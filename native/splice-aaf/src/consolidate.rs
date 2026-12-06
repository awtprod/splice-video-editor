//! Consolidate with handles: one mono Broadcast WAV per source channel per used region
//! (`interchange/aaf/consolidate.py`).
//!
//! Every clip's source range, widened by the handles on both sides (cut at the start and end of
//! the source), is merged with the other clips' ranges of the same source; each merged region
//! becomes one mono 24-bit BWF per channel at the session rate, its `bext` TimeReference set to
//! the region's original source time (start timecode plus offset). The samples come from
//! `splice-audio`'s offline source readers: exact at the source rate, `rubato` at the exact
//! rational ratio otherwise (the reference resamples with FFmpeg's soxr or swr).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::bwf;
use crate::cut::{InterchangeError, refuse};
use crate::media::{TimecodeState, quote, stem};
use crate::plan::Plan;
use crate::q::Q;

pub const BITS: u16 = 24;

/// One consolidated file of a region.
#[derive(Clone, Debug)]
pub struct RegionFile {
    pub url: String,
    pub summary: Vec<u8>,
    pub name: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct Region {
    /// Index into the plan's media.
    pub media: usize,
    /// Session samples from the source's first sample.
    pub first: i64,
    pub length: i64,
    pub name: String,
    pub channels: BTreeSet<i64>,
    pub files: BTreeMap<i64, RegionFile>,
}

fn safe(text: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut in_bad = false;
    for c in text.chars() {
        let bad = "\\/:*?\"<>|".contains(c) || (c as u32) < 0x20;
        if bad {
            if !in_bad {
                out.push('-');
            }
            in_bad = true;
        } else {
            out.push(c);
            in_bad = false;
        }
    }
    let trimmed: String = out.trim_matches(|c| c == ' ' || c == '.' || c == '-').chars().take(limit).collect();
    if trimmed.is_empty() { "sound".into() } else { trimmed }
}

/// Merged, handle-widened source ranges per sound, in sound and time order.
pub fn plan_regions(plan: &Plan, handle_samples: i64) -> Result<Vec<Region>, InterchangeError> {
    if handle_samples < 0 {
        return refuse("Handles cannot be negative");
    }
    // per media: (first sample, end sample, channel) of every clip
    type Spans = Vec<(usize, Vec<(i64, i64, i64)>)>;
    let mut spans: Spans = Vec::new();
    for track in &plan.tracks {
        for clip in &track.clips {
            let available = plan.media[clip.media].samples(&plan.cut, plan.rate);
            let low = (clip.source - handle_samples).max(0);
            let mut high = clip.source + clip.length + handle_samples;
            if let Some(a) = available {
                high = high.min(a);
            }
            match spans.iter_mut().find(|(m, _)| *m == clip.media) {
                Some((_, list)) => list.push((low, high, clip.channel)),
                None => spans.push((clip.media, vec![(low, high, clip.channel)])),
            }
        }
    }
    let mut regions = Vec::new();
    let mut used_names: Vec<String> = Vec::new();
    for (media, mut ranges) in spans {
        ranges.sort();
        let mut merged: Vec<(i64, i64, BTreeSet<i64>)> = Vec::new();
        for (low, high, channel) in ranges {
            match merged.last_mut() {
                Some(last) if low <= last.1 => {
                    last.1 = last.1.max(high);
                    last.2.insert(channel);
                }
                _ => merged.push((low, high, BTreeSet::from([channel]))),
            }
        }
        let count = merged.len();
        let media_name = &plan.media[media].name;
        for (number, (low, high, channels)) in merged.into_iter().enumerate() {
            let s = stem(media_name);
            let base = safe(if s.is_empty() { media_name } else { &s }, 60);
            let mut name = if count == 1 { base } else { format!("{base}_{:02}", number + 1) };
            while used_names.contains(&name.to_lowercase()) {
                name.push('_');
            }
            used_names.push(name.to_lowercase());
            regions.push(Region { media, first: low, length: high - low, name, channels, files: BTreeMap::new() });
        }
    }
    Ok(regions)
}

pub fn file_name(plan: &Plan, region: &Region, channel: i64) -> String {
    let suffix = if plan.media[region.media].channels() > 1 { format!(".A{}", channel + 1) } else { String::new() };
    format!("{}{suffix}.wav", region.name)
}

/// The region's first sample counted from midnight at `rate` (BWF TimeReference).
pub fn time_reference(plan: &Plan, region: &Region, rate: i64) -> i64 {
    let source = &plan.cut.sources[plan.media[region.media].source];
    let start = if source.timecode_state == TimecodeState::Embedded { source.start } else { Q::ZERO };
    (start.mul(Q::int(rate)).round_half_up() as i64 + region.first).max(0)
}

/// Hooks for a long extraction.
#[derive(Default)]
pub struct Hooks<'a> {
    pub progress: Option<&'a dyn Fn(f64)>,
    pub cancelled: Option<&'a dyn Fn() -> bool>,
    /// Test hook: fail before decoding the `n`th file (1-based), as a failing decoder would.
    pub fail_at: Option<usize>,
}

