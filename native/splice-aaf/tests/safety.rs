//! Regressions from the review of the first version: the audio stream a clip selects, a failed
//! turnover leaving an earlier one intact, and constant-power crossfades at Splice's level.
#![cfg(feature = "media")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};
use splice_aaf::consolidate::{AudioSource, Hooks};
use splice_aaf::inspect::{Param, Transition, composition};
use splice_aaf::reader::Aaf;
use splice_aaf::turnover::{self, Export};

fn scratch(name: &str) -> PathBuf {
    let dir = splice_testmedia::scratch(&format!("aaf-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn export(hooks: Hooks<'static>) -> Export<'static> {
    Export { seed: splice_aaf::ids::parse("6f8e2b1a-0c4d-4e5f-8a9b-1c2d3e4f5a6b"), hooks, ..Export::default() }
}

fn first_sample(wav: &Path) -> i32 {
    let bytes = std::fs::read(wav).unwrap();
    let at = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
    i32::from_le_bytes([0, bytes[at], bytes[at + 1], bytes[at + 2]]) >> 8
}

/// Two mono PCM streams (0.125 and -0.25), `default` the one FFmpeg decodes.
fn two_streams(dir: &Path, default: usize) -> PathBuf {
    let path = dir.join(format!("two-default{default}.mkv"));
    let (d0, d1) = if default == 0 { ("default", "0") } else { ("0", "default") };
    splice_testmedia::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "aevalsrc=0.125:s=48000:d=2",
        "-f",
        "lavfi",
        "-i",
        "aevalsrc=-0.25:s=48000:d=2",
        "-map",
        "0:a",
        "-map",
        "1:a",
        "-c:a",
        "pcm_s24le",
        "-disposition:a:0",
        d0,
        "-disposition:a:1",
        d1,
        path.to_str().unwrap(),
    ]);
    path
}

fn stream_project(path: &Path, stream: i64) -> Json {
    json!({
        "name": "Streams", "fps": 25,
        "media": [{"id": "s", "name": path.file_name().unwrap().to_string_lossy(), "src": "", "type": "audio",
                   "duration": 2, "sourcePath": path.to_string_lossy(), "audioSampleRate": 48000,
                   "audioStreamDetails": [{"index": 0, "channels": 1}, {"index": 1, "channels": 1}],
                   "timeReference": null, "timecode": null}],
        "clips": [{"id": "c", "mediaId": "s", "type": "audio", "track": -1, "start": 0, "duration": 0.4, "in": 0.5,
                   "audioStream": stream, "volume": 100, "transition": "none"}],
    })
}

#[test]
fn the_selected_audio_stream_is_read_or_refused_before_any_file() {
    let dir = scratch("streams");
    for default in [1usize, 0] {
        let path = two_streams(&dir, default);
        let level = [1_048_576, -2_097_152]; // 0.125 and -0.25 as 24-bit samples
        for stream in [0i64, 1] {
            let package = dir.join(format!("pkg-{default}-{stream}"));
            let result = turnover::consolidated(
                &stream_project(&path, stream),
                &export(Hooks::default()),
                &package,
                "Audio Files",
                Some(&package.join("t.aaf")),
                &AudioSource,
            );
            if stream as usize == default {
                let (_data, _plan, wavs) = result.unwrap();
                assert_eq!(wavs.len(), 1);
                assert_eq!(first_sample(&wavs[0]), level[stream as usize], "default {default}, stream {stream}");
            } else {
                let error = result.err().expect("another stream than the decoded one is refused");
                assert!(error.0.contains(&format!("audio stream {stream}")), "{error:?}");
                // refused before anything was written: the package folder was never kept
                assert!(!package.exists() || std::fs::read_dir(&package).unwrap().next().is_none());
            }
        }
    }
    std::fs::remove_dir_all(dir).ok();
}

fn counter_wav(path: &Path, seconds: u32, channels: u16, offset: u32) {
    let n = (seconds * 48000) as usize;
    let mut data = Vec::new();
    for i in 0..n {
        for c in 0..channels as usize {
            data.extend_from_slice(&(((i * 8 + c) as u32 + offset) & 0x7F_FFFF).to_le_bytes()[..3]);
        }
    }
    let mut file = splice_aaf::bwf::header(channels, 48000, 24, n as u64, &[]).unwrap();
    file.extend(data);
    std::fs::write(path, file).unwrap();
}

