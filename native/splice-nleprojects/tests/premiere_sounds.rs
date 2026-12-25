//! What a save to Premiere writes for the sound of a transition: a linked sound comes in with
//! its picture's in Splice, and only with its own in Premiere. Read from the saved file itself
//! (its `AudioTransitionTrackItem`s), because Splice hides a missing one when it opens the file
//! again.

use std::io::Read as _;
use std::path::Path;

use serde_json::{Map, Value, json};
use splice_model::edit::Ids;
use splice_model::edit::ops::{Ctx, add_default_transition, split};
use splice_model::migrate::{ImportOptions, export_reference, import_reference};
use splice_model::schema::TrackRef;
use splice_model::{Time, ValidProject};
use splice_nleprojects::cli::Roots;
use splice_nleprojects::premiere::document::{Framing, compress};
use splice_nleprojects::premiere::{OpenOptions, mark_cuts, open_project, save_project};

const TICKS: i64 = 254_016_000_000;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(name)).expect("fixture")
}

fn open(bytes: &[u8], sequence: i64) -> Value {
    open_project(bytes, sequence, &OpenOptions::default()).expect("opens")
}

/// A picture and its linked sound from 0 s to about 5.9 s, by Adobe.
fn linked() -> Value {
    open(&fixture("13_track_mute.prproj"), 1)
}

/// One transition of a saved file, in ticks.
#[derive(Debug, Clone, PartialEq)]
struct Written {
    start: i64,
    end: i64,
    alignment: i64,
    name: String,
    outgoing: bool,
}

/// The transitions of `kind` ("Audio", "Video") in a saved file, by their place.
fn transitions(bytes: &[u8], kind: &str) -> Vec<Written> {
    let mut xml = String::new();
    flate2::read::GzDecoder::new(bytes).read_to_string(&mut xml).expect("a gzip of XML");
    let close = format!("</{kind}TransitionTrackItem>");
    let mut out: Vec<Written> = xml
        .split(&format!("<{kind}TransitionTrackItem ObjectID="))
        .skip(1)
        .map(|part| {
            let part = part.split(&close).next().unwrap();
            let get = |tag: &str| {
                let text = part.split_once(&format!("<{tag}>")).map(|(_, r)| r.split('<').next().unwrap());
                text.unwrap_or("0").to_owned()
            };
            Written {
                start: get("Start").parse().unwrap(),
                end: get("End").parse().unwrap(),
                alignment: get("Alignment").parse().unwrap(),
                name: get("MatchName"),
                outgoing: get("HasOutgoingClip") == "true",
            }
        })
        .collect();
    out.sort_by_key(|w| w.start);
    out
}

fn save(p: &Value) -> Vec<u8> {
    save_project(p, &Roots::default()).unwrap_or_else(|e| panic!("refused: {e}"))
}

fn refusal(p: &Value, roots: &Roots) -> String {
    let e = save_project(p, roots).expect_err("must be refused").message;
    for word in ["`", "not ported", "reference application", "audioTransition"] {
        assert!(!e.contains(word), "{word}: {e}");
    }
    e
}

fn model(p: &Value) -> ValidProject {
    import_reference(p, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

/// Frames of the fixture's 29.97 as seconds and as ticks.
fn seconds(frames: i64) -> f64 {
    frames as f64 * 1001.0 / 30000.0
}

fn ticks(frames: i64) -> i64 {
    frames * TICKS * 1001 / 30000
}

/// The linked clip cut at frame 90 as the razor cuts it, with `transition` on the new picture.
fn cut_with(transition: Value) -> Value {
    let p = linked();
    let m = model(&p);
    let id = m.clips[0].id.to_string();
    let time = m.frame_rate.frames(90);
    let ctx = Ctx { time, selected: Some(&id), linking: true, block: None };
    let mut out = export_reference(&split(&m, ctx, &mut Ids::counter("cut")).expect("cuts").expect("changes"));
    assert_eq!(out["clips"].as_array().unwrap().len(), 4, "both are cut");
    piece(&mut out, "video").extend(transition.as_object().unwrap().clone());
    out
}

/// The clip of `kind` Premiere does not have.
fn piece<'a>(p: &'a mut Value, kind: &str) -> &'a mut Map<String, Value> {
    let clips = p["clips"].as_array_mut().unwrap().iter_mut();
    let mut new = clips.filter(|c| c["type"] == kind && c.get("premiereIndex").is_none_or(Value::is_null));
    new.next().expect("a new clip").as_object_mut().unwrap()
}

fn with(transition: &str, frames: i64, before: i64) -> Value {
    json!({"transition": transition, "transitionDuration": seconds(frames), "transitionBefore": seconds(before)})
}

/// What the sound's track must hold for a transition of `frames` at frame `cut`.
fn crossfade(cut: i64, frames: i64, before: i64) -> Written {
    Written {
        start: ticks(cut - before),
        end: ticks(cut - before + frames),
        alignment: ticks(before),
        name: "Constant Gain".into(),
        outgoing: true,
    }
}

#[test]
fn ctrl_d_on_a_cut_linked_clip_writes_the_crossfade_of_its_sound() {
    // The edits themselves: the razor, then the default transition on the picture.
    let m = model(&cut_with(json!({})));
    let ctx = Ctx { time: Time::ZERO, selected: None, linking: true, block: None };
    let at = m.frame_rate.frames(90);
    let (next, _) = add_default_transition(&m, false, m.frame_rate.frames(30), TrackRef::video(1).unwrap(), at, ctx)
        .expect("room for it")
        .expect("changes");
    let p = export_reference(&next);
    let sounds: Vec<&Value> = p["clips"].as_array().unwrap().iter().filter(|c| c["type"] == "audio").collect();
    assert!(sounds.iter().all(|c| ["", "none"].contains(&c["transition"].as_str().unwrap_or(""))), "it only follows");
    let bytes = save(&p);
    assert_eq!(transitions(&bytes, "Audio"), [crossfade(90, 30, 15)]);
    assert_eq!(transitions(&bytes, "Video").len(), 1);
    // Saved again from what was opened, with nothing changed, it is the same one.
    assert_eq!(transitions(&save(&open(&bytes, 1)), "Audio"), [crossfade(90, 30, 15)]);
}

