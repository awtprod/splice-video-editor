//! Decode-ahead for one playing stream: a worker thread fills a bounded queue in the playback
//! direction, through the [`FrameCache`].
//!
//! * **Forward** decodes in order (or seeks when the next wanted frame is past the next
//!   keyframe, as in fast shuttle on intra-only media).
//! * **Reverse** decodes a GOP at a time: from the keyframe at or before the wanted frame up to
//!   it, caching every frame on the way, then hands frames out backwards from the cache. Each
//!   GOP is decoded once (if the cache holds a GOP), not once per frame.
//! * **Shuttle** (J/K/L at 2×, 4×, 8×) plays every `step`th frame in either direction.
//!
//! **Never out of order, never stale.** Every request (play, seek, pause) starts a new
//! *generation*; queued frames carry theirs, and the consumer only ever receives frames of the
//! generation it asks for, at the number it asks for ([`ReadAhead::take`]) or the newest due one
//! in play direction ([`ReadAhead::take_due`]). Frames a newer request made obsolete are
//! discarded, and a frame behind one already handed out is never handed out.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::cache::{FrameCache, SourceId};
use crate::frame::VideoFrame;
use crate::index::FrameIndex;
use crate::video::VideoDecoder;

/// Frames decoded per reverse step at least (intra-only media; long GOPs decode their GOP).
const REVERSE_CHUNK: u64 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum Direction {
    Forward,
    Reverse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    Idle,
    /// Produce `from`, `from ± step`, ... until the end of the clip.
    Play {
        direction: Direction,
        step: u64,
    },
    /// Produce frame `n` and stop.
    Frame,
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct ReadAheadStats {
    /// Frames the decoder produced (including those decoded only to reach a wanted one).
    pub decoded: u64,
    /// Wanted frames served from the cache without decoding.
    pub from_cache: u64,
    pub seeks: u64,
    pub queued: u64,
    /// Frames dropped because a newer request made them obsolete.
    pub discarded: u64,
    pub errors: u64,
    /// Decode time per produced frame, total.
    pub decode_ms: f64,
}

/// The frames waiting to be taken, each with its generation. Their bytes count against the
/// cache's budget.
struct Queue {
    frames: VecDeque<(u64, VideoFrame)>,
    bytes: usize,
    cache: Arc<FrameCache>,
}

impl Queue {
    fn push(&mut self, generation: u64, f: VideoFrame) {
        let bytes = f.byte_size();
        self.bytes += bytes;
        self.cache.hold(bytes);
        self.frames.push_back((generation, f));
    }

    fn gone(&mut self, f: Option<(u64, VideoFrame)>) -> Option<(u64, VideoFrame)> {
        let bytes = f.as_ref().map_or(0, |(_, f)| f.byte_size());
        self.bytes -= bytes;
        self.cache.let_go(bytes);
        f
    }

    fn pop_front(&mut self) -> Option<(u64, VideoFrame)> {
        let f = self.frames.pop_front();
        self.gone(f)
    }

    fn pop_back(&mut self) -> Option<(u64, VideoFrame)> {
        let f = self.frames.pop_back();
        self.gone(f)
    }

    fn clear(&mut self) {
        self.cache.let_go(std::mem::take(&mut self.bytes));
        self.frames.clear();
    }

    fn len(&self) -> usize {
        self.frames.len()
    }

    fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    fn front(&self) -> Option<&(u64, VideoFrame)> {
        self.frames.front()
    }

    fn iter(&self) -> impl Iterator<Item = &(u64, VideoFrame)> {
        self.frames.iter()
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.clear();
    }
}

struct State {
    generation: u64,
    request: Request,
    /// The next frame to produce for the current request.
    cursor: u64,
    queue: Queue,
    /// The most bytes queued ([`ReadAhead::set_limit`]), and the bytes of the last frame produced.
    limit: usize,
    frame_bytes: usize,
    /// Counts the times frames were taken off the end of the queue again.
    trims: u64,
    /// The last frame number handed out in this generation.
    last_taken: Option<u64>,
    /// The play direction of this generation (kept after the request finishes).
    direction: Direction,
    depth: usize,
    stop: bool,
    /// The worker has returned.
    finished: bool,
    stats: ReadAheadStats,
    last_error: Option<String>,
}

impl State {
    /// Whether the worker rests: it has queued all it may. One frame it always may.
    fn full(&self) -> bool {
        self.queue.len() >= self.depth
            || !self.queue.is_empty() && self.queue.bytes.saturating_add(self.frame_bytes) > self.limit
    }
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    ready: Condvar,
}

/// Decode-ahead for one stream.
pub struct ReadAhead {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    frame_count: u64,
    /// Aborts the worker's decoder I/O on drop, so shutdown does not wait out a slow read.
    interrupt: crate::input::Interrupter,
}

/// The decoder a worker owns: a plain one or one from a [`crate::DecoderPool`].
pub trait Decoder: std::ops::DerefMut<Target = VideoDecoder> + Send + 'static {}
impl<T: std::ops::DerefMut<Target = VideoDecoder> + Send + 'static> Decoder for T {}

/// A `VideoDecoder` owned outright (for [`ReadAhead::new`] without a pool).
pub struct Owned(pub VideoDecoder);

impl std::ops::Deref for Owned {
    type Target = VideoDecoder;
    fn deref(&self) -> &VideoDecoder {
        &self.0
    }
}

impl std::ops::DerefMut for Owned {
    fn deref_mut(&mut self) -> &mut VideoDecoder {
        &mut self.0
    }
}

impl ReadAhead {
    /// Starts a worker for `decoder`, caching into `cache` under `source`, keeping at most
    /// `depth` frames queued ahead of the consumer.
    ///
    /// `source` can be an application-defined cache key. The decoder's colour override is
    /// incorporated into it. Fails only if the worker thread cannot be started. Prefer
    /// [`ReadAhead::for_decoder`], which takes the key from the file version actually opened.
    pub fn new(
        decoder: impl Decoder,
        source: SourceId,
        cache: Arc<FrameCache>,
        depth: usize,
    ) -> std::io::Result<ReadAhead> {
        let source = if decoder.source_id() == Some(source) { source } else { decoder.cache_source_id(source) };
        let frame_count = decoder.info().frame_count as u64;
        let interrupt = decoder.interrupter();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                generation: 0,
                request: Request::Idle,
                cursor: 0,
                queue: Queue { frames: VecDeque::new(), bytes: 0, cache: cache.clone() },
                limit: usize::MAX,
                frame_bytes: 0,
                trims: 0,
                last_taken: None,
                direction: Direction::Forward,
                depth: depth.max(1),
                stop: false,
                finished: false,
                stats: ReadAheadStats::default(),
                last_error: None,
            }),
            wake: Condvar::new(),
            ready: Condvar::new(),
        });
        let worker = shared.clone();
        let thread = std::thread::Builder::new().name("splice-readahead".into()).spawn(move || {
            let done = worker.clone();
            // Mark the worker finished however it ends (its decoder is dropped first).
            struct Finished(Arc<Shared>);
            impl Drop for Finished {
                fn drop(&mut self) {
                    if let Ok(mut s) = self.0.state.lock() {
                        s.finished = true;
                    }
                    self.0.ready.notify_all();
                }
            }
            let _finished = Finished(done);
            run(decoder, source, cache, worker)
        })?;
        Ok(ReadAhead { shared, thread: Some(thread), frame_count, interrupt })
    }

    /// As [`ReadAhead::new`], caching under the decoder's own file version
    /// ([`VideoDecoder::source_id`]), so frames of a replaced file can never be served for the
    /// new one. Fails if the decoder has no identity (not a regular file).
    pub fn for_decoder(decoder: impl Decoder, cache: Arc<FrameCache>, depth: usize) -> std::io::Result<ReadAhead> {
        let source = decoder
            .identity()
            .map(SourceId::of)
            .ok_or_else(|| std::io::Error::other("the decoder's file has no identity to cache it under"))?;
        Self::new(decoder, source, cache, depth)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }

    fn restart(&self, request: Request, cursor: u64) -> u64 {
        let mut s = self.lock();
        s.generation += 1;
        s.stats.discarded += s.queue.len() as u64;
        s.queue.clear();
        s.request = request;
        s.direction = match request {
            Request::Play { direction, .. } => direction,
            _ => Direction::Forward,
        };
        s.cursor = cursor.min(self.frame_count.saturating_sub(1));
        s.last_taken = None;
        // Wake the worker (a new request) and every consumer waiting on the old one: their
        // generation is gone and they must return now, not at their timeout.
        self.shared.wake.notify_all();
        self.shared.ready.notify_all();
        s.generation
    }

    /// Plays from `from` in `direction`, every `step`th frame (1 for normal speed). Returns the
    /// generation to ask for frames with.
    pub fn play(&self, from: u64, direction: Direction, step: u64) -> u64 {
        self.restart(Request::Play { direction, step: step.max(1) }, from)
    }

    /// Produces frame `n` alone (a seek, a step, a scrub position).
    pub fn seek(&self, n: u64) -> u64 {
        self.restart(Request::Frame, n)
    }

    /// Stops producing; queued frames are dropped.
    pub fn pause(&self) -> u64 {
        self.restart(Request::Idle, 0)
    }

    pub fn stats(&self) -> ReadAheadStats {
        self.lock().stats
    }

    pub fn last_error(&self) -> Option<String> {
        self.lock().last_error.clone()
    }

    /// Keeps at most `bytes` of frames queued (but always one), as well as at most the depth
    /// asked for. `trim`: at once, giving back what is queued beyond it; else as it is used up.
    pub fn set_limit(&self, bytes: usize, trim: bool) {
        let mut s = self.lock();
        let more = bytes > s.limit;
        s.limit = bytes;
        if trim && matches!(s.request, Request::Play { .. }) {
            while s.queue.len() > 1 && s.queue.bytes > bytes {
                let Some((_, f)) = s.queue.pop_back() else { break };
                s.cursor = f.frame_number;
                s.trims += 1;
            }
        }
        if more {
            self.shared.wake.notify_all();
        }
    }

    /// Whether the decoder is ahead of what is taken: it has queued all it may, or is done.
    pub fn is_ahead(&self) -> bool {
        let s = self.lock();
        s.full() || s.request == Request::Idle
    }

    /// Frames queued for the current generation.
    pub fn queued(&self) -> usize {
        self.lock().queue.len()
    }

    /// Frame `n` of `generation`, if it has been produced. Frames of other generations, and
    /// frames behind `n` in the play direction, are dropped; frames ahead stay queued.
    pub fn take(&self, generation: u64, n: u64) -> Option<VideoFrame> {
        let mut s = self.lock();
        let f = take_locked(&mut s, generation, Some(n), None).0;
        // Room in the queue: the worker may be waiting for it.
        self.shared.wake.notify_all();
        f
    }

    /// Waits up to `timeout` for frame `n` of `generation`.
    pub fn wait(&self, generation: u64, n: u64, timeout: Duration) -> Option<VideoFrame> {
        let deadline = Instant::now() + timeout;
        let mut s = self.lock();
        loop {
            let taken = take_locked(&mut s, generation, Some(n), None).0;
            // Taking or purging may have made room: the worker may be waiting for it.
            self.shared.wake.notify_all();
            if let Some(f) = taken {
                return Some(f);
            }
            if s.generation != generation || s.request == Request::Idle && s.queue.is_empty() {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            s = self.shared.ready.wait_timeout(s, deadline - now).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0);
        }
    }

    /// Waits up to `timeout` for frame `due` of `generation`; when it does not come, the newest
    /// frame before it (in play direction) that was not handed out yet, if any. For a player
    /// that shows a picture late rather than none.
    pub fn wait_due(&self, generation: u64, due: u64, direction: Direction, timeout: Duration) -> Option<VideoFrame> {
        let deadline = Instant::now() + timeout;
        let mut s = self.lock();
        loop {
            // Whether `due` is there, or never will be: nothing more is coming for it.
            let there = s.queue.iter().any(|(g, f)| *g == generation && !behind(f.frame_number, due, direction));
            let over = s.generation != generation || s.request == Request::Idle || s.finished;
            let now = Instant::now();
            if there || over || now >= deadline {
                let r = take_locked(&mut s, generation, None, Some((due, direction))).0;
                self.shared.wake.notify_all();
                return r;
            }
            // Frames before it fill the queue: only the newest of them can still be shown.
            if s.full() {
                s.queue.pop_front();
                s.stats.discarded += 1;
                self.shared.wake.notify_all();
            }
            s = self.shared.ready.wait_timeout(s, deadline - now).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0);
        }
    }

    /// The newest frame of `generation` that is due at frame position `due` (forward: at or
    /// before it; reverse: at or after it), and how many due frames it skipped. Never a frame
    /// behind one already handed out, never one that is not due yet.
    pub fn take_due(&self, generation: u64, due: u64, direction: Direction) -> (Option<VideoFrame>, u64) {
        let mut s = self.lock();
        let r = take_locked(&mut s, generation, None, Some((due, direction)));
        self.shared.wake.notify_all();
        r
    }
}

