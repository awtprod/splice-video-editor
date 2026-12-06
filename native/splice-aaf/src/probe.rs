//! What a media file says about itself, read through FFmpeg's libraries the way the reference
//! reads `ffprobe -show_streams -show_format` (`interchange/media.py` `parse_probe`).

use std::path::Path;

use crate::media::Probe;
#[cfg(feature = "media")]
use crate::q::Q;

#[cfg(feature = "media")]
fn tag(dict: &ffmpeg_next::DictionaryRef<'_>, names: &[&str]) -> Option<String> {
    for (key, value) in dict.iter() {
        if names.contains(&key.to_lowercase().as_str()) && !value.trim().is_empty() {
            return Some(value.trim().to_string());
        }
    }
    None
}

#[cfg(feature = "media")]
fn rational(r: ffmpeg_next::Rational) -> Option<Q> {
    (r.numerator() > 0 && r.denominator() > 0).then(|| Q::new(r.numerator() as i128, r.denominator() as i128))
}

/// Probes one local regular file.
#[cfg(feature = "media")]
pub fn probe_file(path: &Path) -> Result<Probe, String> {
    use ffmpeg_next as ff;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !path.is_file() {
        return Err(format!("{name} is not a readable file"));
    }
    splice_media::init();
    let input = ff::format::input(&path).map_err(|_| format!("ffprobe could not read {name}"))?;
    let mut result = Probe::default();
    let streams: Vec<_> = input.streams().collect();
    let video = streams.iter().find(|s| {
        s.parameters().medium() == ff::media::Type::Video
            && !s.disposition().contains(ff::format::stream::Disposition::ATTACHED_PIC)
    });
    let audio: Vec<_> = streams.iter().filter(|s| s.parameters().medium() == ff::media::Type::Audio).collect();
    result.has_video = video.is_some();
    result.has_audio = !audio.is_empty();
    if let Some(v) = video {
        let average = rational(v.avg_frame_rate());
        let base = rational(v.rate());
        result.raw_rate = average.or(base).map(crate::timecode::rate_text);
        result.rate = average.and_then(crate::timecode::snap).or_else(|| base.and_then(crate::timecode::snap));
        result.vfr = matches!((average, base), (Some(a), Some(b)) if a.sub(b).abs() > b.div(Q::int(1000)))
            || result.rate.is_none();
        if let Ok(ctx) = ff::codec::Context::from_parameters(v.parameters())
            && let Ok(dec) = ctx.decoder().video()
        {
            result.width = Some(dec.width() as i64).filter(|w| *w > 0);
            result.height = Some(dec.height() as i64).filter(|h| *h > 0);
        }
    }
    let mut timecodes = vec![video.and_then(|v| tag(&v.metadata(), &["timecode"]))];
    for s in &streams {
        if video.is_some_and(|v| v.index() == s.index()) {
            continue;
        }
        timecodes.push(tag(&s.metadata(), &["timecode"]));
    }
    timecodes.push(tag(&input.metadata(), &["timecode"]));
    result.timecode = timecodes.into_iter().flatten().next();
    result.reel = tag(&input.metadata(), &["reel_name", "reel", "com.apple.proapps.reel"])
        .or_else(|| video.and_then(|v| tag(&v.metadata(), &["reel_name", "reel"])));
    if let Some(reference) = tag(&input.metadata(), &["time_reference"])
        && reference.bytes().all(|b| b.is_ascii_digit())
    {
        result.time_reference = reference.parse().ok();
    }
    for (index, s) in audio.iter().take(64).enumerate() {
        let channels = ff::codec::Context::from_parameters(s.parameters())
            .ok()
            .and_then(|c| c.decoder().audio().ok())
            .map(|a| a.channels() as i64)
            .unwrap_or(0);
        result.audio_streams.push((index as i64, channels));
    }
    if let Some(first) = audio.first() {
        result.audio_rate = ff::codec::Context::from_parameters(first.parameters())
            .ok()
            .and_then(|c| c.decoder().audio().ok())
            .map(|a| a.rate() as i64)
            .filter(|r| *r > 0);
    }
    // ffprobe prints the container duration in microseconds (AV_TIME_BASE)
    let duration = input.duration();
    if duration > 0 {
        let d = Q::new(duration as i128, 1_000_000);
        if d <= Q::int(86400 * 2) {
            result.duration = Some(d);
        }
    }
    Ok(result)
}

/// The audio stream (its number among the file's audio streams, as a clip's `audioStream` counts
/// them) that `splice-media` decodes: FFmpeg's best audio stream.
#[cfg(feature = "media")]
pub fn decoded_audio_stream(path: &Path) -> Result<i64, String> {
    use ffmpeg_next as ff;
    splice_media::init();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let input = ff::format::input(&path).map_err(|e| format!("{name}: {e}"))?;
    let best = input.streams().best(ff::media::Type::Audio).ok_or_else(|| format!("{name} has no sound"))?.index();
    let ordinal = input
        .streams()
        .filter(|s| s.parameters().medium() == ff::media::Type::Audio)
        .position(|s| s.index() == best)
        .unwrap_or(0);
    Ok(ordinal as i64)
}

#[cfg(not(feature = "media"))]
pub fn probe_file(path: &Path) -> Result<Probe, String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Err(format!("Could not probe {name}: built without media support"))
}