/// Reads one channel of a source at the session rate: `read(first, length)` returns exactly
/// `length` samples from session sample `first` (silence outside the source).
pub trait ChannelReader {
    fn read(
        &mut self,
        first: i64,
        length: i64,
        out: &mut dyn FnMut(&[f32]) -> Result<(), String>,
    ) -> Result<(), String>;
}

/// Opens [`ChannelReader`]s for the plan's media.
pub trait ChannelSource {
    fn open(&self, plan: &Plan, media: usize, stream: i64, channel: i64) -> Result<Box<dyn ChannelReader>, String>;
}

/// Writes every region's mono BWF files into `folder`; fills `region.files`. Returns the paths
/// written. A failure part way (decoding, cancel, a full disk) leaves none of this run's files.
pub fn extract(
    plan: &Plan,
    regions: &mut [Region],
    folder: &Path,
    url_for: &dyn Fn(&Path) -> String,
    source: &dyn ChannelSource,
    hooks: &Hooks,
    when: bwf::When,
) -> Result<Vec<PathBuf>, InterchangeError> {
    let created = !folder.exists();
    std::fs::create_dir_all(folder).map_err(|e| InterchangeError(format!("{}: {e}", folder.display())))?;
    let mut written = Vec::new();
    let result = extract_into(plan, regions, folder, url_for, source, hooks, when, &mut written);
    if result.is_err() {
        clean_up(&written);
        if created {
            let _ = std::fs::remove_dir(folder);
        }
    }
    result.map(|_| written)
}

#[allow(clippy::too_many_arguments)]
fn extract_into(
    plan: &Plan,
    regions: &mut [Region],
    folder: &Path,
    url_for: &dyn Fn(&Path) -> String,
    source: &dyn ChannelSource,
    hooks: &Hooks,
    when: bwf::When,
    written: &mut Vec<PathBuf>,
) -> Result<(), InterchangeError> {
    let total = regions.iter().map(|r| r.channels.len()).sum::<usize>().max(1);
    let mut done = 0usize;
    for region in regions.iter_mut() {
        let media = &plan.media[region.media];
        let src = &plan.cut.sources[media.source];
        if !src.local.as_ref().is_some_and(|p| p.is_file()) {
            return refuse(format!(
                "{}: the source file is not on this machine, so it cannot be consolidated. Relink it, or export a linked AAF.",
                media.name
            ));
        }
        let reference = time_reference(plan, region, plan.rate);
        for &channel in &region.channels.clone() {
            if hooks.cancelled.is_some_and(|c| c()) {
                return refuse("AAF consolidation was cancelled");
            }
            if hooks.fail_at == Some(done + 1) {
                return refuse(format!("simulated decoder failure on region {}", done + 1));
            }
            let Some((stream, index)) = media.channel(channel) else {
                return refuse(format!("{}: channel {} is not in the source", media.name, channel + 1));
            };
            let name = file_name(plan, region, channel);
            let target = folder.join(&name);
            let description = format!("Splice AAF turnover: {} channel {}", media.name, channel + 1);
            let reference_name: String = name.chars().take(32).collect();
            let head = bwf::header(
                1,
                plan.rate as u32,
                BITS,
                region.length as u64,
                &bwf::bext_chunk(
                    &description,
                    "Splice",
                    &reference_name,
                    reference as u64,
                    when,
                    &format!("A=PCM,F={},W={BITS},M=mono,T=Splice consolidate\r\n", plan.rate),
                ),
            )
            .map_err(InterchangeError)?;
            written.push(target.clone());
            write_channel(plan, region, stream, index, &target, &head, source)
                .map_err(|e| InterchangeError(format!("{}: could not read its sound: {e}", media.name)))?;
            let summary = bwf::summary(&head).map_err(InterchangeError)?;
            region.files.insert(channel, RegionFile { url: url_for(&target), summary, name, path: target });
            done += 1;
            if let Some(p) = hooks.progress {
                p(done as f64 / total as f64);
            }
        }
    }
    Ok(())
}

