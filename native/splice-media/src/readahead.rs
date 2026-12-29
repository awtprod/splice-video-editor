//! Decode-ahead for one playing stream: a worker thread fills a bounded queue in the playback
//! direction, through the [`FrameCache`].
//!
//! * **Forward** decodes in order (or seeks when the next wanted frame is past the next
//!   keyframe, as in fast shuttle on intra-only media).
//! * **Reverse** decodes a GOP at a time: from the keyframe at or before the wanted frame up to
//!   it, caching every frame on the way, then hands frames out backwards from the cache. Each
//!   GOP is decoded once (if the cache holds a GOP), not once per frame; with less room it is
//!   decoded again for each part of it that fits.
//! * **Shuttle** (J/K/L at 2×, 4×, 8×) plays every `step`th frame in either direction.
//!
//! **Never out of order, never stale.** Every request (play, seek, pause) starts a new
//! *generation*; queued frames carry theirs, and the consumer only ever receives frames of the
//! generation it asks for, at the number it asks for ([`ReadAhead::take`]) or the newest due one
//! in play direction ([`ReadAhead::take_due`]). Frames a newer request made obsolete are
//! discarded, and a frame behind one already handed out is never handed out.
//!
//! **One place.** A picture waits in the queue or is in the cache, not in both: the cache gets it
//! when it is handed out (so the last ones shown are there for a step back) or not waited for any
//! more.
//!
//! **Damage.** A picture that cannot be decoded has its place in the queue too ([`Decoded::Lost`]):
//! whoever waits for it hears so as soon as it is known, and the worker does not run on through a
//! damaged stretch that nobody has come to yet. The decoder is not sent back for its neighbours: it
//! goes on, and what it leaves out on its way to the next picture after an error is lost with the one
//! that failed. So a damaged group of pictures is decoded once, whichever way it plays, and what
//! there is of it is handed out.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::cache::{FrameCache, SourceId};
use crate::frame::VideoFrame;
use crate::index::FrameIndex;
use crate::video::VideoDecoder;
use crate::{Error, Result};

/// How far from a failed packet's place the picture may be that it was for.
const REORDER: u64 = 32;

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

/// A decoded picture, or the number of one that cannot be decoded and why.
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)] // Nearly all are pictures, and few are kept.
pub enum Decoded {
    Picture(VideoFrame),
    Lost(u64, Error),
}

impl Decoded {
    pub fn number(&self) -> u64 {
        match self {
            Decoded::Picture(f) => f.frame_number,
            Decoded::Lost(n, _) => *n,
        }
    }

    pub fn picture(self) -> Option<VideoFrame> {
        match self {
            Decoded::Picture(f) => Some(f),
            Decoded::Lost(..) => None,
        }
    }

    fn byte_size(&self) -> usize {
        match self {
            Decoded::Picture(f) => f.byte_size(),
            Decoded::Lost(..) => 0,
        }
    }
}

/// The frames waiting to be taken, each with its generation. Their bytes count against the
/// cache's budget, and the cache gets them when they leave.
struct Queue {
    frames: VecDeque<(u64, Decoded)>,
    bytes: usize,
    cache: Arc<FrameCache>,
    source: SourceId,
}

impl Queue {
    fn push(&mut self, generation: u64, f: Decoded) {
        let bytes = f.byte_size();
        self.bytes += bytes;
        self.cache.hold(bytes);
        self.frames.push_back((generation, f));
    }

    fn gone(&mut self, f: &Decoded) {
        self.bytes -= f.byte_size();
        self.cache.let_go(f.byte_size());
        if let Decoded::Picture(f) = f {
            self.cache.insert(self.source, f);
        }
    }

    /// The first frame, handed out or passed over.
    fn pop_front(&mut self) -> Option<(u64, Decoded)> {
        let (g, f) = self.frames.pop_front()?;
        self.gone(&f);
        Some((g, f))
    }

    /// The last frame, given back.
    fn pop_back(&mut self) -> Option<(u64, Decoded)> {
        let (g, f) = self.frames.pop_back()?;
        self.gone(&f);
        Some((g, f))
    }

    fn clear(&mut self) {
        while self.pop_back().is_some() {}
    }

    fn len(&self) -> usize {
        self.frames.len()
    }

    fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    fn front(&self) -> Option<&(u64, Decoded)> {
        self.frames.front()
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
    /// What this generation was asked to play: gone on with when frames of it are given back
    /// after the last was made.
    asked: Request,
    depth: usize,
    stop: bool,
    /// The worker has returned.
    finished: bool,
    /// The worker is done with its decoder and lets go of it: it may be in a pool again, or somebody
    /// else's, before the worker has returned. It is not to be interrupted any more.
    let_go: bool,
    stats: ReadAheadStats,
    last_error: Option<String>,
    /// Why the file could not be read for the last picture the worker tried for, whoever asked for
    /// it.
    failing: Option<Error>,
}

impl State {
    /// Whether the worker has yet to come to `due`.
    fn is_coming(&self, generation: u64, due: u64, direction: Direction) -> bool {
        let over = self.generation != generation || self.request == Request::Idle || self.finished;
        !over && !behind(due, self.cursor, direction)
    }

    /// How many more pictures the cache has room for on this worker's part: the pictures of a pass
    /// backwards that it can keep until they are shown.
    fn room(&self) -> u64 {
        let (free, half) = (self.queue.cache.free(), self.queue.cache.budget() / 2);
        let part = if self.limit < half { free / half * self.limit + free % half * self.limit / half } else { free };
        (part / self.frame_bytes.max(1)) as u64
    }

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
                queue: Queue { frames: VecDeque::new(), bytes: 0, cache: cache.clone(), source },
                limit: usize::MAX,
                frame_bytes: 0,
                trims: 0,
                last_taken: None,
                direction: Direction::Forward,
                asked: Request::Idle,
                depth: depth.max(1),
                stop: false,
                finished: false,
                let_go: false,
                stats: ReadAheadStats::default(),
                last_error: None,
                failing: None,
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
        (s.request, s.asked) = (request, request);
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
        if trim && matches!(s.asked, Request::Play { .. }) {
            while s.queue.len() > 1 && s.queue.bytes > bytes {
                let Some((_, f)) = s.queue.pop_back() else { break };
                (s.cursor, s.request) = (f.number(), s.asked);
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
        let f = take_locked(&mut s, generation, Some(n), None).0.and_then(Decoded::picture);
        // Room in the queue: the worker may be waiting for it.
        self.shared.wake.notify_all();
        f
    }

    /// Waits up to `timeout` for frame `n` of `generation`. `None` at once if it cannot be decoded.
    pub fn wait(&self, generation: u64, n: u64, timeout: Duration) -> Option<VideoFrame> {
        let deadline = Instant::now() + timeout;
        let mut s = self.lock();
        loop {
            let taken = take_locked(&mut s, generation, Some(n), None).0;
            // Taking or purging may have made room: the worker may be waiting for it.
            self.shared.wake.notify_all();
            if let Some(f) = taken {
                return f.picture();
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
    /// that shows a picture late rather than none. Only of `due` itself is it said that it cannot be
    /// decoded, or of the one in whose place `due` is where pictures are left out ([`stands_for`]): a
    /// player that has come past such a one waits for the next picture.
    pub fn wait_due(&self, generation: u64, due: u64, direction: Direction, timeout: Duration) -> Option<Decoded> {
        let deadline = Instant::now() + timeout;
        let mut s = self.lock();
        let mut passed: Option<Decoded> = None;
        loop {
            let now = Instant::now();
            if !s.is_coming(generation, due, direction) || now >= deadline {
                let newer = take_locked(&mut s, generation, None, Some((due, direction, true))).0;
                self.shared.wake.notify_all();
                return newer.or_else(|| passed.filter(|_| s.generation == generation));
            }
            // Frames before it fill the queue: only the newest of them can still be shown. (More
            // than one may have to go: its limit may be lower than when they were queued.)
            while s.full() {
                let Some((g, f)) = s.queue.pop_front() else { break };
                s.stats.discarded += 1;
                if g == generation && s.last_taken.is_none_or(|l| behind(l, f.number(), direction)) {
                    s.last_taken = Some(f.number());
                    if matches!(f, Decoded::Picture(_)) {
                        passed = Some(f);
                    }
                }
                self.shared.wake.notify_all();
            }
            s = self.shared.ready.wait_timeout(s, deadline - now).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0);
        }
    }

    /// How far the frames of this generation have been taken: the last one handed out or left out,
    /// also for being lost. `None`: none yet.
    pub fn reached(&self) -> Option<u64> {
        self.lock().last_taken
    }

    /// Why the file could not be read for the last picture the decoder tried for (a disk with bad
    /// sectors, or one that does not answer): `None` if it could be, also if the picture is damaged.
    /// Also of a request that is over by now, whose answer nobody gets.
    pub fn failing(&self) -> Option<Error> {
        self.lock().failing.clone()
    }

    /// Whether the worker has yet to come to frame `due` of `generation`. If not, it is queued or
    /// was taken, or the worker began after it.
    pub fn is_coming(&self, generation: u64, due: u64) -> bool {
        let s = self.lock();
        s.is_coming(generation, due, s.direction)
    }

    /// The newest frame of `generation` that is due at frame position `due` (forward: at or
    /// before it; reverse: at or after it), and how many due frames it skipped. Never a frame
    /// behind one already handed out, never one that is not due yet. Those that cannot be decoded
    /// are left out.
    pub fn take_due(&self, generation: u64, due: u64, direction: Direction) -> (Option<VideoFrame>, u64) {
        let mut s = self.lock();
        let (f, skipped) = take_locked(&mut s, generation, None, Some((due, direction, false)));
        self.shared.wake.notify_all();
        (f.and_then(Decoded::picture), skipped)
    }
}

fn behind(a: u64, b: u64, direction: Direction) -> bool {
    match direction {
        Direction::Forward => a < b,
        Direction::Reverse => a > b,
    }
}

/// Whether frame `n` is what there is for frame `due` when only every `step`-th is played: the last
/// one up to it.
pub fn stands_for(n: u64, due: u64, direction: Direction, step: u64) -> bool {
    !behind(due, n, direction) && n.abs_diff(due) < step.max(1)
}

/// `due`: the frame due, the direction, and whether it is said when that one cannot be decoded.
fn take_locked(
    s: &mut State,
    generation: u64,
    exact: Option<u64>,
    due: Option<(u64, Direction, bool)>,
) -> (Option<Decoded>, u64) {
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
            if behind(f.number(), n, direction) {
                s.queue.pop_front();
                s.stats.discarded += 1;
            } else {
                break;
            }
        }
        if s.queue.front().is_some_and(|(_, f)| f.number() == n)
            && s.last_taken.is_none_or(|l| behind(l, n, direction))
            && let Some((_, f)) = s.queue.pop_front()
        {
            s.last_taken = Some(n);
            return (Some(f), 0);
        }
        return (None, 0);
    }
    let Some((due, direction, lost)) = due else { return (None, 0) };
    let step = if let Request::Play { step, .. } = s.asked { step } else { 1 };
    let mut picked = None;
    let mut skipped = 0;
    while let Some(n) = s.queue.front().map(|(_, f)| f.number()) {
        if behind(due, n, direction) {
            break; // not due yet
        }
        let Some((_, f)) = s.queue.pop_front() else { break };
        if s.last_taken.is_some_and(|l| !behind(l, n, direction)) {
            s.stats.discarded += 1;
            continue;
        }
        s.last_taken = Some(n);
        if matches!(f, Decoded::Lost(..)) && !(lost && stands_for(n, due, direction, step)) {
            continue;
        }
        if picked.is_some() {
            skipped += 1;
        }
        picked = Some(f);
    }
    (picked, skipped)
}

struct Worker<D: Decoder> {
    dec: D,
    source: SourceId,
    cache: Arc<FrameCache>,
    index: Arc<FrameIndex>,
    /// The frame the decoder will output next, or one after it if that is damaged. `None`: it has to
    /// be sent somewhere first.
    next: Option<u64>,
    /// The last error on the way, and about where.
    failed: Option<(u64, Error)>,
    /// The frames that are known not to come: the first of each run, the one after it, and why.
    lost: BTreeMap<u64, (u64, Error)>,
    /// Where the last seek began to decode.
    began: u64,
    shared: Arc<Shared>,
}

impl<D: Decoder> Worker<D> {
    fn stat(&self, f: impl FnOnce(&mut ReadAheadStats)) {
        if let Ok(mut s) = self.shared.state.lock() {
            f(&mut s.stats);
        }
    }

