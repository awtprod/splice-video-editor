//! Playback: decode ahead of the playhead in the play direction.
//!
//! A [`PlaybackSession`] keeps one `splice-media` [`ReadAhead`] per run of source frames the
//! playhead is in (or is about to reach), started at the frame the sequence needs and moving in
//! the play direction at the step the clip's speed and the play rate need. The next second of
//! the sequence is looked over once, so a clip starts from frames that are already decoded, and
//! a cut inside one file has a decoder waiting on either side of it.
//!
//! A frame that is not ready in time is decoded synchronously (and counted as a miss), so every
//! frame drawn is the one asked for. A monitor playing against a clock sets
//! [`PlaybackSession::hold_late`] instead: a late source keeps showing the newest picture it
//! has, the others go on, and a decoder that has fallen far behind starts again at a keyframe
//! ahead of the playhead rather than decoding pictures nobody will see.
//!
//! **Memory.** The pictures queued by all the decoders and those in the frame cache together keep
//! to [`EngineOptions::cache_bytes`], whatever their size: half of it is for the queues of the
//! sources that play, a quarter for clips prepared ahead, and the cache has what they leave. (One
//! picture each decoder may always queue, however large.) What the decoders themselves need comes
//! on top (some twenty pictures with eight threads), so there are few: one that is done with its
//! clip goes on to the next in the same file, and no more than one waits for a clip ahead when two
//! would need more than half that limit again.
//!
//! [`EngineOptions::cache_bytes`]: crate::EngineOptions::cache_bytes

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use splice_media::{Direction, FrameIndex, PooledDecoder, ReadAhead, Time, VideoFrame};
use splice_model::{FrameRate, Project};
use splice_render::Gpu;

use crate::plan::{self, Content, SequenceId, Strictness};
use crate::{Engine, FrameReport, Result};

/// Clips prepared ahead of the playhead at once (each holds a decoder and its queue).
const MAX_PREPARED: usize = 4;
/// Decoders kept a little for a clip that comes back to them, at most.
const MAX_IDLE: usize = 2;
/// Timeline frames looked over in the first pass at most (fast shuttle skips between them).
const MAX_LOOKED: i64 = 240;
/// How far a late picture may fall behind before its decoder starts again ahead of the playhead.
const MAX_LAG: f64 = 0.4;
/// And how far before it does so even for a keyframe more than a second ahead.
const LOST: f64 = 1.0;
/// The head start given to a decoder that starts again ahead of the playhead.
const LEAD: f64 = 0.15;
/// The longest a clip's very first picture is waited for (the picture before stays up).
const FIRST: Duration = Duration::from_secs(2);

/// How playback went.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct PlaybackStats {
    pub frames: u64,
    /// Source frames that were decoded ahead and waiting.
    pub ready: u64,
    /// Source frames that had to be decoded when asked for.
    pub missed: u64,
    /// Source frames that were late: a picture before them was shown in their place
    /// ([`PlaybackSession::hold_late`]).
    pub held: u64,
    pub restarts: u64,
    /// Times a decoder that could not keep up went on from a keyframe ahead.
    pub jumps: u64,
}

/// A source frame the sequence shows at a timeline frame.
struct Wanted {
    path: PathBuf,
    /// The source frame, and the timeline frame that shows it.
    n: u64,
    at: i64,
    step: u64,
    /// Source frames per timeline frame.
    pace: f64,
    backwards: bool,
}

impl Wanted {
    /// Whether both are the same frame of the same file.
    fn same(&self, o: &Wanted) -> bool {
        self.path == o.path && self.n == o.n
    }
}

struct Worker {
    path: PathBuf,
    ahead: ReadAhead,
    /// The stamp of the file version it decodes, and the cache key its frames go under: a file
    /// overwritten in place gets a new worker, and the old one's frames are forgotten.
    stamp: Option<splice_raw::sequence::Stamp>,
    source: Option<splice_media::SourceId>,
    index: std::sync::Arc<FrameIndex>,
    /// Source frames per second, and how many times the pictures are halved.
    fps: f64,
    reduce: u8,
    /// The bytes of a picture as it is decoded, and the threads that decode them.
    frame_bytes: usize,
    threads: usize,
    generation: u64,
    direction: Direction,
    step: u64,
    /// The source frame last asked for and the timeline frame that showed it (at the start: the
    /// first one it was made for).
    due: (u64, i64),
    /// Where decoding began: `due`'s, or a keyframe ahead after a jump.
    from: u64,
    /// The last frame handed to the engine: shown again while the next one is late, and taken
    /// once when the program and the multicam viewer show the same angle.
    shown: Option<VideoFrame>,
    /// When it was last read for the picture on screen, and in which round of reading
    /// ([`PlaybackSession::round`]); `None`: prepared for a clip ahead.
    used: Option<(Instant, u64)>,
}

