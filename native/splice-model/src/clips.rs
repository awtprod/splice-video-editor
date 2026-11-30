//! [`Clips`]: a sequence's timeline items as a persistent, chunked vector.
//!
//! Undo keeps whole project states, and every edit makes a new one. With a plain
//! `Vec<Arc<Clip>>` each new state touches every clip's reference count (one cache miss per clip:
//! about half a millisecond per state at 20,000 clips) and every scan reads every clip. Here clips
//! sit in chunks of at most [`CHUNK`] behind an `Arc`, so a new state shares every chunk it did
//! not change, and each chunk keeps a compact [`Summary`] of its clips (id and link-group hashes,
//! lane, start and end) that lookups and scans read instead of the clips themselves.
//!
//! The summaries can never go stale: the only ways to change a clip are [`Clips::make_mut`]
//! (whose guard re-summarizes the clip when it is dropped), [`Clips::set`], [`Clips::push`],
//! [`Clips::retain`] and the constructors.

use std::hash::Hasher;
use std::ops::{Deref, DerefMut, Index};
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::schema::{Clip, ClipKind, Lane};
use crate::time::Time;

/// Clips per chunk, at most.
pub const CHUNK: usize = 64;

/// A hash of a clip id or link group (0 is "no link group").
pub fn text_hash(text: &str) -> u64 {
    let mut h = crate::edit::checks::FastHasher::default();
    h.write(text.as_bytes());
    h.write_u64(text.len() as u64);
    h.finish() | 1
}

/// What scans need to know about a clip, kept beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    /// [`text_hash`] of the id.
    pub id_hash: u64,
    /// [`text_hash`] of the link group, or 0.
    pub group_hash: u64,
    /// The lane.
    pub lane: Lane,
    /// A sound clip.
    pub audio: bool,
    /// A title.
    pub title: bool,
    /// Timeline start.
    pub start: Time,
    /// Timeline end.
    pub end: Time,
}

