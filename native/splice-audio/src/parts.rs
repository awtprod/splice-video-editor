//! The parts a clip's sound is taken apart into, kept on disk: worked out once for each source file by a
//! net ([`splice_models::sound`]), read while the mix plays.
//!
//! What is kept is for one file (told by what is in it: [`Content`]) and one net: a folder with a file for
//! each block of the net's grid, so that a part of a source can be worked out, stopped, and gone on with.
//! The samples are at the net's rate, from the source's time 0 on, in 16 bits against the block's own peak.
//! Sound of more than two channels is folded to two first, as the mix does with it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use sha2::{Digest as _, Sha256};
use splice_model::schema::{Clip, Media, MediaKind, Project};
use splice_model::separate::SeparateInto;
use splice_model::{ClipId, Time};
use splice_models::Content;
use splice_models::sound::{Blocks, Grid, Planar, STEMS, Separate, VOICE};

use crate::Error;
use crate::plan::Plan;
use crate::source::SourceReader;

/// What the parts of each way to take a sound apart are worked out by.
pub fn grid(into: SeparateInto) -> Grid {
    match into {
        SeparateInto::Voice => VOICE,
        SeparateInto::Music => STEMS,
    }
}

const MAGIC: &[u8; 8] = b"SplPart1";
/// The folder of parts that belong to no more than one of Splice's folders.
const ENDING: &str = "part";

/// A file that is locked, until it is dropped.
pub struct Held(pub std::fs::File);

impl Drop for Held {
    /// (To close the file is not enough: a program that Splice is starting at this moment has the
    /// files that are open here until it runs, and with them the lock, for as long as that takes on
    /// a slow disk. Let go of, it is free whoever has the file.)
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Parts worked out, in a folder.
#[derive(Clone, Debug)]
pub struct Store {
    folder: PathBuf,
    unusable: Unusable,
}

/// The blocks that were there when they were to be read and could not be used: they count as not there until
/// they are worked out again. (All copies of a [`Store`] know them.)
type Unusable = Arc<Mutex<BTreeSet<PathBuf>>>;

/// The parts of one source by one net.
#[derive(Clone, Debug)]
pub struct Kept {
    folder: PathBuf,
    grid: Grid,
    unusable: Unusable,
}

/// One block: its parts, each with one or two channels.
type Block = Vec<Planar>;

impl Store {
    pub fn new(folder: impl Into<PathBuf>) -> Store {
        Store { folder: folder.into(), unusable: Unusable::default() }
    }

    /// The parts of the sound named `source`.
    pub fn of(&self, source: &str, grid: Grid) -> Kept {
        self.kept(self.folder.join(format!("{source}.{}", grid.name)), grid)
    }

    fn kept(&self, folder: PathBuf, grid: Grid) -> Kept {
        Kept { folder, grid, unusable: self.unusable.clone() }
    }

    /// The parts of a file's sound. `picture` says whether its times count from its first picture.
    pub fn of_file(&self, path: &Path, picture: bool, into: SeparateInto) -> std::io::Result<Kept> {
        Ok(self.of_content(&Content::known(path)?, picture, into))
    }

    /// [`Store::of_file`] of a file that is known.
    pub fn of_content(&self, content: &Content, picture: bool, into: SeparateInto) -> Kept {
        let (grid, end) = (grid(into), if picture { "" } else { "-sound" });
        let kept = self.of(&format!("{}{end}", content.name()), grid);
        if kept.folder.is_dir() {
            return kept;
        }
        // (Its time may have been kept less exactly where it was before.)
        let same = |folder: &PathBuf| {
            let source = folder.file_stem().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(end));
            folder.extension().is_some_and(|e| e == grid.name)
                && source.and_then(Content::named).is_some_and(|c| c.is(content))
        };
        let there = folders(&self.folder).into_iter().find(same);
        there.map_or(kept, |folder| self.kept(folder, grid))
    }

    /// Says to other windows of Splice that parts are being worked out, for as long as it is kept.
    pub fn working(&self) -> std::io::Result<Held> {
        let lock = self.lock()?;
        lock.lock_shared()?;
        Ok(Held(lock))
    }

    fn lock(&self) -> std::io::Result<std::fs::File> {
        std::fs::create_dir_all(&self.folder)?;
        std::fs::File::options().write(true).create(true).truncate(false).open(self.folder.join("working.lock"))
    }

    /// How many bytes all of them take.
    pub fn bytes(&self) -> u64 {
        folders(&self.folder).iter().map(|f| bytes(f)).sum()
    }

