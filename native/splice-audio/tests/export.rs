//! Exports and sources as delivered: the limiter on the final sample, missing media inside a
//! nested sequence, speaker layouts of real files, positions out of range.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};
use splice_audio::deliver::{self, Finishing};
use splice_audio::layout::{SourceLayout, speaker};
use splice_audio::mixer::{Mixer, MixerOptions};
use splice_audio::plan::{Plan, PlanOptions};
use splice_audio::render::{self, ExportOptions};
use splice_audio::source::{MediaProvider, MemoryProvider, SourceProvider};
use splice_audio::wav::SampleFormat;

const RATE: u32 = 48000;

fn project(value: Value) -> splice_model::Project {
    let options = splice_model::migrate::ImportOptions { validate: false, rate: None };
    splice_model::migrate::import_reference(&value, options).expect("imports").project
}

fn one_clip(media: Value, seconds: f64) -> splice_model::Project {
    project(json!({
        "name": "t", "width": 32, "height": 18, "fps": 25,
        "media": [media],
        "clips": [{"id": "c", "type": "audio", "mediaId": "m", "track": -1, "start": 0, "duration": seconds, "in": 0}]
    }))
}

fn audio_media(src: &str) -> Value {
    json!({"id": "m", "name": "m", "type": "audio", "duration": 60, "src": src})
}

fn render_all(
    p: &splice_model::Project,
    provider: Arc<dyn SourceProvider>,
    frames: usize,
) -> Result<Vec<Vec<f32>>, splice_audio::Error> {
    let plan = Arc::new(Plan::new(p, &PlanOptions::default())?);
    let opts = MixerOptions { strict: true, ..Default::default() };
    let mut mixer = Mixer::new(plan, provider, opts);
    let mut out = vec![vec![0f32; frames]; 2];
    mixer.render(0, &mut out, frames)?;
    Ok(out)
}

