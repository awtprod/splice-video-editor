//! Export: a sequence's frames rendered at full size by the same engine as the monitor and
//! encoded into a file.
//!
//! The range follows the reference export: `[first, stop)` timeline frames, the end exclusive,
//! frame numbers taken from times with round-half-to-even (Python's `round`). The default range
//! is the whole timeline: every frame up to the latest end of any clip, sound and titles
//! included. Output frame `i` is timeline frame `first + i`; the file's start timecode is the
//! sequence's plus `first`.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use splice_media::encode::{
    AudioCodec, AudioSource, Container, EncodeReport, EncodeSettings, Encoder, Samples, VideoCodec,
};
use splice_media::{Rational, Time};
use splice_model::{FrameRate, Project};
use splice_render::{Gpu, PlaneFormat};

use crate::plan::{self, SequenceId, Strictness};
use crate::{Engine, EngineError, Notice, Result};

/// What to export and how.
pub struct ExportOptions {
    pub sequence: SequenceId,
    /// Timeline range `[start, end)`; `None` for the whole timeline.
    pub range: Option<(Time, Time)>,
    pub codec: VideoCodec,
    /// `None`: from the file name's extension.
    pub container: Option<Container>,
    /// Bits per second for H.264, HEVC and AV1.
    pub bitrate: Option<u64>,
    /// Constant quality for H.264, HEVC and AV1 (CRF-like; overrides the bit rate).
    pub quality: Option<u32>,
    /// A VAAPI render node for VAAPI encoders.
    pub hw_device: Option<String>,
    /// The user's own FFmpeg, for H.264, HEVC and AV1 when no encoder in this build opens.
    pub external: Option<splice_media::external::ExternalFfmpeg>,
    /// The one file at its destination the finished one may replace
    /// ([`splice_media::encode::EncodeSettings::replace`]; `None`: any).
    pub replace: Option<splice_media::encode::Replace>,
    /// Bits per second for AAC sound (MP4; other containers carry PCM). `None`: 256,000.
    pub audio_bitrate: Option<u32>,
    /// The sound to write (`splice_audio::deliver::program` makes it from the sequence). An
    /// export without it is refused unless it is [`ExportOptions::picture_only`]: a file is never
    /// given a silent track in place of a mix nobody supplied.
    pub audio: Option<Box<dyn AudioSource>>,
    pub picture_only: bool,
    /// A transparent background, written to the codec's alpha (ProRes 4444, FFV1 with alpha);
    /// otherwise gaps are opaque black.
    pub alpha: bool,
    /// Write the start timecode (a timecode track in MOV/MP4, MXF's material timecode).
    pub timecode: bool,
    /// The file's colour encoding (matrix, range, primaries, transfer); `None`: BT.709 limited
    /// range, the encoder's default.
    pub color: Option<splice_media::encode::OutputColor>,
    /// Called after each frame with (frames done, frames in all); returning
    /// [`ExportControl::Stop`] cancels the export.
    pub progress: Option<Box<dyn FnMut(u64, u64) -> ExportControl>>,
    /// Set from anywhere (another thread, a signal handler) to cancel the export: honoured
    /// before each frame and once more just before the finished file is put in place.
    pub cancel: Option<Arc<AtomicBool>>,
    /// The program's colour space (the reference's `colorSpace`).
    pub color_space: ColorSpace,
    /// The captions are part of the picture ([`crate::captions`]).
    pub burn_captions: bool,
}

/// What an export's picture is written in (`delivery.py` `COLOR_SPACES`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub enum ColorSpace {
    /// A single HDR source's own transfer (PQ or HLG) when the format carries HDR; otherwise
    /// Rec. 709 (HDR sources tone mapped).
    #[default]
    Source,
    /// Rec. 709: HDR sources tone mapped.
    Rec709,
    /// Rec. 2100 PQ: SDR sources conformed with 203 cd/m² as reference white.
    Pq,
    /// Rec. 2100 HLG: HLG sources only.
    Hlg,
}

impl ColorSpace {
    pub fn parse(text: &str) -> Option<ColorSpace> {
        Some(match text {
            "source" => ColorSpace::Source,
            "rec709" => ColorSpace::Rec709,
            "pq" => ColorSpace::Pq,
            "hlg" => ColorSpace::Hlg,
            _ => return None,
        })
    }
}

/// Whether a format can carry HDR (`delivery.py`: HEVC, AV1, ProRes and DNxHR at 10 bits or more).
pub fn hdr_capable(codec: VideoCodec) -> bool {
    let deep = codec.planar().depth >= 10;
    deep && matches!(
        codec,
        VideoCodec::ProRes(_) | VideoCodec::DnxHr(_) | VideoCodec::Hevc { .. } | VideoCodec::Av1 { .. }
    )
}

