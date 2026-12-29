//! The parts a clip's sound is taken apart into, kept on disk: worked out once for each source file by a
//! net ([`splice_models::sound`]), read while the mix plays.
//!
//! What is kept is for one file (told by what is in it: [`Content`]) and one net: a folder with a file for
//! each block of the net's grid, so that a part of a source can be worked out, stopped, and gone on with.
//! The samples are at the net's rate, from the source's time 0 on, in 16 bits against the block's own peak.
//! Sound of more than two channels is folded to two first, as the mix does with it.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use sha2::{Digest as _, Sha256};
use splice_model::schema::{Clip, ClipKind, Media, MediaKind, Project};
use splice_model::separate::{Separate as Levels, SeparateInto};
use splice_model::{ClipId, Time, editorial};
use splice_models::Content;
use splice_models::sound::{Blocks, Grid, Planar, STEMS, Separate, VOICE};

use crate::Error;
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

/// Parts worked out, in a folder.
#[derive(Clone, Debug)]
pub struct Store {
    folder: PathBuf,
}

/// The parts of one source by one net.
#[derive(Clone, Debug)]
pub struct Kept {
    folder: PathBuf,
    grid: Grid,
}

/// One block: its parts, each with one or two channels.
type Block = Vec<Planar>;

impl Store {
    pub fn new(folder: impl Into<PathBuf>) -> Store {
        Store { folder: folder.into() }
    }

    /// The parts of the sound named `source`.
    pub fn of(&self, source: &str, grid: Grid) -> Kept {
        Kept { folder: self.folder.join(format!("{source}.{}", grid.name)), grid }
    }

    /// The parts of a file's sound. `picture` says whether its times count from its first picture.
    pub fn of_file(&self, path: &Path, picture: bool, into: SeparateInto) -> std::io::Result<Kept> {
        Ok(self.of_content(&Content::of(path)?, picture, into))
    }

    /// [`Store::of_file`] of a file that is known.
    pub fn of_content(&self, content: &Content, picture: bool, into: SeparateInto) -> Kept {
        let name = content.name();
        self.of(&if picture { name } else { format!("{name}-sound") }, grid(into))
    }

    /// How many bytes all of them take.
    pub fn bytes(&self) -> u64 {
        folders(&self.folder).iter().map(|f| bytes(f)).sum()
    }

    /// Deletes all of them. (Only what is named as Splice names it.)
    pub fn clear(&self) -> std::io::Result<()> {
        folders(&self.folder).iter().try_for_each(|f| clear(f))
    }
}

/// The folders of parts in `folder`.
fn folders(folder: &Path) -> Vec<PathBuf> {
    let ours = |p: &PathBuf| {
        let name = p.extension().and_then(|e| e.to_str());
        name.is_some_and(|n| n == VOICE.name || n == STEMS.name) && p.is_dir() && !p.is_symlink()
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

    /// The blocks that seconds `from` to `to` of the source are heard from. (A little more than those: a
    /// change of rate hears around what it gives.)
    pub fn blocks(&self, from: f64, to: f64) -> std::ops::Range<i64> {
        const AROUND: f64 = 0.1;
        let at = |s: f64| s * f64::from(self.grid.rate) / self.grid.step as f64;
        let first = at((from - AROUND).max(0.0)).floor() as i64;
        first..(at((to + AROUND).max(0.0)).ceil() as i64).max(first)
    }

    /// Those of `blocks` that are not there.
    pub fn missing(&self, blocks: std::ops::Range<i64>) -> Vec<i64> {
        blocks.filter(|n| !self.path(*n).is_file()).collect()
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

    /// Block `n`; `None` when it is not there. One that is damaged is deleted: it is worked out again.
    fn load(&self, n: i64) -> Option<Block> {
        let path = self.path(n);
        let file = std::fs::File::open(&path).ok()?;
        let most = 64 + self.grid.parts * 2 * (5 + 2 * self.grid.step);
        let mut data = Vec::new();
        file.take(most as u64).read_to_end(&mut data).ok()?;
        let block = unpack(&data, self.grid);
        if block.is_none() {
            log::warn!("separated sound {}: damaged, deleted", path.file_name().unwrap_or_default().display());
            let _ = std::fs::remove_file(&path);
        }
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
        if written.is_err() {
            let _ = std::fs::remove_file(&new);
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
                    let peak = f32::from_le_bytes(take(4)?.try_into().ok()?);
                    let one = |s: &[u8]| f32::from(i16::from_le_bytes([s[0], s[1]])) / 32767.0 * peak;
                    take(2 * frames)?.chunks_exact(2).map(one).collect()
                }
                _ => return None,
            });
        }
        block.push(part);
    }
    Some(block)
}

