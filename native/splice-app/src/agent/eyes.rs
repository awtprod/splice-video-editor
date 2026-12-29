//! What the assistant can see and hear: frames of the sequence (or of one clip, or of a media
//! item not on the timeline yet), what the scopes would say of one, and where the sound is loud,
//! quiet and silent. All of it is made from the project as it was asked about, on a thread and
//! with an engine of its own: the playhead and the monitors stay where the user has them.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use serde_json::{Value, json};
use splice_audio::loudness::{self, Program as _};
use splice_engine::stabilize::Stabilizer;
use splice_engine::{Engine, EngineOptions, Strictness};
use splice_model::edit::Ids;
use splice_model::edit::ops::{self, Ctx, PlaceMode, Placement};
use splice_model::schema::{MediaKind, SourceMarks};
use splice_model::{ClipId, MediaId, Time, ValidProject};
use splice_render::{Encoding, Gpu, ScopeData, ScopeSettings};

use super::http::Wake;
use super::tools::without_folders;
use super::wire::Picture;

/// Between the frames of a sheet, pixels.
const GAP: u32 = 4;
/// The picture measured is about this wide.
const MEASURED: u32 = 960;
/// Sound is looked at in steps of this many samples (10 ms).
const STEP: usize = 480;

/// The most quiet stretches that are listed.
const STRETCHES: usize = 300;

/// What is asked.
pub enum Look {
    /// These frames on one sheet, each at most this many pixels wide.
    Frames { times: Vec<Time>, width: u32 },
    /// The levels and colours of a frame.
    Measure { time: Time },
    /// The loudness from one time to another, and the stretches quieter than `quiet` (dBFS) that
    /// last at least `least`.
    Listen { from: Time, to: Time, quiet: f64, least: Time },
}

/// What came of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub text: String,
    pub picture: Option<Picture>,
}

/// What a look needs of the application.
pub struct Setting {
    pub gpu: Option<Arc<Gpu>>,
    pub base: crate::engine::SharedBase,
    pub stabilizer: Arc<Stabilizer>,
    pub parts: Option<splice_audio::parts::Store>,
    pub maps: Arc<splice_engine::maps::Maps>,
    /// Where the clips were in the frames it was shown.
    pub seen: crate::subject::Seen,
}

/// Looks on a thread of its own.
pub fn look(project: ValidProject, look: Look, setting: Setting, wake: Wake) -> Receiver<Result<Seen, String>> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new().name("splice-assistant-look".into()).spawn(move || {
        let _ = tx.send(match look {
            Look::Frames { times, width } => frames(&project, &times, width, &setting),
            Look::Measure { time } => measure(&project, time, &setting),
            Look::Listen { from, to, quiet, least } => listen(&project, (from, to), quiet, least, &setting),
        });
        wake();
    });
    rx
}

/// The sequence with only this clip on it (and its sound).
pub fn only_clip(p: &ValidProject, id: &ClipId) -> Result<ValidProject, String> {
    let clip = p.clip(id).ok_or("There is no such clip.")?;
    let group = clip.link_group.clone();
    let mut q = p.to_project();
    q.clips.retain(|c| c.id == *id || (group.is_some() && c.link_group == group));
    q.captions = None;
    q.track_mix = None;
    q.master_fx = None;
    q.track_state = None;
    for i in 0..q.clips.len() {
        // (A transition needs the clip before it.)
        let mut c = q.clips.make_mut(i);
        c.transition = None;
        c.transition_duration = None;
        c.transition_before = None;
    }
    ValidProject::check(q).map_err(|e| e.message)
}

/// A media item by itself, from the timeline's start.
pub fn only_media(p: &ValidProject, id: &MediaId) -> Result<ValidProject, String> {
    let item = p.media_by_id(id).ok_or("There is no such media item.")?;
    let sound = item.kind == MediaKind::Audio;
    let mut q = p.to_project();
    q.clips.retain(|_| false);
    q.captions = None;
    q.markers = None;
    q.marks = None;
    q.track_mix = None;
    q.master_fx = None;
    q.track_state = None;
    let q = ValidProject::check(q).map_err(|e| e.message)?;
    let how = Placement {
        mode: PlaceMode::Overwrite,
        track: Some(if sound { -1 } else { 1 }),
        audio_track: (!sound).then_some(-1),
        marks: Some(SourceMarks::default()),
        at: Some(Time::ZERO),
    };
    let ctx = Ctx { time: Time::ZERO, selected: None, linking: true, block: None };
    let mut ids = Ids::counter("look");
    ids.reserve_project(&q);
    ops::place_source(&q, id, &how, ctx, &mut ids).map_err(|e| e.message)?.ok_or_else(|| "It cannot be shown.".into())
}