#[test]
fn the_delivered_file_holds_the_ceiling_on_its_last_sample() {
    let dir = splice_testmedia::scratch("audio-tail");
    let mut src = vec![0f32; RATE as usize * 2];
    src[RATE as usize * 2 - 2] = 1.0; // the last frame of a 1 s clip, both channels
    src[RATE as usize * 2 - 1] = 1.0;
    let mut mem = MemoryProvider::new();
    mem.insert("m", RATE, 2, src);
    let p = one_clip(audio_media(""), 1.0);
    let opts = ExportOptions { ceiling: Some(-6.0), format: SampleFormat::Float32, ..Default::default() };
    let out = dir.join("tail.wav");
    let done = render::export_wav(&p, Arc::new(mem), &opts, &out).expect("exports");
    assert!(done.finish.report.limiter_acted, "{:?}", done.finish.report);
    let wav = splice_audio::wav::read(&out).unwrap();
    assert_eq!(wav.data[0].len(), RATE as usize);
    let ceiling = 10f32.powf(-6.0 / 20.0);
    for channel in &wav.data {
        let last = *channel.last().unwrap();
        assert!(last.abs() <= ceiling, "delivered last frame {last} over {ceiling}");
        assert!(last.abs() > 0.4, "the click is limited, not removed: {last}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The sound a picture export carries (MOV, MP4, MXF) is held under the ceiling too.
#[test]
fn the_sound_of_a_picture_export_holds_the_ceiling() {
    let mut mem = MemoryProvider::new();
    mem.insert("m", RATE, 2, (0..RATE as usize * 2).map(|i| (i as f32 / 40.0).sin()).collect());
    let finishing = Finishing { ceiling: Some(-6.0), ..Default::default() };
    let p = one_clip(audio_media(""), 1.0);
    let mut done = deliver::program(&p, (0, 25), finishing, Arc::new(mem), &AtomicBool::new(false), || ()).unwrap();
    let mut out = vec![0f32; RATE as usize * 2];
    done.source.read(0, &mut out).unwrap();
    let peak = out.iter().fold(0f32, |m, s| m.max(s.abs()));
    assert!((0.4..=10f32.powf(-6.0 / 20.0)).contains(&peak), "full scale held under -6 dBTP: peak {peak}");
}

#[test]
fn the_report_describes_the_file_written_even_when_the_target_cannot_be_reached() {
    let dir = splice_testmedia::scratch("audio-unreachable");
    let n = RATE as usize * 4;
    // A mono source (folded to the stereo program): a tone with a loud second half.
    let src: Vec<f32> = (0..n)
        .map(|i| {
            let level = if i < n / 2 { 0.1 } else { 0.32 };
            level * (2.0 * std::f64::consts::PI * 997.0 * i as f64 / RATE as f64).sin() as f32
        })
        .collect();
    for (target, ceiling, limit) in
        [(-8.0, -24.0, true), (-8.0, -24.0, false), (-14.0, -1.0, true), (-20.0, -6.0, true)]
    {
        let mut mem = MemoryProvider::new();
        mem.insert("m", RATE, 1, src.clone());
        let p = one_clip(audio_media(""), 4.0);
        let opts = ExportOptions {
            ceiling: Some(ceiling),
            normalization: Some(splice_audio::loudness::Normalization { target, limit }),
            format: SampleFormat::Pcm24,
            ..Default::default()
        };
        let out = dir.join(format!("u{target}{ceiling}{limit}.wav"));
        let done = render::export_wav(&p, Arc::new(mem), &opts, &out).expect("exports");
        let mut file = splice_audio::wav::WavReader::open(&out).unwrap();
        let measured = splice_audio::loudness::measure(&mut file, 0.0).unwrap();
        let reported = &done.report["output"];
        let what = format!("target {target} ceiling {ceiling} limit {limit}: report {reported}, file {measured:?}");
        assert!(measured.true_peak <= ceiling, "{what}");
        assert!((reported["truePeakDbtp"].as_f64().unwrap() - measured.true_peak).abs() <= 0.006, "{what}");
        assert!((reported["integratedLufs"].as_f64().unwrap() - measured.integrated).abs() <= 0.006, "{what}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

fn nested(missing_src: &str) -> splice_model::Project {
    project(json!({
        "name": "t", "width": 32, "height": 18, "fps": 25,
        "media": [{"id": "n", "name": "n", "type": "video", "duration": 1, "src": "", "nestedProject": {
            "name": "child", "width": 32, "height": 18, "fps": 25,
            "media": [audio_media(missing_src)],
            "clips": [{"id": "a", "type": "audio", "mediaId": "m", "track": -1, "start": 0, "duration": 1, "in": 0}]
        }}],
        "clips": [{"id": "v", "type": "video", "mediaId": "n", "track": 1, "start": 0, "duration": 1, "in": 0}]
    }))
}

#[test]
fn missing_media_inside_a_nested_sequence_fails_the_export_as_at_the_top_level() {
    let offline: Arc<dyn SourceProvider> = Arc::new(MediaProvider::new(|_| None));
    let top = one_clip(audio_media("missing.wav"), 1.0);
    let top_err = render_all(&top, offline.clone(), 4800).expect_err("top-level missing media fails");
    let nested_err = render_all(&nested("missing.wav"), offline.clone(), 4800).expect_err("nested missing media fails");
    assert!(top_err.to_string().contains("offline"), "{top_err}");
    assert!(nested_err.to_string().contains("offline"), "{nested_err}");
    // Playback (not strict) keeps going and names the problem.
    let plan = Arc::new(Plan::new(&nested("missing.wav"), &PlanOptions::default()).unwrap());
    let mut mixer = Mixer::new(plan, offline, MixerOptions::default());
    let mut out = vec![vec![0f32; 4800]; 2];
    mixer.render(0, &mut out, 4800).unwrap();
    assert!(mixer.warnings.iter().any(|w| w.contains("offline")), "{:?}", mixer.warnings);
}

#[test]
fn in_memory_layouts_fold_by_speaker_or_are_refused() {
    use speaker::*;
    // 3.0 with only the centre at 0.25 → 0.176777 a side (the reference's value).
    let mut mem = MemoryProvider::new();
    let n = RATE as usize;
    mem.insert_with_layout(
        "m",
        RATE,
        SourceLayout { mask: FL | FR | FC },
        (0..n).flat_map(|_| [0.0, 0.0, 0.25]).collect(),
    );
    let out = render_all(&one_clip(audio_media(""), 0.5), Arc::new(mem), 4800).unwrap();
    assert!(
        (out[0][100] - 0.176777).abs() < 1e-5 && (out[1][100] - 0.176777).abs() < 1e-5,
        "{} {}",
        out[0][100],
        out[1][100]
    );
    // Quad, back left only.
    let mut mem = MemoryProvider::new();
    mem.insert_with_layout(
        "m",
        RATE,
        SourceLayout { mask: FL | FR | BL | BR },
        (0..n).flat_map(|_| [0.0, 0.0, 0.25, 0.0]).collect(),
    );
    let out = render_all(&one_clip(audio_media(""), 0.5), Arc::new(mem), 4800).unwrap();
    assert!((out[0][100] - 0.176777).abs() < 1e-5 && out[1][100] == 0.0);
    // Nine channels with no layout: refused, not partly dropped.
    let mut mem = MemoryProvider::new();
    mem.insert("m", RATE, 9, vec![0.1; n * 9]);
    let err = render_all(&one_clip(audio_media(""), 0.5), Arc::new(mem), 4800).expect_err("refused");
    assert!(err.to_string().contains("layout"), "{err}");
}

fn ffmpeg_file(dir: &std::path::Path, name: &str, layout: &str, expr: &str) -> PathBuf {
    let path = dir.join(name);
    let src = format!("aevalsrc='{expr}':s=48000:d=1:c={layout}");
    splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", &src, "-c:a", "pcm_f32le", path.to_str().unwrap()]);
    path
}

#[test]
fn files_with_centre_and_rear_speakers_fold_as_the_reference() {
    let dir = splice_testmedia::scratch("audio-layouts");
    for (name, layout, expr, want) in [
        ("c30.wav", "3.0", "0|0|0.25", (0.176777f32, 0.176777f32)),
        ("quad.wav", "quad", "0|0|0.25|0", (0.176777, 0.0)),
        ("c40.wav", "4.0", "0|0|0|0.25", (0.125, 0.125)),
    ] {
        let path = ffmpeg_file(&dir, name, layout, expr);
        let file = path.clone();
        let provider: Arc<dyn SourceProvider> = Arc::new(MediaProvider::new(move |_| Some(file.clone())));
        let out = render_all(&one_clip(audio_media(""), 0.5), provider, 4800).expect(name);
        assert!(
            (out[0][1000] - want.0).abs() < 1e-5 && (out[1][1000] - want.1).abs() < 1e-5,
            "{layout}: {} {} vs {want:?}",
            out[0][1000],
            out[1][1000]
        );
    }
    // A layout with a top speaker cannot be folded yet: refused loudly.
    let path = ffmpeg_file(&dir, "top.wav", "FL+FR+TC", "0.1|0.1|0.1");
    let provider: Arc<dyn SourceProvider> = Arc::new(MediaProvider::new(move |_| Some(path.clone())));
    let err = render_all(&one_clip(audio_media(""), 0.5), provider, 4800).expect_err("refused");
    assert!(err.to_string().contains("layout"), "{err}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn positions_out_of_range_are_errors_not_panics() {
    let mut mem = MemoryProvider::new();
    mem.insert("m", RATE, 2, vec![0.1; 9600]);
    let p = one_clip(audio_media(""), 0.1);
    let plan = Arc::new(Plan::new(&p, &PlanOptions::default()).unwrap());
    let mut mixer = Mixer::new(plan, Arc::new(mem), MixerOptions::default());
    let mut out = vec![vec![0f32; 1024]; 2];
    assert!(mixer.render(i64::MAX - 10, &mut out, 1024).is_err());
    assert!(mixer.render(i64::MIN, &mut out, 1024).is_err());
    assert!(mixer.render(0, &mut out, 4096).is_err(), "a buffer smaller than asked");
    assert!(mixer.render(0, &mut out, 1024).is_ok());
}