/// A stretch of a file, in seconds, that a clip hears whose sound is taken apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    pub clip: ClipId,
    pub media: Arc<Media>,
    pub separate: Levels,
    pub from: f64,
    pub to: f64,
}

/// How much is worked out before and after what a clip hears, seconds: it can be trimmed longer, and
/// a crossfade hears past its ends.
pub const AROUND: f64 = 5.0;
/// And how much of that has to be there.
pub const NEAR: f64 = 2.0;

/// What a clip hears, and `around` seconds more of it: of one file, or of each a multicam clip hears.
/// Nothing when it is not separated, or is a nested sequence.
pub fn heard_by(p: &Project, clip: &Clip, around: f64) -> Vec<Heard> {
    let Some(separate) = &clip.separate else { return Vec::new() };
    let mut played = vec![Arc::new(clip.clone())];
    if p.media_of(clip).is_some_and(|m| editorial::is_multicam(m)) {
        let Ok(Some(all)) = editorial::expand_multicam(p) else { return Vec::new() };
        let of = |c: &Arc<Clip>| all.original_of(&c.id).is_some_and(|o| *o == clip.id);
        played = all.clips.iter().filter(|c| of(c)).cloned().collect();
    }
    let one = |c: Arc<Clip>| {
        if c.kind == ClipKind::Title || c.kind == ClipKind::Video && c.embedded_audio == Some(false) {
            return None;
        }
        let c = editorial::resolve_subclip_clip(p, &c).ok()?;
        let media = p.media_of(&c).filter(|m| m.nested_project.is_none() && m.still != Some(true))?;
        let points = splice_model::edit::curves::ramp_points(&c);
        let (from, d, speed) = (c.source_in.as_secs_f64(), c.duration.as_secs_f64(), c.speed());
        let long = points.map_or(d * speed, |p| splice_model::edit::curves::ramp_source(&p, d));
        let around = around * (long / d.max(1e-6)).max(1.0);
        let end = Some(media.duration.as_secs_f64()).filter(|e| *e > 0.0).unwrap_or(f64::MAX);
        let (from, to) = ((from - around).max(0.0), (from + long + around).min(end));
        let heard = || Heard { clip: clip.id.clone(), media: media.clone(), separate: separate.clone(), from, to };
        (from < to).then(heard)
    };
    played.into_iter().filter_map(one).collect()
}

/// [`heard_by`] for all clips that sound between two times (`None`: everywhere), nested ones too.
pub fn heard(p: &Project, range: Option<(Time, Time)>, around: f64) -> Vec<Heard> {
    let muted = |c: &Clip| {
        let mix = p.track_mix.as_ref().and_then(|m| m.get(&c.track.signed().to_string()));
        mix.is_some_and(|t| t.mute == Some(true))
    };
    let sounds = |c: &&Arc<Clip>| {
        c.is_enabled()
            && range.is_none_or(|(a, b)| c.start < b && c.end() > a)
            && !(c.kind == ClipKind::Video && c.embedded_audio == Some(false))
            && !muted(c)
    };
    let of = |c: &Arc<Clip>| match p.media_of(c).and_then(|m| m.nested_project.as_deref()) {
        Some(nested) => heard(nested, None, around),
        None => heard_by(p, c, around),
    };
    p.clips.iter().filter(sounds).flat_map(of).collect()
}

