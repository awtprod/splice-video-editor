//! Playback: decode ahead of the playhead in the play direction.
//!
//! A [`PlaybackSession`] keeps one `splice-media` [`ReadAhead`] per run of source frames the
//! playhead is in (or is about to reach), started at the frame the sequence needs and moving in
//! the play direction at the step the clip's speed and the play rate need. The next second of
//! the sequence is looked over once, so a clip starts from frames that are already decoded, and
//! a cut inside one file has a decoder waiting on either side of it.
//!
//! A frame that is not ready in time is decoded synchronously (and counted as a miss), so every
//! frame drawn is the one asked for.
//!
//! **Against a clock** ([`PlaybackSession::hold_late`], a monitor's) nothing is decoded on the
//! thread that draws, which would take a whole group of pictures and stop every layer meanwhile.
//! What a source shows is, in this order:
//!
//! 1. the picture due, from its decoder's queue or the cache;
//! 2. the newest picture it has of those before it (a late source; the others go on), while a
//!    decoder that has fallen far behind starts again at a keyframe ahead of the playhead rather
//!    than decoding pictures nobody will see;
//! 3. when the clock steps back by up to [`STEP_BACK`] frames inside a clip, the picture that is
//!    up: it was right a moment ago, and will be again in as long;
//! 4. nothing yet: the whole picture before stays on the monitor until its decoder has the first.
//!
//! A picture that cannot be decoded (a damaged file) is what its source shows at its place, as it is
//! at rest and in an export: the frame fails with the decoder's reason, which the decoder's thread
//! has found out. It is said of that picture only: while the one after it is late, the last picture
//! there was is up again. (If there was none yet, it still says so.) In a damaged stretch nothing is
//! waited for longer than a late picture is. Where the file cannot be read at all (a disk with bad
//! sectors, which takes long to say so) each picture due is told so once the last one is
//! [`MAX_LAG`] old, until the decoder has read one again.
//!
//! A cut starts anew. A clip that begins behind where the decoder of the one before it is, by one
//! frame or a thousand, is never played by that decoder as it goes on: it has one prepared, or one
//! that is done with its clip is sent there. And no picture from before a cut stands in after it,
//! nor one that the cut left out, unless the clip goes on where the last one ended.
//!
//! **Memory.** The pictures queued by all the decoders and those in the frame cache together keep
//! to [`EngineOptions::cache_bytes`], whatever their size: half of it is for the queues of the
//! sources that play, a quarter for clips prepared ahead, and the cache has what they leave. (One
//! picture each decoder may always queue, however large; one that is done with its clip has none.)
//! What the decoders themselves need comes
//! on top (some twenty pictures with eight threads), so there are few: one that is done with its
//! clip goes on to the next in the same file, and no more than one waits for a clip ahead when two
//! would need more than half that limit again.
//!
//! [`EngineOptions::cache_bytes`]: crate::EngineOptions::cache_bytes

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use splice_media::{Decoded, Direction, FrameIndex, PooledDecoder, ReadAhead, Time, VideoFrame, readahead};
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
/// How long a clip's very first picture is waited for at a time (the picture before stays up).
const FIRST: Duration = Duration::from_secs(2);
/// How many timeline frames the clock may step back within a clip while the picture that is up
/// stays: a sound clock is sometimes put right by one or two.
pub const STEP_BACK: i64 = 2;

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
    /// Source frames that cannot be decoded: told in their place.
    pub lost: u64,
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
    /// Which clip shows it ([`crate::nest::VideoLayer::place`]); `None`: the multicam viewer, which
    /// goes along with the clip it is about.
    place: Option<u64>,
}

/// A source frame, the timeline frame that shows it, and the clip.
#[derive(Clone, Copy)]
struct Spot {
    n: u64,
    at: i64,
    place: Option<u64>,
}

impl Wanted {
    fn spot(&self) -> Spot {
        Spot { n: self.n, at: self.at, place: self.place }
    }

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
    /// What was last asked of it (at the start: the first frame it was made for), and the last it
    /// will be asked for as far as the timeline has been looked over.
    due: Spot,
    planned: Spot,
    /// It is done with its clip and has given back its pictures: it goes on only where it is sent.
    rests: bool,
    /// Where decoding began (`due`'s, or a keyframe ahead after a jump), or where the clip did that
    /// it went on to: nothing before that is shown for it.
    from: u64,
    /// What it shows, handed to the engine: again while the next one is late, and taken once when
    /// the program and the multicam viewer show the same angle. That a picture is lost, too.
    shown: Option<Decoded>,
    /// The last picture there was, for when the one after a lost one is late.
    picture: Option<VideoFrame>,
    /// How many times that picture is halved, when another decoder made it (the resolution went
    /// down since): it is not kept as one of this decoder's.
    lent: Option<u8>,
    /// How far its decoder has come: the last frame it handed out or left out. Not what is shown,
    /// which may be older or a message.
    reached: u64,
    /// When it was last read for the picture on screen, and in which round of reading
    /// ([`PlaybackSession::round`]); `None`: prepared for a clip ahead.
    used: Option<(Instant, u64)>,
}