fn behind(a: u64, b: u64, direction: Direction) -> bool {
    match direction {
        Direction::Forward => a < b,
        Direction::Reverse => a > b,
    }
}

fn take_locked(
    s: &mut State,
    generation: u64,
    exact: Option<u64>,
    due: Option<(u64, Direction)>,
) -> (Option<VideoFrame>, u64) {
    // Drop frames of generations before the current one. (Not "other than the one asked
    // for": a consumer asking with a stale generation must not throw away current frames.)
    let current = s.generation;
    while s.queue.front().is_some_and(|(g, _)| *g != current) {
        s.queue.pop_front();
        s.stats.discarded += 1;
    }
    if generation != current {
        return (None, 0);
    }
    let direction = match s.request {
        Request::Frame => due.map_or(s.direction, |d| d.1),
        _ => s.direction,
    };
    if let Some(n) = exact {
        // Frames behind n are stale for this consumer.
        while let Some((_, f)) = s.queue.front() {
            if behind(f.frame_number, n, direction) {
                s.queue.pop_front();
                s.stats.discarded += 1;
            } else {
                break;
            }
        }
        if s.queue.front().is_some_and(|(_, f)| f.frame_number == n)
            && s.last_taken.is_none_or(|l| behind(l, n, direction))
            && let Some((_, f)) = s.queue.pop_front()
        {
            s.last_taken = Some(n);
            return (Some(f), 0);
        }
        return (None, 0);
    }
    let Some((due, direction)) = due else { return (None, 0) };
    let mut picked = None;
    let mut skipped = 0;
    while let Some(n) = s.queue.front().map(|(_, f)| f.frame_number) {
        if behind(due, n, direction) {
            break; // not due yet
        }
        let Some((_, f)) = s.queue.pop_front() else { break };
        if s.last_taken.is_some_and(|l| !behind(l, n, direction)) {
            s.stats.discarded += 1;
            continue;
        }
        if picked.is_some() {
            skipped += 1;
        }
        picked = Some(f);
    }
    if let Some(f) = &picked {
        s.last_taken = Some(f.frame_number);
    }
    (picked, skipped)
}

