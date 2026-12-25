//! A pool of open decoders under one thread budget, for timelines that open dozens of files.
//!
//! * **LRU of open decoders.** [`DecoderPool::checkout`] hands out an idle decoder for the file
//!   if there is one (no open, no index), else opens one. Dropping the [`PooledDecoder`]
//!   returns it. Idle decoders beyond [`PoolConfig::max_open`] are closed, least recently used
//!   first.
//! * **One thread budget.** Every open software decoder holds its frame threads (FFmpeg starts
//!   them at open, and each keeps a frame of state). The pool keeps the sum of threads over all
//!   open decoders within [`PoolConfig::thread_budget`]: a new decoder gets the budget's share
//!   for [`PoolConfig::streams`] concurrent streams, closes idle decoders to make room, and
//!   gets fewer threads (at least one) when the budget is spent. Only when more decoders are
//!   checked out at once than the budget has threads does the sum exceed it (one thread each),
//!   and for the streams that play now ([`DecoderPool::checkout_playing`]).
//! * **Shared indexes, by file identity.** Decoders of the same file *version* share its frame
//!   index (keyed by [`FileIdentity`], checked on every checkout; at most 64 kept); the first open builds
//!   it (or loads it from the [`crate::IndexCache`]), later ones reuse it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::Result;
use crate::index::FrameIndex;
use crate::index_cache::FileIdentity;
use crate::video::{DEFAULT_MAX_THREADS, VideoDecoder, VideoOptions};

/// How the pool shares the machine.
#[derive(Clone, Debug)]
pub struct PoolConfig {
    /// Most decoders kept open (idle and checked out).
    pub max_open: usize,
    /// Most software decode threads over all open decoders.
    pub thread_budget: usize,
    /// How many streams are expected to decode at once (the budget is split this many ways).
    pub streams: usize,
    /// Options for every decoder (its `threads` is set by the pool).
    pub options: VideoOptions,
}

impl Default for PoolConfig {
    fn default() -> Self {
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        PoolConfig { max_open: 32, thread_budget: cores, streams: 2, options: VideoOptions::default() }
    }
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct PoolStats {
    pub open: usize,
    pub idle: usize,
    pub checked_out: usize,
    /// Software decode threads held by open decoders.
    pub threads: usize,
    /// Decoders opened, handed out again from the idle list, and closed to make room.
    pub opens: u64,
    pub reuses: u64,
    pub evictions: u64,
    /// The most threads ever held at once.
    pub peak_threads: usize,
}

struct Idle {
    path: PathBuf,
    used: u64,
    threads: usize,
    decoder: VideoDecoder,
}

/// Indexes kept for reuse, at most this many (least recently used dropped).
const MAX_INDEXES: usize = 64;

struct Inner {
    idle: Vec<Idle>,
    checked_out: usize,
    threads: usize,
    clock: u64,
    /// Built indexes by the file version they describe, with when each was last used.
    indexes: HashMap<FileIdentity, (Arc<FrameIndex>, bool, u64)>,
    stats: PoolStats,
}

/// Open decoders shared under one thread budget.
pub struct DecoderPool {
    config: PoolConfig,
    inner: Mutex<Inner>,
}

impl DecoderPool {
    pub fn new(config: PoolConfig) -> Arc<DecoderPool> {
        Arc::new(DecoderPool {
            config,
            inner: Mutex::new(Inner {
                idle: Vec::new(),
                checked_out: 0,
                threads: 0,
                clock: 0,
                indexes: HashMap::new(),
                stats: PoolStats::default(),
            }),
        })
    }

    pub fn config(&self) -> &PoolConfig {
        &self.config
    }

