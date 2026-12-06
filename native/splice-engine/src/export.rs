//! Export: a sequence's frames rendered at full size by the same engine as the monitor and
//! encoded into a file.
//!
//! The range follows the reference export: `[first, stop)` timeline frames, the end exclusive,
//! frame numbers taken from times with round-half-to-even (Python's `round`). The default range
//! is the whole timeline: every frame up to the latest end of any clip, sound and titles
//! included. Output frame `i` is timeline frame `first + i`; the file's start timecode is the
//! sequence's plus `first`.

use std::path::Path;
use std::time::Instant;

use splice_media::encode::{AudioSource, Container, EncodeReport, EncodeSettings, Encoder, Silence, VideoCodec};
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
    /// Bits per second for H.264 and HEVC.
    pub bitrate: Option<u64>,
    /// Constant quality for H.264 and HEVC (CRF-like; overrides the bit rate).
    pub quality: Option<u32>,
    /// A VAAPI render node for VAAPI encoders.
    pub hw_device: Option<String>,
    /// The sound to write. `None` writes silence (the audio engine supplies the mix later);
    /// use [`ExportOptions::picture_only`] for a file without sound.
    pub audio: Option<Box<dyn AudioSource>>,
    pub picture_only: bool,
    /// A transparent background, written to the codec's alpha (ProRes 4444, FFV1 with alpha);
    /// otherwise gaps are opaque black.
    pub alpha: bool,
    /// Write the start timecode (a timecode track in MOV/MP4, MXF's material timecode).
    pub timecode: bool,
    /// Called after each frame with (frames done, frames in all).
    pub progress: Option<Box<dyn FnMut(u64, u64)>>,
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
            audio: None,
            picture_only: false,
            alpha: false,
            timecode: true,
            progress: None,
        }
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
    /// Mean milliseconds per frame: render (plan, decode, upload, composite submitted), planes
    /// (GPU conversion and read-back), encode (hand-over and encoding).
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