struct Worker<D: Decoder> {
    dec: D,
    source: SourceId,
    cache: Arc<FrameCache>,
    index: Arc<FrameIndex>,
    /// The frame the decoder will output next, if known.
    next: Option<u64>,
    shared: Arc<Shared>,
}

impl<D: Decoder> Worker<D> {
    fn stat(&self, f: impl FnOnce(&mut ReadAheadStats)) {
        if let Ok(mut s) = self.shared.state.lock() {
            f(&mut s.stats);
        }
    }

    fn error(&self, e: &crate::Error) {
        if let Ok(mut s) = self.shared.state.lock() {
            s.stats.errors += 1;
            s.last_error = Some(e.to_string());
        }
    }

    /// The next frame in decode order, cached. `None` at the end or on a fatal error.
    fn decode_next(&mut self) -> Option<VideoFrame> {
        loop {
            let t = Instant::now();
            match self.dec.next_frame() {
                Ok(Some(f)) => {
                    let ms = t.elapsed().as_secs_f64() * 1e3;
                    self.stat(|s| {
                        s.decoded += 1;
                        s.decode_ms += ms
                    });
                    self.next = Some(f.frame_number + 1);
                    self.cache.insert(self.source, &f);
                    return Some(f);
                }
                Ok(None) => {
                    self.next = None;
                    return None;
                }
                Err(e) if !e.is_fatal() => {
                    self.error(&e);
                    self.next = None;
                }
                Err(e) => {
                    self.error(&e);
                    self.next = None;
                    return None;
                }
            }
        }
    }