fn three_sources(dir: &Path, offset: u32) -> Json {
    let mut media = Vec::new();
    let mut clips = Vec::new();
    for n in 0..3 {
        let path = dir.join(format!("src{n}.wav"));
        counter_wav(&path, 4, 2, offset);
        media.push(json!({"id": format!("m{n}"), "name": format!("src{n}.wav"), "src": "", "type": "audio",
                          "duration": 4, "sourcePath": path.to_string_lossy(), "audioSampleRate": 48000,
                          "audioStreamDetails": [{"index": 0, "channels": 2}], "timeReference": null, "timecode": null}));
        clips.push(json!({"id": format!("c{n}"), "mediaId": format!("m{n}"), "type": "audio", "track": -1,
                          "start": n as f64 * 1.2, "duration": 1, "in": 1, "volume": 100, "transition": "none"}));
    }
    json!({"name": "Retry", "fps": 25, "media": media, "clips": clips})
}

/// Every file under `dir` (the staging folders must be gone) with its length and a hash of its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (usize, u64)> {
    use std::hash::{Hash, Hasher};
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let bytes = std::fs::read(&p).unwrap();
                let mut h = std::collections::hash_map::DefaultHasher::new();
                bytes.hash(&mut h);
                out.insert(p.clone(), (bytes.len(), h.finish()));
            }
        }
    }
    out
}

#[test]
fn a_failed_turnover_leaves_an_earlier_one_untouched() {
    let dir = scratch("retry");
    let sources = dir.join("sources");
    std::fs::create_dir_all(&sources).unwrap();
    let package = dir.join("package");
    let aaf = package.join("Retry.aaf");
    let (_, _, wavs) = turnover::consolidated(
        &three_sources(&sources, 0),
        &export(Hooks::default()),
        &package,
        "Audio Files",
        Some(&aaf),
        &AudioSource,
    )
    .unwrap();
    assert_eq!(wavs.len(), 6);
    let before = snapshot(&package);
    assert_eq!(before.len(), 7, "six WAVs and the AAF");
    // the sources change (a new mix of the same names), and each retry fails somewhere
    counter_wav(&sources.join("src0.wav"), 4, 2, 77);
    let failures: Vec<(&str, Hooks<'static>)> = vec![
        ("decoding the second file", Hooks { fail_at: Some(2), ..Hooks::default() }),
        ("publishing the third file", Hooks { fail_publish_at: Some(3), ..Hooks::default() }),
        ("publishing the AAF", Hooks { fail_publish_at: Some(7), ..Hooks::default() }),
    ];
    for (what, hooks) in failures {
        let result = turnover::consolidated(
            &three_sources(&sources, 77),
            &export(hooks),
            &package,
            "Audio Files",
            Some(&aaf),
            &AudioSource,
        );
        assert!(result.is_err(), "{what}");
        assert_eq!(snapshot(&package), before, "after a failure {what}, the earlier turnover is as it was");
    }
    // the AAF cannot be written at all (its path is a folder)
    let blocked = package.join("blocked.aaf");
    std::fs::create_dir(&blocked).unwrap();
    std::fs::write(blocked.join("keep"), b"x").unwrap();
    let mut with_block = before.clone();
    with_block.insert(blocked.join("keep"), snapshot(&blocked)[&blocked.join("keep")]);
    let result = turnover::consolidated(
        &three_sources(&sources, 77),
        &export(Hooks::default()),
        &package,
        "Audio Files",
        Some(&blocked),
        &AudioSource,
    );
    assert!(result.is_err());
    assert_eq!(snapshot(&package), with_block, "a failure writing the AAF changes no media");
    std::fs::remove_dir_all(&blocked).unwrap();
    // a successful retry replaces the turnover whole
    turnover::consolidated(
        &three_sources(&sources, 77),
        &export(Hooks::default()),
        &package,
        "Audio Files",
        Some(&aaf),
        &AudioSource,
    )
    .unwrap();
    let after = snapshot(&package);
    assert_eq!(after.len(), 7);
    assert_ne!(
        after[&package.join("Audio Files").join("src0.A1.wav")],
        before[&package.join("Audio Files").join("src0.A1.wav")]
    );
    std::fs::remove_dir_all(dir).ok();
}