    /// Keeps windows from working parts out while some are deleted, for as long as it is kept; refused while
    /// one does.
    pub fn alone(&self) -> std::io::Result<Held> {
        let lock = self.lock()?;
        if let Err(std::fs::TryLockError::WouldBlock) = lock.try_lock() {
            return Err(std::io::Error::other("Another window of Splice is separating sound. Stop that first."));
        }
        Ok(Held(lock))
    }

    /// Deletes all of them. (Only what is named as Splice names it.)
    pub fn clear(&self) -> std::io::Result<()> {
        let _alone = self.alone()?;
        folders(&self.folder).iter().try_for_each(|f| clear(f))
    }
}

/// The folders of parts in `folder`, those of earlier nets as well.
fn folders(folder: &Path) -> Vec<PathBuf> {
    let net = |name: &str| name.rsplit_once('-').map(|(net, n)| (net.to_string(), n.parse::<u32>().is_ok()));
    let nets = [VOICE, STEMS].map(|g| net(g.name));
    let ours = |p: &PathBuf| {
        let name = p.extension().and_then(|e| e.to_str());
        name.is_some_and(|n| nets.contains(&net(n))) && p.is_dir() && !p.is_symlink()
    };
    std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(ours).collect()
}

fn files(folder: &Path) -> impl Iterator<Item = PathBuf> {
    let ours = |p: &PathBuf| p.extension().is_some_and(|e| e == ENDING || e == "new");
    std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(ours)
}

fn bytes(folder: &Path) -> u64 {
    files(folder).filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum()
}