    fn error(&self, e: &Error) {
        if let Ok(mut s) = self.shared.state.lock() {
            s.stats.errors += 1;
            s.last_error = Some(e.to_string());
        }
    }

    /// Why frame `n` cannot be decoded, if that is known.
    fn is_lost(&self, n: u64) -> Option<Error> {
        self.lost.range(..=n).next_back().filter(|(_, (to, _))| n < *to).map(|(_, (_, e))| e.clone())
    }

    /// The decoder gave nothing for frames `from..to`. They are lost if it said why: an error at
    /// about where they begin, or before them. (A hardware decoder may be to blame itself.)
    fn left_out(&mut self, from: u64, to: u64) {
        let known = self.failed.as_ref().filter(|(at, _)| at + REORDER >= from);
        let Some((at, e)) = known.filter(|_| from < to && self.dec.hw_status().active.is_none()) else { return };
        // An error before a group that decoding ran into says nothing of its pictures: those may be
        // there from its own keyframe. dav1d is late with an error, and drops the pictures it was at
        // by then: it never does.
        let (own, late) = (self.index.gop_start(from), self.dec.info().codec == "libdav1d");
        let ran_in = self.began < own;
        if ran_in && (late || *at < own) {
            return;
        }
        let to = if ran_in || late { to.min(self.index.next_gop_start(from + 1).unwrap_or(to)) } else { to };
        match self.lost.range_mut(..=from).next_back().filter(|(_, (end, _))| *end >= from) {
            Some((_, (end, _))) => *end = to.max(*end),
            None => _ = self.lost.insert(from, (to, e.clone())),
        }
    }