/// Where nothing may be replaced, the folder for the sound has to be a new one, and an .aaf that
/// appears at the last moment stays: nothing of the turnover is left then.
#[test]
fn where_only_new_files_are_wanted_what_is_there_stays() {
    use splice_aaf::staging::OnlyNew;
    let dir = scratch("only-new");
    let sources = dir.join("sources");
    std::fs::create_dir_all(&sources).unwrap();
    let project = three_sources(&sources, 0);
    let package = dir.join("package");
    std::fs::create_dir_all(package.join("Audio Files")).unwrap();
    std::fs::write(package.join("Audio Files/other.txt"), b"the user's").unwrap();
    let before = snapshot(&package);
    let aaf = package.join("New.aaf");
    let make = |folder: &str, hooks: Hooks<'static>| {
        turnover::consolidated(&project, &export(hooks), &package, folder, Some(&aaf), &AudioSource)
    };
    let but = |files: &[&Path], folder| OnlyNew::But { files: files.iter().map(|f| f.to_path_buf()).collect(), folder };
    let all = || Hooks { only_new: but(&[], true), ..Hooks::default() };
    let e = make("Audio Files", all()).err().expect("refused").0;
    assert!(e.contains("Audio Files") && e.contains("there already"), "{e}");
    assert_eq!(snapshot(&package), before);

    // (Leaked: the hook has to live as long as the test's helper wants it to.)
    let late: &'static Path = Box::leak(aaf.clone().into_boxed_path());
    let appears: &'static dyn Fn() -> Result<(), String> =
        Box::leak(Box::new(move || std::fs::write(late, b"it came meanwhile").map_err(|e| e.to_string())));
    for only_new in [but(&[], true), but(&[], false)] {
        let e = make("Sound", Hooks { only_new, before_publish: Some(appears), ..Hooks::default() })
            .err()
            .expect("refused")
            .0;
        assert!(e.contains("New.aaf") && e.contains("there already"), "{e}");
        assert_eq!(std::fs::read(&aaf).unwrap(), b"it came meanwhile");
        std::fs::remove_file(&aaf).unwrap();
        assert_eq!(snapshot(&package), before);
        assert!(!package.join("Sound").exists(), "not even the folder");
    }
    make("Sound", all()).unwrap();
    assert!(aaf.is_file() && package.join("Sound").is_dir());

    // Of what is there only what is named is replaced: with one that is not, none is.
    let sound: Vec<PathBuf> = std::fs::read_dir(package.join("Sound")).unwrap().map(|f| f.unwrap().path()).collect();
    assert!(sound.len() > 1);
    let named = |n: usize| sound[n..].iter().map(PathBuf::as_path).chain([aaf.as_path()]).collect::<Vec<_>>();
    std::fs::write(&sound[0], b"the user's").unwrap();
    let before = snapshot(&package);
    let e = make("Sound", Hooks { only_new: but(&named(1), false), ..Hooks::default() }).err().expect("refused").0;
    assert!(e.contains("there already"), "{e}");
    assert_eq!(snapshot(&package), before);
    make("Sound", Hooks { only_new: but(&named(0), false), ..Hooks::default() }).unwrap();
    assert_ne!(std::fs::read(&sound[0]).unwrap(), b"the user's");
    std::fs::remove_dir_all(dir).ok();
}

/// Everything in a folder, folders and hidden files included.
fn everything(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                stack.push(p.clone());
            }
            out.push(p);
        }
    }
    out.sort();
    out
}

/// A turnover folder holds the deliverables and nothing else (no lock, staging or partial file,
/// which would travel to the sound house with it), and a failed turnover into a new folder
/// leaves no folder behind.
#[test]
fn only_the_deliverables_land_in_the_destination() {
    let dir = scratch("deliverables");
    let sources = dir.join("sources");
    std::fs::create_dir_all(&sources).unwrap();
    let failed = dir.join("failed");
    let result = turnover::consolidated(
        &three_sources(&sources, 0),
        &export(Hooks { fail_publish_at: Some(3), ..Hooks::default() }),
        &failed,
        "Audio Files",
        Some(&failed.join("Mix.aaf")),
        &AudioSource,
    );
    assert!(result.is_err());
    assert!(!failed.exists(), "a failed turnover into a new folder leaves no folder: {:?}", everything(&dir));
    let package = dir.join("package");
    let aaf = package.join("Mix.aaf");
    let (_, _, wavs) = turnover::consolidated(
        &three_sources(&sources, 0),
        &export(Hooks::default()),
        &package,
        "Audio Files",
        Some(&aaf),
        &AudioSource,
    )
    .unwrap();
    let mut expected: Vec<PathBuf> = wavs.clone();
    expected.push(aaf.clone());
    expected.push(package.join("Audio Files"));
    expected.sort();
    assert_eq!(everything(&package), expected);
    // And again over it (the earlier files replaced): still only the deliverables.
    turnover::consolidated(
        &three_sources(&sources, 0),
        &export(Hooks::default()),
        &package,
        "Audio Files",
        Some(&aaf),
        &AudioSource,
    )
    .unwrap();
    assert_eq!(everything(&package), expected);
    std::fs::remove_dir_all(dir).ok();
}