fn clear(folder: &Path) -> std::io::Result<()> {
    files(folder).try_for_each(std::fs::remove_file)?;
    match std::fs::remove_dir(folder) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

impl Kept {
    pub fn grid(&self) -> Grid {
        self.grid
    }

    /// Those of `blocks` that are not there.
    pub fn missing(&self, blocks: impl IntoIterator<Item = i64>) -> Vec<i64> {
        let unusable = self.unusable();
        blocks
            .into_iter()
            .map(|n| (n, self.path(n)))
            .filter(|(_, f)| unusable.contains(f) || !f.is_file())
            .map(|b| b.0)
            .collect()
    }

    /// The blocks that are there.
    pub fn there(&self) -> BTreeSet<i64> {
        let number =
            |f: PathBuf| f.extension().is_some_and(|e| e == ENDING).then(|| f.file_stem()?.to_str()?.parse().ok());
        let unusable = self.unusable();
        files(&self.folder).filter(|f| !unusable.contains(f)).filter_map(|f| number(f)?).collect()
    }

    fn unusable(&self) -> MutexGuard<'_, BTreeSet<PathBuf>> {
        self.unusable.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn bytes(&self) -> u64 {
        bytes(&self.folder)
    }

    pub fn clear(&self) -> std::io::Result<()> {
        clear(&self.folder)
    }

    fn path(&self, n: i64) -> PathBuf {
        self.folder.join(format!("{n}.{ENDING}"))
    }

    /// Block `n`; `None` when it is not there, or cannot be used: that is noted ([`Unusable`]). One that is
    /// damaged is deleted: it is worked out again.
    fn load(&self, n: i64) -> Option<Block> {
        let path = self.path(n);
        let most = 64 + self.grid.parts * 2 * (5 + 2 * self.grid.step);
        let mut data = Vec::new();
        let block = match std::fs::File::open(&path).and_then(|f| f.take(most as u64).read_to_end(&mut data)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => {
                log::warn!("a piece of separated sound cannot be read: {e}");
                None
            }
            Ok(_) => {
                let block = unpack(&data, self.grid);
                if block.is_none() {
                    log::warn!("a piece of separated sound is damaged: deleted");
                    let _ = std::fs::remove_file(&path);
                }
                block
            }
        };
        match block {
            Some(_) => self.unusable().remove(&path),
            None => self.unusable().insert(path),
        };
        block
    }

    fn save(&self, n: i64, block: &Block) -> std::io::Result<()> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(&self.folder)?;
        let own = format!("{n}-{}-{}.new", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let new = self.folder.join(own);
        let written = (|| {
            let mut file = std::fs::File::create(&new)?;
            file.write_all(&pack(block))?;
            file.sync_all()?;
            std::fs::rename(&new, self.path(n))
        })();
        match written {
            Ok(()) => drop(self.unusable().remove(&self.path(n))),
            Err(_) => drop(std::fs::remove_file(&new)),
        }
        written
    }
}

/// The file of a block: what it is, for each part and channel how it is kept (0: silence, 1: as the
/// channel before it, 2: its peak and its samples against that), and a checksum of all of it.
fn pack(block: &Block) -> Vec<u8> {
    let channels = block.first().map_or(0, Vec::len);
    let frames = block.iter().flatten().next().map_or(0, Vec::len);
    let mut out = MAGIC.to_vec();
    for n in [block.len(), channels, frames] {
        out.extend((n as u32).to_le_bytes());
    }
    for part in block {
        for (c, x) in part.iter().enumerate() {
            let peak = x.iter().fold(0f32, |m, s| m.max(s.abs()));
            if peak == 0.0 || !peak.is_finite() {
                out.push(0);
            } else if c > 0 && *x == part[c - 1] {
                out.push(1);
            } else {
                out.push(2);
                out.extend(peak.to_le_bytes());
                out.extend(x.iter().flat_map(|s| ((s / peak * 32767.0).round() as i16).to_le_bytes()));
            }
        }
    }
    let sum = Sha256::digest(&out);
    out.extend(&sum[..16]);
    out
}

fn unpack(data: &[u8], grid: Grid) -> Option<Block> {
    let (data, sum) = data.split_at_checked(data.len().checked_sub(16)?)?;
    if Sha256::digest(data)[..16] != *sum {
        return None;
    }
    let mut data = data.strip_prefix(MAGIC)?;
    let mut take = |n: usize| {
        let (now, rest) = data.split_at_checked(n)?;
        data = rest;
        Some(now)
    };
    let mut number = || Some(u32::from_le_bytes(take(4)?.try_into().ok()?) as usize);
    let (parts, channels, frames) = (number()?, number()?, number()?);
    if parts != grid.parts || !(1..=2).contains(&channels) || frames != grid.step {
        return None;
    }
    let mut block = Block::new();
    for _ in 0..parts {
        let mut part = Planar::new();
        for _ in 0..channels {
            part.push(match take(1)? {
                [0] => vec![0.0; frames],
                [1] => part.last()?.clone(),
                [2] => {
                    let peak = Some(f32::from_le_bytes(take(4)?.try_into().ok()?)).filter(|p| p.is_finite())?;
                    let one = |s: &[u8; 2]| f32::from(i16::from_le_bytes(*s)) / 32767.0 * peak;
                    take(2 * frames)?.as_chunks().0.iter().map(one).collect()
                }
                _ => return None,
            });
        }
        block.push(part);
    }
    Some(block)
}

/// The blocks of a grid that seconds `from` to `to` of the source are heard from. (A little more than
/// those: a change of rate hears around what it gives.)
pub fn blocks(grid: Grid, from: f64, to: f64) -> std::ops::Range<i64> {
    const AROUND: f64 = 0.1;
    let at = |s: f64| s * f64::from(grid.rate) / grid.step as f64;
    let first = at((from - AROUND).max(0.0)).floor() as i64;
    first..(at((to + AROUND).max(0.0)).ceil() as i64).max(first)
}

/// A stretch of a file, in seconds, that the mix hears for clips whose sound is taken apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    /// More than one where the sound runs on over a cut.
    pub clips: Vec<ClipId>,
    pub media: Arc<Media>,
    pub into: SeparateInto,
    /// Whether a level is another than 0 dB: the parts are heard.
    pub levels: bool,
    pub from: f64,
    pub to: f64,
}

impl Heard {
    /// The blocks it is heard from.
    pub fn blocks(&self) -> std::ops::Range<i64> {
        blocks(grid(self.into), self.from, self.to)
    }

    /// Whether its media is of pictures: its times count from the first.
    pub fn picture(&self) -> bool {
        self.media.kind == MediaKind::Video
    }
}

/// What a mix of `range` (`None`: everything) hears of clips whose sound is taken apart, by the plan that
/// it plays: crossfades, handles, angles, subclips and nested sequences as they are heard.
pub fn heard(p: &Project, range: Option<(Time, Time)>) -> Result<Vec<Heard>, Error> {
    let mut all = Vec::new();
    let range = range.map(|(a, b)| (a.as_secs_f64(), b.as_secs_f64()));
    heard_in(p, None, range, &|p| p.preroll(crate::render::PREROLL), &mut all)?;
    Ok(all)
}