/// The program an export writes (`render_movie._render_delivery`): `None` for Rec. 709.
/// `profiles`: the (transfer, fully tagged) of every video source drawn in the range.
pub fn choose_program(
    space: ColorSpace,
    codec: VideoCodec,
    profiles: &[Profile],
) -> Result<Option<crate::colour::Program>> {
    use splice_media::Transfer;
    use splice_render::SignalCurve;
    let capable = hdr_capable(codec);
    let mut distinct: Vec<_> = profiles.to_vec();
    distinct.sort_by_key(|p| format!("{p:?}"));
    distinct.dedup();
    let hdr = distinct.iter().any(|p| matches!(p.0, Transfer::Pq | Transfer::Hlg));
    let label = codec.name();
    if matches!(space, ColorSpace::Pq | ColorSpace::Hlg) && !capable {
        return Err(EngineError::Plan(format!(
            "{label} cannot carry HDR: choose a 10-bit HEVC, AV1, ProRes or DNxHR HQX/444 format, or Rec. 709"
        )));
    }
    if hdr && capable && distinct.len() != 1 && space == ColorSpace::Source {
        return Err(EngineError::Plan(format!(
            "{label}: an HDR master needs one HDR color space. Select Rec. 2100 PQ or Rec. 709 to combine HDR and SDR sources."
        )));
    }
    let single = (distinct.len() == 1 && distinct[0].3).then(|| distinct[0]);
    let hlg_source = single.is_some_and(|p| p.0 == Transfer::Hlg);
    Ok(match space {
        ColorSpace::Rec709 => None,
        ColorSpace::Pq => Some(crate::colour::Program { signal: SignalCurve::Pq }),
        ColorSpace::Hlg if hlg_source => Some(crate::colour::Program { signal: SignalCurve::Hlg }),
        ColorSpace::Hlg => {
            return Err(EngineError::Plan(
                "An HLG delivery keeps HLG sources as they are; this range has no single HLG source. \
                 Splice does not convert other material to HLG: choose Rec. 2100 PQ or Rec. 709."
                    .into(),
            ));
        }
        ColorSpace::Source => match single {
            Some(p) if capable && p.0 == Transfer::Pq => Some(crate::colour::Program { signal: SignalCurve::Pq }),
            Some(p) if capable && p.0 == Transfer::Hlg => Some(crate::colour::Program { signal: SignalCurve::Hlg }),
            _ => None,
        },
    })
}

/// A source's colour for the programme choice: (transfer, primaries, matrix, fully tagged).
pub type Profile = (splice_media::Transfer, splice_media::Primaries, splice_media::Matrix, bool);

/// The (transfer, primaries, matrix, fully tagged) of each video source that draws in timeline
/// frames `[first, stop)` (stills and generators excluded, as the reference collects them).
///
/// A clip counts only where the picture planner draws it inside the range: its own frames, and
/// the lead or tail frames of a dissolve or wipe only where [`plan::plan_frame`] shows it there
/// (a clip after a cut or a dip to black contributes nothing before its start). Multicam clips
/// count as the clips of their angles (as they are drawn). A nested sequence counts as the
/// reference's intermediate of it is tagged: the programme its own contents get for the child
/// frames it shows in the range (chosen with the same `space` and `codec`, recursively; Rec. 709
/// for an SDR child), and a child whose contents cannot be one programme refuses the export.
pub fn range_profiles(
    engine: &mut Engine,
    seq: &Project,
    first: i64,
    stop: i64,
    space: ColorSpace,
    codec: VideoCodec,
) -> Result<Vec<Profile>> {
    use splice_model::schema::{ClipKind, Transition};
    let rate = seq.frame_rate;
    let mut plans: std::collections::HashMap<i64, plan::FramePlan> = std::collections::HashMap::new();
    let mut plan_at = |frame: i64| -> Result<plan::FramePlan> {
        if let Some(p) = plans.get(&frame) {
            return Ok(p.clone());
        }
        let p = plan::plan_frame(seq, frame, Strictness::Monitor)?;
        if plans.len() < 4096 {
            plans.insert(frame, p.clone());
        }
        Ok(p)
    };
    // Multicam clips as the clips of their angles, as the planner draws them.
    let expanded = splice_model::editorial::expand_multicam(seq).map_err(EngineError::Plan)?;
    let clips: Vec<Arc<splice_model::schema::Clip>> = match expanded {
        Some(e) => e.clips,
        None => seq.clips.iter().cloned().collect(),
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for clip in &clips {
        if clip.kind != ClipKind::Video || seq.track_hidden(&clip.kind, clip.track) || !clip.is_enabled() {
            continue;
        }
        let Some(m) = clip.media_id.as_deref().and_then(|id| seq.media_by_id(id)) else { continue };
        let (root, _) = plan::root_media(seq, m)?;
        if plan::is_still(root)
            || root.native_generator.is_some()
            || root.multicam.is_some()
            || root.adjustment == Some(true)
        {
            continue;
        }
        let (own_a, own_b) = (rate.frame_ceil(clip.start), rate.frame_ceil(clip.end()));
        // A dissolve's or wipe's lead before its start, and its tail past its end for the next
        // clip's transition.
        let lead = match clip.transition_kind() {
            Transition::Dissolve | Transition::Wipe | Transition::Native => {
                clip.transition_before.unwrap_or(Time::ZERO).max(Time::ZERO)
            }
            _ => Time::ZERO,
        };
        let tail = clips
            .iter()
            .filter(|n| {
                n.track == clip.track && n.id != clip.id && rate.frame_round(n.start) == rate.frame_round(clip.end())
            })
            .filter(|n| matches!(n.transition_kind(), Transition::Dissolve | Transition::Wipe | Transition::Native))
            .map(|n| n.transition_duration.unwrap_or(plan::DEFAULT_TRANSITION))
            .max()
            .unwrap_or(Time::ZERO);
        let (lead_a, tail_b) = (rate.frame_floor(clip.start - lead), rate.frame_ceil(clip.end() + tail) + 1);
        if let Some(child) = root.nested_project.as_deref() {
            // The child frames the nest shows inside the range, asked of the planner.
            let (mut lo, mut hi) = (i64::MAX, i64::MIN);
            for f in lead_a.max(first)..tail_b.min(stop) {
                for l in plan_at(f)?.layers() {
                    if l.clip == clip.id
                        && let plan::Content::Nested { plan: p, .. } = &l.content
                    {
                        lo = lo.min(p.frame);
                        hi = hi.max(p.frame);
                    }
                }
            }
            if lo > hi {
                continue;
            }
            let inner = range_profiles(engine, child, lo, hi + 1, space, codec)?;
            // Only titles, stills and other made pictures: they take the master's colour, as they do
            // outside a nest.
            if inner.is_empty() {
                continue;
            }
            let profile = match choose_program(space, codec, &inner)? {
                Some(p) if p.signal == splice_render::SignalCurve::Hlg => (
                    splice_media::Transfer::Hlg,
                    splice_media::Primaries::Bt2020,
                    splice_media::Matrix::Bt2020Ncl,
                    true,
                ),
                Some(_) => {
                    (splice_media::Transfer::Pq, splice_media::Primaries::Bt2020, splice_media::Matrix::Bt2020Ncl, true)
                }
                None => {
                    (splice_media::Transfer::Bt709, splice_media::Primaries::Bt709, splice_media::Matrix::Bt709, true)
                }
            };
            out.push(profile);
            continue;
        }
        // Its own frames, else the planner's lead or tail frames (a few frames).
        let mut contributes = own_a.max(first) < own_b.min(stop);
        if !contributes {
            let candidates = (lead_a.max(first)..own_a.min(stop)).chain(own_b.max(first)..tail_b.min(stop));
            for f in candidates {
                if plan_at(f)?.layers().any(|l| l.clip == clip.id && matches!(l.content, plan::Content::Video { .. })) {
                    contributes = true;
                    break;
                }
            }
        }
        if !contributes {
            continue;
        }
        let Some(mut path) = engine.resolve(root) else { continue };
        // Camera RAW counts as what the reference develops it into before choosing the
        // programme: tagged BT.709 SDR (its 16-bit intermediate); a clip with no decoder plays
        // its attached proxy, which counts as its own tags.
        match engine.raw_source_for_programme(root, &path)? {
            Some(None) => {
                if seen.insert((path, None)) {
                    out.push((
                        splice_media::Transfer::Bt709,
                        splice_media::Primaries::Bt709,
                        splice_media::Matrix::Bt709,
                        true,
                    ));
                }
                continue;
            }
            Some(Some(proxy)) => path = proxy,
            None => {}
        }
        let input = plan::input_color(&plan::media_chain(seq, m));
        if !seen.insert((path.clone(), input.as_ref().map(|i| i.space.clone()))) {
            continue;
        }
        let mut c = engine.source_colour(&path)?;
        if let Some(i) = &input {
            c = c.with_override(&crate::render::input_reading(i, &c, &c));
        }
        let tagged = !(c.guessed.matrix || c.guessed.primaries || c.guessed.transfer);
        out.push((c.transfer, c.primaries, c.matrix, tagged));
    }
    Ok(out)
}

/// What a progress callback asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportControl {
    Continue,
    Stop,
}

