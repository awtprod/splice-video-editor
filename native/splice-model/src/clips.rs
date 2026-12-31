//! [`Clips`]: a sequence's timeline items as a persistent, chunked vector.
//!
//! Undo keeps whole project states, and every edit makes a new one. With a plain
//! `Vec<Arc<Clip>>` each new state touches every clip's reference count (one cache miss per clip:
//! about half a millisecond per state at 20,000 clips) and every scan reads every clip. Here clips
//! sit in chunks of at most [`CHUNK`] behind an `Arc`, so a new state shares every chunk it did
//! not change, and each chunk keeps a compact [`Summary`] of its clips (id and link-group hashes,
//! lane, start and end) that lookups and scans read instead of the clips themselves.
//!
//! Lookups by clip id or link group go through an index (id hash to first position and count,
//! group hash to positions) that is built on the first lookup and then shared by every state
//! derived from this one while their clips keep their positions, ids and groups: changing a
//! clip's times, appending clips (found by a short scan of the clips added since) and replacing a
//! clip by one with the same id and group all keep it. Removing clips, or changing a clip's id or
//! group, drops it, and the next lookup builds it again.
//!
//! The summaries can never go stale: the only ways to change a clip are [`Clips::make_mut`]
//! (whose guard re-summarizes the clip when it is dropped), [`Clips::set`], [`Clips::push`],
//! [`Clips::retain`] and the constructors.

use std::collections::HashMap;
use std::hash::Hasher;
use std::ops::{Deref, DerefMut, Index};
use std::sync::{Arc, OnceLock};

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

/// Clips appended since the index was built that lookups scan before it is rebuilt.
const TAIL_LIMIT: usize = 4 * CHUNK;

/// Where each id and link group is, for the first `len` clips.
#[derive(Debug, Default)]
struct IdIndex {
    len: usize,
    /// Id hash: the first position with it and how many clips have it.
    ids: HashMap<u64, (u32, u32), crate::edit::checks::FastBuild>,
    /// Group hash: the positions with it, in order.
    groups: HashMap<u64, Vec<u32>, crate::edit::checks::FastBuild>,
}