    fn seek(&mut self, n: u64) -> Option<VideoFrame> {
        let t = Instant::now();
        self.stat(|s| s.seeks += 1);
        match self.dec.seek_frame(n) {
            Ok(f) => {
                let ms = t.elapsed().as_secs_f64() * 1e3;
                self.stat(|s| {
                    s.decoded += 1 + self.dec.last_seek.frames_decoded.saturating_sub(1) as u64;
                    s.decode_ms += ms
                });
                self.next = Some(n + 1);
                self.cache.insert(self.source, &f);
                Some(f)
            }
            Err(e) => {
                self.error(&e);
                self.next = None;
                None
            }
        }
    }

    /// Frame `n`, from the cache or decoded; `cancelled` is checked between frames of a long
    /// decode so a newer request is not kept waiting.
    fn produce(&mut self, n: u64, direction: Direction, cancelled: &dyn Fn() -> bool) -> Option<VideoFrame> {
        if let Some(f) = self.cache.get(self.source, n) {
            self.stat(|s| s.from_cache += 1);
            return Some(f);
        }
        let start = self.index.gop_start(n);
        // Decoding on from where the decoder is beats seeking when the target's GOP starts at
        // or before the decoder's position (a seek would decode at least as much).
        let sequential = self.next.is_some_and(|next| next <= n && start <= next);
        if direction == Direction::Forward && sequential {
            while let Some(f) = self.decode_next() {
                if f.frame_number >= n || cancelled() {
                    return (f.frame_number == n).then_some(f);
                }
            }
            return None;
        }
        // Reverse: decode forward from a keyframe at least REVERSE_CHUNK frames back, caching
        // every frame; the frames before n are then served from the cache as reverse play
        // reaches them. For long GOPs that is the GOP; for intra-only media it turns one seek
        // per frame into one per chunk.
        let start = if direction == Direction::Reverse {
            self.index.gop_start(n.saturating_sub(REVERSE_CHUNK - 1)).min(start)
        } else {
            start
        };
        if direction == Direction::Reverse && start < n {
            let mut f = self.seek(start)?;
            while f.frame_number < n {
                if cancelled() {
                    return None;
                }
                f = self.decode_next()?;
            }
            return (f.frame_number == n).then_some(f);
        }
        self.seek(n)
    }
}