impl Summary {
    /// The summary of a clip.
    pub fn of(clip: &Clip) -> Summary {
        Summary {
            id_hash: text_hash(&clip.id),
            group_hash: clip.link_group.as_deref().map_or(0, text_hash),
            lane: clip.lane(),
            audio: clip.kind == ClipKind::Audio,
            title: clip.kind == ClipKind::Title,
            start: clip.start,
            end: clip.end(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Chunk {
    items: Vec<Arc<Clip>>,
    summary: Vec<Summary>,
}

/// A sequence's clips, in the reference's order.
#[derive(Clone, Default)]
pub struct Clips {
    chunks: Vec<Arc<Chunk>>,
    /// `starts[k]` is the index of chunk `k`'s first clip.
    starts: Vec<usize>,
    len: usize,
}

impl Clips {
    /// No clips.
    pub fn new() -> Clips {
        Clips::default()
    }
    /// Clips from a vector.
    pub fn from_vec(items: Vec<Arc<Clip>>) -> Clips {
        let mut clips = Clips::new();
        for chunk in items.chunks(CHUNK) {
            let summary = chunk.iter().map(|c| Summary::of(c)).collect();
            clips.chunks.push(Arc::new(Chunk { items: chunk.to_vec(), summary }));
        }
        clips.reindex();
        clips
    }
    fn reindex(&mut self) {
        self.chunks.retain(|c| !c.items.is_empty());
        self.starts.clear();
        let mut at = 0;
        for c in &self.chunks {
            self.starts.push(at);
            at += c.items.len();
        }
        self.len = at;
    }
    fn locate(&self, i: usize) -> (usize, usize) {
        assert!(i < self.len, "clip index {i} out of range ({} clips)", self.len);
        let k = self.starts.partition_point(|&s| s <= i) - 1;
        (k, i - self.starts[k])
    }
    /// The number of clips.
    pub fn len(&self) -> usize {
        self.len
    }
    /// No clips.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// The clip at an index.
    pub fn get(&self, i: usize) -> Option<&Arc<Clip>> {
        (i < self.len).then(|| {
            let (k, j) = self.locate(i);
            &self.chunks[k].items[j]
        })
    }
    /// The summary of the clip at an index.
    pub fn summary(&self, i: usize) -> &Summary {
        let (k, j) = self.locate(i);
        &self.chunks[k].summary[j]
    }
    /// The first clip.
    pub fn first(&self) -> Option<&Arc<Clip>> {
        self.get(0)
    }
    /// Every clip, in order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Arc<Clip>> + Clone {
        self.chunks.iter().flat_map(|c| c.items.iter())
    }
    /// Every clip's summary, in order.
    pub fn summaries(&self) -> impl Iterator<Item = &Summary> + Clone {
        self.chunks.iter().flat_map(|c| c.summary.iter())
    }
    /// Every clip with its summary and index.
    pub fn entries(&self) -> impl Iterator<Item = (usize, &Arc<Clip>, &Summary)> {
        self.chunks.iter().flat_map(|c| c.items.iter().zip(&c.summary)).enumerate().map(|(i, (c, s))| (i, c, s))
    }
    /// The index of the clip with an id.
    pub fn position(&self, id: &str) -> Option<usize> {
        let h = text_hash(id);
        self.entries().find(|(_, c, s)| s.id_hash == h && c.id == id).map(|(i, _, _)| i)
    }
    /// The clip with an id.
    pub fn find(&self, id: &str) -> Option<&Arc<Clip>> {
        let h = text_hash(id);
        self.entries().find(|(_, c, s)| s.id_hash == h && c.id == id).map(|(_, c, _)| c)
    }
    /// How many clips have this id.
    pub fn count_id(&self, id: &str) -> usize {
        let h = text_hash(id);
        self.entries().filter(|(_, c, s)| s.id_hash == h && c.id == id).count()
    }
    /// The clips in a link group, in order.
    pub fn in_group<'a>(&'a self, group: &'a str) -> impl Iterator<Item = &'a Arc<Clip>> + 'a {
        let h = text_hash(group);
        self.entries()
            .filter(move |(_, c, s)| s.group_hash == h && c.link_group.as_deref() == Some(group))
            .map(|(_, c, _)| c)
    }
    /// The clips on a lane, in order.
    pub fn in_lane(&self, lane: Lane) -> impl Iterator<Item = &Arc<Clip>> {
        self.entries().filter(move |(_, _, s)| s.lane == lane).map(|(_, c, _)| c)
    }
    /// The latest clip end.
    pub fn end(&self) -> Time {
        self.summaries().map(|s| s.end).max().unwrap_or(Time::ZERO).max(Time::ZERO)
    }
    /// Change the clip at an index; its summary is updated when the guard is dropped.
    pub fn make_mut(&mut self, i: usize) -> ClipMut<'_> {
        let (k, j) = self.locate(i);
        ClipMut { chunk: Arc::make_mut(&mut self.chunks[k]), j }
    }
    /// Put a clip at an index.
    pub fn set(&mut self, i: usize, clip: Arc<Clip>) {
        let (k, j) = self.locate(i);
        let chunk = Arc::make_mut(&mut self.chunks[k]);
        chunk.summary[j] = Summary::of(&clip);
        chunk.items[j] = clip;
    }
    /// Add a clip at the end.
    pub fn push(&mut self, clip: Arc<Clip>) {
        let summary = Summary::of(&clip);
        self.push_summarized(clip, summary);
    }
    /// Add a clip at the end, with its summary already known (the clip unchanged from another
    /// list).
    pub fn push_summarized(&mut self, clip: Arc<Clip>, summary: Summary) {
        debug_assert_eq!(summary, Summary::of(&clip));
        match self.chunks.last_mut() {
            Some(last) if last.items.len() < CHUNK => {
                let chunk = Arc::make_mut(last);
                chunk.items.push(clip);
                chunk.summary.push(summary);
            }
            _ => {
                self.starts.push(self.len);
                self.chunks.push(Arc::new(Chunk { items: vec![clip], summary: vec![summary] }));
            }
        }
        self.len += 1;
    }
    /// Add clips at the end.
    pub fn extend(&mut self, clips: impl IntoIterator<Item = Arc<Clip>>) {
        for c in clips {
            self.push(c);
        }
    }
    /// Keep the clips `keep` accepts. Chunks with nothing removed stay shared.
    pub fn retain(&mut self, mut keep: impl FnMut(&Arc<Clip>) -> bool) {
        for chunk in &mut self.chunks {
            let flags: Vec<bool> = chunk.items.iter().map(&mut keep).collect();
            if flags.iter().all(|f| *f) {
                continue;
            }
            let c = Arc::make_mut(chunk);
            let mut flags_iter = flags.iter();
            c.items.retain(|_| *flags_iter.next().expect("flag"));
            let mut flags_iter = flags.iter();
            c.summary.retain(|_| *flags_iter.next().expect("flag"));
        }
        self.reindex();
    }
    /// What changed from `before` to `self`, by identity: `(fresh, gone)`, the clips of `self`
    /// that are not `before`'s own `Arc`s, and the clips of `before` that are not in `self`.
    /// Only chunks the two lists do not share are looked at.
    pub fn diff<'a>(&'a self, before: &'a Clips) -> (Vec<&'a Arc<Clip>>, Vec<&'a Arc<Clip>>) {
        type Set = std::collections::HashSet<usize, crate::edit::checks::FastBuild>;
        let chunk_ptrs = |c: &Clips| -> Set { c.chunks.iter().map(|k| Arc::as_ptr(k) as usize).collect() };
        let (mine, theirs) = (chunk_ptrs(self), chunk_ptrs(before));
        let fresh: Vec<&Arc<Clip>> = self
            .chunks
            .iter()
            .filter(|k| !theirs.contains(&(Arc::as_ptr(k) as usize)))
            .flat_map(|k| k.items.iter())
            .collect();
        let gone: Vec<&Arc<Clip>> = before
            .chunks
            .iter()
            .filter(|k| !mine.contains(&(Arc::as_ptr(k) as usize)))
            .flat_map(|k| k.items.iter())
            .collect();
        let item_ptrs = |list: &[&Arc<Clip>]| -> Set { list.iter().map(|c| Arc::as_ptr(c) as usize).collect() };
        let (fresh_ptrs, gone_ptrs) = (item_ptrs(&fresh), item_ptrs(&gone));
        let fresh = fresh.into_iter().filter(|c| !gone_ptrs.contains(&(Arc::as_ptr(c) as usize))).collect();
        let gone = gone.into_iter().filter(|c| !fresh_ptrs.contains(&(Arc::as_ptr(c) as usize))).collect();
        (fresh, gone)
    }
    /// The same clips (by identity) in the same order.
    pub fn same_order(&self, other: &Clips) -> bool {
        self.len == other.len && self.iter().zip(other.iter()).all(|(a, b)| Arc::ptr_eq(a, b))
    }
    /// The indices of the clips whose ids are in `ids`.
    pub fn positions_of(&self, ids: &[&str]) -> Vec<usize> {
        let hashes: Vec<u64> = ids.iter().map(|i| text_hash(i)).collect();
        self.entries()
            .filter(|(_, c, s)| hashes.iter().zip(ids).any(|(h, id)| *h == s.id_hash && c.id == *id))
            .map(|(i, _, _)| i)
            .collect()
    }
    /// Visit the clips in chunks `before` does not share (the clips an edit may have made or
    /// changed), changing those the visitor asks to change.
    pub fn for_each_mut_unshared(&mut self, before: &Clips, mut visit: impl FnMut(&mut Slot<'_>)) {
        let shared: std::collections::HashSet<usize, crate::edit::checks::FastBuild> =
            before.chunks.iter().map(|k| Arc::as_ptr(k) as usize).collect();
        let mut index = 0;
        for chunk in &mut self.chunks {
            let n = chunk.items.len();
            if shared.contains(&(Arc::as_ptr(chunk) as usize)) {
                index += n;
                continue;
            }
            for j in 0..n {
                let mut slot = Slot { chunk, j, index, touched: false };
                visit(&mut slot);
                if slot.touched {
                    let c = Arc::make_mut(slot.chunk);
                    c.summary[j] = Summary::of(&c.items[j]);
                }
                index += 1;
            }
        }
    }
    /// Visit every clip in order, changing those the visitor asks to change
    /// ([`Slot::to_mut`]); chunks with no change stay shared.
    pub fn for_each_mut(&mut self, mut visit: impl FnMut(&mut Slot<'_>)) {
        let _ = self.try_for_each_mut(|slot| -> Result<(), std::convert::Infallible> {
            visit(slot);
            Ok(())
        });
    }
    /// [`Clips::for_each_mut`] that stops at the first error.
    pub fn try_for_each_mut<E>(&mut self, mut visit: impl FnMut(&mut Slot<'_>) -> Result<(), E>) -> Result<(), E> {
        let mut index = 0;
        for chunk in &mut self.chunks {
            for j in 0..chunk.items.len() {
                let mut slot = Slot { chunk, j, index, touched: false };
                let result = visit(&mut slot);
                if slot.touched {
                    let c = Arc::make_mut(slot.chunk);
                    c.summary[j] = Summary::of(&c.items[j]);
                }
                result?;
                index += 1;
            }
        }
        Ok(())
    }
    /// The clips as a vector.
    pub fn to_vec(&self) -> Vec<Arc<Clip>> {
        self.iter().cloned().collect()
    }
}

/// One clip during [`Clips::for_each_mut`]: read it through `Deref`, change it with
/// [`Slot::to_mut`].
pub struct Slot<'a> {
    chunk: &'a mut Arc<Chunk>,
    j: usize,
    index: usize,
    touched: bool,
}
impl Slot<'_> {
    /// The clip's index.
    pub fn index(&self) -> usize {
        self.index
    }
    /// The clip's `Arc`.
    pub fn arc(&self) -> &Arc<Clip> {
        &self.chunk.items[self.j]
    }
    /// The clip, to change (copied on write).
    pub fn to_mut(&mut self) -> &mut Clip {
        self.touched = true;
        Arc::make_mut(&mut Arc::make_mut(self.chunk).items[self.j])
    }
}
impl Deref for Slot<'_> {
    type Target = Clip;
    fn deref(&self) -> &Clip {
        &self.chunk.items[self.j]
    }
}