/// `only`: these clips.
fn heard_in(
    p: &Project,
    only: Option<&HashSet<&ClipId>>,
    range: Option<(f64, f64)>,
    preroll: &dyn Fn(&Plan) -> f64,
    all: &mut Vec<Heard>,
) -> Result<(), Error> {
    if !any(p) {
        return Ok(());
    }
    let plan = Plan::new(p, &Default::default())?;
    let (before, after) = crate::mixer::reach(&plan, preroll(&plan), crate::DEFAULT_RATE);
    let (from, to) = range.unwrap_or((0.0, f64::MAX));
    for e in plan.events.iter().filter(|e| only.is_none_or(|o| e.of.iter().any(|c| o.contains(c)))) {
        let start = e.start.as_secs_f64();
        let late = after + e.fx.latency(crate::DEFAULT_RATE) as f64 / f64::from(crate::DEFAULT_RATE);
        let (from, to) = ((from - before - start).max(0.0), (to + late - start).min(e.length.as_secs_f64()));
        let Some((from, to)) = (from < to).then(|| e.source_of(from, to)).flatten() else { continue };
        if let Some(nested) = &e.media.nested_project {
            // (Backwards it is read a second at a time, and what rings in it begins as much earlier.)
            let from = if e.reverse { from - 1.0 } else { from };
            heard_in(nested, None, Some((from, to)), &|_| crate::source::NESTED_PREROLL, all)?;
        } else if let Some((into, gains)) = &e.separate {
            let (clips, levels) = (e.of.clone(), gains.iter().any(|g| *g != 1.0));
            all.push(Heard { clips, media: e.media.clone(), into: *into, levels, from, to });
        }
    }
    Ok(())
}

/// Whether a clip of the project or of a sequence nested in it is taken apart.
fn any(p: &Project) -> bool {
    p.clips.iter().any(|c| c.separate.is_some())
        || p.media.iter().any(|m| m.nested_project.as_ref().is_some_and(|n| any(n)))
}

/// What `clips` would hear in `p` if they were as they are here, wherever that is, and if their tracks and
/// they were not switched off.
pub fn heard_by(p: &Project, clips: &[Clip]) -> Result<Vec<Heard>, Error> {
    let mut p = p.clone();
    for c in clips {
        if let Some(i) = p.clips.position(&c.id) {
            p.clips.set(i, Arc::new(Clip { enabled: None, ..c.clone() }));
        }
    }
    p.track_mix = None;
    p.extra.remove("renderOptions");
    let (ids, mut all) = (clips.iter().map(|c| &c.id).collect(), Vec::new());
    heard_in(&p, Some(&ids), None, &|p| p.preroll(crate::render::PREROLL), &mut all)?;
    Ok(all)
}

/// The names of the files of which some of `heard` is heard as it was recorded, because the parts whose
/// levels were set are not worked out (`resolve`: where a file is).
pub fn missing(store: &Store, heard: &[Heard], resolve: &dyn Fn(&Media) -> Option<PathBuf>) -> Vec<String> {
    let mut there: HashMap<(PathBuf, bool, SeparateInto), Option<BTreeSet<i64>>> = HashMap::new();
    let mut names: Vec<String> = Vec::new();
    for h in heard.iter().filter(|h| h.levels) {
        if names.contains(&h.media.name) {
            continue;
        }
        // (One that is not here is said by what reads it.)
        let Some(file) = resolve(&h.media) else { continue };
        let of = |(file, picture, into): &(PathBuf, bool, SeparateInto)| {
            store.of_file(file, *picture, *into).ok().map(|k| k.there())
        };
        let there = there.entry((file, h.picture(), h.into)).or_insert_with_key(of);
        if there.as_ref().is_some_and(|t| h.blocks().any(|n| !t.contains(&n))) {
            names.push(h.media.name.clone());
        }
    }
    names
}

/// [`missing`] of what a mix of `range` hears. (Of one that cannot be mixed nothing: that is said by it.)
/// Asked again after the mix was read, it names those of which a block could not be used, too.
pub fn not_ready(
    store: &Store,
    p: &Project,
    range: Option<(Time, Time)>,
    resolve: &dyn Fn(&Media) -> Option<PathBuf>,
) -> Vec<String> {
    missing(store, &heard(p, range).unwrap_or_default(), resolve)
}

/// How much blocks of a sound of `channels` channels take on the disk at most, bytes.
pub fn size(grid: Grid, blocks: usize, channels: usize) -> u64 {
    (blocks * grid.step * grid.parts * channels.clamp(1, 2) * 2) as u64
}

