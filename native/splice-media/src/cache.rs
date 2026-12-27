//! A RAM-budgeted cache of decoded frames, keyed by (source identity, frame number).
//!
//! Frames are held by reference (the decoder's buffers; see [`crate::frame`]), so a cached
//! frame costs its picture's bytes and nothing is copied in or out. Least recently used frames
//! are evicted once the cached pictures, and those waiting in the queues that fill from here
//! ([`FrameCache::hold`]), exceed the budget. Hardware surfaces are not cached
//! (the decoder's surface pool is small and must not be starved); cache their downloads.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use crate::color::ColorOverride;
use crate::frame::VideoFrame;
use crate::index_cache::FileIdentity;

/// Identifies one version of one source file (see [`FileIdentity`]), so frames of a file that
/// changed on disk are never mistaken for the new file's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub struct SourceId(pub u64);

impl SourceId {
    pub fn of(identity: &FileIdentity) -> SourceId {
        SourceId(identity.key())
    }

    /// Frames decoded with different colour overrides have different cache keys. The default
    /// retains the file key used by existing `for_path` callers.
    pub fn with_color(base: SourceId, color: &ColorOverride) -> SourceId {
        if color.is_empty() {
            return base;
        }
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        base.hash(&mut hash);
        color.hash(&mut hash);
        SourceId(hash.finish())
    }

    /// The frames taken for a whole picture of `size`, with their border or without it
    /// ([`crate::VideoFrame::without`]).
    pub fn shown_as(base: SourceId, size: (u32, u32), bordered: bool) -> SourceId {
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        ("shown as", base, size, bordered).hash(&mut hash);
        SourceId(hash.finish())
    }

    /// The key of the same frames decoded at a fraction of their size ([`crate::reduce`]).
    pub fn reduced(base: SourceId, halvings: u8) -> SourceId {
        if halvings == 0 {
            return base;
        }
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        ("reduced", base, halvings).hash(&mut hash);
        SourceId(hash.finish())
    }

    pub fn for_path(path: &std::path::Path) -> std::io::Result<SourceId> {
        Ok(Self::of(&FileIdentity::of(path)?))
    }
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub inserts: u64,
    pub evictions: u64,
    pub frames: usize,
    pub bytes: usize,
    /// The bytes of the pictures waiting in queues.
    pub held: usize,
    pub budget: usize,
}

impl CacheStats {
    pub fn hit_rate(&self) -> f64 {
        let total = self.hits + self.misses;
        if total == 0 { 0.0 } else { self.hits as f64 / total as f64 }
    }
}

type Key = (SourceId, u64);

struct Inner {
    frames: HashMap<Key, (VideoFrame, u64)>,
    /// Use tick → key, oldest first.
    order: BTreeMap<u64, Key>,
    tick: u64,
    bytes: usize,
    held: usize,
    stats: CacheStats,
}

impl Inner {
    fn tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    /// Marks a cached frame as used now.
    fn mark(&mut self, key: Key) -> Option<VideoFrame> {
        let tick = self.tick();
        let (frame, used) = self.frames.get_mut(&key)?;
        let old = std::mem::replace(used, tick);
        let frame = frame.clone();
        self.order.remove(&old);
        self.order.insert(tick, key);
        Some(frame)
    }

    fn remove(&mut self, key: &Key) -> Option<VideoFrame> {
        let (f, used) = self.frames.remove(key)?;
        self.order.remove(&used);
        self.bytes -= f.byte_size();
        Some(f)
    }

    fn evict(&mut self, budget: usize) {
        while self.bytes + self.held > budget {
            let Some((_, oldest)) = self.order.pop_first() else { break };
            if let Some((f, _)) = self.frames.remove(&oldest) {
                self.bytes -= f.byte_size();
                self.stats.evictions += 1;
            }
        }
    }
}

/// Decoded frames under a RAM budget.
pub struct FrameCache {
    budget: usize,
    inner: Mutex<Inner>,
}

impl FrameCache {
    pub fn new(budget_bytes: usize) -> Arc<FrameCache> {
        Arc::new(FrameCache {
            budget: budget_bytes,
            inner: Mutex::new(Inner {
                frames: HashMap::new(),
                order: BTreeMap::new(),
                tick: 0,
                bytes: 0,
                held: 0,
                stats: CacheStats { budget: budget_bytes, ..Default::default() },
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn budget(&self) -> usize {
        self.budget
    }

    /// What the pictures in queues leave of the budget.
    pub(crate) fn free(&self) -> usize {
        self.budget.saturating_sub(self.lock().held)
    }

    pub fn stats(&self) -> CacheStats {
        let inner = self.lock();
        CacheStats { frames: inner.frames.len(), bytes: inner.bytes, held: inner.held, ..inner.stats }
    }

    /// Frame `n` of `source`, if cached (counts a hit or a miss and marks it recently used).
    pub fn get(&self, source: SourceId, n: u64) -> Option<VideoFrame> {
        let mut inner = self.lock();
        let found = inner.mark((source, n));
        match found {
            Some(_) => inner.stats.hits += 1,
            None => inner.stats.misses += 1,
        }
        found
    }

    /// Frame `n`, taken out of the cache to wait in a queue (counts a hit or a miss).
    pub(crate) fn take(&self, source: SourceId, n: u64) -> Option<VideoFrame> {
        let mut inner = self.lock();
        let found = inner.remove(&(source, n));
        match found {
            Some(_) => inner.stats.hits += 1,
            None => inner.stats.misses += 1,
        }
        found
    }

    /// Whether frame `n` is cached (no statistics, no use).
    pub fn contains(&self, source: SourceId, n: u64) -> bool {
        self.lock().frames.contains_key(&(source, n))
    }

    /// Caches a frame (system-memory pictures only; larger than the budget: not cached).
    pub fn insert(&self, source: SourceId, frame: &VideoFrame) {
        let cost = frame.byte_size();
        if frame.cpu().is_none() || cost == 0 || cost > self.budget {
            return;
        }
        let mut inner = self.lock();
        let key = (source, frame.frame_number);
        inner.remove(&key);
        let tick = inner.tick();
        inner.frames.insert(key, (frame.clone(), tick));
        inner.order.insert(tick, key);
        inner.bytes += cost;
        inner.stats.inserts += 1;
        inner.evict(self.budget);
    }

    /// Pictures of `bytes` in all wait in a queue (and are not cached meanwhile): the cache makes
    /// room for them, so that both together keep to the budget.
    pub(crate) fn hold(&self, bytes: usize) {
        let mut inner = self.lock();
        inner.held += bytes;
        inner.evict(self.budget);
    }

    pub(crate) fn let_go(&self, bytes: usize) {
        let mut inner = self.lock();
        inner.held = inner.held.saturating_sub(bytes);
    }

    /// Drops every frame of `source`.
    pub fn forget(&self, source: SourceId) {
        let mut inner = self.lock();
        let keys: Vec<Key> = inner.frames.keys().filter(|k| k.0 == source).copied().collect();
        for key in keys {
            inner.remove(&key);
        }
    }

    pub fn clear(&self) {
        let mut inner = self.lock();
        inner.frames.clear();
        inner.order.clear();
        inner.bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::SourceId;

    #[test]
    fn frames_shown_at_another_size_are_other_frames() {
        let base = SourceId(7);
        let one = SourceId::shown_as(base, (1920, 1080), false);
        assert_eq!(one, SourceId::shown_as(base, (1920, 1080), false));
        for other in [base, SourceId::shown_as(base, (1920, 1013), false), SourceId::shown_as(base, (1920, 1080), true)]
        {
            assert_ne!(one, other);
        }
    }
}