impl ExportOptions {
    pub fn new(codec: VideoCodec) -> ExportOptions {
        ExportOptions {
            sequence: SequenceId::Main,
            range: None,
            codec,
            container: None,
            bitrate: None,
            quality: None,
            hw_device: None,
            external: None,
            replace: None,
            audio_bitrate: None,
            audio: None,
            picture_only: false,
            alpha: false,
            timecode: true,
            color: None,
            progress: None,
            cancel: None,
            color_space: ColorSpace::Source,
            burn_captions: false,
        }
    }

    /// An export of the picture alone (no sound track).
    pub fn picture(codec: VideoCodec) -> ExportOptions {
        ExportOptions { picture_only: true, ..ExportOptions::new(codec) }
    }
}

/// What an export did.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct ExportReport {
    pub first: i64,
    pub frames: u64,
    pub width: u32,
    pub height: u32,
    pub rate: String,
    pub timecode: Option<String>,
    pub encode: EncodeReport,
    pub notices: Vec<Notice>,
    pub seconds: f64,
    /// Frames written per second of wall time.
    pub fps: f64,
    /// Mean milliseconds per frame: render (plan, decode, upload, composite and plane conversion
    /// submitted), planes (all the render then waited for, with as many frames under way as may be),
    /// encode (hand-over and encoding, on a thread of its own).
    pub render_ms: f64,
    pub planes_ms: f64,
    pub encode_ms: f64,
}

/// `t × rate` rounded half to even (Python's `round`), as the reference turns range times
/// into frames.
pub fn frame_half_even(rate: FrameRate, t: Time) -> i64 {
    let n = t.ticks() as i128 * rate.num() as i128;
    let d = splice_model::time::TICKS_PER_SECOND as i128 * rate.den() as i128;
    let q = n.div_euclid(d);
    let r = n.rem_euclid(d);
    let up = 2 * r > d || (2 * r == d && q % 2 != 0);
    (q + up as i128) as i64
}

/// The longest timeline the export takes (the reference's `MAX_TIMELINE_SECONDS`).
pub const MAX_TIMELINE: Time = Time::from_secs(12 * 3600);

/// The reference export's frame-size and length refusals, with its messages.
pub fn check_sequence(seq: &Project) -> Result<()> {
    for (key, value, limit) in [("width", seq.width, 8192), ("height", seq.height, 4320)] {
        if !(16..=limit).contains(&value) {
            return Err(EngineError::Plan(format!(
                "Frame {key} {value} is outside the supported range 16 to {limit} pixels"
            )));
        }
        if value % 2 == 1 {
            return Err(EngineError::Plan(format!("Frame {key} {value} must be an even number of pixels")));
        }
    }
    let end = seq.clips.iter().map(|c| c.end()).max().unwrap_or(Time::ZERO);
    if end > MAX_TIMELINE + Time::from_micros_approx(1) {
        let total = end.as_secs_f64();
        let limit = MAX_TIMELINE.as_secs_f64();
        return Err(EngineError::Plan(format!(
            "The timeline is {:.3} seconds longer than the export limit of 12 hours ({:.4} hours)",
            total - limit,
            total / 3600.0
        )));
    }
    Ok(())
}