impl Worker {
    /// How many frames `w` is from where this worker's source would be by then if it goes on from
    /// `spot` (where it is, or will be); `None` when `w` is not reached that way. The clock may
    /// have moved any number of timeline frames, but the source must have moved with it.
    fn off(&self, spot: Spot, w: &Wanted, reduce: u8) -> Option<f64> {
        let direction = direction(w.backwards);
        if self.rests
            || self.path != w.path
            || self.direction != direction
            || self.step != w.step
            || self.reduce != reduce
        {
            return None;
        }
        let forward = |a: u64, b: u64| if w.backwards { a as f64 - b as f64 } else { b as f64 - a as f64 };
        let clock = (w.at - spot.at).unsigned_abs() as f64;
        let on = forward(spot.n, w.n);
        let past = self.shown.as_ref().map_or(0.0, |f| -forward(f.number(), w.n));
        // (Sent ahead to a keyframe, for being late.)
        let past_it = past > 0.0 || forward(self.from, w.n) < 0.0;
        if same_clip(spot, w) && on < 0.0 {
            // The clock stepped back: by a little, also from the picture that is up.
            let little = |by: f64, frames: f64| by <= frames * w.pace + 1.0;
            let stays = clock <= STEP_BACK as f64 && little(-on, clock) && little(past, STEP_BACK as f64);
            return stays.then_some(-on);
        }
        if !same_clip(spot, w) && (on < 0.0 || past_it) {
            // A cut to what its decoder has left behind.
            return None;
        }
        // The playhead went elsewhere, if to the same clip.
        if clock * w.pace > 3.0 * self.fps * self.step as f64 + self.step as f64 {
            return None;
        }
        let slack = (2 * self.step + 2) as f64 + clock * w.pace * 0.25;
        let off = (on - clock * w.pace).abs();
        (off <= slack).then_some(off)
    }

    /// Whether `w`'s clip goes on where the one before it ended (a cut through one take): what is
    /// up may stay. After a longer stand the two only happen to be as far apart as the clock went.
    fn goes_on(&self, w: &Wanted) -> bool {
        w.n.abs_diff(self.due.n) as f64 <= MAX_LAG * self.fps * self.step as f64
            && self.off(self.due, w, self.reduce).is_some_and(|off| off <= 1.0)
    }

