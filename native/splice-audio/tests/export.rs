//! Exports and sources as delivered: the limiter on the final sample, missing media inside a
//! nested sequence, speaker layouts of real files, positions out of range.

#[allow(dead_code)] // The rest is for the writers of other formats.
mod layouts;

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

/// A file that clips on one channel says so, whichever it is, and by how much.
#[test]
fn clipping_is_counted_on_every_channel() {
    let open = Finishing { ceiling: None, ..Default::default() };
    for loud in [0, 1] {
        let mut mem = MemoryProvider::new();
        let sound = (0..RATE as usize * 2).map(|i| if i % 2 == loud { 1.995_262_3 } else { 0.25 });
        mem.insert("m", RATE, 2, sound.collect());
        let p = one_clip(audio_media(""), 1.0);
        let mut done = deliver::program(&p, (0, 25), open, Arc::new(mem), &AtomicBool::new(false), || ()).unwrap();
        done.source.read(0, &mut vec![0f32; RATE as usize * 2]).unwrap();
        let said = done.handed.warnings();
        assert!(said.len() == 1 && said[0].contains("up to 6.0 dB over"), "channel {loud}: {said:?}");
    }
}

/// The sound of a range starts on the sample its first frame starts on, and ends with its last.
#[test]
fn a_range_has_the_sound_of_its_own_frames() {
    let mut mem = MemoryProvider::new();
    // Every sample is another value.
    mem.insert("m", RATE, 2, (0..RATE as usize * 4).map(|i| i as f32 / (RATE as f32 * 5.0)).collect());
    let mem: Arc<dyn SourceProvider> = Arc::new(mem);
    let mut p = one_clip(audio_media(""), 2.0);
    p.frame_rate = splice_model::FrameRate::new(30000, 1001).unwrap();
    let whole = render_all(&p, mem.clone(), RATE as usize * 2).unwrap();
    let open = Finishing { ceiling: None, ..Default::default() };
    // Frame 7 starts at sample 11211.2, frame 31 at 49649.6.
    let mut done = deliver::program(&p, (7, 31), open, mem, &AtomicBool::new(false), || ()).unwrap();
    let mut out = vec![0f32; (49650 - 11211 + 100) * 2];
    done.source.read(0, &mut out).unwrap();
    for (i, f) in out.chunks(2).enumerate() {
        let at = 11211 + i;
        let want = if at < 49650 { [whole[0][at], whole[1][at]] } else { [0.0; 2] };
        assert_eq!(f, want, "sample {at}");
    }
}

fn files() -> Arc<dyn SourceProvider> {
    Arc::new(MediaProvider::new(|m| Some(PathBuf::from(&m.src))))
}

/// What the encoder of a picture export is given for the whole of `p`, and what is said after it.
fn delivered(p: &splice_model::Project, finishing: Finishing) -> (Vec<f32>, Vec<String>) {
    let span = (0, splice_testmedia::SOUND_TOOLS_FRAMES);
    let mut d = deliver::program(p, span, finishing, files(), &AtomicBool::new(false), || ()).unwrap();
    let mut out = vec![0f32; span.1 as usize * RATE as usize / 25 * 2];
    // In an encoder's pieces.
    for (i, piece) in out.chunks_mut(1920 * 2).enumerate() {
        d.source.read(i as i64 * 1920, piece).unwrap();
    }
    (out, d.handed.warnings())
}