/// An export that crashed mid-publish (the process killed: nothing put back, the staging folder
/// left with the earlier files in it as numbered files) is reported by the next export into the
/// folder, with the paths of what it left, and nothing outside the next export's own staging is
/// changed: not the files the crash left in place, not the leftovers.
#[test]
fn an_export_that_crashed_mid_publish_is_reported_by_the_next() {
    let dir = scratch("crashed");
    let sources = dir.join("sources");
    std::fs::create_dir_all(&sources).unwrap();
    let package = dir.join("package");
    let aaf = package.join("Crashed.aaf");
    let run = |seed, hooks: Hooks<'static>| {
        turnover::consolidated(
            &three_sources(&sources, seed),
            &export(hooks),
            &package,
            "Audio Files",
            Some(&aaf),
            &AudioSource,
        )
    };
    run(0, Hooks::default()).unwrap();
    counter_wav(&sources.join("src0.wav"), 4, 2, 77);
    // Crash before the fourth move: three earlier files moved aside, three new ones in place.
    assert!(run(77, Hooks { crash_publish_at: Some(4), ..Hooks::default() }).is_err());
    let staging = |p: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(p)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".splice-aaf-staging-"))
            .map(|e| e.path())
            .collect()
    };
    let left = staging(&package);
    assert_eq!(left.len(), 1, "the crash leaves its staging folder");
    let after_crash = snapshot(&package);
    // A next export that fails changes nothing the crash left.
    assert!(run(77, Hooks { fail_at: Some(2), ..Hooks::default() }).is_err());
    assert_eq!(snapshot(&package), after_crash, "nothing outside the failed export's own staging changed");
    // A good export replaces the turnover as always, and its report names what the crash left.
    let (_, plan, _) = run(77, Hooks::default()).unwrap();
    let text = turnover::report_text(&plan, &[]);
    assert!(text.contains("did not finish") && text.contains(&left[0].display().to_string()), "{text}");
    assert!(text.contains("previous"), "the earlier files' paths are given: {text}");
    assert_eq!(staging(&package), left, "the leftovers stay where they are");
    std::fs::remove_dir_all(dir).ok();
}

fn gain_at(gain: &Option<Param>, at: i64, length: i64) -> f64 {
    let ratio = |(n, d): (i32, i32)| n as f64 / d as f64;
    match gain {
        None => 1.0,
        Some(Param::Constant(v)) => ratio(*v),
        Some(Param::Varying(points, _)) => {
            let x = at as f64 / length as f64;
            for w in points.windows(2) {
                let (t0, v0) = (ratio(w[0].0), ratio(w[0].1));
                let (t1, v1) = (ratio(w[1].0), ratio(w[1].1));
                if x <= t1 {
                    return if t1 == t0 { v1 } else { v0 + (v1 - v0) * (x - t0) / (t1 - t0) };
                }
            }
            ratio(points.last().unwrap().1)
        }
    }
}

