//! Linked and consolidated turnovers written, read back by this crate's reader, and imported
//! into a `splice-model` project. The sources are counter signals (sample `n` of channel `c` holds
//! `n · 8 + c` as 24-bit PCM), so every consolidated sample names where it came from.

use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};
use splice_aaf::inspect::{Param, composition};
use splice_aaf::reader::Aaf;
use splice_aaf::turnover::{self, Export};
use splice_aaf::writer::Stamp;

fn scratch(name: &str) -> PathBuf {
    let base = std::env::var_os("SPLICE_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("splice-aaf-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn counter_wav(path: &Path, seconds: u32, rate: u32, channels: u16, time_reference: Option<u64>) {
    let samples = (seconds * rate) as usize;
    let mut data = Vec::with_capacity(samples * channels as usize * 3);
    for n in 0..samples {
        for c in 0..channels as usize {
            let v = ((n * 8 + c) & 0x7F_FFFF) as u32;
            data.extend_from_slice(&v.to_le_bytes()[..3]);
        }
    }
    let when = splice_aaf::bwf::When { year: 2026, month: 1, day: 1, hour: 0, minute: 0, second: 0 };
    let bext = match time_reference {
        Some(r) => splice_aaf::bwf::bext_chunk("fixture", "test", "", r, when, ""),
        None => Vec::new(),
    };
    let mut file = splice_aaf::bwf::header(channels, rate, 24, samples as u64, &bext).unwrap();
    file.extend(data);
    if file.len() % 2 == 1 {
        file.push(0);
    }
    std::fs::write(path, file).unwrap();
}

#[cfg(feature = "media")]
fn decode(sample: &[u8]) -> (u32, u32) {
    let v = u32::from_le_bytes([sample[0], sample[1], sample[2], 0]) & 0x7F_FFFF;
    (v >> 3, v & 7)
}

fn media(id: &str, path: &Path, seconds: f64, channels: u32, time_reference: Json) -> Json {
    json!({"id": id, "name": path.file_name().unwrap().to_string_lossy(), "src": "", "type": "audio",
           "duration": seconds, "path": path.file_name().unwrap().to_string_lossy(), "sourcePath": path.to_string_lossy(),
           "audioStreamDetails": [{"index": 0, "channels": channels}], "audioSampleRate": 48000,
           "timeReference": time_reference, "timecode": null})
}

fn clip(id: &str, media: &str, start_frame: i64, frames: i64, source_in: f64, track: i64, extra: Json) -> Json {
    let mut c = json!({"id": id, "mediaId": media, "type": "audio", "track": track,
                       "start": start_frame as f64 / 25.0, "duration": frames as f64 / 25.0, "in": source_in,
                       "title": "", "volume": 100, "transition": "none"});
    for (k, v) in extra.as_object().unwrap() {
        c[k] = v.clone();
    }
    c
}

fn export() -> Export<'static> {
    Export {
        seed: splice_aaf::ids::parse("1b4e28ba-2fa1-11d2-883f-0016d3cca427"),
        when: Some(Stamp { year: 2026, month: 12, day: 6, hour: 12, minute: 0, second: 0, centi: 0 }),
        ..Export::default()
    }
}

fn timeline(dir: &Path) -> Json {
    let stereo = dir.join("Scene 1 take 2.wav");
    let mono = dir.join("room.wav");
    counter_wav(&stereo, 8, 48000, 2, Some(48000 * 3600));
    counter_wav(&mono, 8, 48000, 1, None);
    json!({
        "name": "Round trip", "width": 1920, "height": 1080, "fps": 25,
        "media": [media("s", &stereo, 8.0, 2, json!(48000 * 3600)), media("m", &mono, 8.0, 1, json!(null))],
        "clips": [
            clip("a", "s", 0, 50, 1.0, -1, json!({"volume": 50, "fadeIn": 0.4})),
            clip("b", "s", 50, 50, 4.0, -1, json!({"transition": "dissolve", "transitionDuration": 0.4, "transitionBefore": 0.2})),
            clip("c", "m", 10, 40, 2.0, -2, json!({"pan": -50,
                 "keyframes": {"volume": [{"time": 0, "value": 100}, {"time": 1, "value": 50}]}})),
        ],
        "startTimecode": "10:00:00:00",
    })
}

#[test]
fn linked_turnover_reads_back_sample_exact() {
    let dir = scratch("linked");
    let project = timeline(&dir);
    let (data, plan) = turnover::linked(&project, &export()).unwrap();
    // the same inputs, seed and time give the same bytes
    let (again, _) = turnover::linked(&project, &export()).unwrap();
    assert_eq!(data, again);
    let aaf = Aaf::read(&data).unwrap();
    let comp = composition(&aaf).unwrap();
    assert_eq!(comp.name, "Round trip");
    let (start, fps, drop, rate, length) = comp.timecode.unwrap();
    assert_eq!((start, fps, drop, rate, length), (10 * 3600 * 25, 25, false, (25, 1), 100));
    let names: Vec<&str> = comp.tracks.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["A1 L", "A1 R", "A2"]);
    let left = &comp.tracks[0];
    // a: 0..2 s at In 1 s, plays on 0.2 s under the crossfade; b starts 0.2 s before its cut
    assert_eq!((left.clips[0].record, left.clips[0].length, left.clips[0].start), (0, 96000 + 9600, 48000));
    assert_eq!((left.clips[1].record, left.clips[1].start), (96000 - 9600, 4 * 48000 - 9600));
    assert_eq!(left.clips[0].gain, Some(Param::Constant((1, 2))));
    assert_eq!(left.clips[0].fade_in, 19200);
    let kinds: Vec<_> = left.transitions.iter().map(|t| (t.kind, t.at, t.length, t.cut)).collect();
    assert_eq!(kinds, [("fade_in", 0, 19200, 0), ("crossfade", 96000 - 9600, 19200, 9600)]);
    let chain = left.clips[0].chain.as_ref().unwrap();
    assert_eq!(chain.descriptor, "WAVEDescriptor");
    assert!(chain.locators[0].starts_with("file://") && chain.locators[0].ends_with("Scene%201%20take%202.wav"));
    assert_eq!(
        (chain.physical_slot, comp.tracks[1].clips[0].chain.as_ref().unwrap().physical_slot),
        (Some(1), Some(2))
    );
    assert_eq!(chain.master_comments[0], ("Original file".into(), "Scene 1 take 2.wav".into()));
    // the source timecode: the BWF time reference, 3600 s after midnight in sequence frames
    assert_eq!(chain.source_timecode, Some((3600 * 25, 25, false, (25, 1))));
    // the mono track: pan -50 on every clip is the track's pan (1/4 right of hard left)
    let a2 = &comp.tracks[2];
    assert_eq!(a2.pan, Some(Param::Constant((1, 4))));
    assert!(matches!(a2.clips[0].gain, Some(Param::Varying(ref p, _)) if p.len() == 3));
    assert!(plan.cut.report.format("AAF").iter().any(|l| l.contains("Stereo sources are written as two mono tracks")));
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn linked_turnover_imports_back_into_a_project() {
    let dir = scratch("import");
    let project = timeline(&dir);
    let (data, _plan) = turnover::linked(&project, &export()).unwrap();
    let path = dir.join("turnover.aaf");
    std::fs::write(&path, &data).unwrap();
    let (imported, warnings) = splice_aaf::import::project(&data, Some(&path)).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let reference = splice_model::migrate::export_reference(&imported.project);
    let clips = reference["clips"].as_array().unwrap();
    assert_eq!(clips.len(), 3, "the stereo pair is one clip again");
    let a = &clips[0];
    assert_eq!((a["start"].as_f64(), a["duration"].as_f64(), a["in"].as_f64()), (Some(0.0), Some(2.0), Some(1.0)));
    assert_eq!(a["volume"].as_f64(), Some(50.0));
    assert_eq!(a["fadeIn"].as_f64(), Some(0.4));
    let b = &clips[1];
    assert_eq!((b["start"].as_f64(), b["in"].as_f64()), (Some(2.0), Some(4.0)));
    assert_eq!(b["transition"].as_str(), Some("dissolve"));
    assert_eq!((b["transitionDuration"].as_f64(), b["transitionBefore"].as_f64()), (Some(0.4), Some(0.2)));
    let c = &clips[2];
    assert_eq!((c["start"].as_f64(), c["in"].as_f64(), c["track"].as_i64()), (Some(0.4), Some(2.0), Some(-2)));
    let keys = c["keyframes"]["volume"].as_array().unwrap();
    assert_eq!(keys.first().unwrap()["value"].as_f64(), Some(100.0));
    assert_eq!(keys.last().unwrap()["value"].as_f64(), Some(50.0));
    assert_eq!(reference["trackMix"]["-2"]["pan"].as_f64(), Some(-50.0));
    std::fs::remove_dir_all(dir).ok();
}

#[cfg(feature = "media")]
#[test]
fn consolidated_turnover_holds_the_source_samples_with_handles() {
    let dir = scratch("consolidated");
    let project = timeline(&dir);
    let mut ex = export();
    ex.options.insert("aaf".into(), json!({"handleFrames": 5}));
    let package = dir.join("package");
    let (data, _plan, wavs) =
        turnover::consolidated(&project, &ex, &package, "Audio Files", None, &splice_aaf::consolidate::AudioSource)
            .unwrap();
    let names: Vec<String> = wavs.iter().map(|w| w.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(
        names,
        [
            "Scene 1 take 2_01.A1.wav",
            "Scene 1 take 2_01.A2.wav",
            "Scene 1 take 2_02.A1.wav",
            "Scene 1 take 2_02.A2.wav",
            "room.wav"
        ]
    );
    let aaf = Aaf::read(&data).unwrap();
    let comp = composition(&aaf).unwrap();
    for (track, channel) in [(0usize, 0u32), (1, 1)] {
        for clip in &comp.tracks[track].clips {
            let chain = clip.chain.as_ref().unwrap();
            assert_eq!(chain.locators[0].split('/').next(), Some("Audio%20Files"));
            let wav = package
                .join("Audio Files")
                .join(splice_aaf::media::unquote(chain.locators[0].split('/').nth(1).unwrap()));
            let bytes = std::fs::read(&wav).unwrap();
            let header = splice_aaf::bwf::read_header(&wav).unwrap();
            let body = &bytes[bytes.len() - header.samples as usize * 3 - (header.samples as usize * 3) % 2..];
            let first = decode(&body[..3]).0 as i64;
            // the handle: 5 frames (0.2 s) before the clip's source In
            let expected_in = if clip.record == 0 { 48000 } else { 4 * 48000 - 9600 };
            assert_eq!(first, expected_in - 9600);
            assert_eq!(clip.start, 9600);
            for offset in [0, clip.length / 2, clip.length - 1] {
                let at = ((clip.start + offset) * 3) as usize;
                assert_eq!(decode(&body[at..at + 3]), ((expected_in + offset) as u32, channel));
            }
            // TimeReference: 3600 s after midnight plus the region's first source sample
            assert_eq!(header.time_reference, Some(48000 * 3600 + first as u64));
            assert_eq!(chain.physical_start, Some(first));
        }
    }
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn refusals_carry_the_reference_messages() {
    let project = json!({"name": "x", "fps": 25, "media": [], "clips": []});
    for (aaf, message) in [
        (json!({"sampleRate": 44100}), "48000 or 96000"),
        (json!({"handleFrames": -1}), "whole number"),
        (json!({"handleFrames": 2.5}), "whole number"),
        (json!({"fades": "shape"}), "transition"),
    ] {
        let mut ex = export();
        ex.options.insert("aaf".into(), aaf);
        let error = turnover::linked(&project, &ex).err().expect("refused");
        assert!(error.0.contains(message), "{error:?}");
    }
    assert!(turnover::linked(&json!({"fps": 25}), &export()).is_err());
    assert!(turnover::linked(&json!({"fps": 12.5, "media": [], "clips": []}), &export()).is_err());
}

/// An AAF holds no markers: the report counts and names every clip marker the editor lists, also
/// on a reversed clip's first frame and between two frames of a ramp, and only the one the clip
/// does not show is said to be outside it.
#[test]
fn the_report_counts_the_clip_markers_the_editor_lists() {
    let dir = scratch("markers");
    let mut project = timeline(&dir);
    let marker = |name: &str, time: f64| json!([{"id": name, "name": name, "time": time}]);
    for (i, (name, time)) in [("First backwards", 2.96), ("On the ramp", 6.513), ("Out", 3.6)].into_iter().enumerate() {
        project["clips"][i]["markers"] = marker(name, time);
    }
    project["clips"][0]["reverse"] = json!(true);
    project["clips"][0]["in"] = json!(1.013);
    project["clips"][1]["keyframes"] = json!({"speed": [{"time": 0, "value": 50}, {"time": 2, "value": 250}]});
    let (_, plan) = turnover::linked(&project, &export()).unwrap();
    let all = plan.cut.report.format("AAF").join("\n");
    assert!(
        all.contains("Markers: 2 clip markers (\"First backwards\", \"On the ramp\") are not in the AAF."),
        "{all}"
    );
    let general = plan.cut.report.general.join("\n");
    assert_eq!(general.matches("lies outside").count(), 1, "{general}");
    assert!(general.contains("clip marker \"Out\" lies outside"), "{general}");

    // An export range counts from its start, frame 49 of the sequence: the first clip's marker is
    // before it, and the other in it.
    let mut ex = export();
    ex.options.insert("range".into(), json!({"start": 1.96, "end": 4}));
    let (_, plan) = turnover::linked(&project, &ex).unwrap();
    let all = plan.cut.report.format("AAF").join("\n");
    assert!(all.contains("Markers: 1 clip marker (\"On the ramp\") is not in the AAF."), "{all}");
    let general = plan.cut.report.general.join("\n");
    assert!(general.contains("clip marker \"First backwards\" lies outside the part"), "{general}");
    std::fs::remove_dir_all(dir).ok();
}

/// Two pictures end to end on V1 with their linked sounds on A1, from frame 0 and 50; `picture`
/// and `sound` are the second pair's settings.
fn pairs(dir: &Path, picture: Json, sound: Json) -> Json {
    let mut p = timeline(dir);
    let mut film = p["media"][1].clone();
    film["id"] = json!("film");
    film["type"] = json!("video");
    p["media"].as_array_mut().unwrap().push(film);
    let pair = |n: i64, picture: &Json, sound: &Json| {
        let link = json!({"linkGroup": format!("g{n}")});
        let mut v = clip(&format!("v{n}"), "film", n * 50, 50, 2.0, 1, link.clone());
        v["type"] = json!("video");
        v["embeddedAudio"] = json!(false);
        let mut a = clip(&format!("a{n}"), "m", n * 50, 50, 2.0, -1, link);
        v.as_object_mut().unwrap().extend(picture.as_object().unwrap().clone());
        a.as_object_mut().unwrap().extend(sound.as_object().unwrap().clone());
        [v, a]
    };
    p["clips"] = json!([pair(0, &json!({}), &json!({})), pair(1, &picture, &sound)].concat());
    p
}

fn with(style: &str, frames: i64, before: i64) -> Json {
    json!({"transition": style, "transitionDuration": frames as f64 / 25.0, "transitionBefore": before as f64 / 25.0})
}

/// The sound transitions of the written file (kind, place, length and its part before the cut, in
/// frames), and the report's lines that name a sound's transition.
fn written(project: &Json) -> (Vec<(&'static str, i64, i64, i64)>, String) {
    let (data, plan) = turnover::linked(project, &export()).unwrap();
    let comp = composition(&Aaf::read(&data).unwrap()).unwrap();
    let frames = |samples: i64| {
        assert_eq!(samples % 1920, 0);
        samples / 1920
    };
    let all = comp.tracks.iter().flat_map(|t| &t.transitions);
    let all = all.map(|t| (t.kind, frames(t.at), frames(t.length), frames(t.cut))).collect();
    let text = turnover::report_text(&plan, &[]);
    let named =
        |l: &&str| ["sound dips", "transition", "crossfade needs", "constant-power"].iter().any(|w| l.contains(w));
    (all, text.lines().filter(named).filter(|l| l.contains(" at 10:00:")).collect::<Vec<_>>().join("\n"))
}

#[test]
fn a_sound_is_turned_over_with_the_transition_the_mix_plays() {
    let dir = scratch("follow");
    let none = json!({});
    let told = |to: &str| json!({"audioTransition": to});
    for (frames, before) in [(10, 5), (10, 0), (10, 10), (15, 4)] {
        let crossed = (vec![("crossfade", 50 - before, frames, before)], String::new());
        for (picture, sound) in [
            (with("dissolve", frames, before), none.clone()),
            (with("wipe", frames, before), none.clone()),
            (with("fade", frames, before), told("crossfade")),
            (none.clone(), with("dissolve", frames, before)),
        ] {
            assert_eq!(written(&pairs(&dir, picture.clone(), sound.clone())), crossed, "{picture} {sound}");
        }
        for (picture, sound) in [
            (with("fade", frames, before), none.clone()),
            (with("dissolve", frames, before), told("dip")),
            (none.clone(), with("fade", frames, before)),
        ] {
            let (all, lines) = written(&pairs(&dir, picture.clone(), sound.clone()));
            assert_eq!(all, [], "{picture} {sound}");
            assert!(lines.contains("(A1 at 10:00:02:00): its sound dips out and in again"), "{lines}");
        }
    }
    for style in ["dissolve", "fade"] {
        let cut = written(&pairs(&dir, with(style, 10, 5), told("cut")));
        assert_eq!(cut, (vec![], String::new()), "a cut is what it is");
    }
    // The curve comes along.
    let mut power = with("dissolve", 10, 5);
    power["transitionMatchName"] = json!("Constant Power");
    let (all, lines) = written(&pairs(&dir, power, none.clone()));
    assert_eq!((all.len(), lines.contains("constant-power crossfade")), (1, true), "{lines}");
    // With no sound before it, a dip is a fade in after the cut.
    for (picture, sound) in [(with("fade", 10, 4), none.clone()), (none.clone(), with("fade", 10, 4))] {
        let mut p = pairs(&dir, picture, sound);
        p["clips"].as_array_mut().unwrap().drain(..2);
        let (all, lines) = written(&p);
        assert_eq!(all, [("fade_in", 50, 6, 0)]);
        assert!(!lines.contains("dips"), "{lines}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn nested_and_camera_sound_is_turned_over_as_the_mix_plays_it() {
    let dir = scratch("follow-nested");
    // In a nested sequence the sound is parted from its picture when it is flattened.
    let nest = |picture: Json, sound: Json| {
        let mut p = pairs(&dir, picture, sound);
        let inner = p.clone();
        p["media"] = json!([{"id": "n", "name": "Scene", "type": "video", "duration": 4, "nestedProject": inner}]);
        p["clips"] = json!([clip("outer", "n", 0, 100, 0.0, -1, json!({}))]);
        written(&p)
    };
    assert_eq!(nest(with("dissolve", 10, 5), json!({})).0, [("crossfade", 45, 10, 5)]);
    assert_eq!(nest(with("dissolve", 10, 5), json!({"audioTransition": "cut"})), (vec![], String::new()));
    let (all, lines) = nest(with("fade", 10, 5), json!({}));
    assert!(all.is_empty() && lines.contains("its sound dips out and in again"), "{lines}");
    // A camera clip's own sound.
    let camera = |picture: Json| {
        let mut p = pairs(&dir, picture, json!({}));
        p["clips"].as_array_mut().unwrap().retain(|c| c["type"] == "video");
        for c in p["clips"].as_array_mut().unwrap() {
            c["embeddedAudio"] = json!(true);
        }
        written(&p)
    };
    assert_eq!(camera(with("dissolve", 10, 5)).0, [("crossfade", 45, 10, 5)]);
    let (all, lines) = camera(with("fade", 10, 5));
    assert!(all.is_empty() && lines.contains("(V1 at 10:00:02:00): its sound dips out"), "{lines}");
    for (to, want) in [("cut", vec![]), ("crossfade", vec![("crossfade", 45, 10, 5)])] {
        let mut told = with("fade", 10, 5);
        told["audioTransition"] = json!(to);
        assert_eq!(camera(told), (want, String::new()), "{to}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The report names the input colour of a source as the other interchange formats' do, once for
/// the source, and an input LUT as before.
#[test]
fn the_report_names_an_input_colour() {
    let dir = scratch("input-colour");
    let mut project = timeline(&dir);
    let video = |id: &str| json!({"id": id, "name": format!("{id}.mov"), "src": format!("{id}.mov"), "type": "video", "duration": 8, "timecode": "00:00:00:00"});
    project["media"].as_array_mut().unwrap().extend([video("log"), video("plain")]);
    for (id, media, start) in [("v1", "log", 0), ("v2", "log", 25), ("v3", "plain", 50)] {
        let shot = clip(id, media, start, 25, 0.0, 1, json!({"type": "video", "title": media}));
        project["clips"].as_array_mut().unwrap().push(shot);
    }
    let lines = |project: &Json| -> Vec<String> {
        let (_, plan) = turnover::linked(project, &export()).unwrap();
        turnover::report_text(&plan, &[]).lines().filter(|l| l.contains("input colour")).map(str::to_string).collect()
    };
    assert!(lines(&project).is_empty());
    let at = project["media"].as_array().unwrap().iter().position(|m| m["id"] == "log").unwrap();
    project["media"][at]["inputColor"] = json!({"space": "sony-slog3-cine", "detected": true});
    let said = lines(&project);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("input colour (Sony S-Log3 / S-Gamut3.Cine) of its source is not carried"), "{said:?}");
    std::fs::remove_dir_all(dir).ok();
}
