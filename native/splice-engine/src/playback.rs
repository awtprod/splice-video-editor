//! Playback: decode ahead of the playhead in the play direction.
//!
//! A [`PlaybackSession`] keeps one `splice-media` [`ReadAhead`] per source the playhead is in
//! (or is about to reach), started at the frame the sequence needs and moving in the play
//! direction at the step the clip's speed and the play rate need. The workers decode into the
//! engine's frame cache, so [`PlaybackSession::render`] finds its frames there; a frame that
//! is not ready in time is decoded synchronously (and counted as a miss).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use splice_media::{Direction, ReadAhead, Time};
use splice_model::Project;
use splice_render::Gpu;

use crate::plan::{self, Content, SequenceId, Strictness};
use crate::{Engine, FrameReport, Result};

/// How playback went.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct PlaybackStats {
    pub frames: u64,
    /// Source frames that were decoded ahead and waiting.
    pub ready: u64,
    /// Source frames that had to be decoded when asked for.
    pub missed: u64,
    pub restarts: u64,
}

struct Worker {
    ahead: ReadAhead,
    /// The stamp of the file version it decodes, and the cache key its frames go under: a file
    /// overwritten in place gets a new worker, and the old one's frames are forgotten.
    stamp: Option<splice_raw::sequence::Stamp>,
    source: Option<splice_media::SourceId>,
    generation: u64,
    direction: Direction,
    step: u64,
    /// The frame expected next.
    next: u64,
    /// The last frame handed to the engine (it is in the engine's frame cache now: the program
    /// and the multicam viewer showing one angle take it once).
    handed: Option<u64>,
    last_used: Instant,
    /// When a shown frame last came from it: a source being prepared for a clip ahead
    /// (look-ahead) does not move a worker that the frames on screen are still reading (the
    /// program and the multicam viewer share workers).
    shown_at: Option<Instant>,
}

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
    workers: HashMap<PathBuf, Worker>,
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
            workers: HashMap::new(),
            stats: PlaybackStats::default(),
        }
    }

    /// Changes the play rate (direction and speed); workers restart where needed.
    pub fn set_rate(&mut self, rate: f64) {
        if rate.is_finite() && rate != 0.0 {
            self.rate = rate;
        }
    }

    pub fn stats(&self) -> PlaybackStats {
        self.stats
    }

    fn direction(&self) -> Direction {
        if self.rate < 0.0 { Direction::Reverse } else { Direction::Forward }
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
            // What is needed now, and what will be needed `lookahead` from now.
            let ahead_frames = (rate.frame_round(self.lookahead) as f64 * self.rate.abs()).round().max(1.0) as i64;
            let ahead = frame + if self.rate < 0.0 { -ahead_frames } else { ahead_frames };
            // (source, frame number, step, backwards, needed for the frame shown now)
            let mut wanted: Vec<(PathBuf, u64, u64, bool, bool)> = Vec::new();
            for (f, current) in [(frame, true), (ahead, false)] {
                if f < 0 {
                    continue;
                }
                let plan = plan::plan_frame(seq, f, Strictness::Monitor)?;
                // Sources inside nested sequences too, at the speed and direction through every level.
                for (owner, layer, speed, reverse) in crate::nest::video_layers(seq, &plan) {
                    if let Content::Video { media, time, pick, .. } = &layer.content {
                        let Some(m) = owner.media_by_id(media) else { continue };
                        let Some(path) = engine.resolve(m) else { continue };
                        let step = (speed * self.rate.abs()).round().max(1.0) as u64;
                        let backwards = reverse != (self.rate < 0.0);
                        // Camera RAW reads ahead on its own workers (not the FFmpeg decoder pool).
                        let signed = if backwards { -(step as i64) } else { step as i64 };
                        if engine.raw_ahead(m, &path, *time, *pick, signed).is_some() {
                            continue;
                        }
                        let Ok((_, n)) = engine.locate(&path, *time, *pick) else { continue };
                        if current || !wanted.iter().any(|w| w.0 == path) {
                            wanted.push((path, n, step, backwards, current));
                        }
                    }
                }
            }
            self.feed(engine, &wanted, rate, now)?;
            self.stats.frames += 1;
            engine.render(gpu, project, &self.sequence, time, target)
        })();
        // On every way out (a frame that fails to plan included): otherwise the engine would
        // stay "in a session", never start a new stamp frame, and keep drawing an overwritten
        // file's old picture on the paused monitor.
        engine.prefetched.clear();
        engine.in_session = false;
        report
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
        let mut wanted: Vec<(PathBuf, u64, u64, bool, bool)> = Vec::new();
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
                if !wanted.iter().any(|w| w.0 == path) {
                    wanted.push((path, n, step, backwards, true));
                }
            }
        }
        let fed = self.feed(engine, &wanted, rate, now);
        let playing = true;
        let report = fed.and_then(|()| engine.render_multicam(gpu, project, &self.sequence, position, playing, target));
        engine.prefetched.clear();
        engine.in_session = false;
        report
    }

    /// Starts (or keeps) a worker per wanted source and takes the frames needed now out of the
    /// queues into the engine.
    fn feed(
        &mut self,
        engine: &mut Engine,
        wanted: &[(PathBuf, u64, u64, bool, bool)],
        rate: splice_model::FrameRate,
        now: Instant,
    ) -> Result<()> {
        for (path, n, step, backwards, current) in wanted {
            let direction = if *backwards { Direction::Reverse } else { Direction::Forward };
            // A file overwritten in place (or whose stamp cannot be read) since its worker
            // started: the worker and every frame it decoded go, and its decoder is not reused.
            let stamp = engine.stamp_of(path);
            if let Some(w) = self.workers.get(path)
                && (stamp.is_none() || w.stamp != stamp)
            {
                let source = w.source;
                drop(self.workers.remove(path));
                engine.pool.forget(path);
                if let Some(id) = source {
                    engine.cache.forget(id);
                }
                engine.prefetched.retain(|(p, _), _| p != path);
            }
            let restart = match self.workers.get(path) {
                Some(w)
                    if !current && w.shown_at.is_some_and(|t| now.duration_since(t) < Duration::from_millis(250)) =>
                {
                    false
                }
                Some(w) => w.direction != direction || w.step != *step || n.abs_diff(w.next) > 2 * *step + 2,
                None => true,
            };
            if restart {
                let (worker, source) = match self.workers.remove(path) {
                    Some(w) => (w.ahead, w.source),
                    None => {
                        let decoder = engine
                            .pool
                            .checkout(path)
                            .map_err(|e| crate::EngineError::Media(path.display().to_string(), e))?;
                        let source = decoder.identity().map(splice_media::SourceId::of);
                        (ReadAhead::for_decoder(decoder, engine.cache.clone(), self.depth)?, source)
                    }
                };
                let generation = worker.play(*n, direction, *step);
                self.stats.restarts += 1;
                self.workers.insert(
                    path.clone(),
                    Worker {
                        ahead: worker,
                        stamp,
                        source,
                        generation,
                        direction,
                        step: *step,
                        next: *n,
                        handed: None,
                        last_used: now,
                        shown_at: None,
                    },
                );
            }
        }
        // Take the frames needed now out of the queues (the cache keeps them for the render),
        // waiting at most one frame slot in all; sources being prepared are left to decode.
        let slot = Duration::from_secs_f64(1.0 / (rate.as_f64() * self.rate.abs()).max(1e-3));
        let deadline = now + self.wait.min(slot);
        for (path, n, step, backwards, current) in wanted {
            let Some(w) = self.workers.get_mut(path) else { continue };
            w.last_used = now;
            if *current {
                w.shown_at = Some(now);
            }
            if !current || w.handed == Some(*n) {
                continue;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let got = w.ahead.take(w.generation, *n).or_else(|| w.ahead.wait(w.generation, *n, left));
            if let Some(f) = got {
                self.stats.ready += 1;
                w.handed = Some(*n);
                engine.prefetched.insert((path.clone(), *n), (f, w.stamp));
            } else {
                self.stats.missed += 1;
            }
            w.next = if *backwards { n.saturating_sub(*step) } else { n + step };
        }
        // Workers for sources no longer near the playhead stop.
        self.workers.retain(|_, w| now.duration_since(w.last_used) < Duration::from_secs(2));
        let _ = self.direction();
        Ok(())
    }
}