/// The reference export's footage checks, before anything is rendered: a picture clip may not
/// read more than 50 ms past its source's end ("ends before this clip's out point"), and the
/// clip before a dissolve or wipe must have the footage its tail plays ("needs ... of unused
/// outgoing footage").
pub fn check_footage(engine: &mut Engine, seq: &Project) -> Result<()> {
    use splice_model::schema::{ClipKind, Transition};
    let rate = seq.frame_rate;
    let frame = rate.frame().as_secs_f64();
    let picture: Vec<_> =
        seq.clips.iter().filter(|c| c.kind == ClipKind::Video && !seq.track_hidden(&c.kind, c.track)).collect();
    let mut length = |clip: &splice_model::schema::Clip| -> Result<Option<(f64, String, f64)>> {
        let Some(m) = clip.media_id.as_deref().and_then(|id| seq.media_by_id(id)) else { return Ok(None) };
        let (root, sub_in) = plan::root_media(seq, m)?;
        if plan::is_still(root)
            || root.native_generator.is_some()
            || root.nested_project.is_some()
            || root.multicam.is_some()
        {
            return Ok(None);
        }
        let Some(path) = engine.resolve(root) else { return Ok(None) };
        let (_, end) = engine.source_length(&path)?;
        Ok(Some((end.as_secs_f64(), root.name.clone(), sub_in.as_secs_f64())))
    };
    for clip in &picture {
        let Some((actual, name, sub_in)) = length(clip)? else { continue };
        let speed = clip.speed();
        let before = clip.transition_before.unwrap_or(Time::ZERO).as_secs_f64();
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
        let before = before.min(clip.start.as_secs_f64());
        let duration = clip
            .transition_duration
            .unwrap_or(plan::DEFAULT_TRANSITION)
            .as_secs_f64()
            .min(clip.duration.as_secs_f64() + before);
        let tail = (duration - before).max(0.0);
        let start = rate.frame_round(clip.start);
        let Some(prior) =
            picture.iter().find(|o| o.track == clip.track && o.id != clip.id && rate.frame_round(o.end()) == start)
        else {
            continue;
        };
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

/// Exports a sequence of `project` to `path`.
pub fn export(
    engine: &mut Engine,
    gpu: &Gpu,
    project: &Project,
    path: &Path,
    mut options: ExportOptions,
) -> Result<ExportReport> {
    let started = Instant::now();
    let seq = plan::sequence(project, &options.sequence)?;
    let (first, stop) = export_range(seq, options.range)?;
    check_footage(engine, seq)?;
    let container = options.container.or_else(|| Container::of_path(path)).ok_or_else(|| {
        EngineError::Plan(format!("{}: unknown container (use .mov, .mp4, .mxf or .mkv)", path.display()))
    })?;
    let mut settings = EncodeSettings::new(options.codec, container, seq.width, seq.height, seq.frame_rate);
    settings.bitrate = options.bitrate;
    settings.quality = options.quality;
    settings.hw_device = options.hw_device.clone();
    let tc = seq.timecode();
    let timecode = splice_model::timecode::format_smpte(tc.start + first, seq.frame_rate, tc.drop_frame).ok();
    settings.timecode = if options.timecode { timecode.clone() } else { None };
    if options.picture_only {
        settings.audio = None;
    }
    let audio: Option<Box<dyn AudioSource>> = match (settings.audio, options.audio.take()) {
        (None, _) => None,
        (Some(_), Some(a)) => Some(a),
        (Some(_), None) => Some(Box::new(Silence::default())),
    };
    if options.alpha && !options.codec.planar().alpha {
        return Err(EngineError::Plan(format!(
            "{:?} cannot store alpha (use ProRes 4444 or FFV1 with alpha)",
            options.codec
        )));
    }
    let mut encoder = Encoder::create(path, settings, audio).map_err(EngineError::Encode)?;
    engine.set_transparent_background(options.alpha);
    let planar = encoder.planar();
    let format = PlaneFormat {
        log2_chroma_w: planar.log2_chroma_w,
        log2_chroma_h: planar.log2_chroma_h,
        depth: planar.depth,
        alpha: planar.alpha,
    };
    let color = encoder.settings().color;
    let total = (stop - first) as u64;
    let mut report = ExportReport {
        first,
        width: seq.width,
        height: seq.height,
        rate: seq.frame_rate.to_string(),
        timecode,
        ..Default::default()
    };
    let (mut render_ms, mut planes_ms, mut encode_ms) = (0.0, 0.0, 0.0);
    for (i, frame) in (first..stop).enumerate() {
        let t0 = Instant::now();
        let (texture, encoding, r) = engine.render_frame(gpu, seq, frame, seq.width, seq.height, Strictness::Export)?;
        for n in r.notices {
            if !report.notices.contains(&n) {
                report.notices.push(n);
            }
        }
        let t1 = Instant::now();
        let planes = engine.planes(gpu, &texture, encoding, color, format)?;
        let t2 = Instant::now();
        let mut out = encoder.frame().map_err(EngineError::Encode)?;
        write_planes(&planes, &mut out);
        encoder.write(out).map_err(EngineError::Encode)?;
        let t3 = Instant::now();
        render_ms += (t1 - t0).as_secs_f64() * 1e3;
        planes_ms += (t2 - t1).as_secs_f64() * 1e3;
        encode_ms += (t3 - t2).as_secs_f64() * 1e3;
        if let Some(p) = options.progress.as_mut() {
            p(i as u64 + 1, total);
        }
    }
    engine.set_transparent_background(false);
    report.encode = encoder.finish().map_err(EngineError::Encode)?;
    report.frames = report.encode.frames;
    report.seconds = started.elapsed().as_secs_f64();
    let n = total.max(1) as f64;
    (report.render_ms, report.planes_ms, report.encode_ms) = (render_ms / n, planes_ms / n, encode_ms / n);
    Ok(report)
}

/// Copies read-back codes into an encoder's planes (8-bit samples as bytes, deeper ones as
/// little-endian 16-bit words).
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
            if deep {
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
}