/// Why an export stops at media with no file, in the reference's words: an offline item asks to
/// relink; a file that is simply not there is unavailable (a proxy of it may be, and is not used).
pub fn unavailable(m: &splice_model::schema::Media) -> EngineError {
    EngineError::Plan(if m.offline == Some(true) {
        format!("Relink {} before exporting.", m.name)
    } else {
        format!("Media file is unavailable: the original of {} is missing. Relink it before exporting.", m.name)
    })
}

/// The picture that the wipe `clip` starts with goes by is a file it needs, as its own is. (One that
/// was never chosen, or that no item has, is no file: the wipe is then a dissolve, and says so.)
pub fn check_wipe_picture(
    seq: &Project,
    clip: &splice_model::schema::Clip,
    resolve: &dyn Fn(&splice_model::schema::Media) -> Option<std::path::PathBuf>,
) -> Result<()> {
    let wipes = clip.transition_kind() == splice_model::schema::Transition::Wipe;
    let by = splice_model::edit::uses::picture_of(clip).filter(|_| wipes).and_then(|id| seq.media_by_id(id));
    let Some(m) = by else { return Ok(()) };
    let (root, _) = plan::root_media(seq, m)?;
    let made = root.nested_project.is_some() || root.native_generator.is_some();
    if !made && (root.offline == Some(true) || resolve(root).is_none()) {
        return Err(unavailable(root));
    }
    Ok(())
}

/// The reference export's footage checks, before anything is rendered or mixed: an enabled
/// picture clip has its file, a picture clip may not read more than 50 ms past its source's end
/// ("ends before this clip's out point"), and the clip before a dissolve or wipe must have the
/// footage its tail plays ("needs ... of unused outgoing footage").
///
/// Only clips (and transition tails) that draw in timeline frames `[first, stop)` are checked:
/// a broken file elsewhere in the sequence does not stop a range that does not use it. `cancel`: the
/// export's (a look through a long analysis takes a while).
pub fn check_footage(
    engine: &mut Engine,
    seq: &Project,
    (first, stop): (i64, i64),
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let resolver = engine.options.resolver.clone();
    let root = engine.options.media_root.clone();
    let resolve = move |m: &splice_model::schema::Media| match &resolver {
        Some(r) => r(m),
        None => crate::resolve_media(m, root.as_deref()),
    };
    check_footage_with(seq, first, stop, &resolve, &mut |m, path| engine.media_length(m, path))?;
    engine.check_maps(seq, first, stop, &|| cancel.is_none_or(|c| !c.load(Ordering::Acquire)))
}

/// A source's frame count and length, by media item and file.
pub type SourceLength<'a> = dyn FnMut(&splice_model::schema::Media, &Path) -> Result<(u64, Time)> + 'a;