    /// The decoder has met so many errors in a row that it says no more, at frame `n` or on the way
    /// to it from its keyframe. It would for all the rest of that group of pictures, and nothing it
    /// makes of what follows can be trusted before the next.
    fn gave_up(&mut self, n: u64, in_a_row: bool) {
        let group = self.index.next_gop_start(n + 1).unwrap_or(u64::MAX);
        self.left_out(n, if in_a_row { group.max(n + REORDER) } else { group });
        self.next = None;
    }

    /// The next frame in decode order. `None` at the end or on a fatal error.
    fn decode_next(&mut self) -> Option<VideoFrame> {
        let next = self.next?;
        loop {
            let t = Instant::now();
            match self.dec.next_frame() {
                Ok(Some(f)) => {
                    let ms = t.elapsed().as_secs_f64() * 1e3;
                    self.stat(|s| {
                        s.decoded += 1;
                        s.decode_ms += ms
                    });
                    self.left_out(next, f.frame_number);
                    self.next = Some(f.frame_number + 1);
                    return Some(f);
                }
                Ok(None) => {
                    self.left_out(next, u64::MAX);
                    self.next = None;
                    return None;
                }
                Err(e) => {
                    self.error(&e);
                    if !e.is_fatal() {
                        // (Each error is at least one packet further on.)
                        let at = self.failed.as_ref().map_or(next, |(at, _)| next.max(at + 1));
                        self.failed = Some((at, e));
                        continue;
                    }
                    self.next = None;
                    if matches!(e, Error::TooManyErrors(_)) {
                        self.gave_up(next, true);
                    }
                    return None;
                }
            }
        }
    }

    fn seek(&mut self, n: u64) -> Result<VideoFrame> {
        let t = Instant::now();
        self.failed = None;
        self.began = self.index.gop_start(n);
        self.stat(|s| s.seeks += 1);
        let got = self.dec.seek_frame(n);
        let (ms, decoded) = (t.elapsed().as_secs_f64() * 1e3, self.dec.last_seek.frames_decoded.max(1));
        self.stat(|s| {
            s.decoded += decoded as u64;
            s.decode_ms += ms
        });
        self.next = got.is_ok().then_some(n + 1);
        if let Err(e) = &got {
            self.error(e);
            self.failed = Some((n + u64::from(self.dec.last_seek.errors), e.clone()));
            match e {
                // The decoder goes on after it.
                Error::SeekFailed(_) => {
                    self.left_out(n, n + 1);
                    self.next = Some(n);
                }
                e if !e.is_fatal() => self.gave_up(n, self.dec.info().intra_only),
                _ => {}
            }
        }
        got
    }