#[test]
fn a_followed_crossfade_keeps_its_length_and_place() {
    for style in ["dissolve", "wipe"] {
        for (frames, before) in [(30, 15), (31, 15), (24, 0), (24, 24), (20, 5)] {
            let bytes = save(&cut_with(with(style, frames, before)));
            assert_eq!(transitions(&bytes, "Audio"), [crossfade(90, frames, before)], "{style} {frames} {before}");
            // The same as the sound's own dissolve gets.
            let mut own = cut_with(json!({}));
            piece(&mut own, "audio").extend(with("dissolve", frames, before).as_object().unwrap().clone());
            assert_eq!(transitions(&save(&own), "Audio"), [crossfade(90, frames, before)], "{style}: its own");
        }
    }
    // A wipe of the sound's own is heard as a crossfade too.
    let mut own = cut_with(json!({}));
    piece(&mut own, "audio").extend(with("wipe", 30, 15).as_object().unwrap().clone());
    assert_eq!(transitions(&save(&own), "Audio"), [crossfade(90, 30, 15)]);
}

/// Half a second (what a sound set to Crossfade on a plain cut gets) is no whole number of frames
/// at 29.97 or 23.976: the nearest is written, not the one below.
#[test]
fn a_crossfade_between_two_frames_gets_the_nearest() {
    for (duration, before, whole) in
        [(0.5, 0.0, (15, 0)), (0.5, 0.25, (15, 7)), (1.0, 0.5, (30, 15)), (0.51, 0.0, (15, 0))]
    {
        let mut p = cut_with(json!({}));
        let set = json!({"audioTransition": "crossfade", "transitionDuration": duration, "transitionBefore": before});
        piece(&mut p, "audio").extend(set.as_object().unwrap().clone());
        let bytes = save(&p);
        assert_eq!(transitions(&bytes, "Audio"), [crossfade(90, whole.0, whole.1)], "{duration} {before}");
        assert_eq!(transitions(&save(&open(&bytes, 1)), "Audio"), [crossfade(90, whole.0, whole.1)], "saved again");
    }
    // Where the shots have no room for the nearest it is the one below, as before.
    let long = |frames: f64| {
        let mut p = cut_with(json!({}));
        let set =
            json!({"audioTransition": "crossfade", "transitionDuration": frames * seconds(1), "transitionBefore": 0});
        piece(&mut p, "audio").extend(set.as_object().unwrap().clone());
        save_project(&p, &Roots::default())
    };
    let most = (16..2000).take_while(|&n| long(n as f64).is_ok()).last().expect("some room");
    assert_eq!(transitions(&long(most as f64 + 0.6).unwrap(), "Audio"), [crossfade(90, most, 0)]);
    // Half-way between two frames: the one below, as the reference application has it.
    assert_eq!(transitions(&long(12.5).unwrap(), "Audio"), [crossfade(90, 12, 0)]);
    // As the inspector leaves it: nothing but the choice.
    let mut p = cut_with(json!({}));
    piece(&mut p, "audio").insert("audioTransition".into(), json!("crossfade"));
    assert_eq!(transitions(&save(&p), "Audio"), [crossfade(90, 15, 0)]);
}

#[test]
fn a_dip_of_the_sound_is_refused_with_the_way_out() {
    let dip = cut_with(with("fade", 30, 15));
    let set = |p: &Value, to: &str| {
        let mut p = p.clone();
        piece(&mut p, "audio").insert("audioTransition".into(), json!(to));
        p
    };
    let dissolve = cut_with(with("dissolve", 30, 15));
    let mut own = cut_with(json!({}));
    piece(&mut own, "audio").extend(with("fade", 30, 15).as_object().unwrap().clone());
    for p in [&dip, &set(&dissolve, "dip"), &own] {
        let e = refusal(p, &Roots::default());
        for needle in ["“Seq A” (A1 at 00:00:03;00)", "Sound transition", "to Cut or Crossfade"] {
            assert!(e.contains(needle), "{needle}: {e}");
        }
    }
    // Both ways out save, and hold what is then heard.
    for p in [&dip, &dissolve] {
        let bytes = save(&set(p, "cut"));
        assert_eq!(transitions(&bytes, "Audio"), [], "a cut");
        assert_eq!(transitions(&bytes, "Video").len(), 1, "the picture keeps its own");
        assert_eq!(transitions(&save(&set(p, "crossfade")), "Audio"), [crossfade(90, 30, 15)]);
    }
}

#[test]
fn a_sound_set_to_cut_loses_the_crossfade_premiere_had() {
    // A clip Premiere has, with the crossfade the first save wrote.
    let mut p = open(&save(&cut_with(with("dissolve", 30, 15))), 1);
    let sound = |p: &mut Value| -> usize {
        let clips = p["clips"].as_array().unwrap();
        clips.iter().position(|c| c["type"] == "audio" && c["transition"] == "dissolve").expect("its own dissolve")
    };
    let at = sound(&mut p);
    let mut cut = p.clone();
    cut["clips"][at]["audioTransition"] = json!("cut");
    assert_eq!(transitions(&save(&cut), "Audio"), []);
    let mut dip = p.clone();
    dip["clips"][at]["audioTransition"] = json!("dip");
    assert!(refusal(&dip, &Roots::default()).contains("Cut or Crossfade"));
    // Its own taken off: it follows the picture, which is the same crossfade.
    p["clips"][at]["transition"] = json!("none");
    assert_eq!(transitions(&save(&p), "Audio"), [crossfade(90, 30, 15)]);
}