fn run<D: Decoder>(dec: D, source: SourceId, cache: Arc<FrameCache>, shared: Arc<Shared>) {
    let index = dec.index().clone();
    let count = index.len() as u64;
    let mut w = Worker { dec, source, cache, index, next: None, shared: shared.clone() };
    // The last chunk start prefetched for, so a prefetch is not repeated.
    let mut prefetched: Option<(u64, u64)> = None;
    loop {
        let (generation, trims, request, n, prefetch) = {
            let mut s = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if s.stop {
                    return;
                }
                if s.request != Request::Idle && !s.full() {
                    break (s.generation, s.trims, s.request, s.cursor, None);
                }
                // Reverse play with a full queue: decode the chunk the queue will need next
                // into the cache now, instead of when the consumer gets there.
                // The target is the highest frame not cached yet among the next `depth` the
                // queue will want: decoding its chunk caches everything from the chunk start up
                // to it, so no frame in between is left for a second decode.
                if let Request::Play { direction: Direction::Reverse, step } = s.request {
                    let wanted = (0..s.depth as u64)
                        .map(|k| s.cursor.checked_sub(k * step))
                        .take_while(Option::is_some)
                        .flatten()
                        .find(|&m| !w.cache.contains(w.source, m));
                    if let Some(m) = wanted {
                        let key = (s.generation, m);
                        if prefetched != Some(key) {
                            prefetched = Some(key);
                            break (s.generation, s.trims, s.request, s.cursor, Some(m));
                        }
                    }
                }
                s = shared.wake.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        if let Some(ahead) = prefetch {
            let cancelled = || shared.state.lock().map(|s| s.generation != generation || s.stop).unwrap_or(true);
            let _ = w.produce(ahead, Direction::Reverse, &cancelled);
            continue;
        }
        let direction = match request {
            Request::Play { direction, .. } => direction,
            _ => Direction::Forward,
        };
        let cancelled = || shared.state.lock().map(|s| s.generation != generation || s.stop).unwrap_or(true);
        let frame = w.produce(n, direction, &cancelled);
        let mut s = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.generation != generation {
            continue; // a newer request arrived while decoding
        }
        if s.trims != trims {
            continue; // the end of the queue was given back: from there again
        }
        // Advance, or stop at the end of the clip / after a single frame.
        match s.request {
            Request::Play { direction: Direction::Forward, step } => {
                if n + step < count {
                    s.cursor = n + step;
                } else {
                    s.request = Request::Idle;
                }
            }
            Request::Play { direction: Direction::Reverse, step } => {
                if n >= step {
                    s.cursor = n - step;
                } else {
                    s.request = Request::Idle;
                }
            }
            Request::Frame | Request::Idle => s.request = Request::Idle,
        }
        match frame {
            Some(f) if f.frame_number == n => {
                s.frame_bytes = f.byte_size();
                s.queue.push(generation, f);
                s.stats.queued += 1;
            }
            // A frame that cannot be produced is skipped (its error is recorded); playback goes on.
            _ => {}
        }
        shared.ready.notify_all();
    }
}

impl Drop for ReadAhead {
    fn drop(&mut self) {
        let mut s = self.lock();
        s.stop = true;
        self.shared.wake.notify_all();
        self.shared.ready.notify_all();
        // Give the worker a moment to finish the frame it is on; if it is still inside a
        // decode (a slow or stalled read), abort its I/O through the decoder's interrupt
        // callback so shutdown does not wait out the I/O deadline. An aborted decoder is not
        // used again (a pool closes it instead of reusing it).
        let deadline = Instant::now() + Duration::from_millis(100);
        while !s.finished {
            let now = Instant::now();
            if now >= deadline {
                self.interrupt.abort();
                break;
            }
            s = self.shared.ready.wait_timeout(s, deadline - now).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0);
        }
        drop(s);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