impl Worker {
    /// Whether `w` goes on from what this worker plays: the clock may have moved any number of
    /// timeline frames, but the source must have moved with it.
    fn follows(&self, w: &Wanted, reduce: u8) -> bool {
        self.off(w, reduce).is_some()
    }

    /// How many frames `w` is from where this worker's source would be by now, if it goes on
    /// from there.
    fn off(&self, w: &Wanted, reduce: u8) -> Option<f64> {
        let direction = direction(w.backwards);
        if self.path != w.path || self.direction != direction || self.step != w.step || self.reduce != reduce {
            return None;
        }
        let forward = |a: u64, b: u64| if w.backwards { a as f64 - b as f64 } else { b as f64 - a as f64 };
        let clock = (w.at - self.due.1).unsigned_abs() as f64;
        // The playhead went elsewhere, if to the same clip.
        if clock * w.pace > 3.0 * self.fps * self.step as f64 + self.step as f64 {
            return None;
        }
        let slack = (2 * self.step + 2) as f64 + clock * w.pace * 0.25;
        let off = (forward(self.due.0, w.n) - clock * w.pace).abs();
        (off <= slack).then_some(off)
    }

    /// Leaves where it was for `w`.
    fn go(&mut self, w: &Wanted) {
        (self.direction, self.step, self.due, self.shown) = (direction(w.backwards), w.step, (w.n, w.at), None);
        self.play(w.n);
    }

    /// About what its decoder keeps for itself, in bytes: the pictures its threads are at work
    /// on and those they refer to.
    fn own_bytes(&self) -> usize {
        self.frame_bytes * (self.threads + 12)
    }

    /// Whether it plays (or was read within the last few rounds: the program and the multicam
    /// viewer each read in a round of their own).
    fn plays(&self, round: u64) -> bool {
        self.used.is_some_and(|(_, r)| round - r <= 3)
    }

    /// Whether it is done with the clip it played.
    fn idle(&self, round: u64) -> bool {
        self.used.is_some() && !self.plays(round)
    }

    fn play(&mut self, from: u64) {
        self.from = from;
        self.generation = self.ahead.play(from, self.direction, self.step);
    }
}

fn direction(backwards: bool) -> Direction {
    if backwards { Direction::Reverse } else { Direction::Forward }
}

/// A decoder being opened away from the thread that draws.
type Opening = mpsc::Receiver<splice_media::Result<PooledDecoder>>;

/// Decodes ahead of a moving playhead.
pub struct PlaybackSession {
    sequence: SequenceId,
    /// Timeline frames per displayed frame: 1 normal speed, 2 double, −1 reverse.
    rate: f64,
    /// How far ahead clips that are about to start are prepared.
    pub lookahead: Time,
    /// Frames each worker keeps queued.
    pub depth: usize,
    /// The longest the frame being shown waits, in all, for its sources' decode-ahead frames
    /// before they are decoded here; never more than one frame slot at the play rate. Sources
    /// that are only being prepared (look-ahead) are never waited for.
    pub wait: Duration,
    /// Shows the newest picture a source has when the one due is late, instead of decoding the
    /// one due there and then: for a monitor playing against a clock
    /// ([`FrameReport::repeated`], [`PlaybackStats::held`]). Off: every frame drawn is exact.
    pub hold_late: bool,
    workers: Vec<Worker>,
    opening: HashMap<PathBuf, Opening>,
    /// Files that did not open ahead of their clip: they are told when it is reached.
    failed: HashSet<PathBuf>,
    /// The last timeline frame looked over for clips to prepare.
    looked: Option<i64>,
    /// Counts the times the sources were read ([`PlaybackSession::feed`]).
    round: u64,
    repeated: bool,
    is_ahead: bool,
    stats: PlaybackStats,
}