/// [`check_footage`] with the media lookup and the source lengths supplied (`splice validate`
/// runs it without a GPU).
pub fn check_footage_with(
    seq: &Project,
    first: i64,
    stop: i64,
    resolve: &dyn Fn(&splice_model::schema::Media) -> Option<std::path::PathBuf>,
    source_length: &mut SourceLength<'_>,
) -> Result<()> {
    use splice_model::schema::{ClipKind, Transition};
    let rate = seq.frame_rate;
    let (from, to) = (rate.frames(first), rate.frames(stop));
    let overlaps = |a: Time, b: Time| a < to && b > from;
    let frame = rate.frame().as_secs_f64();
    // Multicam clips are checked as the clips of their angles they play.
    let expanded = splice_model::editorial::expand_multicam(seq).map_err(EngineError::Plan)?;
    let clips: Vec<&std::sync::Arc<splice_model::schema::Clip>> = match &expanded {
        Some(e) => e.clips.iter().collect(),
        None => seq.clips.iter().collect(),
    };
    let picture: Vec<_> =
        clips.into_iter().filter(|c| c.kind == ClipKind::Video && !seq.track_hidden(&c.kind, c.track)).collect();
    // A nest is rendered whole, as the reference renders its intermediate: its own clips are
    // checked over its whole length, once per nest an enabled clip in the range shows.
    // How long before its start a clip is drawn: its dissolve's or wipe's part before the cut (what
    // is left of one that was taken off says nothing), never before the timeline.
    let lead = |clip: &splice_model::schema::Clip| match clip.transition_kind() {
        Transition::Dissolve | Transition::Wipe | Transition::Native => {
            clip.transition_before.unwrap_or(Time::ZERO).clamp(Time::ZERO, clip.start.max(Time::ZERO))
        }
        _ => Time::ZERO,
    };
    let mut nests: Vec<&splice_model::schema::Media> = Vec::new();
    for clip in &picture {
        if !clip.is_enabled() || !overlaps(clip.start - lead(clip), clip.end()) {
            continue;
        }
        let Some(m) = clip.media_id.as_deref().and_then(|id| seq.media_by_id(id)) else { continue };
        let (root, _) = plan::root_media(seq, m)?;
        if root.nested_project.is_some() && !nests.iter().any(|n| n.id == root.id) {
            nests.push(root);
        }
    }
    for root in nests {
        let child = root.nested_project.as_deref().expect("a nest");
        if !child.clips.is_empty() {
            check_footage_with(child, 0, crate::nest::nested_frames(root, child), resolve, source_length)?;
        }
    }
    let mut length = |clip: &splice_model::schema::Clip| -> Result<Option<(f64, String, f64)>> {
        let Some(m) = clip.media_id.as_deref().and_then(|id| seq.media_by_id(id)) else { return Ok(None) };
        let (root, sub_in) = plan::root_media(seq, m)?;
        if let Some(child) = root.nested_project.as_deref() {
            // A nest is as long as its media duration or its last clip, whichever is later.
            let end = crate::nest::nested_length(root, child).as_secs_f64();
            return Ok(Some((end, root.name.clone(), sub_in.as_secs_f64())));
        }
        if plan::is_still(root)
            || root.native_generator.is_some()
            || root.multicam.is_some()
            || root.adjustment == Some(true)
        {
            return Ok(None);
        }
        let Some(path) = resolve(root) else { return Ok(None) };
        let (_, end) = source_length(root, &path)?;
        Ok(Some((end.as_secs_f64(), root.name.clone(), sub_in.as_secs_f64())))
    };
    for clip in &picture {
        if clip.is_enabled() && overlaps(clip.start - lead(clip), clip.end()) {
            check_wipe_picture(seq, clip, resolve)?;
        }
    }
    for clip in &picture {
        let before_time = lead(clip);
        // The clip draws from its transition's lead to its end; a tail it plays past its end for
        // the next clip's dissolve or wipe is checked with that clip (below), as the prior.
        // A switched-off clip draws nothing (not even as a transition's side), so its footage
        // does not matter.
        if !clip.is_enabled() || !overlaps(clip.start - before_time, clip.end()) {
            continue;
        }
        if let Some(m) = clip.media_id.as_deref().and_then(|id| seq.media_by_id(id)) {
            let (root, _) = plan::root_media(seq, m)?;
            // An adjustment clip, like any made picture, has no file.
            let made = root.nested_project.is_some()
                || root.native_generator.is_some()
                || root.multicam.is_some()
                || root.adjustment == Some(true);
            if !made && resolve(root).is_none() {
                return Err(unavailable(root));
            }
        }
        let Some((actual, name, sub_in)) = length(clip)? else { continue };
        let speed = clip.speed();
        let before = before_time.as_secs_f64();
        let required = sub_in
            + clip.source_in.as_secs_f64()
            + match splice_model::edit::curves::ramp_points(clip) {
                Some(p) => splice_model::edit::curves::ramp_source(&p, clip.duration.as_secs_f64()),
                None => (clip.duration.as_secs_f64() + if clip.is_reverse() { before } else { 0.0 }) * speed,
            };
        if required > actual + 0.05 {
            return Err(EngineError::Plan(format!("{name} ends before this clip's out point")));
        }
        if !matches!(clip.transition_kind(), Transition::Dissolve | Transition::Wipe | Transition::Native) {
            continue;
        }
        let duration = clip
            .transition_duration
            .unwrap_or(plan::DEFAULT_TRANSITION)
            .as_secs_f64()
            .min(clip.duration.as_secs_f64() + before);
        let tail = (duration - before).max(0.0);
        // The tail plays from the cut for `tail` seconds; skip it when the range does not.
        let cut = clip.start;
        if !overlaps(cut, cut + Time::from_secs_f64(tail).unwrap_or(Time::ZERO)) {
            continue;
        }
        let start = rate.frame_round(clip.start);
        let Some(prior) =
            picture.iter().find(|o| o.track == clip.track && o.id != clip.id && rate.frame_round(o.end()) == start)
        else {
            continue;
        };
        // A switched-off clip before the transition plays no tail, so it needs no footage.
        if !prior.is_enabled() {
            continue;
        }
        let Some((actual, _, sub_in)) = length(prior)? else { continue };
        let ps = prior.speed();
        let available = if prior.is_reverse() {
            prior.source_in.as_secs_f64() / ps
        } else {
            (actual - (sub_in + prior.source_in.as_secs_f64() + prior.duration.as_secs_f64() * ps)) / ps
        };
        if tail >= frame - 1e-6 && available + 1e-6 < tail {
            return Err(EngineError::Plan(format!(
                "Transition at {:.2}s needs {tail:.2}s of unused outgoing footage",
                clip.start.as_secs_f64()
            )));
        }
    }
    Ok(())
}

/// The frames `[first, stop)` an export writes.
pub fn export_range(seq: &Project, range: Option<(Time, Time)>) -> Result<(i64, i64)> {
    check_sequence(seq)?;
    let total = plan::timeline_frames(seq);
    if total <= 0 {
        return Err(EngineError::Plan("The sequence is empty.".into()));
    }
    let (first, stop) = match range {
        None => (0, total),
        Some((a, b)) => (frame_half_even(seq.frame_rate, a), frame_half_even(seq.frame_rate, b)),
    };
    if first < 0 || stop <= first || stop > total {
        return Err(EngineError::Plan("The export range must contain frames inside the sequence".into()));
    }
    Ok((first, stop))
}

/// The length of a source on its container's clock (one decoder, opened and closed): for
/// checks made without an engine.
pub fn probe_length(path: &Path) -> Result<(u64, Time)> {
    let err = |e| EngineError::Media(path.display().to_string(), e);
    let d = splice_media::VideoDecoder::open(path, &splice_media::VideoOptions::default()).map_err(err)?;
    let index = d.index();
    let last = index.pts.last().copied().unwrap_or(0);
    let end = index.time_of_model(last).unwrap_or_else(|e| e.nearest.unwrap_or(Time::ZERO));
    let start = d.info().start_offset.to_time_nearest().unwrap_or(Time::ZERO);
    let one = d.info().model_frame_rate().map(|r| r.frame()).unwrap_or(Time::ZERO);
    Ok((d.info().frame_count as u64, start + end + one))
}

/// [`probe_length`] for a media item: a camera RAW source's length is its frames at its rate
/// (no GPU needed).
pub fn probe_media_length(m: &splice_model::schema::Media, path: &Path) -> Result<(u64, Time)> {
    let mut raw = crate::raw::RawState::new(64 << 20);
    if let Some(format) = raw.format(m, path) {
        let src = raw.open(m, path, format)?;
        return Ok((src.frames, src.rate.frames(src.frames as i64)));
    }
    probe_length(path)
}