#[test]
fn a_project_as_premiere_made_it_still_saves_as_it_is() {
    // A picture transition over a sound that cuts, which Premiere holds and Splice plays as a
    // crossfade: nothing changed there, nothing is written there.
    let mut made = cut_with(with("dissolve", 30, 15));
    piece(&mut made, "audio").insert("audioTransition".into(), json!("cut"));
    let opened = open(&save(&made), 1);
    assert!(opened["clips"].as_array().unwrap().iter().all(|c| c.get("audioTransition").is_none_or(Value::is_null)));
    let mut elsewhere = opened.clone();
    let first = elsewhere["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["type"] == "audio").unwrap();
    first["volume"] = json!(50);
    for p in [&opened, &elsewhere] {
        let bytes = save(p);
        assert_eq!((transitions(&bytes, "Audio").len(), transitions(&bytes, "Video").len()), (0, 1));
    }
    // The same with a dip, which would be refused as an edit.
    let mut dipped = cut_with(with("fade", 30, 15));
    piece(&mut dipped, "audio").insert("audioTransition".into(), json!("cut"));
    let opened = open(&save(&dipped), 1);
    assert_eq!(transitions(&save(&opened), "Audio"), []);
    // The picture's changed: now the sound is written as it is heard.
    let mut longer = open(&save(&made), 1);
    let clips = longer["clips"].as_array_mut().unwrap();
    let picture = clips.iter_mut().find(|c| c["transition"] == "dissolve").unwrap();
    picture.as_object_mut().unwrap().extend(with("dissolve", 40, 20).as_object().unwrap().clone());
    assert_eq!(transitions(&save(&longer), "Audio"), [crossfade(90, 40, 20)]);

    // Every project the tests have, untouched.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let mut seen = 0;
    for file in std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()) {
        if file.extension().is_none_or(|e| e != "prproj") {
            continue;
        }
        let bytes = std::fs::read(&file).unwrap();
        let sequences = open(&bytes, 0)["premiereSequences"].as_array().map_or(1, Vec::len).min(3);
        for sequence in 0..sequences as i64 {
            // (And as the application opens it.)
            let mut marked = open(&bytes, sequence);
            mark_cuts(&mut marked);
            for saved in [save(&open(&bytes, sequence)), save(&marked)] {
                for kind in ["Audio", "Video"] {
                    assert_eq!(transitions(&saved, kind), transitions(&bytes, kind), "{} {sequence}", file.display());
                }
            }
            seen += 1;
        }
    }
    assert!(seen > 40, "{seen}");
}

#[test]
fn pasted_linked_clips_write_the_crossfade_of_their_sound() {
    // Copies of the linked pair laid after it, trimmed so that there is footage to cross with.
    let mut p = linked();
    for c in p["clips"].as_array_mut().unwrap() {
        c["duration"] = json!(seconds(120));
    }
    let copies: Vec<Value> = p["clips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            let mut c = c.clone();
            let map = c.as_object_mut().unwrap();
            map.retain(|k, _| !k.starts_with("premiere"));
            map.insert("id".into(), json!(format!("copy-{}", map["id"].as_str().unwrap())));
            map.extend([
                ("start".to_owned(), json!(seconds(120))),
                ("in".to_owned(), json!(c_in(map) + seconds(40))),
                ("linkGroup".to_owned(), json!("copy")),
            ]);
            c
        })
        .collect();
    p["clips"].as_array_mut().unwrap().extend(copies);
    assert_eq!(transitions(&save(&p), "Audio"), []);
    piece(&mut p, "video").extend(with("dissolve", 30, 15).as_object().unwrap().clone());
    assert_eq!(transitions(&save(&p), "Audio"), [crossfade(120, 30, 15)]);
    piece(&mut p, "video").insert("transition".into(), json!("fade"));
    assert!(refusal(&p, &Roots::default()).contains("A1 at 00:00:04;00"));
    // Alone after a gap, a crossfade from before the cut has nothing to cross with.
    let mut alone = p.clone();
    for c in alone["clips"].as_array_mut().unwrap().iter_mut().filter(|c| c["linkGroup"] == "copy") {
        c["start"] = json!(seconds(150));
    }
    piece(&mut alone, "video").insert("transition".into(), json!("dissolve"));
    let e = refusal(&alone, &Roots::default());
    assert!(e.contains("no sound ends there") && e.contains("A1 at 00:00:05;00"), "{e}");
    piece(&mut alone, "video").insert("transitionBefore".into(), json!(0));
    let one_sided = Written { outgoing: false, ..crossfade(150, 30, 0) };
    assert_eq!(transitions(&save(&alone), "Audio"), [one_sided]);
}

fn c_in(c: &Map<String, Value>) -> f64 {
    c["in"].as_f64().unwrap()
}

/// A folder with 8 s of picture and sound, `camera.mov`.
fn camera_file(name: &str) -> std::path::PathBuf {
    let dir = splice_testmedia::scratch(name);
    let file = dir.join("camera.mov");
    splice_testmedia::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=blue:s=64x36:r=30000/1001:d=8",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=8",
        "-c:v",
        "prores_ks",
        "-profile:v",
        "0",
        "-c:a",
        "pcm_s16le",
        file.to_str().unwrap(),
    ]);
    dir
}