impl PlaybackSession {
    pub fn new(sequence: SequenceId, rate: f64) -> PlaybackSession {
        PlaybackSession {
            sequence,
            rate: if rate.is_finite() && rate != 0.0 { rate } else { 1.0 },
            lookahead: Time::from_secs(1),
            depth: 12,
            wait: Duration::from_millis(40),
            hold_late: false,
            workers: Vec::new(),
            opening: HashMap::new(),
            failed: HashSet::new(),
            looked: None,
            round: 0,
            repeated: false,
            is_ahead: false,
            stats: PlaybackStats::default(),
        }
    }

    /// Changes the play rate (direction and speed); workers restart where needed.
    pub fn set_rate(&mut self, rate: f64) {
        if rate.is_finite() && rate != 0.0 && rate != self.rate {
            self.rate = rate;
            self.looked = None;
        }
    }

    pub fn stats(&self) -> PlaybackStats {
        self.stats
    }

    /// Whether every source of the last picture was ahead when it was asked for, with all it may
    /// queue ready: its decoder has time to spare.
    pub fn is_ahead(&self) -> bool {
        self.is_ahead
    }

    /// Renders the frame at `time` into `target` (as [`Engine::render`]) and keeps decoding
    /// ahead for the frames after it.
    pub fn render(
        &mut self,
        engine: &mut Engine,
        gpu: &Gpu,
        project: &Project,
        time: Time,
        target: &wgpu::Texture,
    ) -> Result<FrameReport> {
        let seq = plan::sequence(project, &self.sequence)?;
        let rate = seq.frame_rate;
        let frame = rate.frame_floor(time);
        let now = Instant::now();
        // One engine frame for the look-ahead and the render: each file is stamped once.
        engine.begin_frame();
        engine.in_session = true;
        let report = (|| {
            let wanted = self.wanted(engine, seq, frame, false, true)?.0;
            self.feed(engine, &wanted, rate, now)?;
            self.look_ahead(engine, seq, frame)?;
            self.stats.frames += 1;
            engine.render(gpu, project, &self.sequence, time, target)
        })();
        // On every way out (a frame that fails to plan included): otherwise the engine would
        // stay "in a session", never start a new stamp frame, and keep drawing an overwritten
        // file's old picture on the paused monitor.
        self.leave(engine);
        report.map(|r| FrameReport { repeated: self.repeated, ..r })
    }

    fn leave(&self, engine: &mut Engine) {
        engine.prefetched.clear();
        engine.standing_in = false;
        engine.in_session = false;
    }

    /// The source frames timeline frame `f` shows, sources inside nested sequences too, at the
    /// speed and direction through every level. With `known`, files the engine has not opened
    /// yet are left out and returned. `raw`: camera RAW starts reading there.
    fn wanted(
        &self,
        engine: &mut Engine,
        seq: &Project,
        f: i64,
        known: bool,
        raw: bool,
    ) -> Result<(Vec<Wanted>, Vec<PathBuf>)> {
        let (mut out, mut unknown) = (Vec::<Wanted>::new(), Vec::new());
        if f < 0 {
            return Ok((out, unknown));
        }
        let plan = plan::plan_frame(seq, f, Strictness::Monitor)?;
        for (owner, layer, speed, reverse) in crate::nest::video_layers(seq, &plan) {
            if let Content::Video { media, time, pick, .. } = &layer.content {
                let Some(m) = owner.media_by_id(media) else { continue };
                let Some(path) = engine.resolve(m) else { continue };
                let step = (speed * self.rate.abs()).round().max(1.0) as u64;
                let backwards = reverse != (self.rate < 0.0);
                // Camera RAW reads ahead on its own workers (not the FFmpeg decoder pool).
                let signed = if backwards { -(step as i64) } else { step as i64 };
                if engine.is_raw(m, &path) {
                    if raw {
                        engine.raw_ahead(m, &path, *time, *pick, signed);
                    }
                    continue;
                }
                if known && !engine.is_open(&path) {
                    if !self.failed.contains(&path) {
                        unknown.push(path);
                    }
                    continue;
                }
                let Ok((_, n)) = engine.locate(&path, *time, *pick) else { continue };
                out.push(self.want(engine, seq.frame_rate, path, n, f, speed, backwards));
            }
        }
        Ok((out, unknown))
    }