/// The file's start timecode: the sequence's start plus `first`, wrapped at the end of the day
/// (a range starting one frame after 23:59:59:59 starts at 00:00:00:00).
pub fn start_timecode(seq: &Project, first: i64) -> Result<String> {
    let tc = seq.timecode();
    let frames = splice_model::timecode::wrap_day(tc.start + first, seq.frame_rate, tc.drop_frame);
    splice_model::timecode::format_smpte(frames, seq.frame_rate, tc.drop_frame)
        .map_err(|e| EngineError::Plan(format!("The start timecode cannot be written: {e:?}")))
}

/// Exports a sequence of `project` to `path`.
///
/// The file is written beside `path` under a temporary name and moved over `path` only when it
/// is complete: an error or a cancellation leaves an existing file at `path` untouched and
/// removes the partial one.
pub fn export(
    engine: &mut Engine,
    gpu: &Gpu,
    project: &Project,
    path: &Path,
    options: ExportOptions,
) -> Result<ExportReport> {
    // A vendor RAW decoder running for this export stops with it, and the engine's own stop
    // (the player's) is back as it was when the export is over, whichever way it ends.
    let before = std::mem::replace(&mut engine.raw.cancel, options.cancel.clone());
    let _waits = crate::maps::Exporting::begin();
    // (Nor does a scale change half way, when another window works on the same map.)
    let live = engine.maps.clone();
    engine.maps = live.as_ref().map(crate::maps::Maps::as_now);
    let result = export_to(engine, gpu, project, path, options);
    (engine.raw.cancel, engine.maps) = (before, live);
    result
}

fn export_to(
    engine: &mut Engine,
    gpu: &Gpu,
    project: &Project,
    path: &Path,
    mut options: ExportOptions,
) -> Result<ExportReport> {
    let started = Instant::now();
    let seq = plan::sequence(project, &options.sequence)?;
    let (first, stop) = export_range(seq, options.range)?;
    check_footage(engine, seq, (first, stop), options.cancel.as_deref())?;
    let container = options.container.or_else(|| Container::of_path(path)).ok_or_else(|| {
        EngineError::Plan(format!(
            "{}: unknown container (use .mov, .mp4, .mxf or .mkv, or .png, .tif, .dpx or .exr for an image sequence)",
            path.display()
        ))
    })?;
    let mut settings = EncodeSettings::new(options.codec, container, seq.width, seq.height, seq.frame_rate);
    settings.bitrate = options.bitrate;
    settings.quality = options.quality;
    settings.hw_device = options.hw_device.clone();
    settings.external = options.external.clone();
    settings.cancel = options.cancel.clone();
    settings.replace = options.replace.clone();
    if let (Some(AudioCodec::Aac(rate)), Some(asked)) = (&mut settings.audio, options.audio_bitrate) {
        *rate = asked;
    }
    if let Some(color) = options.color.filter(|_| options.codec.picture_color().is_none()) {
        settings.color = color;
    }
    let timecode = if options.timecode && options.codec.keeps_timecode(seq.frame_rate) {
        Some(start_timecode(seq, first)?)
    } else {
        None
    };
    settings.timecode = timecode.clone();
    if options.picture_only {
        settings.audio = None;
    }
    let audio: Option<Box<dyn AudioSource>> = match (settings.audio, options.audio.take()) {
        (None, _) => None,
        (Some(_), Some(a)) => Some(a),
        (Some(_), None) => {
            return Err(EngineError::Plan(
                "The export was asked for sound but was given none: supply the mix, or export the picture only.".into(),
            ));
        }
    };
    if options.alpha && !options.codec.planar().alpha {
        return Err(EngineError::Plan(format!(
            "{} cannot store alpha (use ProRes 4444, FFV1 with alpha or PNG with alpha)",
            options.codec.name()
        )));
    }
    let profiles = range_profiles(engine, seq, first, stop, options.color_space, options.codec)?;
    let program = choose_program(options.color_space, options.codec, &profiles)?;
    if program.is_some() {
        settings.color = splice_media::encode::OutputColor {
            matrix: splice_media::Matrix::Bt2020Ncl,
            range: splice_media::Range::Limited,
            primaries: splice_media::Primaries::Bt2020,
            transfer: match program.map(|p| p.signal) {
                Some(splice_render::SignalCurve::Hlg) => splice_media::Transfer::Hlg,
                _ => splice_media::Transfer::Pq,
            },
        };
    }
    let encoder = Encoder::create(path, settings, audio).map_err(EngineError::Encode)?;
    let previous = engine.transparent_background();
    let previous_program = engine.program();
    let previous_captions = engine.captions();
    engine.set_transparent_background(options.alpha);
    engine.set_captions(options.burn_captions);
    let result =
        engine.set_program(program).and_then(|()| encode_frames(engine, gpu, seq, encoder, first, stop, &mut options));
    // Back as it was, whatever happened.
    engine.set_transparent_background(previous);
    engine.set_captions(previous_captions);
    let _ = engine.set_program(previous_program);
    let (encode, mut report) = result.map_err(|e| match &options.cancel {
        // A cancelled external encoder is killed: that is the cancel, not a failure of its own.
        Some(c) if c.load(Ordering::Acquire) => EngineError::Cancelled,
        _ => e,
    })?;
    report.notices.extend(crate::denoise::said(seq, first, stop));
    report.timecode = timecode;
    report.encode = encode;
    report.frames = report.encode.frames;
    report.seconds = started.elapsed().as_secs_f64();
    report.fps = report.frames as f64 / report.seconds.max(1e-9);
    Ok(report)
}