fn engine(setting: &Setting) -> Result<(Arc<Gpu>, Engine), String> {
    let gpu = setting.gpu.clone().ok_or("There is no graphics processor to draw the picture with.")?;
    let options = EngineOptions {
        resolver: Some(crate::engine::resolver(setting.base.clone())),
        stabilize_store: Some(setting.stabilizer.store().root().to_path_buf()),
        stabilizer: Some(setting.stabilizer.clone()),
        maps: Some(setting.maps.clone()),
        ..Default::default()
    };
    let engine = Engine::new(&gpu, options);
    Ok((gpu, engine))
}

/// `w`×`h` made to fit a width, even.
fn fitted(p: &ValidProject, width: u32) -> (u32, u32) {
    let (w, h) = (f64::from(p.width), f64::from(p.height));
    // (An upright picture is as tall as another is wide.)
    let scale = (f64::from(width) / w.max(h)).min(1.0);
    let even = |v: f64| ((v * scale / 2.0).round() as u32 * 2).max(16);
    (even(w), even(h))
}

/// Draws a frame; the notices say what could not be drawn.
fn draw(
    engine: &mut Engine,
    gpu: &Gpu,
    p: &ValidProject,
    time: Time,
    (w, h): (u32, u32),
) -> Result<(splice_render::wgpu::Texture, Encoding, Vec<String>, Vec<splice_engine::Placement>), String> {
    let frame = p.frame_rate.frame_floor(time);
    let mut waited = false;
    loop {
        let (texture, encoding, report) =
            engine.render_frame(gpu, p, frame, w, h, Strictness::Monitor).map_err(|e| e.to_string())?;
        // (A title is drawn in another font until the computer's have been read.)
        if !waited && splice_engine::title::waiting(&report.notices) {
            waited = true;
            splice_engine::fonts::fonts().wait(Duration::from_secs(10));
            continue;
        }
        let notes = report.notices.iter().map(|n| without_folders(&crate::notices::said(p, n))).collect();
        return Ok((texture, encoding, notes, report.placed));
    }
}