    #[allow(clippy::too_many_arguments)]
    fn want(
        &self,
        engine: &Engine,
        rate: FrameRate,
        path: PathBuf,
        n: u64,
        at: i64,
        speed: f64,
        backwards: bool,
    ) -> Wanted {
        let step = (speed * self.rate.abs()).round().max(1.0) as u64;
        let fps = engine.index_of(&path).and_then(|i| i.1).unwrap_or(rate.as_f64());
        Wanted { path, n, at, step, pace: speed * fps / rate.as_f64(), backwards }
    }

    /// Looks over the timeline between the last frame looked at and `lookahead` from now, and
    /// starts decoding what will be needed there.
    fn look_ahead(&mut self, engine: &mut Engine, seq: &Project, frame: i64) -> Result<()> {
        let sign = if self.rate < 0.0 { -1 } else { 1 };
        let reach =
            (seq.frame_rate.frame_round(self.lookahead) as f64 * self.rate.abs()).round().clamp(1.0, 1e6) as i64;
        let end = frame + sign * reach;
        // Looked over already up to here, unless the playhead went elsewhere.
        let from = self.looked.filter(|l| (0..=reach).contains(&((l - frame) * sign))).unwrap_or(frame);
        let stride = ((end - from).abs() / MAX_LOOKED).max(1);
        let mut f = from;
        'look: while (end - f) * sign > 0 {
            f = if (end - f).abs() <= stride { end } else { f + sign * stride };
            // With a clock to keep, opening a file waits on its own thread; without one, here.
            let (wanted, unknown) = self.wanted(engine, seq, f, self.hold_late, f == end)?;
            if let Some(path) = unknown.first() {
                match self.opened(engine, path) {
                    // Back to the pool, where the engine finds it and its index.
                    Some(Ok(decoder)) => {
                        drop(decoder);
                        let _ = engine.locate(path, Time::ZERO, plan::Pick::First);
                    }
                    Some(Err(_)) => {
                        self.failed.insert(path.clone());
                    }
                    None => {}
                }
                break 'look;
            }
            let mut claimed = Vec::new();
            for (i, w) in wanted.iter().enumerate() {
                if wanted[..i].iter().any(|o| o.same(w)) {
                    continue;
                }
                let goes_on = |k: &usize| !claimed.contains(k) && self.workers[*k].follows(w, engine.reduce);
                if let Some(k) = (0..self.workers.len()).find(goes_on) {
                    claimed.push(k);
                    continue;
                }
                let prepared = self.workers.iter().filter(|k| k.used.is_none());
                if prepared.clone().count() >= MAX_PREPARED {
                    break 'look;
                }
                // One that is done with its clip in this file goes there; else another is opened,
                // while those that wait their turn need no more than half of what the pictures may.
                let (waiting, own) = prepared.fold((0, 0), |(n, b), k| (n + 1, b + k.own_bytes()));
                let (round, reduce) = (self.round, engine.reduce);
                let done = |k: &Worker| k.path == w.path && k.reduce == reduce && k.idle(round);
                if let Some(k) = self.workers.iter().position(done) {
                    self.workers[k].go(w);
                    self.workers[k].used = None;
                    self.stats.restarts += 1;
                    claimed.push(k);
                    continue;
                }
                if waiting > 0 && own + own / waiting > engine.cache.budget() / 2 {
                    break 'look;
                }
                let decoder = if self.hold_late {
                    let Some(d) = self.opened(engine, &w.path) else { break 'look };
                    d
                } else {
                    self.checkout(engine, &w.path, self.streams())
                };
                // Not here: a file that does not open is told when its clip is reached.
                if let Ok(d) = decoder {
                    self.start(engine, w, d)?;
                    claimed.push(self.workers.len() - 1);
                }
            }
            self.looked = Some(f);
        }
        self.share(engine);
        Ok(())
    }