/// A sequence's clips, in the reference's order.
///
/// Summaries are always computed here, never taken from a caller (a forged one would let the id
/// index disagree with the clips):
///
/// ```compile_fail
/// # use splice_model::clips::Clips;
/// fn forge(clips: &mut Clips, other: &Clips) {
///     let clip = other[0].clone();
///     clips.push_summarized(clip, *other.summary(1));
/// }
/// ```
#[derive(Default)]
pub struct Clips {
    chunks: Vec<Arc<Chunk>>,
    /// `starts[k]` is the index of chunk `k`'s first clip.
    starts: Vec<usize>,
    len: usize,
    index: Arc<OnceLock<IdIndex>>,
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
        self.forget_index();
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
    fn forget_index(&mut self) {
        if self.index.get().is_some() {
            self.index = Arc::default();
        }
    }
    fn id_index(&self) -> &IdIndex {
        self.index.get_or_init(|| {
            let mut index = IdIndex { len: self.len, ..IdIndex::default() };
            index.ids.reserve(self.len);
            for (i, s) in self.summaries().enumerate() {
                let entry = index.ids.entry(s.id_hash).or_insert((i as u32, 0));
                entry.1 += 1;
                if s.group_hash != 0 {
                    index.groups.entry(s.group_hash).or_default().push(i as u32);
                }
            }
            index
        })
    }
    /// The clips appended since the index was built.
    fn tail(&self, from: usize) -> impl Iterator<Item = (usize, &Arc<Clip>, &Summary)> {
        let k = if from >= self.len { self.chunks.len() } else { self.locate(from).0 };
        let first = self.starts.get(k).copied().unwrap_or(self.len);
        self.chunks[k..]
            .iter()
            .flat_map(|c| c.items.iter().zip(&c.summary))
            .enumerate()
            .map(move |(i, (c, s))| (first + i, c, s))
            .filter(move |(i, _, _)| *i >= from)
    }
    /// The positions of the clips with an id, in order.
    fn id_positions(&self, id: &str) -> impl Iterator<Item = usize> + '_ {
        let h = text_hash(id);
        let index = self.id_index();
        let indexed: Box<dyn Iterator<Item = usize> + '_> = match index.ids.get(&h) {
            None => Box::new(std::iter::empty()),
            Some(&(first, 1)) => Box::new(std::iter::once(first as usize)),
            // Duplicate ids (an invalid project) or a hash collision: scan the indexed clips.
            Some(&(first, _)) => Box::new(
                self.entries()
                    .skip(first as usize)
                    .take_while(move |(i, _, _)| *i < index.len)
                    .filter(move |(_, _, s)| s.id_hash == h)
                    .map(|(i, _, _)| i),
            ),
        };
        let tail = self.tail(index.len).filter(move |(_, _, s)| s.id_hash == h).map(|(i, _, _)| i);
        let id = id.to_owned();
        indexed.chain(tail).filter(move |&i| self[i].id == *id)
    }
    /// The index of the clip with an id.
    pub fn position(&self, id: &str) -> Option<usize> {
        self.id_positions(id).next()
    }
    /// The clip with an id.
    pub fn find(&self, id: &str) -> Option<&Arc<Clip>> {
        self.position(id).map(|i| &self[i])
    }
    /// How many clips have this id.
    pub fn count_id(&self, id: &str) -> usize {
        self.id_positions(id).count()
    }
    /// The clips in a link group, in order.
    pub fn in_group<'a>(&'a self, group: &'a str) -> impl Iterator<Item = &'a Arc<Clip>> + 'a {
        let h = text_hash(group);
        let index = self.id_index();
        let indexed = index.groups.get(&h).map(Vec::as_slice).unwrap_or_default().iter().map(|&i| i as usize);
        let tail = self.tail(index.len).filter(move |(_, _, s)| s.group_hash == h).map(|(i, _, _)| i);
        indexed.chain(tail).map(|i| &self[i]).filter(move |c| c.link_group.as_deref() == Some(group))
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
        ClipMut { chunk: Arc::make_mut(&mut self.chunks[k]), j, index: &mut self.index }
    }
    /// Put a clip at an index.
    pub fn set(&mut self, i: usize, clip: Arc<Clip>) {
        let (k, j) = self.locate(i);
        let chunk = Arc::make_mut(&mut self.chunks[k]);
        let summary = Summary::of(&clip);
        let moved = !same_keys(&chunk.summary[j], &summary);
        chunk.summary[j] = summary;
        chunk.items[j] = clip;
        if moved {
            self.forget_index();
        }
    }
    /// Add a clip at the end.
    pub fn push(&mut self, clip: Arc<Clip>) {
        let summary = Summary::of(&clip);
        self.push_summarized(clip, summary);
    }
    /// Add a clip at the end, with its summary already known (the clip unchanged from another
    /// list).
    pub(crate) fn push_summarized(&mut self, clip: Arc<Clip>, summary: Summary) {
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
        if self.index.get().is_some_and(|index| self.len - index.len > TAIL_LIMIT) {
            self.forget_index();
        }
    }
    /// Add clips at the end.
    pub fn extend(&mut self, clips: impl IntoIterator<Item = Arc<Clip>>) {
        for c in clips {
            self.push(c);
        }
    }
    /// Keep the clips `keep` accepts. Chunks with nothing removed stay shared.
    pub fn retain(&mut self, mut keep: impl FnMut(&Arc<Clip>) -> bool) {
        let mut removed = false;
        for chunk in &mut self.chunks {
            let flags: Vec<bool> = chunk.items.iter().map(&mut keep).collect();
            if flags.iter().all(|f| *f) {
                continue;
            }
            removed = true;
            let c = Arc::make_mut(chunk);
            let mut flags_iter = flags.iter();
            c.items.retain(|_| *flags_iter.next().expect("flag"));
            let mut flags_iter = flags.iter();
            c.summary.retain(|_| *flags_iter.next().expect("flag"));
        }
        if removed {
            self.reindex();
        }
    }
    /// What changed from `before` to `self`, by identity and occurrence count: `(fresh, gone)`.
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
        let mut balance: HashMap<usize, isize, crate::edit::checks::FastBuild> = HashMap::default();
        for c in &fresh {
            *balance.entry(Arc::as_ptr(c) as usize).or_default() += 1;
        }
        for c in &gone {
            *balance.entry(Arc::as_ptr(c) as usize).or_default() -= 1;
        }
        // Emit only uncancelled occurrences, in each list's original order.
        let mut take = |clip: &Arc<Clip>, side: isize| {
            let count = balance.get_mut(&(Arc::as_ptr(clip) as usize)).expect("counted");
            if count.signum() == side {
                *count -= side;
                true
            } else {
                false
            }
        };
        let fresh = fresh.into_iter().filter(|clip| take(clip, 1)).collect();
        let gone = gone.into_iter().filter(|clip| take(clip, -1)).collect();
        (fresh, gone)
    }
    /// The same clips (by identity) in the same order.
    pub fn same_order(&self, other: &Clips) -> bool {
        self.len == other.len && self.iter().zip(other.iter()).all(|(a, b)| Arc::ptr_eq(a, b))
    }
    /// The indices of the clips whose ids are in `ids`.
    pub fn positions_of(&self, ids: &[&str]) -> Vec<usize> {
        let mut found: Vec<usize> = ids.iter().flat_map(|id| self.id_positions(id)).collect();
        found.sort_unstable();
        found.dedup();
        found
    }
    /// Visit the clips in chunks `before` does not share (the clips an edit may have made or
    /// changed), changing those the visitor asks to change.
    pub fn for_each_mut_unshared(&mut self, before: &Clips, mut visit: impl FnMut(&mut Slot<'_>)) {
        let shared: std::collections::HashSet<usize, crate::edit::checks::FastBuild> =
            before.chunks.iter().map(|k| Arc::as_ptr(k) as usize).collect();
        let mut index = 0;
        let mut moved = false;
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
                    let summary = Summary::of(&c.items[j]);
                    moved |= !same_keys(&c.summary[j], &summary);
                    c.summary[j] = summary;
                }
                index += 1;
            }
        }
        if moved {
            self.forget_index();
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
        let mut moved = false;
        let result = self.chunks.iter_mut().try_for_each(|chunk| {
            for j in 0..chunk.items.len() {
                let mut slot = Slot { chunk, j, index, touched: false };
                let result = visit(&mut slot);
                if slot.touched {
                    let c = Arc::make_mut(slot.chunk);
                    let summary = Summary::of(&c.items[j]);
                    moved |= !same_keys(&c.summary[j], &summary);
                    c.summary[j] = summary;
                }
                result?;
                index += 1;
            }
            Ok(())
        });
        if moved {
            self.forget_index();
        }
        result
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

/// Whether two summaries have the same id and group (so the index still holds).
fn same_keys(a: &Summary, b: &Summary) -> bool {
    a.id_hash == b.id_hash && a.group_hash == b.group_hash
}

/// A mutable clip in a [`Clips`]; re-summarizes it when dropped.
pub struct ClipMut<'a> {
    chunk: &'a mut Chunk,
    j: usize,
    index: &'a mut Arc<OnceLock<IdIndex>>,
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
        let summary = Summary::of(&self.chunk.items[self.j]);
        if !same_keys(&self.chunk.summary[self.j], &summary) && self.index.get().is_some() {
            *self.index = Arc::default();
        }
        self.chunk.summary[self.j] = summary;
    }
}