#[test]
fn a_constant_power_crossfade_plays_at_splices_level() {
    use splice_audio::layout::Layout;
    use splice_audio::mixer::{Mixer, MixerOptions};
    use splice_audio::plan::{Plan, PlanOptions};
    use splice_audio::source::MemoryProvider;
    use std::sync::Arc;
    let project = json!({
        "name": "Power", "fps": 25, "width": 1920, "height": 1080,
        "media": [{"id": "dc", "name": "dc.wav", "src": "", "type": "audio", "duration": 10, "sourcePath": "/nowhere/dc.wav",
                   "audioSampleRate": 48000, "audioStreamDetails": [{"index": 0, "channels": 1}], "timeReference": null,
                   "timecode": null}],
        "clips": [
            {"id": "a", "mediaId": "dc", "type": "audio", "track": -1, "start": 0, "duration": 2, "in": 1, "volume": 100, "transition": "none"},
            {"id": "b", "mediaId": "dc", "type": "audio", "track": -1, "start": 2, "duration": 2, "in": 5, "volume": 100,
             "transition": "dissolve", "transitionDuration": 0.4, "transitionBefore": 0.2, "transitionMatchName": "Constant Power"},
        ],
    });
    let (data, plan) = turnover::linked(&project, &export(Hooks::default())).unwrap();
    assert!(
        plan.cut.report.format("AAF").iter().any(|l| l.contains("constant-power crossfade")),
        "the report says how it is carried"
    );
    let comp = composition(&Aaf::read(&data).unwrap()).unwrap();
    let track = &comp.tracks[0];
    let t = track.transitions.iter().find(|t| t.kind == "crossfade").unwrap();
    let (a, b) = (&track.clips[0], &track.clips[1]);
    // what a DAW plays from the AAF: each clip's gain times its linear dissolve leg (AS-01 12.19)
    let aaf_level = |n: i64| -> f64 {
        let x = (n - t.at) as f64 / t.length as f64;
        gain_at(&a.gain, n - a.record, a.length) * (1.0 - x) + gain_at(&b.gain, n - b.record, b.length) * x
    };
    // Splice's own mix of the same timeline (a DC source of 0.25)
    let mut provider = MemoryProvider::new();
    provider.insert("dc", 48000, 1, vec![0.25; 48000 * 10]);
    let model = splice_model::migrate::import_reference(
        &project,
        splice_model::migrate::ImportOptions { validate: false, rate: None },
    )
    .unwrap()
    .project;
    let mix_plan = Arc::new(Plan::new(&model, &PlanOptions::default()).unwrap());
    let mut mixer = Mixer::new(
        mix_plan,
        Arc::new(provider),
        MixerOptions { rate: 48000, layout: Layout::Stereo, ..Default::default() },
    );
    let mut out = vec![vec![0f32; 4 * 48000]; 2];
    mixer.render(0, &mut out, 4 * 48000).unwrap();
    let unity = out[0][48000] as f64; // one clip alone, centre pan
    for x in [0.05, 0.25, 0.5, 0.75, 0.95] {
        let n = t.at + (x * t.length as f64) as i64;
        let want = out[0][n as usize] as f64 / unity;
        let got = aaf_level(n);
        let db = 20.0 * (got / want).log10();
        assert!(db.abs() < 0.2, "x = {x}: the AAF plays {got:.4}, Splice {want:.4} ({db:+.3} dB)");
    }
    assert!(aaf_level(t.at + t.length / 2) > 1.4, "the middle is 3 dB up, as constant power is");
}

fn sound_project(clips: Json) -> Json {
    let media = |id: &str, channels: i64| {
        let streams: Vec<Json> = vec![json!({"index": 0, "channels": channels})];
        json!({"id": id, "name": format!("{id}.wav"), "src": "", "type": "audio", "duration": 30,
            "sourcePath": format!("/nowhere/{id}.wav"), "audioSampleRate": 48000, "audioStreamDetails": streams,
            "timeReference": null, "timecode": null})
    };
    json!({"name": "Sounds", "fps": 25, "width": 1920, "height": 1080,
        "media": [media("mono", 1), media("stereo", 2)], "clips": clips})
}

fn sound(id: &str, media: &str, start: f64, duration: f64, source: f64, extra: Json) -> Json {
    let mut clip = json!({"id": id, "mediaId": media, "type": "audio", "track": -1, "start": start,
        "duration": duration, "in": source, "volume": 100, "transition": "none"});
    clip.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    clip
}

fn dissolve(length: f64, before: f64) -> Json {
    json!({"transition": "dissolve", "transitionDuration": length, "transitionBefore": before})
}