/// The names of the files that are heard as they are in there, because the parts whose levels were set
/// are not worked out (`resolve`: where a file is).
pub fn not_ready(
    store: &Store,
    p: &Project,
    range: Option<(Time, Time)>,
    resolve: &dyn Fn(&Media) -> Option<PathBuf>,
) -> Vec<String> {
    let ready = |h: &Heard| {
        let kept =
            resolve(&h.media).and_then(|f| store.of_file(&f, h.media.kind == MediaKind::Video, h.separate.into).ok());
        kept.is_none_or(|k| k.missing(k.blocks(h.from, h.to)).is_empty())
    };
    let mut names: Vec<String> = Vec::new();
    for h in heard(p, range, NEAR).iter().filter(|h| h.separate.is_heard() && !ready(h)) {
        if !names.contains(&h.media.name) {
            names.push(h.media.name.clone());
        }
    }
    names
}

/// That, as it is said to the user.
pub fn said_not_ready(names: &[String]) -> Option<String> {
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
    blocks: std::ops::Range<i64>,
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
    kept: Kept,
    channels: usize,
    /// The next block, and how many of its frames were asked past.
    next: (i64, usize),
    /// The last block read: going back a little does not read it again.
    last: Option<(i64, Block)>,
    /// How much the parts were there on the last frame given; `None` after a seek.
    was: Option<f32>,
}

impl splice_media::audio_reader::Samples for Kepts {
    fn info(&self) -> &splice_media::AudioInfo {
        &self.info
    }

    fn seek_sample(&mut self, sample: i64) -> splice_media::Result<()> {
        let (step, sample) = (self.kept.grid.step as i64, sample.max(0));
        (self.next, self.was) = ((sample / step, (sample % step) as usize), None);
        Ok(())
    }

    fn next_block(&mut self) -> splice_media::Result<Option<splice_media::AudioBlock>> {
        // A second at a time: what is asked for is copied, not all of a block.
        let Grid { rate, step, parts, .. } = self.kept.grid;
        let (n, from) = self.next;
        let to = (from + rate as usize).min(step);
        self.next = if to == step { (n + 1, 0) } else { (n, to) };
        // (One that is not there is looked for each time: it may be worked out while this plays.)
        if self.last.as_ref().is_none_or(|(l, _)| *l != n) {
            self.last = self.kept.load(n).map(|b| (n, b));
        }
        let wide = parts * self.channels + 1;
        let mut samples = vec![0f32; (to - from) * wide];
        if let Some((_, block)) = &self.last {
            let edge = edge(self.kept.grid);
            // (Its ends run into the clip's own sound where the next one is not there.)
            let there = |n: i64| n < 0 || self.kept.path(n).is_file();
            let (before, after) = (from < edge && !there(n - 1), to > step - edge && !there(n + 1));
            // (And its beginning comes from it, where the sound before this was the clip's own.)
            let was = self.was.unwrap_or(1.0);
            for (frame, at) in samples.chunks_exact_mut(wide).zip(from..) {
                for (x, i) in frame.iter_mut().zip(0..parts * self.channels) {
                    let part = &block[i / self.channels];
                    *x = part[(i % self.channels).min(part.len() - 1)][at];
                }
                let from_edge =
                    |out: bool, frames: usize| if out { (frames as f32 / edge as f32).min(1.0) } else { 1.0 };
                let there = from_edge(before, at).min(from_edge(after, step - 1 - at));
                frame[wide - 1] = there.min(was + (at - from) as f32 / edge as f32);
            }
        }
        self.was = samples.last().copied();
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
pub fn open(kept: Kept, channels: usize, rate: u32) -> Result<Box<dyn SourceReader>, Error> {
    let time_base = splice_media::Rational::new(1, i64::from(kept.grid.rate)).unwrap_or(splice_media::Rational::ZERO);
    let info = splice_media::AudioInfo {
        stream_index: 0,
        codec: "separated".into(),
        rate: kept.grid.rate,
        channels: (kept.grid.parts * channels + 1) as u16,
        sample_format: "s16".into(),
        time_base,
        origin: splice_media::Timestamp::new(0, time_base),
        start_offset: 0,
        speakers: 0,
    };
    let blocks = Kepts { info, kept, channels, next: (0, 0), last: None, was: None };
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