fn frames(p: &ValidProject, times: &[Time], width: u32, setting: &Setting) -> Result<Seen, String> {
    let (gpu, mut engine) = engine(setting)?;
    // (As in the monitor.)
    engine.set_captions(true);
    let (w, h) = fitted(p, width);
    let across = (times.len() as f64).sqrt().ceil() as u32;
    let down = (times.len() as u32).div_ceil(across);
    let (sw, sh) = (across * (w + GAP) - GAP, down * (h + GAP) - GAP);
    let mut sheet = vec![0x40u8; (sw * sh * 3) as usize];
    let mut notes: Vec<String> = Vec::new();
    for (i, t) in times.iter().enumerate() {
        let (texture, encoding, said, placed) = draw(&mut engine, &gpu, p, *t, (w, h))?;
        crate::subject::remember(&setting.seen, p, p.frame_rate.frame_floor(*t), &placed);
        said.into_iter().for_each(|n| {
            if !notes.contains(&n) {
                notes.push(n)
            }
        });
        let (_, _, px) = splice_render::read_texture(&gpu, &texture).map_err(|e| e.to_string())?;
        let (x0, y0) = (i as u32 % across * (w + GAP), i as u32 / across * (h + GAP));
        for y in 0..h {
            for x in 0..w {
                let from = ((y * w + x) * 4) as usize;
                let to = (((y0 + y) * sw + x0 + x) * 3) as usize;
                for c in 0..3 {
                    // (Premultiplied: what is transparent is black, as on the monitor.)
                    sheet[to + c] = (signal(px[from + c], encoding).clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
        }
    }
    let png = png(&sheet, sw, sh)?;
    let tc = p.timecode();
    let list: Vec<String> = times.iter().map(|t| format!("{:.3} s ({})", t.as_secs_f64(), tc.label(*t))).collect();
    let mut text = if times.len() == 1 {
        format!("The frame at {}.", list[0])
    } else {
        format!("{} frames, {across} to a row, from the top left: {}.", times.len(), list.join(", "))
    };
    if !notes.is_empty() {
        text.push_str(&format!(" Not drawn as it should be: {}", notes.join(" ")));
    }
    Ok(Seen { text, picture: Some(Picture(Arc::new(png))) })
}

fn signal(v: f32, encoding: Encoding) -> f32 {
    match encoding {
        Encoding::Linear if v < 0.018 => v * 4.5,
        Encoding::Linear => 1.099 * v.powf(0.45) - 0.099,
        _ => v,
    }
}

fn png(rgb: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, w, h);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    let mut writer = e.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgb).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

fn measure(p: &ValidProject, time: Time, setting: &Setting) -> Result<Seen, String> {
    let (gpu, mut engine) = engine(setting)?;
    let size = fitted(p, MEASURED);
    let (texture, encoding, notes, _) = draw(&mut engine, &gpu, p, time, size)?;
    let settings = ScopeSettings::default();
    let data = engine.scopes(&gpu, &texture, encoding, settings).map_err(|e| e.to_string())?;
    let mut v = levels(&data);
    v["time"] = json!(round(time.as_secs_f64(), 3));
    if !notes.is_empty() {
        v["notDrawnAsItShouldBe"] = json!(notes);
    }
    Ok(Seen { text: v.to_string(), picture: None })
}

fn round(v: f64, places: i32) -> f64 {
    let k = 10f64.powi(places);
    (v * k).round() / k
}

/// What a colourist reads off the scopes, in percent of the signal.
fn levels(d: &ScopeData) -> Value {
    let top = f64::from(d.levels.max(2) - 1);
    // The level under which `share` of the picture is.
    let under = |h: &[u32], share: f64| {
        let all: u64 = h.iter().map(|n| u64::from(*n)).sum();
        let mut sum = 0;
        for (i, n) in h.iter().enumerate() {
            sum += u64::from(*n);
            if sum as f64 >= all as f64 * share && sum > 0 {
                return round(i as f64 / top * 100.0, 1);
            }
        }
        0.0
    };
    let mean = |h: &[u32]| {
        let all: f64 = h.iter().map(|n| f64::from(*n)).sum();
        let sum: f64 = h.iter().enumerate().map(|(i, n)| i as f64 * f64::from(*n)).sum();
        round(sum / all.max(1.0) / top * 100.0, 1)
    };
    let spread = |h: &[u32]| json!({ "darkest1percent": under(h, 0.01), "median": under(h, 0.5), "brightest1percent": under(h, 0.99), "mean": mean(h) });
    // The colours: how far from grey on the average, and which way.
    let n = d.vector_cells as usize;
    let (mut u, mut v, mut far, mut all) = (0.0, 0.0, 0.0, 0.0);
    for (i, count) in d.vector.iter().enumerate() {
        let count = f64::from(*count);
        let half = n as f64 / 2.0;
        let (cb, cr) = (((i % n) as f64 + 0.5 - half) / half, (half - (i / n) as f64 - 0.5) / half);
        (u, v, far, all) = (u + cb * count, v + cr * count, far + cb.hypot(cr) * count, all + count);
    }
    let all = f64::max(all, 1.0);
    let share = |n: u32| round(f64::from(n) / f64::from(d.samples.max(1)) * 100.0, 2);
    json!({
        "luma": spread(&d.histogram[3]),
        "red": spread(&d.histogram[0]),
        "green": spread(&d.histogram[1]),
        "blue": spread(&d.histogram[2]),
        "saturation": round(far / all * 100.0, 1),
        "cast": { "towardsBlue": round(u / all * 100.0, 1), "towardsRed": round(v / all * 100.0, 1) },
        "clippedPercent": { "above": d.over.map(share), "below": d.under.map(share) },
    })
}

fn listen(
    p: &ValidProject,
    (from, to): (Time, Time),
    quiet: f64,
    least: Time,
    setting: &Setting,
) -> Result<Seen, String> {
    let resolver = crate::engine::resolver(setting.base.clone());
    let (find, range) = (resolver.clone(), Some((from, to)));
    let lacks =
        || setting.parts.as_ref().map(|s| splice_audio::parts::not_ready(s, p, range, &*find)).unwrap_or_default();
    let mut as_is = lacks();
    let provider = crate::proxies::provider(setting.parts.clone(), move |m| resolver(m));
    let mut mix = splice_audio::render::mixed(p, &provider, Some((from, to))).map_err(|e| e.to_string())?;
    let mut warnings: Vec<String> = mix.mixer().warnings.iter().take(20).map(|w| without_folders(w)).collect();
    let m = loudness::measure(&mut mix, 0.0).map_err(|e| e.to_string())?;
    mix.rewind().map_err(|e| e.to_string())?;
    // The loudest sample of every step.
    let mut peaks: Vec<f32> = Vec::new();
    let mut block = vec![vec![0f32; STEP]; mix.channels()];
    loop {
        block.iter_mut().for_each(|c| c.resize(STEP, 0.0));
        let n = splice_audio::loudness::Program::read(&mut mix, &mut block).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        peaks.push(block.iter().flat_map(|c| &c[..n]).fold(0f32, |m, v| m.max(v.abs())));
    }
    as_is.extend(lacks());
    warnings.extend(splice_audio::parts::said_not_ready(&as_is));
    let step = STEP as f64 / f64::from(mix.rate());
    let quiet_ones = silences(&peaks, 10f32.powf(quiet as f32 / 20.0), step, least.as_secs_f64());
    let start = from.as_secs_f64();
    let end = to.as_secs_f64();
    let level = |v: f64| if v.is_finite() { json!(round(v, 1)) } else { json!("silent") };
    let mut v = json!({
        "from": round(start, 3),
        "to": round(end, 3),
        "integratedLUFS": level(m.integrated),
        "loudestShortTermLUFS": level(m.max_short_term),
        "loudnessRangeLU": level(m.range),
        "truePeakDBTP": level(m.true_peak),
        "quieterThanDBFS": quiet,
        "warnings": warnings,
    });
    list_quiet(&mut v, &quiet_ones, start, end);
    Ok(Seen { text: v.to_string(), picture: None })
}

/// Puts the quiet stretches (in seconds after `start`) into the answer: as many as can be read, and
/// where to listen on from for the others.
fn list_quiet(v: &mut Value, all: &[(f64, f64)], start: f64, end: f64) {
    let list = all.iter().take(STRETCHES);
    let list: Vec<Value> = list.map(|(a, b)| json!([round(start + a, 3), round((start + b).min(end), 3)])).collect();
    v["quietStretches"] = list.into();
    if let Some((a, _)) = all.get(STRETCHES) {
        v["quietStretchesInAll"] = json!(all.len());
        v["goOnWith"] = json!({ "from": round(start + a, 3) });
    }
}

/// The stretches of steps under `limit`, in seconds, that last `least` or more.
fn silences(peaks: &[f32], limit: f32, step: f64, least: f64) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut began = None;
    for (i, loud) in peaks.iter().map(|p| *p >= limit).chain([true]).enumerate() {
        match (loud, began) {
            (false, None) => began = Some(i),
            (true, Some(from)) => {
                if (i - from) as f64 * step >= least - 1e-9 {
                    out.push((from as f64 * step, i as f64 * step));
                }
                began = None;
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silences_are_the_long_quiet_stretches_ends_included() {
        let mut peaks = vec![0.0; 50];
        peaks.extend([0.5; 20]);
        peaks.extend([0.001; 10]);
        peaks.extend([0.5; 5]);
        peaks.extend([0.001; 60]);
        assert_eq!(silences(&peaks, 0.01, 0.01, 0.3), [(0.0, 0.5), (0.85, 1.45)]);
        assert_eq!(silences(&peaks, 0.01, 0.01, 0.1).len(), 3);
        assert_eq!(silences(&[], 0.01, 0.01, 0.1), []);
    }

    #[test]
    fn many_quiet_stretches_are_listed_in_parts() {
        let all: Vec<(f64, f64)> = (0..5000).map(|i| (f64::from(i), f64::from(i) + 0.5)).collect();
        let mut v = json!({});
        list_quiet(&mut v, &all, 10.0, 5010.0);
        assert_eq!(v["quietStretches"].as_array().map(Vec::len), Some(STRETCHES));
        assert_eq!((&v["quietStretchesInAll"], &v["goOnWith"]["from"]), (&json!(5000), &json!(310.0)));
        assert!(v.to_string().len() < 20_000);
        list_quiet(&mut v, &all[..2], 10.0, 11.25);
        assert_eq!(v["quietStretches"], json!([[10.0, 10.5], [11.0, 11.25]]));
    }
}