/// That, as it is said to the user, each once.
pub fn said_not_ready(names: &[String]) -> Option<String> {
    let mut said = HashSet::new();
    let names: Vec<&String> = names.iter().filter(|n| said.insert(*n)).collect();
    let shown: Vec<String> = names.iter().take(3).map(|n| format!("“{n}”")).collect();
    let more = if names.len() > 3 { format!(" and {} more", names.len() - 3) } else { String::new() };
    (!names.is_empty()).then(|| {
        format!(
            "The separated sound of {}{more} is not all worked out yet: where it is not, it is heard as it was recorded.",
            shown.join(", ")
        )
    })
}

/// Works out those of `blocks` that are not there yet, from `sound` (at the net's rate), and tells how
/// many of how many there are after each. `same` says whether the source is still what it was: nothing is
/// kept of one that is not.
pub fn work_out(
    kept: &Kept,
    blocks: impl IntoIterator<Item = i64>,
    sound: &mut dyn SourceReader,
    net: &mut dyn Separate,
    stop: &AtomicBool,
    same: &dyn Fn() -> bool,
    tell: &mut dyn FnMut(usize, usize),
) -> Result<(), Error> {
    let missing = kept.missing(blocks);
    let (of, source) = (sound.channels(), sound.layout().fold()?);
    let channels = if source.mono { 1 } else { 2 };
    let mut raw = Vec::new();
    let mut read = |from: i64, out: &mut Planar| {
        let failed = |e: Error| splice_models::Error::Io(std::io::Error::other(e.to_string()));
        raw.resize(out[0].len() * of, 0.0);
        if sound.position() != from {
            sound.seek(from).map_err(failed)?;
        }
        sound.read(&mut raw).map_err(failed)?;
        for (i, frame) in raw.chunks_exact(of).enumerate() {
            let (l, r) = source.apply(frame);
            // (A broken sample would spoil all of a window.)
            for (c, x) in out.iter_mut().zip([l, r]) {
                c[i] = if x.is_finite() { x } else { 0.0 };
            }
        }
        Ok(())
    };
    let mut worked = Blocks::new(net, channels);
    tell(0, missing.len());
    for (i, n) in missing.iter().enumerate() {
        let block = worked.block(*n, &mut read, stop).map_err(|e| match e {
            splice_models::Error::Io(e) => Error::Io(e),
            e => Error::Source(e.to_string()),
        })?;
        if !same() {
            return Err(Error::Source("Its file was changed while its sound was being separated".into()));
        }
        kept.save(*n, &block)?;
        tell(i + 1, missing.len());
    }
    Ok(())
}

/// How long the sound takes from a stretch that is there to one that is not, in samples (10 ms).
fn edge(grid: Grid) -> usize {
    grid.rate as usize / 100
}

/// The parts at the net's rate, as [`splice_media`] reads any sound: each frame has the channels of each
/// part, and then how much they are there (1, or 0 where a block is not and the clip plays as it is).
struct Kepts {
    info: splice_media::AudioInfo,
    grid: Grid,
    kept: Which,
    channels: usize,
    /// The next block, and how many of its frames were asked past.
    next: (i64, usize),
    /// The last blocks read: going back a little does not read them again.
    read: std::collections::VecDeque<(i64, Block)>,
}

/// Whose parts are read.
pub enum Which {
    Known(Kept),
    /// Told by another thread, once it knows, which is waited for this long. Until then none are there.
    Soon(Receiver<Kept>, Duration),
}

impl Which {
    fn kept(&mut self) -> Option<&Kept> {
        if let Which::Soon(told, wait) = self {
            match told.recv_timeout(std::mem::take(wait)) {
                Ok(kept) => *self = Which::Known(kept),
                Err(_) => return None,
            }
        }
        match self {
            Which::Known(kept) => Some(kept),
            Which::Soon(..) => None,
        }
    }
}

impl Kepts {
    /// Block `n`, if it is there and whole.
    fn block(&mut self, n: i64) -> Option<&Block> {
        if let Some(i) = self.read.iter().position(|(l, _)| *l == n) {
            return self.read.get(i).map(|(_, b)| b);
        }
        let block = self.kept.kept()?.load(n)?;
        // (One, and one beside it.)
        if self.read.len() == 2 {
            self.read.pop_front();
        }
        self.read.push_back((n, block));
        self.read.back().map(|(_, b)| b)
    }
}