fn write_channel(
    plan: &Plan,
    region: &Region,
    stream: i64,
    channel: i64,
    target: &Path,
    head: &[u8],
    source: &dyn ChannelSource,
) -> Result<(), String> {
    use std::io::Write;
    let mut reader = source.open(plan, region.media, stream, channel)?;
    let file = std::fs::File::create(target).map_err(|e| format!("{}: {e}", target.display()))?;
    let mut out = std::io::BufWriter::with_capacity(1 << 20, file);
    out.write_all(head).map_err(|e| e.to_string())?;
    let mut count = 0i64;
    let mut bytes = Vec::with_capacity(3 * 8192);
    reader.read(region.first, region.length, &mut |block: &[f32]| {
        bytes.clear();
        for &s in block {
            let v = (s as f64 * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
            bytes.extend_from_slice(&v.to_le_bytes()[..3]);
        }
        count += block.len() as i64;
        out.write_all(&bytes).map_err(|e| e.to_string())
    })?;
    if count != region.length {
        return Err(format!("read {count} samples for a {}-sample region", region.length));
    }
    if (region.length * 3) % 2 == 1 {
        out.write_all(&[0]).map_err(|e| e.to_string())?;
    }
    out.flush().map_err(|e| e.to_string())?;
    Ok(())
}

pub fn clean_up(paths: &[PathBuf]) {
    for p in paths {
        let _ = std::fs::remove_file(p);
    }
}

/// The URL of a consolidated file inside `media_folder` (relative, percent-encoded).
pub fn relative_url(media_folder: &str, path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    format!("{}/{}", quote(media_folder, ""), quote(&name, ""))
}

/// Source channels through `splice-audio`'s [`splice_audio::source::MediaProvider`].
#[cfg(feature = "media")]
pub struct AudioSource;

#[cfg(feature = "media")]
struct AudioChannel {
    reader: Box<dyn splice_audio::source::SourceReader>,
    channel: usize,
}

#[cfg(feature = "media")]
impl ChannelReader for AudioChannel {
    fn read(
        &mut self,
        first: i64,
        length: i64,
        out: &mut dyn FnMut(&[f32]) -> Result<(), String>,
    ) -> Result<(), String> {
        let channels = self.reader.channels().max(1);
        if self.channel >= channels {
            return Err(format!("the file has {channels} channels, not {}", self.channel + 1));
        }
        self.reader.seek(first).map_err(|e| e.to_string())?;
        const BLOCK: i64 = 8192;
        let mut interleaved = vec![0f32; BLOCK as usize * channels];
        let mut mono = Vec::with_capacity(BLOCK as usize);
        let mut left = length;
        while left > 0 {
            let n = left.min(BLOCK) as usize;
            self.reader.read(&mut interleaved[..n * channels]).map_err(|e| e.to_string())?;
            mono.clear();
            mono.extend(interleaved[..n * channels].chunks_exact(channels).map(|f| f[self.channel]));
            out(&mono)?;
            left -= n as i64;
        }
        Ok(())
    }
}

#[cfg(feature = "media")]
impl ChannelSource for AudioSource {
    fn open(&self, plan: &Plan, media: usize, stream: i64, channel: i64) -> Result<Box<dyn ChannelReader>, String> {
        use splice_audio::source::{MediaProvider, SourceProvider};
        let m = &plan.media[media];
        let src = &plan.cut.sources[m.source];
        let Some(local) = src.local.clone() else { return Err("the source file is not on this machine".into()) };
        // splice-media decodes a file's default audio stream only
        let first_stream = src.audio_streams.first().map(|s| s.0).unwrap_or(0);
        if stream != first_stream && src.audio_streams.len() > 1 {
            return Err(format!(
                "audio stream {stream} of a file with {} streams cannot be consolidated yet (splice-media reads the \
                 default stream only); export a linked AAF",
                src.audio_streams.len()
            ));
        }
        let kind = if src.has_video { "video" } else { "audio" };
        let model_media: splice_model::schema::Media = serde_json::from_value(serde_json::json!({
            "id": src.id, "name": src.name, "src": "", "type": kind, "duration": "0",
        }))
        .map_err(|e| format!("media item: {e}"))?;
        let provider = MediaProvider::new(move |_| Some(local.clone()));
        let reader = provider
            .open(&model_media, Some(stream as usize), plan.rate as u32)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "the file has no sound".to_string())?;
        Ok(Box::new(AudioChannel { reader, channel: channel as usize }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_names() {
        assert_eq!(safe("a/b:c", 60), "a-b-c");
        assert_eq!(safe("  ..x..  ", 60), "x");
        assert_eq!(safe("///", 60), "sound");
        assert_eq!(relative_url("Q Audio Files", Path::new("/x/cam.A1.wav")), "Q%20Audio%20Files/cam.A1.wav");
    }
}