#[test]
fn a_placed_camera_clip_writes_the_transition_of_its_own_sound() {
    let dir = camera_file("premiere-camera-sound");
    let roots = Roots { media: Some(dir.clone()), assets: None };
    let camera = |id: &str, start: i64, length: i64, extra: Value| {
        let mut c = json!({"id": id, "type": "video", "mediaId": "camera", "track": 1, "start": seconds(start),
            "duration": seconds(length), "in": seconds(40), "transition": "none"});
        c.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        c
    };
    // In Premiere's project after its own clip, and in a new one.
    let base = |new: bool, clips: Vec<Value>| {
        let mut p =
            if new { json!({"name": "New", "fps": 30000.0 / 1001.0, "media": [], "clips": []}) } else { linked() };
        p["media"].as_array_mut().unwrap().push(json!({"id": "camera", "name": "camera.mov", "type": "video",
            "src": "/media/camera.mov", "duration": 8, "audioChannels": 1}));
        p["clips"].as_array_mut().unwrap().extend(clips);
        p
    };
    let saved = |p: &Value| save_project(p, &roots).unwrap_or_else(|e| panic!("refused: {e}"));
    for new in [false, true] {
        let pair = |extra: Value| base(new, vec![camera("a", 300, 60, json!({})), camera("b", 360, 60, extra)]);
        assert_eq!(transitions(&saved(&pair(json!({}))), "Audio"), []);
        for style in ["dissolve", "wipe"] {
            let bytes = saved(&pair(with(style, 30, 10)));
            assert_eq!(transitions(&bytes, "Audio"), [crossfade(360, 30, 10)], "{style}, new {new}");
        }
        let e = refusal(&pair(with("fade", 30, 15)), &roots);
        assert!(e.contains("(V1 at 00:00:12;00)") && e.contains("to Cut or Crossfade"), "{e}");
        let told = |style: &str, to: &str| {
            let mut t = with(style, 30, 15);
            t["audioTransition"] = json!(to);
            pair(t)
        };
        for style in ["dissolve", "fade"] {
            let cut = saved(&told(style, "cut"));
            assert_eq!((transitions(&cut, "Audio").len(), transitions(&cut, "Video").len()), (0, 1), "{style}");
            assert_eq!(transitions(&saved(&told(style, "crossfade")), "Audio"), [crossfade(360, 30, 15)], "{style}");
            assert!(refusal(&told(style, "dip"), &roots).contains("to Cut or Crossfade"));
        }
        // With nothing before it: a fade in from the cut, never one from before it.
        let alone = |extra: Value| base(new, vec![camera("b", 360, 60, extra)]);
        for style in ["dissolve", "fade"] {
            let one_sided = Written { outgoing: false, ..crossfade(360, 30, 0) };
            assert_eq!(transitions(&saved(&alone(with(style, 30, 0))), "Audio"), [one_sided], "{style}");
        }
        assert!(refusal(&alone(with("dissolve", 30, 15)), &roots).contains("no sound ends there"));
        let bytes = saved(&alone(with("fade", 30, 10)));
        assert_eq!(transitions(&bytes, "Audio"), [Written { outgoing: false, ..crossfade(360, 20, 0) }]);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_dip_no_sound_leads_up_to_saves_as_a_fade_in() {
    // The film's first clip up from black, and the same clip after a gap: at its cut, and centred
    // on it (half of that is before the sound, where there is none to dip).
    for start in [0, 45] {
        let film = |picture: Value, sound: Value| {
            let mut p = linked();
            for c in p["clips"].as_array_mut().unwrap() {
                let extra = if c["type"] == "video" { &picture } else { &sound };
                c.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
                c["start"] = json!(seconds(start));
            }
            p
        };
        for (frames, before) in [(30, 0), (30, 10)] {
            let dip = with("fade", frames, before);
            let own = film(json!({}), dip.clone());
            let told = film(with("fade", frames, before), json!({"audioTransition": "dip"}));
            for p in [film(dip.clone(), json!({})), own, told] {
                let faded = Written { outgoing: false, ..crossfade(start, frames - before, 0) };
                assert_eq!(transitions(&save(&p), "Audio"), [faded], "at {start}: {frames} {before}");
            }
        }
    }
}

#[test]
fn a_followed_crossfade_keeps_its_curve() {
    // Constant power is 3 dB louder in the middle than constant gain.
    for (name, given) in
        [("Constant Power", "Constant Power"), ("Constant Gain", "Constant Gain"), ("", "Constant Gain")]
    {
        let mut picture = with("dissolve", 30, 15);
        picture["transitionMatchName"] = json!(name);
        let want = Written { name: given.into(), ..crossfade(90, 30, 15) };
        assert_eq!(transitions(&save(&cut_with(picture)), "Audio"), [want], "{name}");
    }
}

#[test]
fn a_camera_sound_before_a_dip_is_never_crossfaded_with_what_dips() {
    // A camera clip put before Premiere's own linked pair, whose sound dips in at the cut.
    let dir = camera_file("premiere-camera-before-dip");
    let roots = Roots { media: Some(dir.clone()), assets: None };
    let film = |picture: Value, sound: Value| {
        let mut p = linked();
        for c in p["clips"].as_array_mut().unwrap() {
            let extra = if c["type"] == "video" { &picture } else { &sound };
            c.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            c["start"] = json!(seconds(60));
            c["duration"] = json!(seconds(60));
            c["in"] = json!(seconds(40));
        }
        p["media"].as_array_mut().unwrap().push(json!({"id": "camera", "name": "camera.mov", "type": "video",
            "src": "/media/camera.mov", "duration": 8, "audioChannels": 1}));
        p["clips"].as_array_mut().unwrap().push(json!({"id": "a", "type": "video", "mediaId": "camera", "track": 1,
            "start": 0, "duration": seconds(60), "in": seconds(40), "transition": "none"}));
        p
    };
    let dip = with("fade", 24, 12);
    let told = |to: &str| json!({"audioTransition": to});
    for p in [film(dip.clone(), json!({})), film(json!({}), dip.clone()), film(with("dissolve", 24, 12), told("dip"))] {
        let e = refusal(&p, &roots);
        assert!(e.contains("(A1 at 00:00:02;00)") && e.contains("to Cut or Crossfade"), "{e}");
    }
    // The way out it names. The camera sound still goes out with the dip of the picture: it fades
    // over the 12 frames before the cut.
    let saved = save_project(&film(dip, told("cut")), &roots).unwrap_or_else(|e| panic!("refused: {e}"));
    assert_eq!(transitions(&saved, "Audio"), []);
    let opened = open(&saved, 1);
    let mut sounds = opened["clips"].as_array().unwrap().iter().filter(|c| c["type"] == "audio");
    let first = sounds.find(|c| c["start"] == json!(0.0) || c["start"] == json!(0)).expect("the camera sound");
    assert!((first["fadeOut"].as_f64().unwrap() - seconds(12)).abs() < 1e-3, "{first}");
    assert!((first["duration"].as_f64().unwrap() - seconds(60)).abs() < 1e-3, "{first}");
    // It cannot run on past the end of its file.
    let mut short = film(with("dissolve", 24, 12), told("cut"));
    let at = |p: &Value, frames: i64| {
        let mut p = p.clone();
        p["clips"].as_array_mut().unwrap().last_mut().unwrap()["in"] = json!(8.0 - seconds(60 + frames));
        p
    };
    save_project(&at(&short, 13), &roots).unwrap_or_else(|e| panic!("refused: {e}"));
    short = at(&short, 6);
    assert!(refusal(&short, &roots).contains("more source footage"));
    // Sounds that fade in there on every track leave none for it.
    let mut full = film(json!({}), with("dissolve", 24, 0));
    let clips = full["clips"].as_array_mut().unwrap();
    let sound = clips.iter().find(|c| c["type"] == "audio").unwrap().clone();
    for track in 2..=3 {
        let mut c = sound.clone();
        c.as_object_mut().unwrap().retain(|k, _| !k.starts_with("premiere") && k != "linkGroup");
        c["id"] = json!(format!("on {track}"));
        c["track"] = json!(-track);
        clips.push(c);
    }
    let e = refusal(&full, &roots);
    assert!(e.contains("no other audio track is free") && e.contains("(V1 at 00:00:00;00)"), "{e}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A new film at 25 fps of `clips` (seconds in frames), with the camera file.
fn film(clips: Vec<Value>) -> Value {
    let mut clips = clips;
    for (n, c) in clips.iter_mut().enumerate() {
        c["id"] = json!(format!("c{n}"));
        for key in ["start", "duration", "in", "transitionDuration", "transitionBefore", "fadeIn", "fadeOut"] {
            if let Some(frames) = c.get(key).and_then(Value::as_f64) {
                c[key] = json!(frames / 25.0);
            }
        }
    }
    json!({"name": "Film", "fps": 25, "clips": clips, "media": [{"id": "camera", "name": "camera.mov",
        "type": "video", "src": "/media/camera.mov", "duration": 8, "audioChannels": 1}]})
}

/// A camera shot of `film`, as changed by `extra`.
fn shot(track: i64, start: i64, length: i64, extra: Value) -> Value {
    let mut c = json!({"type": "video", "mediaId": "camera", "track": track, "start": start, "duration": length,
        "in": 30, "transition": "none"});
    c.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    c
}

/// A shot without sound that a dissolve of 24 frames, half of them before the cut, brings in.
fn silent(start: i64) -> Value {
    shot(
        1,
        start,
        50,
        json!({"in": 35, "embeddedAudio": false, "transition": "dissolve", "transitionDuration": 24,
        "transitionBefore": 12}),
    )
}

/// The sound clips of a saved file: track, first frame, length and In point in frames, fade out.
fn sounds(bytes: &[u8]) -> Vec<(i64, i64, i64, i64, i64)> {
    let opened = open(bytes, 0);
    let frames = |c: &Value, key: &str| (c[key].as_f64().unwrap_or(0.0) * 25.0).round() as i64;
    let sounds = opened["clips"].as_array().unwrap().iter().filter(|c| c["type"] == "audio");
    let mut all: Vec<_> = sounds
        .map(|c| {
            (
                c["track"].as_i64().unwrap(),
                frames(c, "start"),
                frames(c, "duration"),
                frames(c, "in"),
                frames(c, "fadeOut"),
            )
        })
        .collect();
    all.sort_by_key(|c| (c.1, c.0));
    all
}

#[test]
fn a_camera_sound_that_runs_on_reads_its_own_speed_and_holds_its_track() {
    let dir = camera_file("premiere-run-on");
    let roots = Roots { media: Some(dir.clone()), assets: None };
    let save = |p: &Value| save_project(p, &roots).unwrap_or_else(|e| panic!("refused: {e}"));
    for speed in [0.5, 1.0, 2.0] {
        // (The file's own source points are those of the source times the speed.)
        let bytes = save(&film(vec![shot(1, 7, 50, json!({"speed": speed})), silent(57)]));
        assert_eq!(sounds(&bytes), [(-1, 7, 62, 30, 24)], "{speed}: 12 frames on, under the dissolve");
        // Splice takes the length and the speed from elsewhere; Premiere also has the Out point.
        let mut xml = String::new();
        flate2::read::GzDecoder::new(&bytes[..]).read_to_string(&mut xml).unwrap();
        let out = |frames: f64| format!("<OutPoint>{}</OutPoint>", (frames * TICKS as f64 / 25.0).round() as i64);
        assert_eq!(xml.matches(&out((30.0 + 62.0 * speed) * speed)).count(), 1, "{speed}: the sound");
        assert_eq!(xml.matches(&out((30.0 + 50.0 * speed) * speed)).count(), 1, "{speed}: the picture");
    }
    // Another camera shot, above, that starts while the first one's sound is still running on.
    let bytes = save(&film(vec![shot(1, 7, 50, json!({})), silent(57), shot(2, 63, 40, json!({}))]));
    assert_eq!(sounds(&bytes), [(-1, 7, 62, 30, 24), (-2, 63, 40, 30, 0)]);
    // And one that starts as it ends.
    let bytes = save(&film(vec![shot(1, 7, 50, json!({})), silent(57), shot(2, 69, 40, json!({}))]));
    assert_eq!(sounds(&bytes), [(-1, 7, 62, 30, 24), (-1, 69, 40, 30, 0)]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn what_is_in_the_way_of_a_fade_under_the_next_shot_is_named_and_can_be_taken_away() {
    let dir = camera_file("premiere-in-the-way");
    let roots = Roots { media: Some(dir.clone()), assets: None };
    let points = json!({"volume": [{"time": 0, "value": 100}, {"time": 1, "value": 40}]});
    for (extra, says, back) in [
        (
            json!({"fadeOut": 10}),
            "with its own fade out in the way. To save, take its own fade out away, or",
            json!({"fadeOut": 0}),
        ),
        (json!({"fadeIn": 45}), "with its fade in in the way. To save, shorten its fade in, or", json!({"fadeIn": 30})),
        (
            json!({"keyframes": points}),
            "with its volume keyframes in the way. To save, take its volume keyframes away, or",
            json!({"keyframes": {}}),
        ),
        (json!({"reverse": true}), "with Reverse in the way. To save, turn Reverse off, or", json!({"reverse": false})),
        (
            json!({"fadeOut": 10, "reverse": true}),
            "with its own fade out and Reverse in the way. To save, take its own fade out away and turn Reverse off, or",
            json!({"fadeOut": 0, "reverse": false}),
        ),
    ] {
        let p = |extra: &Value, next: Value| film(vec![shot(1, 7, 50, extra.clone()), next]);
        let e = refusal(&p(&extra, silent(57)), &roots);
        assert!(e.contains(says) && e.contains("(V1 at 00:00:00:07)"), "{e}");
        assert!(e.ends_with("remove the transition after it.") && !e.contains("Automatic"), "{e}");
        let mut other = silent(57);
        other["transition"] = json!("none");
        for p in [p(&back, silent(57)), p(&extra, other)] {
            save_project(&p, &roots).unwrap_or_else(|e| panic!("{says}: refused still: {e}"));
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A sound clip of `film`.
fn sound(track: i64, start: i64, length: i64) -> Value {
    shot(-track, start, length, json!({"type": "audio", "in": 0}))
}

#[test]
fn a_camera_sound_without_a_track_is_refused_by_name_with_a_way_out() {
    let dir = camera_file("premiere-no-track");
    let roots = Roots { media: Some(dir.clone()), assets: None };
    let save = |p: &Value| save_project(p, &roots).unwrap_or_else(|e| panic!("refused: {e}"));
    let tracks = (1..=9).take_while(|&n| save_project(&film(vec![sound(n, 0, 10)]), &roots).is_ok()).count() as i64;
    let dissolve = json!({"transition": "dissolve", "transitionDuration": 24, "transitionBefore": 12, "in": 40});
    let pair = |extra: Value, others: Vec<Value>| {
        let mut second = shot(1, 57, 50, dissolve.clone());
        second.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        film([vec![shot(1, 7, 50, json!({})), second], others].concat())
    };
    // By one frame on the first shot's track: a true overlap, though the other tracks are free.
    let e = refusal(&pair(json!({}), vec![sound(1, 106, 20)]), &roots);
    assert!(e.contains("(V1 at 00:00:02:07) crossfades with the shot before it"), "{e}");
    assert!(
        e.contains("Move that sound to another track, or set its Sound transition in the inspector to Cut."),
        "{e}"
    );
    save(&pair(json!({}), vec![sound(1, 107, 20)]));
    let moved = save(&pair(json!({}), vec![sound(2, 106, 20)]));
    assert_eq!(transitions(&moved, "Audio").len(), 1);
    let cut = save(&pair(json!({"audioTransition": "cut"}), vec![sound(1, 106, 20)]));
    assert_eq!(transitions(&cut, "Audio"), []);
    // On every track, for the first shot, and for the sound that runs on.
    let all = |start: i64| (1..=tracks).map(|n| sound(n, start, 20)).collect::<Vec<_>>();
    let e = refusal(&film([vec![shot(1, 7, 50, json!({}))], all(56)].concat()), &roots);
    assert!(e.contains("(V1 at 00:00:00:07) needs an audio track") && e.contains("Move or delete a sound clip"), "{e}");
    save(&film([vec![shot(1, 7, 50, json!({}))], all(57)].concat()));
    save(&film([vec![shot(1, 7, 50, json!({}))], all(56)[1..].to_vec()].concat()));
    let e = refusal(&film([vec![shot(1, 7, 50, json!({})), silent(57)], all(68)].concat()), &roots);
    assert!(e.contains("with another sound on every audio track in the way. To save, move or delete a sound"), "{e}");
    save(&film([vec![shot(1, 7, 50, json!({})), silent(57)], all(68)[1..].to_vec()].concat()));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn all_clips_that_are_refused_are_in_one_message() {
    let dir = camera_file("premiere-all-refused");
    let roots = Roots { media: Some(dir.clone()), assets: None };
    // `dips` camera shots in a row that dip, then a faded one before a silent shot, and one boosted.
    let p = |dips: i64| {
        let dip = json!({"transition": "fade", "transitionDuration": 12, "transitionBefore": 6});
        let mut clips = vec![shot(1, 0, 50, json!({"audioFx": {"boost": 6}}))];
        clips.extend((1..=dips).map(|n| shot(1, n * 50, 50, dip.clone())));
        let at = dips * 50 + 50;
        clips.extend([shot(1, at, 50, json!({"fadeOut": 10})), silent(at + 50)]);
        film(clips)
    };
    let e = refusal(&p(3), &roots);
    let lines: Vec<&str> = e.lines().collect();
    assert_eq!(lines.len(), 3, "{e}");
    assert!(lines[0].contains("(V1 at 00:00:00:00): Boost cannot be saved"), "{e}");
    assert!(lines[1].starts_with("The sounds of “camera.mov” (V1 at 00:00:02:00), “"), "{e}");
    assert!(
        lines[1].contains("and “camera.mov” (V1 at 00:00:06:00) dip out") && lines[1].matches("V1 at").count() == 3,
        "{e}"
    );
    assert!(lines[1].contains("Set their Sound transition"), "{e}");
    assert!(lines[2].contains("(V1 at 00:00:08:00) fades out under the next shot"), "{e}");
    // A shot dissolved from a refused one is not blamed for the sound that is missing before it.
    let mut after = film(vec![
        shot(1, 0, 50, json!({})),
        shot(1, 50, 50, json!({"transition": "fade", "transitionDuration": 12, "transitionBefore": 6})),
        shot(1, 100, 50, json!({"transition": "dissolve", "transitionDuration": 12, "transitionBefore": 6})),
    ]);
    let e = refusal(&after, &roots);
    assert!(e.contains("(V1 at 00:00:02:00) dips out") && e.matches("V1 at").count() == 1, "{e}");
    after["clips"][1]["audioTransition"] = json!("crossfade");
    save_project(&after, &roots).unwrap_or_else(|e| panic!("refused: {e}"));
    let e = refusal(&p(30), &roots);
    assert_eq!((e.matches(" at 00:").count(), e.lines().last()), (10, Some("There are 22 more.")), "{e}");
    assert_eq!(refusal(&p(9), &roots).lines().last(), Some("There is 1 more."));
    // Every clip with a setting that is not written, the same one or another.
    let boost = || json!({"audioFx": {"boost": 6}});
    let extras = [boost(), json!({}), boost(), json!({"stabilize": {"strength": 40}}), boost()];
    let e = refusal(&film((0..).zip(extras).map(|(n, extra)| shot(1, n * 50, 50, extra)).collect()), &roots);
    let lines: Vec<&str> = e.lines().collect();
    let at = |s: i64| format!("“camera.mov” (V1 at 00:00:0{s}:00)");
    assert!(lines[0].starts_with(&format!("{}, {} and {}: Boost cannot be saved", at(0), at(4), at(8))), "{e}");
    assert!(lines.len() == 2 && lines[1].starts_with(&format!("{}: ", at(6))), "{e}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_refused_camera_clip_hides_nothing_on_other_tracks() {
    let dir = camera_file("premiere-other-tracks");
    let roots = Roots { media: Some(dir.clone()), assets: None };
    let blend = |style: &str| json!({"transition": style, "transitionDuration": 12, "transitionBefore": 6, "in": 40});
    // The first shot on V1 is refused for its own fade out; at the cut after it a picture on V2 and
    // a sound on A2 come in with what cannot be written either, the one for want of footage.
    let quiet = |start: i64, extra: Value| {
        let mut c = shot(2, start, 50, json!({"embeddedAudio": false}));
        c.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        c
    };
    let clips = |fade: i64, from: i64| {
        let mut on_two = quiet(50, blend("dissolve"));
        on_two["in"] = json!(from);
        let mut on_one = quiet(50, blend("dissolve"));
        on_one["track"] = json!(1);
        let mut alone = sound(2, 50, 50);
        alone.as_object_mut().unwrap().extend(blend("dissolve").as_object().unwrap().clone());
        // (Not the picture's: that one the first shot's sound could be crossfaded with.)
        alone["transitionDuration"] = json!(20);
        vec![shot(1, 0, 50, json!({"fadeOut": fade})), on_one, quiet(0, json!({})), on_two, alone]
    };
    let e = refusal(&film(clips(10, 0)), &roots);
    assert!(e.contains("(V1 at 00:00:00:00) fades out under the next shot"), "{e}");
    assert!(e.contains("The transition into “camera.mov” (V2 at 00:00:02:00) cannot be written: trim"), "{e}");
    assert!(e.contains("The sound of “camera.mov” (A2 at 00:00:02:00) fades in from before the cut"), "{e}");
    assert_eq!(e.lines().count(), 3, "nothing on V1, which only lacks the refused shot: {e}");
    // Followed, it saves.
    let mut p = clips(0, 40);
    p[4]["audioTransition"] = json!("cut");
    save_project(&film(p), &roots).unwrap_or_else(|e| panic!("refused: {e}"));
    // A sound that the refused shot's would be crossfaded with is not blamed for the want of it.
    let mut next = shot(1, 100, 50, blend("dissolve"));
    next["embeddedAudio"] = json!(false);
    let mut with_it = sound(2, 100, 50);
    with_it.as_object_mut().unwrap().extend(blend("dissolve").as_object().unwrap().clone());
    let p = |style: &str| {
        film(vec![shot(1, 0, 50, json!({})), shot(1, 50, 50, blend(style)), next.clone(), with_it.clone()])
    };
    let e = refusal(&p("fade"), &roots);
    assert!(e.contains("(V1 at 00:00:02:00) dips out") && e.lines().count() == 1, "{e}");
    let mut p = p("fade");
    p["clips"][1]["audioTransition"] = json!("cut");
    let bytes = save_project(&p, &roots).unwrap_or_else(|e| panic!("refused: {e}"));
    assert_eq!(transitions(&bytes, "Audio").len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_sound_right_after_a_faded_one_is_named_and_can_be_told_to_cut() {
    let dir = camera_file("premiere-told-to-cut");
    let roots = Roots { media: Some(dir.clone()), assets: None };
    let mix = |style: &str| json!({"transition": style, "transitionDuration": 12, "transitionBefore": 6, "in": 40});
    // Two shots dissolved, so on one sound track, and a third that dips in with its linked sound
    // told to crossfade. The one sound clip of the film is on that track.
    let linked = |mut c: Value, extra: Value| {
        c["linkGroup"] = json!("third");
        c.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        c
    };
    let p = |told: &str| {
        let mut picture = linked(shot(1, 100, 50, json!({"embeddedAudio": false})), mix("fade"));
        picture["linkGroup"] = json!("third");
        let sound = linked(sound(1, 100, 50), json!({"audioTransition": told, "in": 40}));
        film(vec![shot(1, 0, 50, json!({})), shot(1, 50, 50, mix("dissolve")), picture, sound])
    };
    let e = refusal(&p("crossfade"), &roots);
    assert!(e.starts_with("The sound of “camera.mov” (V1 at 00:00:02:00) fades out under the next shot."), "{e}");
    assert!(e.contains("set the Sound transition of “camera.mov” (A1 at 00:00:04:00) to Cut, or remove"), "{e}");
    assert!(!e.contains("another sound") && !e.contains("every audio track"), "{e}");
    let bytes = save_project(&p("cut"), &roots).unwrap_or_else(|e| panic!("refused: {e}"));
    assert_eq!(transitions(&bytes, "Audio").len(), 1, "that of the first two");
    // Under a dissolve into a shot without sound the second runs on into what lies on that track.
    let on = |track: i64, extra: Value| {
        let mut next = silent(100);
        next.as_object_mut().unwrap().extend(mix("dissolve").as_object().unwrap().clone());
        let mut other = sound(track, 102, 50);
        other.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        film(vec![shot(1, 0, 50, json!({})), shot(1, 50, 50, mix("dissolve")), next, other])
    };
    let e = refusal(&on(1, json!({})), &roots);
    assert!(e.contains("not with another sound on the audio track of the shot before it in the way"), "{e}");
    assert!(e.contains("To save, move or delete that sound, or remove"), "{e}");
    save_project(&on(2, json!({})), &roots).unwrap_or_else(|e| panic!("refused: {e}"));
    // Also when that sound comes in with a transition of its own: told to cut it would still be there.
    let own = json!({"transition": "dissolve", "transitionDuration": 8, "transitionBefore": 0, "in": 40, "start": 100});
    let e = refusal(&on(1, own.clone()), &roots);
    assert!(e.contains("another sound on the audio track of the shot before it") && !e.contains("to Cut"), "{e}");
    save_project(&on(2, own), &roots).unwrap_or_else(|e| panic!("refused: {e}"));
    // And where the picture cuts, a sound that crossfades by itself.
    let own = |told: &str| {
        let mut other = sound(1, 100, 50);
        other.as_object_mut().unwrap().extend(mix("dissolve").as_object().unwrap().clone());
        other["audioTransition"] = json!(told);
        film(vec![shot(1, 0, 50, json!({})), shot(1, 50, 50, mix("dissolve")), other])
    };
    let e = refusal(&own("auto"), &roots);
    assert!(e.contains("(V1 at 00:00:02:00) cuts out where another sound fades in"), "{e}");
    assert!(e.contains("the shot before it on that track") && !e.contains("no other audio track"), "{e}");
    assert!(e.contains("Set the Sound transition of “camera.mov” (A1 at 00:00:04:00) to Cut."), "{e}");
    save_project(&own("cut"), &roots).unwrap_or_else(|e| panic!("refused: {e}"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn several_clips_refused_for_one_reason_agree_in_number() {
    let dir = camera_file("premiere-number");
    let roots = Roots { media: Some(dir.clone()), assets: None };
    let faded = json!({"fadeOut": 10, "fadeIn": 45});
    let clips = |n: i64| (0..n).flat_map(|n| [shot(1, n * 100, 50, faded.clone()), silent(n * 100 + 50)]).collect();
    let one = refusal(&film(clips(1)), &roots);
    assert!(
        one.contains(
            ") fades out under the next shot. Premiere can only be given that as a fade out of its own, not with its own \
             fade out and its fade in in the way. To save, take its own fade out away and shorten its fade in, or remove \
             the transition after it."
        ),
        "{one}"
    );
    let two = refusal(&film(clips(2)), &roots);
    assert!(two.starts_with("The sounds of “camera.mov”") && two.lines().count() == 1, "{two}");
    assert!(
        two.contains(
            ") fade out under the next shots. Premiere can only be given that as a fade out of their own, not with their \
             own fade outs and their fade ins in the way. To save, take their own fade outs away and shorten their fade \
             ins, or remove the transitions after them."
        ),
        "{two}"
    );
    // A name too long for a message says that it is cut.
    for (length, shown) in [(60, "é".repeat(60)), (61, format!("{}…", "é".repeat(60)))] {
        let mut p = film(clips(1));
        p["media"][0]["name"] = json!("é".repeat(length));
        assert!(refusal(&p, &roots).contains(&format!("“{shown}” (V1")), "{length}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn shots_meet_on_one_tick_hours_into_a_film() {
    let dir = camera_file("premiere-hours");
    let roots = Roots { media: Some(dir.clone()), assets: None };
    let fps = 24000.0 / 1001.0;
    let dissolve = json!({"transition": "dissolve", "transitionDuration": 24, "transitionBefore": 12, "in": 40});
    for hour in 0..24 {
        // Many cuts in one film: ten shots, each dissolved into the next.
        let first = hour * 86_400 + 17 * hour + 3;
        let mut p = film((0..10).map(|n| shot(1, first + n * 41, 41, dissolve.clone())).collect());
        p["fps"] = json!(fps);
        for c in p["clips"].as_array_mut().unwrap() {
            for key in ["start", "duration", "in", "transitionDuration", "transitionBefore"] {
                c[key] = json!((c[key].as_f64().unwrap() * 25.0).round() / fps);
            }
        }
        p["clips"][0]["transition"] = json!("none");
        let bytes = save_project(&p, &roots).unwrap_or_else(|e| panic!("hour {hour}: {e}"));
        for kind in ["Audio", "Video"] {
            let made = transitions(&bytes, kind);
            assert_eq!(made.len(), 9, "hour {hour}");
            assert!(made.iter().all(|t| t.outgoing && t.start % 10_594_584_000 == 0), "hour {hour}: {made:?}");
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_sound_that_cuts_under_its_picture_is_still_a_cut_when_opened_again() {
    let told = |to: Option<&str>| {
        let mut p = cut_with(with("dissolve", 30, 15));
        if let Some(to) = to {
            piece(&mut p, "audio").insert("audioTransition".into(), json!(to));
        }
        let mut opened = open(&save(&p), 1);
        mark_cuts(&mut opened);
        opened
    };
    let marks = |p: &Value| p["clips"].as_array().unwrap().iter().filter(|c| c["audioTransition"] == "cut").count();
    let cut = told(Some("cut"));
    let heard = splice_audio::follow::sounds_in(cut["clips"].as_array().unwrap(), 30000.0 / 1001.0);
    assert!(marks(&cut) == 1 && heard.iter().flatten().count() == 1, "only the picture's: {heard:?}");
    // The picture's transition changed: the sound cuts still, and its crossfade is written if asked for.
    let mut longer = cut.clone();
    let clips = longer["clips"].as_array_mut().unwrap();
    let picture = clips.iter_mut().find(|c| c["transition"] == "dissolve").unwrap();
    picture.as_object_mut().unwrap().extend(with("dissolve", 40, 20).as_object().unwrap().clone());
    assert_eq!(transitions(&save(&longer), "Audio"), []);
    let clips = longer["clips"].as_array_mut().unwrap();
    clips.iter_mut().find(|c| c["audioTransition"] == "cut").unwrap()["audioTransition"] = json!("auto");
    assert_eq!(transitions(&save(&longer), "Audio"), [crossfade(90, 40, 20)]);
    // One with a crossfade of its own is left alone; one in a nested sequence is marked there.
    assert_eq!(marks(&told(None)), 0);
    let mut inner = cut;
    inner["clips"].as_array_mut().unwrap().iter_mut().for_each(|c| c["audioTransition"] = Value::Null);
    let mut outer = json!({"fps": 25, "clips": [], "media": [{"id": "n", "nestedProject": inner}]});
    mark_cuts(&mut outer);
    assert_eq!(marks(&outer["media"][0]["nestedProject"]), 1);
}

#[test]
fn a_transition_only_premiere_knows_is_refused_when_it_is_changed_a_little() {
    let made = save(&cut_with(with("dissolve", 30, 15)));
    let mut xml = String::new();
    flate2::read::GzDecoder::new(&made[..]).read_to_string(&mut xml).unwrap();
    let p = open(
        &compress(xml.replace("Constant Gain", "Exponential Fade").as_bytes(), Some(&Framing::default_header())),
        1,
    );
    let at = p["clips"].as_array().unwrap().iter().position(|c| c["type"] == "audio" && c["transition"] == "native");
    let at = at.expect("the sound with it");
    for key in ["transitionDuration", "transitionBefore"] {
        let by = |seconds: f64| {
            let mut p = p.clone();
            p["clips"][at][key] = json!(p["clips"][at][key].as_f64().unwrap() + seconds);
            p
        };
        // (To the last bit is no change: the application holds times in a unit of its own.)
        assert_eq!(transitions(&save(&by(1e-9)), "Audio").len(), 1);
        for seconds in [5e-6, 0.001, seconds(1), 0.09, -0.09] {
            let e = refusal(&by(seconds), &Roots::default());
            assert!(e.contains("transition of Premiere's own"), "{key} by {seconds}: {e}");
        }
    }
}