impl splice_media::audio_reader::Samples for Kepts {
    fn info(&self) -> &splice_media::AudioInfo {
        &self.info
    }

    fn seek_sample(&mut self, sample: i64) -> splice_media::Result<()> {
        let (step, sample) = (self.grid.step as i64, sample.max(0));
        self.next = (sample / step, (sample % step) as usize);
        Ok(())
    }

    fn next_block(&mut self) -> splice_media::Result<Option<splice_media::AudioBlock>> {
        // A second at a time: what is asked for is copied, not all of a block.
        let Grid { rate, step, parts, .. } = self.grid;
        let (n, from) = self.next;
        let to = (from + rate as usize).min(step);
        self.next = if to == step { (n + 1, 0) } else { (n, to) };
        let edge = edge(self.grid);
        // (Its ends run into the clip's own sound where the block beside it is not there. One that is not
        // there is looked for each time: it may be worked out while this plays.)
        let before = from < edge && n > 0 && self.block(n - 1).is_none();
        let after = to > step - edge && self.block(n + 1).is_none();
        let channels = self.channels;
        let wide = parts * channels + 1;
        let mut samples = vec![0f32; (to - from) * wide];
        if let Some(block) = self.block(n) {
            for (frame, at) in samples.chunks_exact_mut(wide).zip(from..) {
                for (x, i) in frame.iter_mut().zip(0..parts * channels) {
                    let part = &block[i / channels];
                    *x = part[(i % channels).min(part.len() - 1)][at];
                }
                let from_edge =
                    |out: bool, frames: usize| if out { (frames as f32 / edge as f32).min(1.0) } else { 1.0 };
                frame[wide - 1] = from_edge(before, at).min(from_edge(after, step - 1 - at));
            }
        }
        let first_sample = n * step as i64 + from as i64;
        Ok(Some(splice_media::AudioBlock { samples, channels: wide as u16, rate, first_sample }))
    }
}

/// The parts, at the mix's rate. Its last channel is how much they are there.
struct PartsReader {
    reader: splice_media::AudioReader,
}

/// Reads parts whose sound has `channels` channels (1 or 2) at `rate`; see
/// [`SourceProvider::open_parts`](crate::source::SourceProvider::open_parts).
pub fn open(kept: Which, grid: Grid, channels: usize, rate: u32) -> Result<Box<dyn SourceReader>, Error> {
    let time_base = splice_media::Rational::new(1, i64::from(grid.rate)).unwrap_or(splice_media::Rational::ZERO);
    let info = splice_media::AudioInfo {
        stream_index: 0,
        codec: "separated".into(),
        rate: grid.rate,
        channels: (grid.parts * channels + 1) as u16,
        sample_format: "s16".into(),
        time_base,
        origin: splice_media::Timestamp::new(0, time_base),
        start_offset: 0,
        speakers: 0,
    };
    let blocks = Kepts { info, grid, kept, channels, next: (0, 0), read: Default::default() };
    let reader = splice_media::AudioReader::of(Box::new(blocks), rate).map_err(|e| Error::Source(e.to_string()))?;
    Ok(Box::new(PartsReader { reader }))
}

impl SourceReader for PartsReader {
    fn channels(&self) -> usize {
        self.reader.channels() as usize
    }
    fn seek(&mut self, sample: i64) -> Result<(), Error> {
        self.reader.seek(sample).map_err(|e| Error::Source(e.to_string()))
    }
    fn position(&self) -> i64 {
        self.reader.position()
    }
    fn read(&mut self, out: &mut [f32]) -> Result<(), Error> {
        self.reader.read(out).map(|_| ()).map_err(|e| Error::Source(e.to_string()))
    }
    fn layout(&self) -> crate::layout::SourceLayout {
        crate::layout::SourceLayout { mask: 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file whose checksum is right can still have been made by hand.
    #[test]
    fn a_peak_that_is_no_number_is_refused() {
        let block = vec![vec![vec![0.5f32; VOICE.step]]];
        let data = pack(&block);
        assert_eq!(unpack(&data, VOICE), Some(block));
        for peak in [f32::INFINITY, f32::NAN] {
            let mut data = data[..data.len() - 16].to_vec();
            // (After the mark, three numbers and the way it is kept.)
            data[21..25].copy_from_slice(&peak.to_le_bytes());
            let sum = Sha256::digest(&data);
            data.extend(&sum[..16]);
            assert_eq!(unpack(&data, VOICE), None);
        }
    }
}