/// Frames whose planes are under way at most, between being drawn and being encoded.
const UNDER_WAY: usize = 4;

fn encode_planes(planes: &splice_render::Planes, encoder: &mut Encoder) -> Result<()> {
    let mut out = encoder.frame().map_err(EngineError::Encode)?;
    write_planes(planes, &mut out);
    encoder.write(out).map_err(EngineError::Encode)
}

/// Renders and encodes `[first, stop)`: three things at once, each of which can be a third of the
/// work at 4K. This thread draws; the next one waits until the graphics processor has converted and
/// copied a frame's planes, and takes them out of its memory; the last one encodes. Frames stay in order.
fn encode_frames(
    engine: &mut Engine,
    gpu: &Gpu,
    seq: &Project,
    mut encoder: Encoder,
    first: i64,
    stop: i64,
    options: &mut ExportOptions,
) -> Result<(EncodeReport, ExportReport)> {
    let planar = encoder.planar();
    let format = PlaneFormat {
        log2_chroma_w: planar.log2_chroma_w,
        log2_chroma_h: planar.log2_chroma_h,
        depth: planar.depth,
        alpha: planar.alpha,
        float: planar.samples == Samples::Light,
    };
    let color = encoder.settings().color;
    let total = (stop - first) as u64;
    let mut report = ExportReport {
        first,
        width: seq.width,
        height: seq.height,
        rate: seq.frame_rate.to_string(),
        ..Default::default()
    };
    let (mut render_ms, mut wait_ms, mut encode_ms) = (0.0, 0.0, 0.0);
    let mut done = 0u64;
    let to_encoder = &mut encoder;
    std::thread::scope(|scope| {
        let (submitted, waiting) = std::sync::mpsc::sync_channel::<splice_render::PendingPlanes>(UNDER_WAY);
        let (give, fetched) = std::sync::mpsc::sync_channel(UNDER_WAY);
        let (encoded, finished) = std::sync::mpsc::sync_channel::<Result<f64>>(UNDER_WAY);
        // (Each ends when one next to it has: no channel can be full, there is room for all under way.)
        scope.spawn(move || waiting.into_iter().try_for_each(|p| give.send(p.wait(gpu))));
        scope.spawn(move || {
            for planes in fetched {
                let t = Instant::now();
                let done = planes.map_err(EngineError::from).and_then(|p| encode_planes(&p, to_encoder));
                let failed = done.is_err();
                if encoded.send(done.map(|()| t.elapsed().as_secs_f64() * 1e3)).is_err() || failed {
                    break;
                }
            }
        });
        let mut submitted = Some(submitted);
        let mut frame = first;
        while done < total {
            if let Some(to) = submitted.as_ref().filter(|_| ((frame - first) as u64) < done + UNDER_WAY as u64) {
                if options.cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Err(EngineError::Cancelled);
                }
                let t0 = Instant::now();
                let (texture, encoding, r) =
                    engine.render_frame(gpu, seq, frame, seq.width, seq.height, Strictness::Export)?;
                r.notices.into_iter().for_each(|n| crate::add_notice(&mut report.notices, n));
                let next = engine.planes_submit(gpu, &texture, encoding, color, format)?;
                render_ms += t0.elapsed().as_secs_f64() * 1e3;
                // (Refused only when encoding has failed: what went wrong is waiting below.)
                let refused = to.send(next).is_err();
                frame += 1;
                if refused || frame == stop {
                    submitted = None;
                }
                continue;
            }
            let t1 = Instant::now();
            // (Without an answer a thread has panicked, and so will this one, at the end of the scope.)
            encode_ms += finished.recv().map_err(|_| EngineError::Cancelled)??;
            wait_ms += t1.elapsed().as_secs_f64() * 1e3;
            done += 1;
            if let Some(p) = options.progress.as_mut()
                && p(done, total) == ExportControl::Stop
            {
                return Err(EngineError::Cancelled);
            }
        }
        Ok(())
    })?;
    // A cancel is honoured until the moment the finished file would be put in place.
    let cancel = options.cancel.clone();
    let encode = encoder
        .finish_unless(|| cancel.as_ref().is_some_and(|c| c.load(Ordering::Acquire)))
        .map_err(EngineError::Encode)?
        .ok_or(EngineError::Cancelled)?;
    let n = total.max(1) as f64;
    (report.render_ms, report.planes_ms, report.encode_ms) = (render_ms / n, wait_ms / n, encode_ms / n);
    Ok((encode, report))
}

/// Copies read-back codes into an encoder's planes (8-bit samples as bytes, deeper ones as
/// little-endian 16-bit words, half floats as the floats they are).
pub fn write_planes(planes: &splice_render::Planes, out: &mut splice_media::encode::EncoderFrame) {
    let deep = planes.format.depth > 8;
    let (cw, ch) = planes.chroma_size();
    let sources: [(&[u16], u32, u32); 4] = [
        (&planes.y, planes.width, planes.height),
        (&planes.cb, cw, ch),
        (&planes.cr, cw, ch),
        (&planes.a, planes.width, planes.height),
    ];
    for (i, (data, w, h)) in sources.iter().enumerate() {
        if i == 3 && !planes.format.alpha {
            break;
        }
        let (bytes, stride) = out.plane_mut(i);
        let w = *w as usize;
        for (y, row) in data.chunks_exact(w).take(*h as usize).enumerate() {
            let line = &mut bytes[y * stride..];
            if planes.format.float {
                for (dst, v) in line[..w * 4].as_chunks_mut::<4>().0.iter_mut().zip(row) {
                    dst.copy_from_slice(&half::f16::from_bits(*v).to_f32().to_le_bytes());
                }
            } else if deep {
                for (dst, v) in line[..w * 2].as_chunks_mut::<2>().0.iter_mut().zip(row) {
                    dst.copy_from_slice(&v.to_le_bytes());
                }
            } else {
                for (dst, v) in line[..w].iter_mut().zip(row) {
                    *dst = *v as u8;
                }
            }
        }
    }
}