/// The sound every export takes ([`deliver::program`]) is the mix, with each sound tool in it.
#[test]
fn every_sound_tool_is_in_the_sound_an_export_delivers() {
    let dir = splice_testmedia::scratch("audio-tools");
    let whole: Value = serde_json::from_str(&splice_testmedia::sound_tools(&dir)).unwrap();
    let open = Finishing { ceiling: None, ..Default::default() };
    let p = project(whole.clone());
    let (raw, said) = delivered(&p, open);
    let mix = render_all(&p, files(), raw.len() / 2).unwrap();
    assert!(raw.chunks(2).enumerate().all(|(i, f)| f == [mix[0][i], mix[1][i]]), "it is the mix");
    let peak = |s: &[f32]| s.iter().fold(0f32, |m, x| m.max(x.abs()));
    let over = 20.0 * f64::from(peak(&raw)).log10();
    assert!(
        over > 1.0 && said.len() == 1 && said[0].contains(&format!("clips in the file: it goes up to {over:.1} dB"))
    );
    // Held under the ceiling: a file that does not clip, and nothing to say.
    let (held, said) = delivered(&p, Finishing::default());
    assert!(peak(&held) <= 10f32.powf(-1.0 / 20.0) && said.is_empty(), "{} {said:?}", peak(&held));
    // Each tool taken away is heard.
    let clip = |id: &str| whole["clips"].as_array().unwrap().iter().position(|c| c["id"] == id).unwrap();
    let (a, b, c) = (clip("a-sound"), clip("b-sound"), clip("c-sound"));
    let (dissolve, dip) = (clip("b-picture"), clip("c-picture"));
    for tool in [
        format!("/clips/{a}/audioFx/boost"),
        format!("/clips/{a}/audioFx/eq"),
        format!("/clips/{a}/audioFx/comp"),
        format!("/clips/{b}/audioFx/gate"),
        format!("/clips/{b}/audioFx/denoise"),
        format!("/clips/{b}/keyframes"),
        format!("/clips/{c}/fadeOut"),
        format!("/clips/{dissolve}/transition"),
        format!("/clips/{dip}/transition"),
        "/trackMix/-1/pan".into(),
        "/trackMix/-2/fx/boost".into(),
        "/trackMix/-2/fx/comp".into(),
        "/trackMix/-2/keyframes".into(),
        "/masterFx/eq".into(),
        "/masterFx/comp".into(),
    ] {
        let mut less = whole.clone();
        let (at, key) = tool.rsplit_once('/').unwrap();
        less.pointer_mut(at).unwrap().as_object_mut().unwrap().remove(key).expect("the project has it");
        let (without, _) = delivered(&project(less), open);
        let most = raw.iter().zip(&without).fold(0f32, |m, (x, y)| m.max((x - y).abs()));
        assert!(most > 0.001, "{tool} makes no difference: {most}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Where two sounds meet at a cut, an export holds what the mix plays, whatever lies before the cut
/// and comes after it (camera sound, linked, silenced, a frame short), cut, dissolved or dipped.
#[test]
fn an_export_holds_every_way_two_sounds_meet_at_a_cut() {
    let sound = |f: f32| {
        (0..RATE * 40).map(|i| ((i / 2) as f32 * f / RATE as f32 * std::f32::consts::TAU).sin() * 0.4).collect()
    };
    let mut mem = MemoryProvider::new();
    mem.insert("lead", RATE, 2, sound(220.0));
    mem.insert("next", RATE, 2, sound(554.0));
    let mem: Arc<dyn SourceProvider> = Arc::new(mem);
    let media = ["lead", "next"].map(
        |n| json!({"id": n, "name": n, "type": "video", "duration": 20, "src": format!("{n}.mov"), "audioChannels": 2}),
    );
    // Around the cut, transitions and a fade out before it included.
    let (lead_in, frames) = (12, 27);
    let samples = frames as usize * RATE as usize / 25;
    let open = Finishing { ceiling: None, ..Default::default() };
    let (mut done, mut sounds) = (0, std::collections::HashSet::new());
    for case in layouts::cases(25.0, &json!(media)) {
        if case.told != "auto" || !matches!(case.before, 0 | 6) {
            continue;
        }
        let first = case.cut - lead_in;
        let p = project(case.project.clone());
        let never = AtomicBool::new(false);
        let mut export = deliver::program(&p, (first, first + frames), open, mem.clone(), &never, || ()).unwrap();
        let mut out = vec![0f32; samples * 2];
        export.source.read(0, &mut out).unwrap();
        let plan = Arc::new(Plan::new(&p, &PlanOptions::default()).unwrap());
        let mut mix = vec![vec![0f32; samples]; 2];
        let from = first * i64::from(RATE) / 25;
        Mixer::new(plan, mem.clone(), MixerOptions::default()).render(from, &mut mix, samples).unwrap();
        let differs = out.chunks(2).enumerate().position(|(i, f)| f != [mix[0][i], mix[1][i]]);
        assert_eq!(differs, None, "{case}");
        done += 1;
        sounds.insert(out.iter().map(|x| x.to_bits()).collect::<Vec<_>>());
    }
    assert!(done > 300 && sounds.len() > 30, "{done} cases, {} different sounds", sounds.len());
    println!("{done} cases, {} different sounds", sounds.len());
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

/// A WAV written over one that not everybody can read is as private, and its owner's alone while it is
/// written.
#[cfg(all(unix, feature = "media"))]
#[test]
fn a_private_file_stays_private() {
    use std::os::unix::fs::PermissionsExt;
    /// A tenth of a second of silence, which looks at the folder it is written to.
    struct Look<'a>(&'a std::path::Path, usize, Vec<u32>);
    impl splice_audio::loudness::Program for Look<'_> {
        fn channels(&self) -> usize {
            1
        }
        fn rate(&self) -> u32 {
            RATE
        }
        fn frames(&self) -> u64 {
            4800
        }
        fn rewind(&mut self) -> Result<(), splice_audio::Error> {
            Ok(())
        }
        fn read(&mut self, out: &mut [Vec<f32>]) -> Result<usize, splice_audio::Error> {
            self.2 = std::fs::read_dir(self.0).unwrap().map(|e| mode(&e.unwrap().path())).collect();
            let n = out[0].len().min(4800 - self.1);
            self.1 += n;
            Ok(n)
        }
    }
    fn mode(p: &std::path::Path) -> u32 {
        p.metadata().unwrap().permissions().mode() & 0o777
    }
    splice_testmedia::usual_umask();
    let dir = splice_testmedia::scratch("audio-private");
    let out = dir.join("mix.wav");
    for (asked, seen) in [(0o644, vec![0o644]), (0o640, vec![0o600, 0o640])] {
        let mut look = Look(&dir, 0, Vec::new());
        assert_eq!(render::write_wav(&mut look, &out, SampleFormat::Pcm24).unwrap(), 4800);
        look.2.sort();
        assert_eq!((mode(&out), look.2), (asked, seen));
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o640)).unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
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

/// A finished file the export then refuses (over its ceiling, say) must not take the previous
/// export with it: the old file stays, and no partial file is left beside it.
#[test]
fn a_refused_export_leaves_the_previous_file_and_no_partial() {
    struct Silence(u64);
    impl splice_audio::loudness::Program for Silence {
        fn channels(&self) -> usize {
            2
        }
        fn rate(&self) -> u32 {
            RATE
        }
        fn frames(&self) -> u64 {
            4800
        }
        fn rewind(&mut self) -> Result<(), splice_audio::Error> {
            self.0 = 0;
            Ok(())
        }
        fn read(&mut self, out: &mut [Vec<f32>]) -> Result<usize, splice_audio::Error> {
            let n = out[0].len().min(4800 - self.0 as usize);
            self.0 += n as u64;
            Ok(n)
        }
    }
    let dir = splice_testmedia::scratch("audio-refused");
    let out = dir.join("mix.wav");
    std::fs::write(&out, b"THE PREVIOUS MIX").unwrap();
    let refused = render::write_wav_checked(&mut Silence(0), &out, SampleFormat::Pcm24, &mut |_| {
        Err(splice_audio::Error::Invalid("refused".into()))
    });
    assert!(refused.is_err());
    assert_eq!(std::fs::read(&out).unwrap(), b"THE PREVIOUS MIX");
    let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 1, "a partial file was left: {names:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Rounding to whole 16 or 24 bit samples may not carry a program that sat just under the
/// ceiling over it: the limiter aims a hair lower for those formats.
#[test]
fn rounding_to_whole_samples_keeps_the_promised_ceiling() {
    let dir = splice_testmedia::scratch("audio-rounding");
    let p = one_clip(audio_media(""), 0.2);
    // A tone whose peak sample rounds up by nearly half a 16 bit step (and 24 bit samples
    // always round down in value, so a negative peak grows).
    let level = (20000.9f64 / 32768.0) as f32;
    let tone = || -> Vec<f32> {
        (0..48000)
            .flat_map(|n| {
                let v = [level, 0.0, -level, 0.0][n % 4];
                [v, v]
            })
            .collect()
    };
    let measured = |format: SampleFormat, ceiling: Option<f64>| {
        let mut mem = MemoryProvider::new();
        mem.insert("m", RATE, 2, tone());
        let out = dir.join("mix.wav");
        let opts = ExportOptions { ceiling, format, ..Default::default() };
        render::export_wav(&p, Arc::new(mem), &opts, &out).map(|_| {
            splice_audio::loudness::measure(&mut splice_audio::wav::WavReader::open(&out).unwrap(), 0.0)
                .unwrap()
                .true_peak
        })
    };
    // The ceiling the tone already meets, to the last digit.
    let met = measured(SampleFormat::Float32, None).unwrap();
    let ceiling = met + 1e-9;
    for format in [SampleFormat::Pcm16, SampleFormat::Pcm24] {
        let delivered = measured(format, Some(ceiling)).unwrap_or_else(|e| panic!("{format:?}: {e}"));
        assert!(delivered <= ceiling, "{format:?} delivered {delivered} over {ceiling}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Exports to one name at the same time each write a file of their own first: whichever is last, the
/// file is a whole one, and none is refused or left behind.
#[test]
fn exports_to_one_name_at_a_time_do_not_disturb_each_other() {
    let dir = splice_testmedia::scratch("audio-same-name");
    let out = dir.join("mix.wav");
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                let mut mem = MemoryProvider::new();
                mem.insert("m", RATE, 2, vec![0.25f32; RATE as usize * 2 * 3]);
                let mut media = audio_media("");
                media["audioChannels"] = json!(2);
                let p = project(json!({
                    "name": "t", "width": 32, "height": 18, "fps": 25, "media": [media],
                    "clips": [{"id": "c", "type": "audio", "mediaId": "m", "track": -1, "start": 0, "duration": 3,
                        "in": 0, "keyframes": {"pan": [{"time": 0, "value": -50}]}}]
                }));
                let done = render::export_wav(&p, Arc::new(mem), &ExportOptions::default(), &out).expect("exports");
                // What the mix has to say is in the result as it is in the report.
                assert!(done.warnings.iter().any(|w| w.contains("pan keyframes")), "{:?}", done.warnings);
                assert_eq!(done.report["warnings"], json!(done.warnings));
            });
        }
    });
    assert_eq!(splice_audio::wav::read(&out).unwrap().data[0].len(), RATE as usize * 3);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    let _ = std::fs::remove_dir_all(dir);
}