impl Clone for Clips {
    /// Shares the chunks, and the index only once it is built: an index not yet built is never
    /// shared, so it is always built from the clips of the one state that reads it.
    fn clone(&self) -> Clips {
        Clips {
            chunks: self.chunks.clone(),
            starts: self.starts.clone(),
            len: self.len,
            index: if self.index.get().is_some() { self.index.clone() } else { Arc::default() },
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Somebody else's ids may be made so that all would have one hash, and be looked through one by one.
    #[test]
    fn ids_cannot_be_made_to_have_one_hash() {
        let quick = |id: &str| {
            let words = id.as_bytes().chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap()));
            words.fold(0u64, |h, w| (h.rotate_left(5) ^ w).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95))
        };
        let (a, b) = ("tefnnl43qNNDtda1", "qj3wrt2wAfW8OuR2");
        assert_eq!(quick(a), quick(b));
        assert_ne!(text_hash(a), text_hash(b));
    }

    fn clips(n: usize) -> Clips {
        let items: Vec<_> = (0..n)
            .map(|i| {
                json!({"id": format!("c{i}"), "mediaId": "m", "type": if i % 2 == 0 { "video" } else { "audio" },
                    "track": if i % 2 == 0 { 1 } else { -1 }, "start": (i / 2) as f64, "duration": 1, "in": 0,
                    "linkGroup": format!("g{}", i / 2)})
            })
            .collect();
        let v = json!({"name": "I", "width": 1920, "height": 1080, "fps": 25,
            "media": [{"id": "m", "name": "M", "src": "m.mp4", "type": "video", "duration": 1e5, "audioChannels": 2}],
            "clips": items});
        crate::migrate::import_reference(&v, crate::migrate::ImportOptions::default()).expect("valid").project.clips
    }

    /// Every lookup through the index agrees with a scan of the clips themselves.
    fn agrees(c: &Clips) {
        let ids: Vec<String> = c.iter().map(|k| k.id.to_string()).chain(["nope".to_owned()]).collect();
        for id in &ids {
            let scan: Vec<usize> = c.iter().enumerate().filter(|(_, k)| k.id == *id).map(|(i, _)| i).collect();
            assert_eq!(c.position(id), scan.first().copied(), "{id}");
            assert_eq!(c.count_id(id), scan.len(), "{id}");
        }
        let groups: Vec<String> = c.iter().filter_map(|k| k.link_group.as_deref().map(str::to_owned)).collect();
        for g in groups.iter().map(String::as_str).chain(["nope"]) {
            let scan: Vec<&str> =
                c.iter().filter(|k| k.link_group.as_deref() == Some(g)).map(|k| k.id.as_str()).collect();
            let found: Vec<&str> = c.in_group(g).map(|k| k.id.as_str()).collect();
            assert_eq!(found, scan, "{g}");
        }
        let wanted: Vec<&str> = ids.iter().step_by(7).map(String::as_str).collect();
        let scan: Vec<usize> =
            c.iter().enumerate().filter(|(_, k)| wanted.contains(&k.id.as_str())).map(|(i, _)| i).collect();
        assert_eq!(c.positions_of(&wanted), scan);
    }

    #[test]
    fn the_index_follows_every_change() {
        let mut c = clips(300);
        agrees(&c);
        let shared = c.clone();
        // Times only: the index is kept, and shared with the state it came from.
        c.make_mut(10).start = Time::from_secs(500);
        assert!(Arc::ptr_eq(&c.index, &shared.index));
        agrees(&c);
        // Appended clips are found before the index is rebuilt; a duplicate id counts twice.
        let mut extra = (*c[3]).clone();
        extra.id = "fresh".into();
        c.push(Arc::new(extra));
        c.push(c[5].clone());
        assert!(Arc::ptr_eq(&c.index, &shared.index));
        agrees(&c);
        // A new id or group drops it.
        c.make_mut(20).id = "renamed".into();
        agrees(&c);
        c.make_mut(21).link_group = Some("g-new".into());
        agrees(&c);
        let mut swapped = (*c[30]).clone();
        swapped.id = "swapped".into();
        c.set(30, Arc::new(swapped));
        agrees(&c);
        c.for_each_mut(|slot| {
            if slot.index() == 40 {
                slot.to_mut().link_group = None;
            }
        });
        agrees(&c);
        // Removing clips shifts positions.
        c.retain(|k| !k.id.ends_with('7'));
        agrees(&c);
        // Many appends: the index is rebuilt.
        for i in 0..(TAIL_LIMIT + 10) {
            let mut k = (*c[0]).clone();
            k.id = format!("t{i}").into();
            c.push(Arc::new(k));
        }
        agrees(&c);
        // Two states cloned before either builds the index each get their own.
        let mut a = clips(10);
        let mut b = a.clone();
        let mut x = (*a[0]).clone();
        x.id = "x".into();
        a.push(Arc::new(x));
        let mut y = (*b[0]).clone();
        y.id = "y".into();
        b.push(Arc::new(y));
        agrees(&b);
        agrees(&a);
        assert_eq!(a.position("x"), Some(10));
        // The state it came from still reads its own clips.
        agrees(&shared);
        assert_eq!(shared.position("c10"), Some(10));
    }
}