/// Whether every clip of the turnover is at least as long as the transitions at its ends together
/// (AAF Object Specification 1.1, 6.6); what is wrong, else.
fn transitions_fit(project: &Json, fades: &str) -> Result<(), String> {
    let mut export = export(Hooks::default());
    export.options = json!({"aaf": {"fades": fades}}).as_object().unwrap().clone();
    let (data, _) = turnover::linked(project, &export).map_err(|e| format!("{e:?}"))?;
    let comp = composition(&Aaf::read(&data).unwrap()).unwrap();
    for track in &comp.tracks {
        for clip in &track.clips {
            let end = clip.record + clip.length;
            let sum = |wanted: &dyn Fn(&Transition) -> bool| -> i64 {
                track.transitions.iter().filter(|t| wanted(t)).map(|t| t.length).sum()
            };
            let head = sum(&|t| matches!(t.kind, "crossfade" | "fade_in") && t.at == clip.record);
            let tail = sum(&|t| matches!(t.kind, "crossfade" | "fade_out") && t.at + t.length == end);
            if head + tail > clip.length {
                return Err(format!(
                    "{}: transitions of {head} and {tail} samples in a clip of {}",
                    track.name, clip.length
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn a_narrow_sound_before_a_wide_one_on_one_track_exports() {
    let project = sound_project(json!([
        sound("a", "mono", 0.0, 2.0, 1.0, json!({})),
        sound("b", "stereo", 2.0, 2.0, 1.0, json!({})),
        sound("c", "stereo", 4.0, 2.0, 5.0, json!({"channelMap": "left"})),
    ]));
    let (data, plan) = turnover::linked(&project, &export(Hooks::default())).unwrap();
    // the mono clip is on the first lane only; the stereo ones fill both
    let lanes: Vec<usize> = plan.tracks.iter().map(|t| t.clips.len()).collect();
    assert_eq!(lanes, [3, 1], "{:?}", plan.tracks.iter().map(|t| &t.name).collect::<Vec<_>>());
    assert!(Aaf::read(&data).is_ok());
}

#[test]
fn crossfades_and_fades_never_outgrow_the_clip_they_touch() {
    // a short clip with a crossfade into it and one out of it (half a second each, ten frames long)
    let two = sound_project(json!([
        sound("a", "mono", 0.0, 2.0, 1.0, json!({})),
        sound("b", "mono", 2.0, 0.4, 5.0, dissolve(0.48, 0.24)),
        sound("c", "mono", 2.4, 2.0, 9.0, dissolve(0.48, 0.24)),
    ]));
    // a crossfade into a clip and a fade out of it, each half a second, in a clip of half a second
    let into_then_out = sound_project(json!([
        sound("a", "mono", 0.0, 2.0, 1.0, json!({})),
        sound("b", "mono", 2.0, 0.5, 5.0, {
            let mut d = dissolve(0.5, 0.25);
            d["fadeOut"] = json!(0.5);
            d
        }),
    ]));
    // a fade in on a clip and a crossfade out of it
    let in_then_out = sound_project(json!([
        sound("a", "mono", 0.0, 0.5, 1.0, json!({"fadeIn": 0.5})),
        sound("b", "mono", 0.5, 2.0, 5.0, dissolve(0.5, 0.25)),
    ]));
    for (name, project) in
        [("two crossfades", two), ("crossfade, fade out", into_then_out), ("fade in, crossfade", in_then_out)]
    {
        for fades in ["transition", "gain", "clip"] {
            transitions_fit(&project, fades).unwrap_or_else(|e| panic!("{name}, fades {fades}: {e}"));
        }
    }
}

/// The level of the nested clip applies to the volume keys of the clips inside it.
#[test]
fn a_nested_clips_level_scales_the_volume_keys_inside_it() {
    let inner = sound_project(json!([sound(
        "i",
        "mono",
        0.0,
        2.0,
        1.0,
        json!({"keyframes": {"volume": [{"time": 0, "value": 100}, {"time": 2, "value": 80}]}})
    )]));
    let mut outer = sound_project(json!([]));
    outer["media"] = json!([{"id": "nest", "name": "Scene", "type": "video", "duration": 2, "nestedProject": inner}]);
    outer["clips"] = json!([{"id": "n", "mediaId": "nest", "type": "video", "track": 1, "start": 0, "duration": 2,
        "in": 0, "title": "", "volume": 50, "transition": "none"}]);
    let (data, _) = turnover::linked(&outer, &export(Hooks::default())).unwrap();
    let comp = composition(&Aaf::read(&data).unwrap()).unwrap();
    let clip = &comp.tracks[0].clips[0];
    let (first, last) = (gain_at(&clip.gain, 0, clip.length), gain_at(&clip.gain, clip.length, clip.length));
    assert!((first - 0.5).abs() < 1e-3 && (last - 0.4).abs() < 1e-3, "{first} {last}");
}