    /// Shares the room for queued pictures between the decoders (see the module's Memory).
    fn share(&mut self, engine: &Engine) {
        let round = self.round;
        let budget = engine.cache.budget();
        let playing = self.workers.iter().filter(|w| w.plays(round)).count().max(1);
        let prepared = self.workers.iter().filter(|w| w.used.is_none()).count().max(1);
        for w in &self.workers {
            match w.used {
                None => w.ahead.set_limit(budget / 4 / prepared, false),
                Some(_) if w.plays(round) => w.ahead.set_limit(budget / 2 / playing, false),
                // What it has queued is of no use where it was.
                Some(_) => w.ahead.set_limit(0, true),
            }
        }
    }

    /// How many sources play now: what the machine's threads are shared between.
    fn streams(&self) -> usize {
        self.workers.iter().filter(|w| w.plays(self.round)).count().max(1)
    }

    fn checkout(&self, engine: &mut Engine, path: &Path, streams: usize) -> splice_media::Result<PooledDecoder> {
        engine.hand_over(path);
        engine.pool.checkout_playing(path, engine.reduce, streams)
    }

    /// The decoder opened for `path` on another thread, once it is there.
    fn opened(&mut self, engine: &mut Engine, path: &Path) -> Option<splice_media::Result<PooledDecoder>> {
        if let Some(rx) = self.opening.get(path) {
            let got = match rx.try_recv() {
                Ok(d) => Some(d),
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => None,
            };
            self.opening.remove(path);
            return got.filter(|d| d.as_ref().map_or(true, |d| d.reduce() == engine.reduce));
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let (pool, file, reduce, streams) = (engine.pool.clone(), path.to_path_buf(), engine.reduce, self.streams());
        engine.hand_over(path);
        let open = move || {
            // The session may be gone by now: the decoder then goes back to the pool.
            let _ = tx.send(pool.checkout_playing(&file, reduce, streams));
        };
        match std::thread::Builder::new().name("splice-open".into()).spawn(open) {
            Ok(_) => {
                self.opening.insert(path.to_path_buf(), rx);
                None
            }
            Err(_) => Some(self.checkout(engine, path, streams)),
        }
    }

    /// Starts a worker at `w`.
    fn start(&mut self, engine: &mut Engine, w: &Wanted, decoder: PooledDecoder) -> Result<()> {
        let source = decoder.source_id();
        let (index, reduce) = (decoder.index().clone(), decoder.reduce());
        let fps = decoder.info().model_frame_rate().map_or(30.0, |r| r.as_f64());
        let info = decoder.info();
        // (Two bytes a sample when the format says ten bits or more: "yuv420p10le", "p010le".)
        let deep = info.pix_fmt.contains("10") || info.pix_fmt.contains("12") || info.pix_fmt.contains("16");
        let samples = info.width as usize * info.height as usize * 3 / 2;
        let (frame_bytes, threads) = (samples * if deep { 2 } else { 1 }, info.threads);
        let ahead = ReadAhead::for_decoder(decoder, engine.cache.clone(), self.depth)?;
        ahead.set_limit(engine.cache.budget() / 4 / MAX_PREPARED, false);
        let mut worker = Worker {
            path: w.path.clone(),
            ahead,
            stamp: engine.stamp_of(&w.path),
            source,
            index,
            fps,
            reduce,
            frame_bytes,
            threads,
            generation: 0,
            direction: direction(w.backwards),
            step: w.step,
            due: (w.n, w.at),
            from: w.n,
            shown: None,
            used: None,
        };
        worker.play(w.n);
        self.stats.restarts += 1;
        self.workers.push(worker);
        Ok(())
    }

    /// Draws the multi-angle viewer (as [`Engine::render_multicam`]) and keeps decoding every
    /// angle ahead in the play direction, so a live grid plays from decoded-ahead frames. Call
    /// it beside [`PlaybackSession::render`] once per displayed frame.
    pub fn render_multicam(
        &mut self,
        engine: &mut Engine,
        gpu: &Gpu,
        project: &Project,
        position: &crate::MulticamPosition,
        target: &wgpu::Texture,
    ) -> Result<crate::GridReport> {
        let seq = plan::sequence(project, &self.sequence)?;
        let rate = seq.frame_rate;
        let now = Instant::now();
        engine.begin_frame();
        engine.in_session = true;
        let clip = seq.clip(&position.clip);
        let speed = clip.map_or(1.0, |c| c.speed());
        let backwards = clip.is_some_and(|c| c.is_reverse()) != (self.rate < 0.0);
        let step = (speed * self.rate.abs()).round().max(1.0) as u64;
        // The timeline frame the multicam's own time stands for.
        let at = clip.map_or(0, |c| {
            let local = (position.time - c.source_in).as_secs_f64() / speed.max(1e-6);
            (local * rate.as_f64()).round() as i64 * if c.is_reverse() { -1 } else { 1 }
        });
        let mut wanted: Vec<Wanted> = Vec::new();
        if let Some(media) = seq.media_by_id(&position.media) {
            for i in 0..position.angles {
                let Ok((item, span)) = splice_model::editorial::angle(seq, media, i) else { continue };
                if span.source_at(position.time).is_none() {
                    continue;
                }
                let (t, pick) = crate::multicam::angle_time(&span, position);
                let Ok((root, sub_in)) = plan::root_media(seq, item) else { continue };
                if root.nested_project.is_some() || plan::is_still(root) || root.native_generator.is_some() {
                    continue;
                }
                let Some(path) = engine.resolve(root) else { continue };
                let signed = if backwards { -(step as i64) } else { step as i64 };
                if engine.raw_ahead(root, &path, t + sub_in, pick, signed).is_some() {
                    continue;
                }
                let Ok((_, n)) = engine.locate(&path, t + sub_in, pick) else { continue };
                if !wanted.iter().any(|w| w.path == path) {
                    wanted.push(self.want(engine, rate, path, n, at, speed, backwards));
                }
            }
        }
        let fed = self.feed(engine, &wanted, rate, now);
        let playing = true;
        let report = fed.and_then(|()| engine.render_multicam(gpu, project, &self.sequence, position, playing, target));
        self.leave(engine);
        report
    }

    /// Finds (or starts) a worker per wanted source and hands the frames needed now to the
    /// engine.
    fn feed(&mut self, engine: &mut Engine, wanted: &[Wanted], rate: FrameRate, now: Instant) -> Result<()> {
        // A file overwritten in place (or whose stamp cannot be read) since its worker started:
        // the worker and every frame it decoded go, and its decoder is not reused.
        let mut gone = Vec::new();
        self.workers.retain(|w| {
            let stamp = engine.stamp_of(&w.path);
            let stale = stamp.is_none() || w.stamp != stamp;
            if stale {
                gone.push((w.path.clone(), w.source));
            }
            !stale
        });
        for (path, source) in gone {
            engine.pool.forget(&path);
            if let Some(id) = source {
                engine.cache.forget(id);
            }
            self.looked = None;
        }
        self.round += 1;
        // Which worker plays each one. Those that go on where they are first, so that a cut
        // does not take a decoder another clip still reads. Never one for two different frames:
        // a decoder that has gone on to the later of them has nothing for the other.
        let streams = (0..wanted.len()).filter(|&i| !wanted[..i].iter().any(|w| w.same(&wanted[i]))).count().max(1);
        let mut taken: Vec<Option<usize>> = vec![None; wanted.len()];
        for (i, w) in wanted.iter().enumerate() {
            if let Some(j) = (0..i).find(|&j| wanted[j].same(w) && taken[j].is_some()) {
                taken[i] = taken[j];
                continue;
            }
            // The one playing nearest, a clip on screen before one prepared.
            let near = (0..self.workers.len())
                .filter(|k| !taken.contains(&Some(*k)))
                .filter_map(|k| Some((self.workers[k].off(w, engine.reduce)?, self.workers[k].used.is_none(), k)));
            taken[i] = near.min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1))).map(|(.., k)| k);
        }
        for (i, w) in wanted.iter().enumerate() {
            if taken[i].is_some() {
                continue;
            }
            // One wanted twice at the same place shares the worker the first one started.
            if let Some(k) = (0..i).find(|&j| wanted[j].same(w)).and_then(|j| taken[j]) {
                taken[i] = Some(k);
                continue;
            }
            // A decoder of this file that played and is not needed where it is moves here.
            let idle = (0..self.workers.len()).find(|&k| {
                let o = &self.workers[k];
                o.path == w.path && o.reduce == engine.reduce && o.used.is_some() && !taken.contains(&Some(k))
            });
            taken[i] = Some(match idle {
                Some(k) => {
                    self.workers[k].go(w);
                    self.stats.restarts += 1;
                    k
                }
                None => {
                    let decoder = self
                        .checkout(engine, &w.path, streams)
                        .map_err(|e| crate::EngineError::Media(w.path.display().to_string(), e))?;
                    self.start(engine, w, decoder)?;
                    let k = self.workers.len() - 1;
                    // The resolution went down while it plays: its last picture stays up until
                    // the first smaller one comes. (Never the other way: a small picture is not
                    // kept as a whole one.)
                    let shown = self.workers[..k].iter().find(|o| {
                        o.path == w.path && o.reduce < engine.reduce && o.due.0.abs_diff(w.n) <= 2 * w.step + 2
                    });
                    let shown = shown.and_then(|o| o.shown.clone());
                    self.workers[k].shown = shown;
                    k
                }
            });
        }
        // Take the frames needed now out of the queues (the cache keeps them for the render),
        // waiting at most one frame slot in all; sources being prepared are left to decode.
        let slot = Duration::from_secs_f64(1.0 / (rate.as_f64() * self.rate.abs()).max(1e-3));
        let deadline = now + self.wait.min(slot);
        (self.repeated, self.is_ahead) = (false, true);
        for (w, k) in wanted.iter().zip(taken) {
            let Some(worker) = k.and_then(|k| self.workers.get_mut(k)) else { continue };
            worker.used = Some((now, self.round));
            self.is_ahead &= worker.ahead.is_ahead();
            let moved = worker.due.0 != w.n;
            worker.due = (w.n, w.at);
            // Never a picture whose time has not come yet (the clock went back a little): the one
            // due is then decoded for the drawing.
            let early = |f: &VideoFrame| if w.backwards { f.frame_number < w.n } else { f.frame_number > w.n };
            let stands_in = |worker: &Worker| self.hold_late && worker.shown.as_ref().is_some_and(|f| !early(f));
            let has = |worker: &Worker| worker.shown.as_ref().is_some_and(|f| f.frame_number == w.n);
            if !has(worker) {
                let left = deadline.saturating_duration_since(Instant::now());
                let got = if self.hold_late {
                    // One already told late is not waited for again.
                    let left = if moved || worker.shown.is_none() { left } else { Duration::ZERO };
                    let first = if worker.shown.is_none() { FIRST } else { left };
                    worker.ahead.wait_due(worker.generation, w.n, worker.direction, first)
                } else {
                    let (g, n) = (worker.generation, w.n);
                    worker.ahead.take(g, n).or_else(|| worker.ahead.wait(g, n, left))
                };
                // Off the step a worker plays at (1.5× speed), the frame is only in the cache.
                let exact = got.as_ref().is_some_and(|f| f.frame_number == w.n);
                let got = match worker.source {
                    Some(id) if self.hold_late && !exact => engine.cache.get(id, w.n).or(got),
                    _ => got,
                };
                match got {
                    Some(f) => {
                        self.stats.ready += u64::from(f.frame_number == w.n);
                        worker.shown = Some(f);
                    }
                    None => self.repeated |= moved && stands_in(worker),
                }
                if !has(worker) {
                    if stands_in(worker) {
                        self.stats.held += 1;
                        engine.standing_in = true;
                        self.stats.jumps += u64::from(catch_up(worker, w));
                    } else {
                        self.stats.missed += 1;
                    }
                }
            }
            if let Some(f) = &worker.shown
                && (self.hold_late || f.frame_number == w.n)
                && !early(f)
            {
                engine.prefetched.insert((w.path.clone(), w.n), (f.clone(), worker.stamp));
            }
        }
        // Workers no longer read stop, and those prepared for a clip that was not reached.
        let (head, back) = (wanted.first().map(|w| w.at), self.rate < 0.0);
        self.workers.retain(|w| match w.used {
            Some((t, _)) => now.duration_since(t) < Duration::from_secs(2),
            None => {
                head.is_none_or(|h| if back { w.due.1 >= h - 2 * MAX_LOOKED } else { w.due.1 <= h + 2 * MAX_LOOKED })
            }
        });
        let round = self.round;
        while self.workers.iter().filter(|w| w.idle(round)).count() > MAX_IDLE {
            let last = |w: &Worker| w.used.map(|(t, _)| t);
            let oldest = (0..self.workers.len()).filter(|&k| self.workers[k].idle(round));
            let Some(k) = oldest.min_by_key(|&k| last(&self.workers[k])) else { break };
            self.workers.remove(k);
        }
        self.share(engine);
        Ok(())
    }
}