    /// Leaves where it was for `w`.
    fn go(&mut self, w: &Wanted) {
        (self.direction, self.step, self.rests) = (direction(w.backwards), w.step, false);
        (self.shown, self.picture) = (None, None);
        (self.due, self.planned) = (w.spot(), w.spot());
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

    /// The first picture at `w`, however long its decoder takes: it is on its way there, and
    /// decoding the same again for the drawing would take longer. A decoder that is past it already
    /// is sent back. One that cannot be decoded is told as soon as the decoder knows. `None`: the
    /// decoder's thread has ended.
    fn first(&mut self, w: &Wanted) -> Option<Decoded> {
        let mut sent = false;
        loop {
            let got = self.ahead.wait_due(self.generation, w.n, self.direction, FIRST);
            // (One that skips pictures may have none from here on that is due.)
            if got.as_ref().is_some_and(|f| !self.left_out(f)) {
                return got;
            }
            if !self.ahead.is_coming(self.generation, w.n) {
                if std::mem::replace(&mut sent, true) {
                    return None;
                }
                self.play(w.n);
            }
        }
    }

    /// Whether a picture is from before where its clip began (or decoding was sent to).
    fn left_out(&self, f: &Decoded) -> bool {
        if self.direction == Direction::Reverse { f.number() > self.from } else { f.number() < self.from }
    }

    fn play(&mut self, from: u64) {
        (self.from, self.reached) = (from, from);
        self.generation = self.ahead.play(from, self.direction, self.step);
    }
}

fn same_clip(spot: Spot, w: &Wanted) -> bool {
    spot.place == w.place || spot.place.is_none() || w.place.is_none()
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
        for l in crate::nest::video_layers(seq, &plan) {
            let (owner, layer, speed, reverse) = (l.seq, l.layer, l.speed, l.reverse);
            if let Content::Video { media, time, pick, .. } = &layer.content {
                let Some(m) = owner.media_by_id(media) else { continue };
                let clip = owner.clip(&layer.clip).map(|c| c.as_ref());
                let Some((path, is_raw)) = engine.shown_file(clip, m) else { continue };
                let step = (speed * self.rate.abs()).round().max(1.0) as u64;
                let backwards = reverse != (self.rate < 0.0);
                // Camera RAW reads ahead on its own workers (not the FFmpeg decoder pool).
                let signed = if backwards { -(step as i64) } else { step as i64 };
                if is_raw {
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
                out.push(self.want(engine, seq.frame_rate, path, (n, f, Some(l.place)), speed, backwards));
            }
        }
        Ok((out, unknown))
    }

    fn want(
        &self,
        engine: &Engine,
        rate: FrameRate,
        path: PathBuf,
        (n, at, place): (u64, i64, Option<u64>),
        speed: f64,
        backwards: bool,
    ) -> Wanted {
        let step = (speed * self.rate.abs()).round().max(1.0) as u64;
        let fps = engine.index_of(&path).and_then(|i| i.1).unwrap_or(rate.as_f64());
        Wanted { path, n, at, step, pace: speed * fps / rate.as_f64(), backwards, place }
    }

    /// Looks over the timeline between the last frame looked at and `lookahead` from now, and
    /// starts decoding what will be needed there.
    fn look_ahead(&mut self, engine: &mut Engine, seq: &Project, frame: i64) -> Result<()> {
        let sign = if self.rate < 0.0 { -1 } else { 1 };
        let reach =
            (seq.frame_rate.frame_round(self.lookahead) as f64 * self.rate.abs()).round().clamp(1.0, 1e6) as i64;
        let end = frame + sign * reach;
        // Looked over already up to here, unless the playhead went elsewhere.
        let looked = self.looked.filter(|l| (0..=reach).contains(&((l - frame) * sign)));
        if looked.is_none() {
            self.workers.iter_mut().for_each(|k| k.planned = k.due);
        }
        let from = looked.unwrap_or(frame);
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
                let goes_on = |k: &usize| {
                    let o = &self.workers[*k];
                    !claimed.contains(k) && o.off(o.planned, w, engine.reduce).is_some()
                };
                if let Some(k) = (0..self.workers.len()).find(goes_on) {
                    self.workers[k].planned = w.spot();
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
        for w in &mut self.workers {
            match w.used {
                None => w.ahead.set_limit(budget / 4 / prepared, false),
                // One not read this time has most likely ended, and what comes after it has its
                // pictures queued already.
                Some((_, r)) if w.plays(round) => w.ahead.set_limit(budget / 2 / playing, r != round),
                // What it has queued is of no use where it was.
                Some(_) if !w.rests => {
                    w.ahead.pause();
                    w.rests = true;
                }
                Some(_) => {}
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
            due: w.spot(),
            planned: w.spot(),
            rests: false,
            from: w.n,
            shown: None,
            picture: None,
            lent: None,
            reached: w.n,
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
                let Some((path, is_raw)) = engine.shown_file(clip.map(|c| c.as_ref()), root) else { continue };
                let signed = if backwards { -(step as i64) } else { step as i64 };
                if is_raw {
                    engine.raw_ahead(root, &path, t + sub_in, pick, signed);
                    continue;
                }
                let Ok((_, n)) = engine.locate(&path, t + sub_in, pick) else { continue };
                if !wanted.iter().any(|w| w.path == path) {
                    wanted.push(self.want(engine, rate, path, (n, at, None), speed, backwards));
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
            let near = (0..self.workers.len()).filter(|k| !taken.contains(&Some(*k))).filter_map(|k| {
                let o = &self.workers[k];
                Some((o.off(o.due, w, engine.reduce)?, o.used.is_none(), k))
            });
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
                    let decoder = engine.try_open(&w.path, |e| self.checkout(e, &w.path, streams))?;
                    self.start(engine, w, decoder)?;
                    let k = self.workers.len() - 1;
                    // The resolution went down while it plays: its last picture stays up until
                    // the first smaller one comes. (Never the other way: a small picture is not
                    // kept as a whole one.)
                    let shown = self.workers[..k].iter().find(|o| {
                        let on = if same_clip(o.due, w) { o.off(o.due, w, o.reduce).is_some() } else { o.goes_on(w) };
                        o.reduce < engine.reduce && on
                    });
                    let lent = shown.map(|o| o.lent.unwrap_or(o.reduce));
                    let shown = shown.and_then(|o| o.shown.clone());
                    self.workers[k].lent = lent;
                    self.workers[k].picture = shown.clone().and_then(Decoded::picture);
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
            let moved = worker.due.n != w.n;
            // What was up before a cut stays only where the clip goes on from it.
            if !same_clip(worker.due, w) && !worker.goes_on(w) {
                worker.shown = worker.shown.take().filter(|f| f.number() == w.n);
                worker.picture = None;
                worker.from = w.n;
            }
            // A clip reached far from where its decoder was prepared for: that goes there, rather
            // than play up to it.
            let far = worker.due.n.abs_diff(w.n) as f64 > MAX_LAG * worker.fps;
            if self.hold_late && worker.shown.is_none() && far && worker.ahead.is_coming(worker.generation, w.n) {
                worker.play(w.n);
                self.stats.restarts += 1;
            }
            let place = w.place.or(worker.due.place);
            worker.due = Spot { place, ..w.spot() };
            let has = |worker: &Worker| worker.shown.as_ref().is_some_and(|f| f.number() == w.n);
            if !has(worker) {
                // The clock stepped back: its decoder is past the one due.
                let past = |f: &Decoded| if w.backwards { f.number() < w.n } else { f.number() > w.n };
                let stepped_back = worker.shown.as_ref().is_some_and(past);
                let left = deadline.saturating_duration_since(Instant::now());
                let got = if self.hold_late {
                    // One already told late is not waited for again.
                    let left = if moved && !stepped_back { left } else { Duration::ZERO };
                    if worker.shown.is_none() {
                        worker.first(w)
                    } else {
                        worker.ahead.wait_due(worker.generation, w.n, worker.direction, left)
                    }
                } else {
                    let (g, n) = (worker.generation, w.n);
                    worker.ahead.take(g, n).or_else(|| worker.ahead.wait(g, n, left)).map(Decoded::Picture)
                };
                worker.reached = worker.ahead.reached().unwrap_or(worker.reached);
                // Off the step a worker plays at (1.5× speed), the frame is only in the cache.
                let exact = matches!(&got, Some(Decoded::Picture(f)) if f.frame_number == w.n);
                let got = match worker.source {
                    Some(id) if self.hold_late && !exact => engine.cache.get(id, w.n).map(Decoded::Picture).or(got),
                    _ => got,
                };
                // Late: what is up stays, but that a picture is lost is said of that one only (and of
                // those left out after it at 2× speed and up).
                let late = got.is_none();
                let (direction, step) = (worker.direction, worker.step);
                let told =
                    |f: &Decoded| matches!(f, Decoded::Lost(n, _) if readahead::stands_for(*n, w.n, direction, step));
                let still = worker.shown.as_ref().is_some_and(told);
                let picture = || worker.picture.clone().filter(|_| !still).map(Decoded::Picture);
                if matches!(got, Some(Decoded::Picture(_))) {
                    worker.lent = None;
                }
                worker.shown = got.or_else(picture).or(worker.shown.take());
                if let Some(Decoded::Picture(f)) = &worker.shown {
                    worker.picture = Some(f.clone());
                }
                if self.hold_late && !has(worker) {
                    self.repeated |= late && moved && worker.shown.is_some();
                    self.stats.jumps += u64::from(worker.shown.is_some() && catch_up(worker, w));
                    if let Some(e) = unreadable(worker, w) {
                        worker.shown = Some(Decoded::Lost(w.n, e));
                    }
                }
                match &worker.shown {
                    Some(f) if told(f) => self.stats.lost += 1,
                    Some(Decoded::Picture(f)) if f.frame_number == w.n => self.stats.ready += 1,
                    Some(_) if self.hold_late => {
                        self.stats.held += 1;
                        engine.standing_in = true;
                    }
                    _ => self.stats.missed += 1,
                }
            }
            if let Some(f) = &worker.shown
                && (self.hold_late || f.number() == w.n)
            {
                let halved = worker.lent.unwrap_or(worker.reduce);
                engine.prefetched.insert((w.path.clone(), w.n), (f.clone(), worker.stamp, halved));
            }
        }
        // Workers no longer read stop, and those prepared for a clip that was not reached.
        let (head, back) = (wanted.first().map(|w| w.at), self.rate < 0.0);
        self.workers.retain(|w| match w.used {
            Some((t, _)) => now.duration_since(t) < Duration::from_secs(2),
            None => {
                head.is_none_or(|h| if back { w.due.at >= h - 2 * MAX_LOOKED } else { w.due.at <= h + 2 * MAX_LOOKED })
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

/// Why `w` cannot be shown when its file cannot be read (a disk with bad sectors, which takes long to
/// say so each time): the picture before does not stand in for that for long.
fn unreadable(worker: &Worker, w: &Wanted) -> Option<splice_media::Error> {
    let late = worker.shown.as_ref()?.number().abs_diff(w.n) as f64;
    (late > MAX_LAG * worker.fps * worker.step as f64).then(|| worker.ahead.failing())?
}

/// Starts a decoder that has fallen more than [`MAX_LAG`] behind `w` again at a keyframe ahead of
/// it: from anywhere else it would first decode pictures whose time has passed.
fn catch_up(worker: &mut Worker, w: &Wanted) -> bool {
    // Still on its way to where it was sent.
    let behind = |a: u64, b: u64| if w.backwards { a > b } else { a < b };
    if behind(w.n, worker.from) {
        return false;
    }
    let since = if behind(worker.reached, worker.from) { worker.from } else { worker.reached };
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
        worker.index.next_gop_start(w.n + lead)
    }
    .filter(|k| lag > LOST || k.abs_diff(w.n) as f64 <= second);
    match to {
        Some(to) if behind(since, to) => {
            worker.play(to);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use splice_media::{Error, FrameCache, VideoDecoder, VideoOptions, readahead::Decoder, readahead::Owned};
    use splice_testmedia as tm;
    use std::sync::{Arc, Condvar, Mutex, MutexGuard};

    fn open(file: &Path) -> VideoDecoder {
        VideoDecoder::open(file, &VideoOptions::default()).unwrap()
    }

    /// A worker of `file` at 24 pictures a second that has been given nothing to do.
    fn worker(file: &Path, decoder: impl Decoder, cache: Arc<FrameCache>, n: u64) -> Worker {
        Worker {
            path: file.to_path_buf(),
            stamp: None,
            source: decoder.source_id(),
            index: decoder.index().clone(),
            ahead: ReadAhead::for_decoder(decoder, cache, 2).unwrap(),
            fps: 24.0,
            reduce: 0,
            frame_bytes: 0,
            threads: 1,
            generation: 0,
            direction: Direction::Forward,
            step: 1,
            due: Spot { n, at: 0, place: None },
            planned: Spot { n, at: 0, place: None },
            rests: false,
            from: n,
            shown: None,
            picture: None,
            lent: None,
            reached: n,
            used: None,
        }
    }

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
        let mut worker = worker(&file, Owned(open(&file)), FrameCache::new(1 << 20), 0);
        worker.reached = 10;
        let want = |n: u64, backwards: bool| Wanted {
            path: file.clone(),
            n,
            at: 0,
            step: 1,
            pace: 1.0,
            backwards,
            place: None,
        };
        assert!(!catch_up(&mut worker, &want(15, false)), "five frames late");
        assert!(!catch_up(&mut worker, &want(21, false)), "a freeze of over a second would be worse");
        assert!(catch_up(&mut worker, &want(24, false)), "fourteen frames late");
        assert_eq!(worker.from, 48, "24 is too near to be reached in time");
        assert!(!catch_up(&mut worker, &want(30, false)), "on its way to 48 already");
        assert!(!catch_up(&mut worker, &want(56, false)), "counted from there");
        assert!(catch_up(&mut worker, &want(60, false)));
        assert_eq!(worker.from, 72);
        (worker.reached, worker.from) = (100, 100);
        assert!(!catch_up(&mut worker, &want(118, false)), "there is no keyframe after it");
        // Backwards: the end of the group of pictures before.
        (worker.reached, worker.from, worker.direction) = (100, 110, Direction::Reverse);
        assert!(!catch_up(&mut worker, &want(95, true)));
        assert!(catch_up(&mut worker, &want(80, true)));
        assert_eq!(worker.from, 71);
        // Sent ahead to 48 when a cut comes: the clip that starts at 26 is not for it, though 26 is
        // after what it was last asked for; and if it has to be, it goes back there.
        let clip = |place: u64, n: u64, at: i64| Wanted { at, place: Some(place), ..want(n, false) };
        (worker.reached, worker.direction) = (10, Direction::Forward);
        (worker.due, worker.from) = (clip(1, 24, 24).spot(), 24);
        assert_eq!(worker.off(worker.due, &clip(2, 26, 25), 0), Some(1.0));
        worker.play(48);
        assert!(worker.off(worker.due, &clip(2, 26, 25), 0).is_none(), "past it");
        assert_eq!(worker.off(worker.due, &clip(1, 26, 26), 0), Some(0.0), "the clip it was sent ahead in");
        assert!(worker.ahead.wait_due(worker.generation, 48, Direction::Forward, FIRST).is_some());
        assert_eq!(worker.first(&clip(2, 26, 25)).map(|f| f.number()), Some(26));
        // Nor does one that plays every third picture give the last before the clip begins.
        (worker.step, worker.from) = (3, 24);
        worker.play(24);
        worker.from = 26;
        assert_eq!(worker.first(&clip(2, 26, 25)).map(|f| f.number()), Some(26));
        drop(worker);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A decoder that is late because its file cannot be read: for a moment the last picture stays up,
    /// then it is said, also when nobody waits any more for the one it failed at. One that is late for
    /// another reason, damage too, keeps the picture.
    #[test]
    fn a_file_that_cannot_be_read_is_told_in_time() {
        let dir = tm::scratch("unreadable");
        let codec = ["-c:v", "prores_ks", "-pix_fmt", "yuv422p10le"];
        let good = tm::numbered(
            &dir.join("g.mov"),
            &tm::Numbered { rate: "24", seconds: 4.0, codec: &codec, ..Default::default() },
        );
        let bad = dir.join("b.mov");
        let mut bytes = std::fs::read(&good).unwrap();
        let n = bytes.len();
        bytes[n * 4 / 10..n * 8 / 10].fill(0);
        std::fs::write(&bad, bytes).unwrap();
        for (file, reads) in [(&good, true), (&bad, true), (&good, false)] {
            let dec = open(file);
            if !reads {
                dec.interrupter().abort();
            }
            let mut worker = worker(file, Owned(dec), FrameCache::new(1 << 20), 47);
            worker.shown = Some(Decoded::Lost(47, Error::OutOfRange(47)));
            let want =
                |n: u64| Wanted { path: file.clone(), n, at: 0, step: 1, pace: 1.0, backwards: false, place: None };
            // It has tried 48, and is sent on before anybody took the answer.
            worker.play(48);
            let deadline = Instant::now() + Duration::from_secs(20);
            while worker.ahead.is_coming(worker.generation, 48) {
                assert!(Instant::now() < deadline, "it tries");
                std::thread::sleep(Duration::from_millis(1));
            }
            worker.ahead.pause();
            assert!(unreadable(&worker, &want(56)).is_none(), "nine frames late");
            assert_eq!(unreadable(&worker, &want(57)).is_none(), reads, "ten frames late");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One GPU at a time (the Vulkan loader fails when several are opened and closed at once), as in
    /// the tests outside the crate.
    static SERIAL: Mutex<()> = Mutex::new(());

    /// The turn to use a GPU, a software one, and a monitor of 64×32; `None`: this machine has none.
    fn monitor() -> Option<(MutexGuard<'static, ()>, Gpu, wgpu::Texture)> {
        let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let gpu = match Gpu::new(&splice_render::GpuOptions { software: true, ..Default::default() }) {
            Ok(gpu) => gpu,
            Err(_) if std::env::var_os("SPLICE_ALLOW_NO_GPU").is_some() => return None,
            Err(e) => panic!("{e}"),
        };
        let target = splice_render::Compositor::target(&gpu, 64, 32).unwrap();
        Some((serial, gpu, target))
    }

    /// A 64×32 sequence of 24 frames a second that shows the first `seconds` of `file`.
    fn one_clip(file: &Path, seconds: u32) -> Project {
        let p = serde_json::json!({"name": "s", "width": 64, "height": 32, "fps": 24,
            "media": [{"id": "m", "name": "m", "src": file.to_string_lossy(), "type": "video", "duration": seconds}],
            "clips": [{"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": seconds, "in": 0}]});
        splice_model::migrate::open_any(&p.to_string()).unwrap().project
    }

    /// The turns a [`Paced`] decoder may take, and whether it waits for more. `None`: any number.
    #[derive(Default)]
    struct Turns(Mutex<(Option<u64>, bool)>, Condvar);

    impl Turns {
        /// As many as it likes from now on.
        fn free(&self) {
            *self.0.lock().unwrap() = (None, false);
            self.1.notify_all();
        }
    }

    /// A decoder that takes a turn for each picture it decodes, so that it is as slow as the test
    /// likes on any machine. (What a seek has cost is paid before the next use.)
    struct Paced(VideoDecoder, Arc<Turns>, Duration);

    impl std::ops::Deref for Paced {
        type Target = VideoDecoder;
        fn deref(&self) -> &VideoDecoder {
            &self.0
        }
    }

    impl std::ops::DerefMut for Paced {
        fn deref_mut(&mut self) -> &mut VideoDecoder {
            let sought = self.0.last_seek;
            let new = std::mem::replace(&mut self.2, sought.elapsed) != sought.elapsed;
            let mut owed = 1 + if new { u64::from(sought.frames_decoded) } else { 0 };
            let mut turns = self.1.0.lock().unwrap();
            while let (Some(left), _) = *turns
                && owed > 0
            {
                let paid = left.min(owed);
                owed -= paid;
                *turns = (Some(left - paid), owed > 0);
                if owed > 0 {
                    self.1.1.notify_all();
                    turns = self.1.1.wait(turns).unwrap();
                }
            }
            &mut self.0
        }
    }

    /// Late after a lost picture, the last there was is up again, not the message; and the decoder,
    /// which has come just as far as that, is not taken for one far behind. When it is late because
    /// the file cannot be read, that is said.
    #[test]
    fn who_is_late_after_a_lost_picture_shows_the_last_one_there_was() {
        let Some((_serial, gpu, target)) = monitor() else { return };
        let dir = tm::scratch("late-after-lost");
        let file = tm::numbered(
            &dir.join("n.mov"),
            &tm::Numbered {
                rate: "24",
                codec: &["-c:v", "prores_ks", "-pix_fmt", "yuv422p10le"],
                ..Default::default()
            },
        );
        let p = one_clip(&file, 4);
        let mut e = Engine::new(&gpu, crate::EngineOptions::default());
        let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
        (session.hold_late, session.wait) = (true, Duration::from_millis(1));
        let turns = Arc::new(Turns::default());
        *turns.0.lock().unwrap() = (Some(0), false);
        e.begin_frame();
        let decoder = open(&file);
        let interrupt = decoder.interrupter();
        let mut worker = worker(&file, Paced(decoder, turns.clone(), Duration::ZERO), e.cache.clone(), 47);
        (worker.stamp, worker.due.at) = (e.stamp_of(&file), 47);
        worker.play(48);
        worker.from = 0;
        worker.picture = open(&file).seek_frame(20).ok();
        worker.shown = Some(Decoded::Lost(47, Error::OutOfRange(47)));
        worker.used = Some((Instant::now(), 0));
        session.workers.push(worker);
        let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(48), &target);
        let stats = session.stats();
        // It fails at 48, and has yet to try the next.
        interrupt.abort();
        *turns.0.lock().unwrap() = (Some(1), false);
        turns.1.notify_all();
        let deadline = Instant::now() + Duration::from_secs(20);
        while session.workers[0].ahead.failing().is_none() {
            assert!(Instant::now() < deadline, "it tries");
            std::thread::sleep(Duration::from_millis(1));
        }
        let unread = session.render(&mut e, &gpu, &p, p.frame_rate.frames(50), &target);
        turns.free();
        assert!(unread.is_err());
        assert_eq!(r.map(|r| r.sources[0].2).unwrap(), 20);
        assert_eq!((stats.held, stats.lost, stats.jumps, stats.restarts), (1, 0, 0, 0), "{stats:?}");
        drop(session);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Nothing was drawn for a while, longer than a decoder may be behind: this one has pictures of
    /// almost up to now, and is not sent on.
    #[test]
    fn a_decoder_is_as_far_behind_as_it_is_not_as_what_was_shown_last() {
        let Some((_serial, gpu, target)) = monitor() else { return };
        let dir = tm::scratch("drawn-late");
        let codec = ["-c:v", "prores_ks", "-pix_fmt", "yuv422p10le"];
        let file = tm::numbered(&dir.join("n.mov"), &tm::Numbered { rate: "24", codec: &codec, ..Default::default() });
        let p = one_clip(&file, 4);
        let mut e = Engine::new(&gpu, crate::EngineOptions::default());
        let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
        (session.hold_late, session.wait) = (true, Duration::from_millis(1));
        let turns = Arc::new(Turns::default());
        e.begin_frame();
        let mut worker = worker(&file, Paced(open(&file), turns.clone(), Duration::ZERO), e.cache.clone(), 30);
        (worker.stamp, worker.due.at) = (e.stamp_of(&file), 30);
        // It has queued 39 and 40, and gets no further.
        worker.play(39);
        worker.from = 0;
        let deadline = Instant::now() + Duration::from_secs(20);
        while worker.ahead.queued() < 2 {
            assert!(Instant::now() < deadline, "two pictures");
            std::thread::sleep(Duration::from_millis(1));
        }
        *turns.0.lock().unwrap() = (Some(0), false);
        worker.picture = open(&file).seek_frame(30).ok();
        worker.shown = worker.picture.clone().map(Decoded::Picture);
        worker.used = Some((Instant::now(), 0));
        session.workers.push(worker);
        let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(41), &target);
        let stats = session.stats();
        turns.free();
        assert_eq!(r.map(|r| r.sources[0].2).unwrap(), 40);
        assert_eq!((stats.held, stats.jumps, stats.restarts), (1, 0, 0), "{stats:?}");
        drop(session);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Damage in long groups of pictures, each of which takes longer to decode than a late picture may
    /// stay: one that is there at rest is never told as lost, and they are shown again soon after the
    /// damage; both ways, for a keyframe, a hole, and one longer than the decoder puts up with.
    #[test]
    fn what_comes_after_damage_is_not_told_as_damaged_by_a_slow_decoder() {
        let Some((_serial, gpu, target)) = monitor() else { return };
        if !tm::has_encoder("libx264") {
            return;
        }
        let dir = tm::scratch("slow-damage");
        let codec = ["-c:v", "libx264", "-g", "96", "-bf", "2", "-movflags", "+faststart"];
        let extra = ["-x264-params", "log-level=error:scenecut=0"];
        let good = tm::numbered(
            &dir.join("g.mp4"),
            &tm::Numbered { rate: "24", seconds: 16.0, codec: &codec, extra: &extra, ..Default::default() },
        );
        for (name, damage) in [("a keyframe", 192..193), ("a hole", 180..215), ("a long hole", 168..260)] {
            let file = dir.join(format!("{}.mp4", damage.start));
            tm::zero_packets(&good, &file, damage);
            let p = one_clip(&file, 16);
            let mut alone = open(&file);
            let there: Vec<bool> = (0..384).map(|n| !(160..300).contains(&n) || alone.seek_frame(n).is_ok()).collect();
            // (Backwards a whole group is decoded before its last picture can be shown: two, where the
            // keyframe between them is gone.)
            for (rate, pace, wait) in [(1.0, 3, 12), (-1.0, 12, 20)] {
                let mut e = Engine::new(&gpu, crate::EngineOptions::default());
                let mut session = PlaybackSession::new(SequenceId::Main, rate);
                (session.hold_late, session.wait) = (true, Duration::from_millis(1));
                let frames: Vec<u64> = if rate > 0.0 { (100..340).collect() } else { (60..340).rev().collect() };
                let (first, turns) = (frames[0], Arc::new(Turns::default()));
                e.begin_frame();
                let mut worker =
                    worker(&file, Paced(open(&file), turns.clone(), Duration::ZERO), e.cache.clone(), first);
                worker.stamp = e.stamp_of(&file);
                worker.due.at = first as i64;
                worker.direction = direction(rate < 0.0);
                worker.play(first);
                session.workers.push(worker);
                let mut shown = Vec::new();
                for &f in &frames {
                    let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(f as i64), &target);
                    shown.push(r.ok().map(|r| r.sources[0].2));
                    // So much decoding for each picture drawn, or less if the decoder is ahead.
                    *turns.0.lock().unwrap() = (Some(pace), false);
                    turns.1.notify_all();
                    let deadline = Instant::now() + Duration::from_secs(20);
                    while *turns.0.lock().unwrap() != (Some(0), true) && !session.workers[0].ahead.is_ahead() {
                        assert!(Instant::now() < deadline, "{name} at {rate}: the decoder is at {f}");
                        std::thread::sleep(Duration::from_micros(200));
                    }
                }
                let stats = session.stats();
                assert_eq!((session.workers.len(), stats.restarts, stats.missed), (1, 0, 0), "{name} at {rate}");
                turns.free();
                drop(session);
                let mut late = 0;
                for (f, shown) in frames.iter().zip(&shown) {
                    println!("{name} at {rate}: {f} {} {shown:?}", there[*f as usize]);
                    late = if there[*f as usize] && *shown != Some(*f) { late + 1 } else { 0 };
                    assert!(shown.is_some() || !there[*f as usize], "{name} at {rate}: {f} is told as lost");
                    assert!(late <= wait, "{name} at {rate}: {f} is not there");
                }
                assert!(shown.contains(&None), "{name} at {rate}: the damage is told");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// At 2x and 4x the decoder leaves pictures out, and the monitor draws those between too, or only
    /// those (after a jump): over damage the message comes once and stays until there is a picture.
    #[test]
    fn a_message_stays_up_over_damage_at_any_speed() {
        let Some((_serial, gpu, target)) = monitor() else { return };
        if !tm::has_encoder("libx264") {
            return;
        }
        let dir = tm::scratch("fast-damage");
        let codec = ["-c:v", "libx264", "-g", "24", "-bf", "2", "-movflags", "+faststart"];
        let extra = ["-x264-params", "log-level=error:scenecut=0"];
        let file = tm::numbered(
            &dir.join("g.mp4"),
            &tm::Numbered { rate: "24", seconds: 10.0, codec: &codec, extra: &extra, ..Default::default() },
        );
        tm::zero_packets(&file, &file, 96..144);
        let p = one_clip(&file, 10);
        for (rate, every, off) in
            [(1.0, 1, 0), (2.0, 1, 0), (2.0, 2, 1), (4.0, 1, 0), (4.0, 4, 3), (-2.0, 1, 0), (-2.0, 2, 1), (-4.0, 4, 1)]
        {
            let mut e = Engine::new(&gpu, crate::EngineOptions::default());
            let mut session = PlaybackSession::new(SequenceId::Main, rate);
            session.hold_late = true;
            let mut frames: Vec<i64> = [60].into_iter().chain((60 + off..180).step_by(every)).collect();
            if rate < 0.0 {
                frames.iter_mut().for_each(|f| *f = 240 - *f);
            }
            let (mut shown, mut turns): (Vec<(i64, bool)>, usize) = (Vec::new(), 0);
            for &f in &frames {
                let there = session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).is_ok();
                turns += usize::from(shown.last().is_some_and(|s| s.1 != there));
                shown.push((f, there));
                let deadline = Instant::now() + Duration::from_secs(20);
                while !session.workers.iter().all(|w| w.ahead.is_ahead()) {
                    assert!(Instant::now() < deadline, "{rate}: the decoder is at {f}");
                    std::thread::sleep(Duration::from_micros(200));
                }
            }
            // (Its one start is counted.)
            assert_eq!((turns, session.stats().restarts), (2, 1), "{rate}, every {every}: {shown:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file that does not open (it may take a disk seconds to say so) is not tried again for each
    /// picture while it plays, but after a while, when it is another version, and at rest.
    #[test]
    fn a_file_that_does_not_open_is_not_tried_for_each_picture() {
        let Some((_serial, gpu, target)) = monitor() else { return };
        let dir = tm::scratch("unopened");
        let file = dir.join("no.mov");
        std::fs::write(&file, vec![7u8; 100_000]).unwrap();
        let p = one_clip(&file, 1);
        let mut e = Engine::new(&gpu, crate::EngineOptions::default());
        let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
        session.hold_late = true;
        let tried = |e: &Engine| e.unopened.get(&file).map(|u| u.0);
        let mut play = |e: &mut Engine, f: i64| session.render(e, &gpu, &p, p.frame_rate.frames(f), &target).is_ok();
        assert!(!play(&mut e, 0));
        let first = tried(&e).unwrap();
        assert!(!play(&mut e, 1));
        assert!(tried(&e) == Some(first) || first.elapsed() >= crate::render::REOPEN);
        // After a while.
        e.unopened.get_mut(&file).unwrap().0 = first - crate::render::REOPEN;
        assert!(!play(&mut e, 2));
        assert!(tried(&e).unwrap() > first);
        let played = tried(&e).unwrap();
        assert!(e.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(3), &target).is_err());
        assert!(tried(&e).unwrap() > played, "at rest it is tried each time");
        tm::numbered(&file, &tm::Numbered { rate: "24", codec: &["-c:v", "prores_ks"], ..Default::default() });
        assert!(play(&mut e, 4), "another version");
        assert!(tried(&e).is_none());
        // Nor is one that has been open, when the decoder to play it does not open.
        let why = (Instant::now(), e.stamp_of(&file), Error::NoVideo);
        e.unopened.insert(file.clone(), why);
        let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
        let mut play = |e: &mut Engine, f: i64| session.render(e, &gpu, &p, p.frame_rate.frames(f), &target).is_ok();
        assert!(!play(&mut e, 5));
        e.unopened.get_mut(&file).unwrap().0 -= crate::render::REOPEN;
        assert!(play(&mut e, 6));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