/// A mutable clip in a [`Clips`]; re-summarizes it when dropped.
pub struct ClipMut<'a> {
    chunk: &'a mut Chunk,
    j: usize,
}
impl Deref for ClipMut<'_> {
    type Target = Clip;
    fn deref(&self) -> &Clip {
        &self.chunk.items[self.j]
    }
}
impl DerefMut for ClipMut<'_> {
    fn deref_mut(&mut self) -> &mut Clip {
        Arc::make_mut(&mut self.chunk.items[self.j])
    }
}
impl Drop for ClipMut<'_> {
    fn drop(&mut self) {
        self.chunk.summary[self.j] = Summary::of(&self.chunk.items[self.j]);
    }
}

impl Index<usize> for Clips {
    type Output = Arc<Clip>;
    fn index(&self, i: usize) -> &Arc<Clip> {
        self.get(i).expect("clip index in range")
    }
}

impl PartialEq for Clips {
    fn eq(&self, other: &Clips) -> bool {
        self.len == other.len && self.iter().zip(other.iter()).all(|(a, b)| Arc::ptr_eq(a, b) || a == b)
    }
}

impl std::fmt::Debug for Clips {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl FromIterator<Arc<Clip>> for Clips {
    fn from_iter<I: IntoIterator<Item = Arc<Clip>>>(iter: I) -> Clips {
        Clips::from_vec(iter.into_iter().collect())
    }
}

impl<'a> IntoIterator for &'a Clips {
    type Item = &'a Arc<Clip>;
    type IntoIter = Box<dyn Iterator<Item = &'a Arc<Clip>> + 'a>;
    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}

impl Serialize for Clips {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.iter())
    }
}
impl<'de> Deserialize<'de> for Clips {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Clips, D::Error> {
        Ok(Clips::from_vec(Vec::<Arc<Clip>>::deserialize(d)?))
    }
}
