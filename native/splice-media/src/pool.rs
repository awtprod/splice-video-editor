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
//!   checked out at once than the budget has threads does the sum exceed it (one thread each).
//! * **Shared indexes.** Decoders of the same file share its frame index; the first open builds
//!   it (or loads it from the [`crate::IndexCache`]), later ones reuse it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::Result;
use crate::index::FrameIndex;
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

struct Inner {
    idle: Vec<Idle>,
    checked_out: usize,
    threads: usize,
    clock: u64,
    indexes: HashMap<PathBuf, (Arc<FrameIndex>, bool)>,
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

    /// A decoder for `path`: an idle one if the pool has it, else a new one within the budget.
    pub fn checkout(self: &Arc<Self>, path: impl AsRef<Path>) -> Result<PooledDecoder> {
        let path = path.as_ref().to_path_buf();
        let (threads, index) = {
            let mut inner = self.lock();
            if let Some(i) = inner.idle.iter().rposition(|d| d.path == path) {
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
            let budget = self.config.thread_budget.max(1);
            let wanted = (budget / self.config.streams.max(inner.checked_out + 1)).clamp(1, DEFAULT_MAX_THREADS);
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
            let threads = wanted.min(budget.saturating_sub(inner.threads)).max(1);
            inner.threads += threads;
            inner.checked_out += 1;
            inner.stats.opens += 1;
            inner.stats.peak_threads = inner.stats.peak_threads.max(inner.threads);
            (threads, inner.indexes.get(&path).cloned())
        };
        let options = VideoOptions { threads: Some(threads), ..self.config.options.clone() };
        let opened = match &index {
            Some((index, field_coded)) => VideoDecoder::open_indexed(&path, index.clone(), *field_coded, &options),
            None => VideoDecoder::open(&path, &options),
        };
        match opened {
            Ok(decoder) => {
                let mut inner = self.lock();
                // A hardware decoder runs one thread: give the rest back.
                let held = decoder.info().threads.min(threads);
                inner.threads -= threads - held;
                if index.is_none() {
                    inner.indexes.insert(path.clone(), (decoder.index().clone(), decoder.info().field_coded));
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

    /// Closes every idle decoder.
    pub fn clear_idle(&self) {
        let mut inner = self.lock();
        let freed: usize = inner.idle.iter().map(|d| d.threads).sum();
        inner.threads -= freed;
        inner.idle.clear();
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