    pub fn stats(&self) -> PoolStats {
        let inner = self.lock();
        let mut s = inner.stats;
        s.idle = inner.idle.len();
        s.checked_out = inner.checked_out;
        s.open = s.idle + s.checked_out;
        s.threads = inner.threads;
        s
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A decoder for `path`: an idle one if the pool has one for the file's current version,
    /// else a new one within the budget.
    ///
    /// Reuse is by file *identity* (the same one the index cache uses), checked on every
    /// checkout: if the file at `path` was replaced, idle decoders and the index of the old
    /// version are dropped and the new version is opened and indexed afresh.
    pub fn checkout(self: &Arc<Self>, path: impl AsRef<Path>) -> Result<PooledDecoder> {
        self.checkout_with(path.as_ref(), self.config.options.reduce, None)
    }

    /// As [`DecoderPool::checkout`], with pictures halved up to `reduce` times
    /// ([`VideoOptions::reduce`]).
    pub fn checkout_at(self: &Arc<Self>, path: impl AsRef<Path>, reduce: u8) -> Result<PooledDecoder> {
        self.checkout_with(path.as_ref(), reduce, None)
    }

    /// As [`DecoderPool::checkout`], for a stream that plays now next to `streams - 1` others:
    /// pictures halved up to `reduce` times ([`VideoOptions::reduce`]), and the budget split
    /// `streams` ways whatever [`PoolConfig::streams`] expects, with at least two threads. Such
    /// a decoder may go past the budget: it is one that is about to be late, and the decoders
    /// it follows are on their way back to the pool.
    pub fn checkout_playing(
        self: &Arc<Self>,
        path: impl AsRef<Path>,
        reduce: u8,
        streams: usize,
    ) -> Result<PooledDecoder> {
        self.checkout_with(path.as_ref(), reduce, Some(streams.max(1)))
    }

    fn checkout_with(self: &Arc<Self>, path: &Path, reduce: u8, playing: Option<usize>) -> Result<PooledDecoder> {
        let path = path.to_path_buf();
        let reduce = reduce.min(crate::reduce::MAX_HALVINGS);
        let identity =
            if std::fs::metadata(&path).is_ok_and(|m| m.is_file()) { FileIdentity::of(&path).ok() } else { None };
        let (threads, index) = {
            let mut inner = self.lock();
            // Idle decoders of an older version of this file are stale: close them.
            let before = inner.idle.len();
            let mut freed = 0;
            inner.idle.retain(|d| {
                let stale = d.path == path && (identity.is_none() || d.decoder.identity() != identity.as_ref());
                if stale {
                    freed += d.threads;
                }
                !stale
            });
            inner.threads -= freed;
            inner.stats.evictions += (before - inner.idle.len()) as u64;
            let budget = self.config.thread_budget.max(1);
            let playing = playing.map(|n| (budget / n).clamp(2, DEFAULT_MAX_THREADS));
            // For playing, one opened with few threads does not do.
            let fits = |d: &Idle| {
                d.path == path
                    && d.decoder.reduce() == reduce
                    && (playing.is_none_or(|n| d.threads >= n) || d.decoder.hw_status().active.is_some())
            };
            if identity.is_some()
                && let Some(i) = inner.idle.iter().rposition(fits)
            {
                let idle = inner.idle.remove(i);
                inner.checked_out += 1;
                inner.stats.reuses += 1;
                return Ok(PooledDecoder {
                    decoder: Some(idle.decoder),
                    threads: idle.threads,
                    path,
                    pool: self.clone(),
                });
            }
            let wanted = playing.unwrap_or_else(|| {
                (budget / self.config.streams.max(inner.checked_out + 1)).clamp(1, DEFAULT_MAX_THREADS)
            });
            // Close idle decoders (least recently used first) to make room, in threads and in
            // open decoders.
            while !inner.idle.is_empty()
                && (inner.threads + wanted > budget || inner.idle.len() + inner.checked_out + 1 > self.config.max_open)
            {
                let lru = (0..inner.idle.len()).min_by_key(|&i| inner.idle[i].used).unwrap_or(0);
                let gone = inner.idle.remove(lru);
                inner.threads -= gone.threads;
                inner.stats.evictions += 1;
            }
            let threads = match playing {
                Some(_) => wanted,
                None => wanted.min(budget.saturating_sub(inner.threads)).max(1),
            };
            inner.threads += threads;
            inner.checked_out += 1;
            inner.stats.opens += 1;
            inner.stats.peak_threads = inner.stats.peak_threads.max(inner.threads);
            inner.clock += 1;
            let now = inner.clock;
            let index = identity.and_then(|id| {
                let e = inner.indexes.get_mut(&id)?;
                e.2 = now;
                Some((id, e.0.clone(), e.1))
            });
            (threads, index)
        };
        let options = VideoOptions { threads: Some(threads), reduce, ..self.config.options.clone() };
        let opened = match &index {
            Some((id, index, field_coded)) => {
                match VideoDecoder::open_indexed(&path, index.clone(), *field_coded, id, &options) {
                    // Replaced between the identity check and the open: open it afresh.
                    Err(crate::Error::Changed(_)) => VideoDecoder::open(&path, &options),
                    other => other,
                }
            }
            None => VideoDecoder::open(&path, &options),
        };
        match opened {
            Ok(decoder) => {
                let mut inner = self.lock();
                // A hardware decoder runs one thread: give the rest back.
                let held = decoder.info().threads.min(threads);
                inner.threads -= threads - held;
                if let Some(id) = decoder.identity().copied() {
                    inner.clock += 1;
                    let now = inner.clock;
                    inner.indexes.insert(id, (decoder.index().clone(), decoder.info().field_coded, now));
                    // Keep the map bounded (an old version's index is never looked up again: its
                    // identity no longer matches any file, so it ages out).
                    while inner.indexes.len() > MAX_INDEXES {
                        let Some(oldest) = inner.indexes.iter().min_by_key(|(_, v)| v.2).map(|(k, _)| *k) else {
                            break;
                        };
                        inner.indexes.remove(&oldest);
                    }
                }
                Ok(PooledDecoder { decoder: Some(decoder), threads: held, path, pool: self.clone() })
            }
            Err(e) => {
                let mut inner = self.lock();
                inner.threads -= threads;
                inner.checked_out -= 1;
                Err(e)
            }
        }
    }

    /// Indexes the pool holds for reuse (bounded, least recently used dropped).
    pub fn indexes(&self) -> usize {
        self.lock().indexes.len()
    }

    fn give_back(&self, path: PathBuf, threads: usize, decoder: VideoDecoder) {
        let mut inner = self.lock();
        inner.checked_out -= 1;
        if decoder.interrupter().is_aborted() {
            // Its I/O was aborted (a read-ahead shut down mid-read): close it.
            inner.threads -= threads;
            inner.stats.evictions += 1;
            return;
        }
        inner.clock += 1;
        let used = inner.clock;
        inner.idle.push(Idle { path, used, threads, decoder });
        // Close idle decoders (least recently used first) while over either limit: a decoder
        // opened when the budget was spent took a thread beyond it.
        while !inner.idle.is_empty()
            && (inner.idle.len() + inner.checked_out > self.config.max_open
                || inner.threads > self.config.thread_budget.max(1))
        {
            let lru = (0..inner.idle.len()).min_by_key(|&i| inner.idle[i].used).unwrap_or(0);
            let gone = inner.idle.remove(lru);
            inner.threads -= gone.threads;
            inner.stats.evictions += 1;
        }
    }

    /// Closes the idle decoders of `path` and forgets their indexes: the file changed in a way
    /// a caller's stronger check saw and the pool's own identity may not (on Windows a same-size
    /// overwrite confined to the middle of a file, with its modification time put back, keeps
    /// the size, times and end-block hashes the pool compares). Its next checkout opens and
    /// indexes the file afresh.
    pub fn forget(&self, path: &Path) {
        let mut inner = self.lock();
        let mut freed = 0;
        let mut identities = Vec::new();
        inner.idle.retain(|d| {
            let stale = d.path == path;
            if stale {
                freed += d.threads;
                identities.extend(d.decoder.identity().copied());
            }
            !stale
        });
        inner.threads -= freed;
        for id in identities {
            inner.indexes.remove(&id);
        }
    }

    /// Closes every idle decoder and forgets every index.
    pub fn clear_idle(&self) {
        let mut inner = self.lock();
        let freed: usize = inner.idle.iter().map(|d| d.threads).sum();
        inner.threads -= freed;
        inner.idle.clear();
        inner.indexes.clear();
    }
}

/// A decoder checked out of a [`DecoderPool`]; returns to it when dropped.
pub struct PooledDecoder {
    decoder: Option<VideoDecoder>,
    threads: usize,
    path: PathBuf,
    pool: Arc<DecoderPool>,
}

impl PooledDecoder {
    /// Software threads this decoder holds.
    pub fn threads(&self) -> usize {
        self.threads
    }
}

impl std::ops::Deref for PooledDecoder {
    type Target = VideoDecoder;
    fn deref(&self) -> &VideoDecoder {
        self.decoder.as_ref().expect("decoder present until drop")
    }
}

impl std::ops::DerefMut for PooledDecoder {
    fn deref_mut(&mut self) -> &mut VideoDecoder {
        self.decoder.as_mut().expect("decoder present until drop")
    }
}

impl Drop for PooledDecoder {
    fn drop(&mut self) {
        if let Some(d) = self.decoder.take() {
            self.pool.give_back(std::mem::take(&mut self.path), self.threads, d);
        }
    }
}