    /// Frame `n`, taken from the cache or decoded, with the frames on the way to it cached, or why
    /// it cannot be; `cancelled` is checked between frames of a long decode so a newer request is
    /// not kept waiting (`None`).
    ///
    /// `room`: how many pictures a pass backwards may keep, asked at each: more than fit would
    /// only push out the ones to be shown first.
    fn produce(
        &mut self,
        n: u64,
        direction: Direction,
        room: &dyn Fn() -> u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<Result<VideoFrame>> {
        if let Some(f) = self.cache.take(self.source, n) {
            self.stat(|s| s.from_cache += 1);
            return Some(Ok(f));
        }
        if let Some(e) = self.is_lost(n) {
            return Some(Err(e));
        }
        let start = self.index.gop_start(n);
        // Decoding on from where the decoder is beats seeking when the target's GOP starts at
        // or before the decoder's position (a seek would decode at least as much).
        let sequential = self.next.is_some_and(|next| next <= n && start <= next);
        let mut got = None;
        if direction == Direction::Reverse {
            // Decode forward from a keyframe at least REVERSE_CHUNK frames back, caching
            // every frame; the frames before n are then served from the cache as reverse play
            // reaches them. For long GOPs that is the GOP; for intra-only media it turns one seek
            // per frame into one per chunk.
            let start = self.index.gop_start(n.saturating_sub(room().clamp(1, REVERSE_CHUNK) - 1)).min(start);
            if start == n {
                return Some(self.seek(n));
            }
            got = self.seek(start).ok();
        } else if !sequential {
            return Some(self.seek(n));
        }
        loop {
            let Some(f) = got.take().or_else(|| self.decode_next()) else { break };
            if f.frame_number == n {
                return Some(Ok(f));
            }
            if direction == Direction::Forward || f.frame_number > n || n - f.frame_number <= room() {
                self.cache.insert(self.source, &f);
            }
            if f.frame_number > n {
                break;
            }
            if cancelled() {
                return None;
            }
        }
        // Not among them: it is damaged, if the decoder said so, else a seek tells.
        Some(match self.is_lost(n) {
            Some(e) => Err(e),
            None => self.seek(n),
        })
    }
}

fn run<D: Decoder>(dec: D, source: SourceId, cache: Arc<FrameCache>, shared: Arc<Shared>) {
    let index = dec.index().clone();
    let count = index.len() as u64;
    let mut w = Worker {
        dec,
        source,
        cache,
        index,
        next: None,
        failed: None,
        lost: BTreeMap::new(),
        began: 0,
        shared: shared.clone(),
    };
    // Said before the decoder goes, however this ends: what is declared last is dropped first.
    struct LetGo(Arc<Shared>);
    impl Drop for LetGo {
        fn drop(&mut self) {
            self.0.state.lock().unwrap_or_else(|e| e.into_inner()).let_go = true;
            self.0.ready.notify_all();
        }
    }
    let _let_go = LetGo(shared.clone());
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
                    break (s.generation, s.trims, s.request, s.cursor, false);
                }
                // Reverse play with a full queue: decode the chunk it will need next into the
                // cache now, instead of when the consumer gets there. Not while pictures of the
                // last chunk are there: the pass keeps as many as there is room for, and would
                // push those out before they are shown.
                if matches!(s.request, Request::Play { direction: Direction::Reverse, .. }) {
                    let key = (s.generation, s.cursor);
                    if prefetched != Some(key) && !w.cache.contains(w.source, s.cursor) {
                        prefetched = Some(key);
                        break (s.generation, s.trims, s.request, s.cursor, true);
                    }
                }
                s = shared.wake.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        let state = || shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let cancelled = || {
            let s = state();
            s.generation != generation || s.stop
        };
        let room = || state().room();
        if prefetch {
            if let Some(Ok(f)) = w.produce(n, Direction::Reverse, &room, &cancelled) {
                w.cache.insert(w.source, &f);
            }
            continue;
        }
        let direction = match request {
            Request::Play { direction, .. } => direction,
            _ => Direction::Forward,
        };
        let made = w.produce(n, direction, &room, &cancelled);
        let mut s = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(made) = &made {
            s.failing = made.as_ref().err().filter(|e| e.is_reading()).cloned();
        }
        // A newer request arrived while decoding, or the end of the queue was given back: from
        // there again.
        if s.generation != generation || s.trims != trims {
            if let Some(Ok(f)) = made {
                w.cache.insert(w.source, &f);
            }
            continue;
        }
        let Some(made) = made else { continue };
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
        match made {
            Ok(f) => {
                s.frame_bytes = f.byte_size();
                s.queue.push(generation, Decoded::Picture(f));
                s.stats.queued += 1;
            }
            Err(e) => s.queue.push(generation, Decoded::Lost(n, e)),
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
        // used again (a pool closes it instead of reusing it). One the worker has let go of is left
        // alone: it may serve somebody else already. (Both are said and done under the lock.)
        let deadline = Instant::now() + Duration::from_millis(100);
        while !s.let_go {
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