/// Starts a decoder that has fallen more than [`MAX_LAG`] behind `w` again at a keyframe ahead of
/// it: from anywhere else it would first decode pictures whose time has passed.
fn catch_up(worker: &mut Worker, w: &Wanted) -> bool {
    let Some(shown) = worker.shown.as_ref().map(|f| f.frame_number) else { return false };
    // Still on its way to where it was sent.
    let behind = |a: u64, b: u64| if w.backwards { a > b } else { a < b };
    if behind(w.n, worker.from) {
        return false;
    }
    let since = if behind(shown, worker.from) { worker.from } else { shown };
    let second = worker.fps * worker.step as f64;
    let lag = w.n.abs_diff(since) as f64 / second.max(1.0);
    if lag < MAX_LAG {
        return false;
    }
    let lead = (LEAD * second).ceil() as u64;
    let to = if w.backwards {
        // Reverse play decodes a group of pictures at a time: the end of the one before.
        worker.index.gop_start(w.n.saturating_sub(lead)).checked_sub(1)
    } else {
        worker.index.next_gop_start(w.n + lead).filter(|k| lag > LOST || (k - w.n) as f64 <= second)
    };
    match to {
        Some(to) if behind(shown, to) => {
            worker.play(to);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use splice_media::{FrameCache, VideoDecoder, VideoOptions, readahead::Owned};
    use splice_testmedia as tm;

    /// A decoder far behind goes on from the next keyframe that leaves it time to get there, a
    /// decoder a little late stays where it is, and one already sent ahead is left alone.
    #[test]
    fn a_decoder_far_behind_goes_on_from_a_keyframe_ahead() {
        if !tm::has_encoder("libx264") {
            return;
        }
        let dir = tm::scratch("catch-up");
        let codec = ["-c:v", "libx264", "-g", "24", "-bf", "0", "-x264-params", "log-level=error:scenecut=0"];
        let file = tm::numbered(
            &dir.join("g.mp4"),
            &tm::Numbered { rate: "24", seconds: 5.0, codec: &codec, ..Default::default() },
        );
        let dec = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
        let index = dec.index().clone();
        let mut frames = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
        let mut at = |n: u64| Some(frames.seek_frame(n).unwrap());
        let mut worker = Worker {
            path: file.clone(),
            ahead: ReadAhead::for_decoder(Owned(dec), FrameCache::new(1 << 20), 2).unwrap(),
            stamp: None,
            source: None,
            index,
            fps: 24.0,
            reduce: 0,
            frame_bytes: 0,
            threads: 1,
            generation: 0,
            direction: Direction::Forward,
            step: 1,
            due: (0, 0),
            from: 0,
            shown: at(10),
            used: None,
        };
        let want = |n: u64, backwards: bool| Wanted { path: file.clone(), n, at: 0, step: 1, pace: 1.0, backwards };
        assert!(!catch_up(&mut worker, &want(15, false)), "five frames late");
        assert!(!catch_up(&mut worker, &want(21, false)), "a freeze of over a second would be worse");
        assert!(catch_up(&mut worker, &want(24, false)), "fourteen frames late");
        assert_eq!(worker.from, 48, "24 is too near to be reached in time");
        assert!(!catch_up(&mut worker, &want(30, false)), "on its way to 48 already");
        assert!(!catch_up(&mut worker, &want(56, false)), "counted from there");
        assert!(catch_up(&mut worker, &want(60, false)));
        assert_eq!(worker.from, 72);
        (worker.shown, worker.from) = (at(100), 100);
        assert!(!catch_up(&mut worker, &want(118, false)), "there is no keyframe after it");
        // Backwards: the end of the group of pictures before.
        (worker.shown, worker.from, worker.direction) = (at(100), 110, Direction::Reverse);
        assert!(!catch_up(&mut worker, &want(95, true)));
        assert!(catch_up(&mut worker, &want(80, true)));
        assert_eq!(worker.from, 71);
        drop(worker);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