/// A rational frame rate as text for reports.
pub fn rate_text(r: FrameRate) -> String {
    let q = Rational::from_frame_rate(r);
    format!("{}/{}", q.num, q.den)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_round_half_to_even() {
        let r = FrameRate::whole(2).unwrap();
        let t = |s: f64| Time::from_secs_f64(s).unwrap();
        // 0.25 s × 2 = 0.5 → 0; 0.75 s × 2 = 1.5 → 2; 1.25 × 2 = 2.5 → 2.
        assert_eq!(frame_half_even(r, t(0.25)), 0);
        assert_eq!(frame_half_even(r, t(0.75)), 2);
        assert_eq!(frame_half_even(r, t(1.25)), 2);
        assert_eq!(frame_half_even(r, t(1.3)), 3);
    }

    fn checked(project: serde_json::Value, lengths: &[(&str, f64)]) -> Result<()> {
        let project = splice_model::migrate::open_any(&project.to_string()).expect("opens").project;
        let frames = project.frame_rate.frame_round(Time::from_secs_f64(10.0).unwrap());
        check_footage_with(&project, 0, frames, &|m| Some(std::path::PathBuf::from(&m.src)), &mut |m, _| {
            let secs = lengths.iter().find(|(id, _)| *id == m.id).map_or(10.0, |(_, s)| *s);
            Ok((240, Time::from_secs_f64(secs).unwrap()))
        })
    }

    fn two_clips(first_enabled: bool) -> serde_json::Value {
        serde_json::json!({
            "name": "t", "width": 64, "height": 36, "fps": 24,
            "media": [
                {"id": "m1", "name": "a.mov", "src": "/fake/a.mov", "type": "video", "duration": 2},
                {"id": "m2", "name": "b.mov", "src": "/fake/b.mov", "type": "video", "duration": 4}
            ],
            "clips": [
                {"id": "c1", "mediaId": "m1", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0,
                 "enabled": first_enabled},
                {"id": "c2", "mediaId": "m2", "type": "video", "track": 1, "start": 2, "duration": 2, "in": 1,
                 "transition": "dissolve", "transitionDuration": 1.0, "transitionBefore": 0.5}
            ]
        })
    }

    #[test]
    fn an_adjustment_clip_needs_no_file() {
        let p = serde_json::json!({
            "name": "t", "width": 64, "height": 36, "fps": 24,
            "media": [{"id": "adj", "name": "Grade", "src": "", "type": "video", "duration": 10, "adjustment": true}],
            "clips": [{"id": "c1", "mediaId": "adj", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]
        });
        let project = splice_model::migrate::open_any(&p.to_string()).expect("opens").project;
        let none = |_: &splice_model::schema::Media| None;
        check_footage_with(&project, 0, 48, &none, &mut |_, _| panic!("no file to measure")).unwrap();
    }

    #[test]
    fn a_switched_off_clip_is_not_checked_for_footage() {
        let p = serde_json::json!({
            "name": "t", "width": 64, "height": 36, "fps": 24,
            "media": [{"id": "m1", "name": "short.mov", "src": "/fake/short.mov", "type": "video", "duration": 10}],
            "clips": [{"id": "c1", "mediaId": "m1", "type": "video", "track": 1, "start": 0, "duration": 5, "in": 0,
                       "enabled": false}]
        });
        checked(p.clone(), &[("m1", 1.0)]).unwrap();
        // The same clip switched on is still refused.
        let mut on = p;
        on["clips"][0]["enabled"] = true.into();
        let err = checked(on, &[("m1", 1.0)]).unwrap_err();
        assert!(err.to_string().contains("ends before this clip's out point"), "{err}");
    }

    /// The part before the cut of a dissolve that was taken off, or that is a fade now, is not drawn:
    /// a reversed clip that reads up to its file's end needs no more of it.
    #[test]
    fn what_is_left_of_a_transition_that_was_taken_off_needs_no_footage() {
        let p = |transition: &str, start: f64| {
            serde_json::json!({
                "name": "t", "width": 64, "height": 36, "fps": 24,
                "media": [{"id": "m1", "name": "a.mov", "src": "/fake/a.mov", "type": "video", "duration": 10}],
                "clips": [{"id": "c1", "mediaId": "m1", "type": "video", "track": 1, "start": start, "duration": 2,
                    "in": 0, "reverse": true, "transition": transition, "transitionDuration": 1,
                    "transitionBefore": 0.5}]
            })
        };
        for (transition, start) in [("none", 2.0), ("fade", 2.0), ("dissolve", 0.0)] {
            checked(p(transition, start), &[("m1", 2.0)]).unwrap_or_else(|e| panic!("{transition}: {e}"));
        }
        let err = checked(p("dissolve", 2.0), &[("m1", 2.0)]).unwrap_err();
        assert!(err.to_string().contains("ends before this clip's out point"), "{err}");
    }

    #[test]
    fn a_transition_needs_no_tail_from_a_switched_off_neighbour() {
        // Nothing of the switched-off clip is drawn, so it has no tail to run short of.
        checked(two_clips(false), &[("m1", 2.0), ("m2", 4.0)]).unwrap();
        let err = checked(two_clips(true), &[("m1", 2.0), ("m2", 4.0)]).unwrap_err();
        assert!(err.to_string().contains("unused outgoing footage"), "{err}");
    }
}
