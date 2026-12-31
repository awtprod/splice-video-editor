//! What a save back to Premiere does with every setting a clip can hold: it is written and
//! reads back, or the save is refused naming it, for a clip Premiere has and for one it does
//! not (placed, pasted, or the new piece of a cut one).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use splice_model::edit::Ids;
use splice_model::edit::ops::{Ctx, split};
use splice_model::migrate::{ImportOptions, clip_json, export_reference, import_reference};
use splice_model::schema::*;
use splice_model::secondary::Secondary;
use splice_model::{Time, ValidProject};
use splice_nleprojects::cli::Roots;
use splice_nleprojects::premiere::{OpenOptions, open_project, save_project};

/// A picture (`clips[0]`, 0 s to about 5 s) and a tone (`clips[1]`, on A1 after it), by Adobe.
fn original() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/13_track_mute.prproj");
    open(&std::fs::read(path).expect("fixture"))
}

fn open(bytes: &[u8]) -> Value {
    open_project(bytes, 0, &OpenOptions::default()).expect("opens")
}

fn save(p: &Value) -> Result<Value, String> {
    save_project(p, &Roots::default()).map(|b| open(&b)).map_err(|e| e.message)
}

fn refused(p: &Value, needle: &str) {
    let e = save(p).expect_err(&format!("must be refused: {needle}"));
    assert!(e.contains(needle), "{e}");
    in_words(&e, "");
}

/// A refusal speaks of what is on screen: no field names (`setting` is the one under test), and
/// nothing the user does not have.
fn in_words(e: &str, setting: &str) {
    let field = setting.rsplit('.').next().unwrap().chars().any(char::is_uppercase).then_some(setting);
    for word in
        ["`", "not ported", "reference application", "audioFx", "channelMap", "audioTransition"].iter().chain(&field)
    {
        assert!(!e.contains(word), "{word}: {e}");
    }
}

fn model(p: &Value) -> ValidProject {
    import_reference(p, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

fn t(seconds: f64) -> Time {
    Time::from_secs_f64(seconds).expect("finite")
}

/// `p` with the clip at `at` cut at `cut` seconds, as the razor cuts it.
fn razored(p: &Value, at: usize, cut: f64) -> Value {
    let project = model(p);
    let id = project.clips[at].id.to_string();
    let time = project.frame_rate.snap(t(cut));
    let ctx = Ctx { time, selected: Some(&id), linking: false, block: None };
    let next = split(&project, ctx, &mut Ids::counter("cut")).expect("cuts").expect("changes");
    let cut = export_reference(&next);
    let new: Vec<&Value> =
        cut["clips"].as_array().unwrap().iter().filter(|c| c.get("premiereIndex").is_none_or(Value::is_null)).collect();
    assert_eq!(new.len(), 1, "one piece Premiere does not have");
    cut
}

fn new_clip(p: &mut Value) -> &mut Map<String, Value> {
    p["clips"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|c| c.get("premiereIndex").is_none_or(Value::is_null))
        .expect("a clip Premiere does not have")
        .as_object_mut()
        .unwrap()
}

fn sound(v: Value) -> Option<splice_model::schema::Dynamics> {
    serde_json::from_value(v).ok()
}

/// A clip with every field set, away from its default. Deliberately without `..`: a field added
/// to the schema stops this compiling until it has a value here, and the test below then
/// checks that Premiere gets it or the save says that it does not.
fn every_field() -> Clip {
    let key = |time: f64, value: f64| Keyframe {
        time: t(time),
        value,
        interp: None,
        in_handle: None,
        out_handle: None,
        ease: None,
        extra: Extra::new(),
    };
    let object = |v: Value| v.as_object().cloned().unwrap();
    let clock = || Clock { origin: t(0.1), rate: 1.0, duration: t(0.5), extra: Extra::new() };
    Clip {
        id: "every".into(),
        media_id: Some("m1".into()),
        kind: ClipKind::Video,
        track: TrackRef::video(2).unwrap(),
        start: t(20.0),
        duration: t(0.4),
        source_in: t(0.2),
        title: Some("A name".into()),
        title_style: Some(json!({"x": 40, "y": 60, "fontFamily": "DM Sans", "fontSize": 6, "align": "left",
            "color": "#ff0000", "strokeColor": "#00ff00", "strokeWidth": 2, "anything": 1})),
        finish: serde_json::from_value(json!({"blur": {"amount": 1}, "grain": {"amount": 5, "seed": 2}})).unwrap(),
        denoise: serde_json::from_value(json!({"luma": 80})).unwrap(),
        color: Some(ClipColor {
            brightness: Some(80.0),
            contrast: Some(120.0),
            saturation: Some(90.0),
            exposure: Some(0.5),
            temperature: Some(10.0),
            tint: Some(-10.0),
            grade: Some(Grade { pivot: Some(0.4), ..Default::default() }),
            lut: Some(Arc::new(Lut {
                size: 2,
                data: vec![0.5; 24],
                domain_min: None,
                domain_max: None,
                curve: None,
                extra: Extra::new(),
            })),
            lut_intensity: Some(40.0),
            secondaries: Some(vec![Secondary { id: 1, ..Default::default() }]),
            highlights: Some(20.0),
            shadows: Some(-20.0),
            whites: Some(5.0),
            blacks: Some(-5.0),
            vibrance: Some(30.0),
            extra: object(json!({"clarity": 20})),
        }),
        volume: Some(60.0),
        pan: Some(-30.0),
        opacity: Some(55.0),
        transform: Some(Transform {
            scale: Some(150.0),
            x: Some(12.0),
            y: Some(-8.0),
            rotation: Some(15.0),
            extra: object(json!({"anchor": 3})),
        }),
        transition: Some(Transition::Dissolve),
        transition_style: serde_json::from_value(json!({"direction": "up", "softness": 20})).unwrap(),
        transition_duration: Some(t(0.2)),
        transition_before: Some(t(0.1)),
        transition_match_name: Some("Constant Power".into()),
        transition_clock: Some(clock()),
        picture_dip: Some(clock()),
        fade_clock: Some(clock()),
        fade_in: Some(t(0.1)),
        fade_out: Some(t(0.2)),
        audio_transition: Some(AudioTransition::Dip),
        link_group: Some("g".into()),
        enabled: Some(false),
        embedded_audio: Some(true),
        separate: serde_json::from_value(json!({"into": "voice", "rest": -20})).unwrap(),
        speed: Some(2.0),
        reverse: Some(true),
        multicam_angle: Some(1),
        multicam_audio_angle: Some(1),
        color_label: Some("blue".into()),
        markers: Some(vec![Marker {
            id: None,
            name: "Mark".into(),
            time: t(0.1),
            color: None,
            note: None,
            duration: None,
            extra: Extra::new(),
        }]),
        keyframes: Some(
            ["x", "y", "scale", "rotation", "opacity", "volume", "exposure", "vibrance"]
                .into_iter()
                .map(|k| (k.to_string(), vec![key(0.0, 20.0), key(0.2, 60.0)]))
                .collect(),
        ),
        effects: Some(Effects { blend: Some("multiply".into()), ..Default::default() }),
        raw_settings: Some(RawSettings { iso: Some(800.0), ..Default::default() }),
        audio_fx: Some(AudioFx {
            boost: Some(6.0),
            eq: None,
            comp: None,
            gate: None,
            denoise: None,
            hum: sound(json!({"strength": 20})),
            pitch: sound(json!({"semitones": 2})),
            deess: sound(json!({"amount": 6})),
            echo: sound(json!({"amount": 20})),
            reverb: sound(json!({"amount": 20})),
            limiter: sound(json!({"ceiling": -1})),
            extra: Extra::new(),
        }),
        channel_map: Some(ChannelMap::Left),
        audio_stream: Some(json!(1)),
        nested_sequence: Some(json!("s1")),
        follow: serde_json::from_value(json!({"clip": "c", "mask": 0, "home": [0.5, 0.5, 0.2, 0]})).unwrap(),
        camera: Some(Arc::new(camera())),
        placed: serde_json::from_value(
            json!({"camera": "beef", "position": [0, 0, 5], "rotation": [0, 0, 0], "size": 3, "anchor": [0.5, 0.5]}),
        )
        .unwrap(),
        corner_pin: serde_json::from_value(json!({"x1": 5, "y3": -4})).unwrap(),
        premiere_track: Some(json!(0)),
        premiere_index: Some(json!(0)),
        native_time_remap: Some(json!(true)),
        extra: object(json!({"nativeUnsupported": true})),
    }
}

/// A tracked camera of two frames and one point.
fn camera() -> splice_model::camera::Camera {
    use splice_model::camera::{Camera, Path, Point, Points, Shot};
    let shot =
        |time| Shot { time, turn: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], at: [0.0; 3], focal: 1.0 };
    Camera {
        id: "beef".into(),
        file: "1-2-3".into(),
        turns: None,
        zooms: None,
        tripod: None,
        lens: None,
        aspect: 1.5,
        bend: 0.0,
        error: 0.3,
        fits: 90.0,
        floor: None,
        path: Path::new(&[shot(0), shot(40_000)]).unwrap(),
        points: Points::new(&[Point { at: [0.0, 0.0, 9.0], seen: (0, 40_000) }]).unwrap(),
        extra: Extra::new(),
    }
}

/// Every setting of [`every_field`] by itself, the maps' (`color.tint`) one at a time.
fn settings() -> Vec<(String, Value)> {
    let project = model(&original());
    let clip = every_field();
    let sent = clip_json(&clip, &project).as_object().cloned().unwrap();
    let held = serde_json::to_value(&clip).unwrap();
    for key in held.as_object().unwrap().keys() {
        assert!(sent.contains_key(key), "`{key}` is not sent to the writer at all");
    }
    let mut out = Vec::new();
    for (key, value) in sent {
        match value {
            Value::Object(map) if ["color", "transform", "titleStyle", "keyframes"].contains(&key.as_str()) => {
                out.extend(map.into_iter().map(|(k, v)| (format!("{key}.{k}"), v)));
            }
            value => out.push((key, value)),
        }
    }
    out
}

fn put(c: &mut Map<String, Value>, setting: &str, value: &Value) {
    match setting.split_once('.') {
        Some((map, key)) => {
            let m = c.entry(map).or_insert_with(|| json!({}));
            if !m.is_object() {
                *m = json!({});
            }
            m[key] = value.clone();
        }
        None => {
            c.insert(setting.into(), value.clone());
        }
    }
}

fn got<'a>(c: &'a Value, setting: &str) -> &'a Value {
    match setting.split_once('.') {
        Some((map, key)) => &c[map][key],
        None => &c[setting],
    }
}

fn close(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => (a.as_f64().unwrap() - b.as_f64().unwrap()).abs() < 1e-3,
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| close(a, b)),
        (Value::Object(a), Value::Object(b)) => {
            a.keys().chain(b.keys()).all(|k| close(a.get(k).unwrap_or(&Value::Null), b.get(k).unwrap_or(&Value::Null)))
        }
        (a, b) => a == b,
    }
}

/// How many colour effects and dissolves the saved project holds.
fn effects(p: &Value) -> usize {
    let bytes = save_project(p, &Roots::default()).expect("saves");
    let mut xml = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&bytes[..]), &mut xml).expect("a gzip of XML");
    ["AE.ADBE Lumetri", "AE.ADBE Cross Dissolve New"]
        .map(|name| xml.matches(&format!("<MatchName>{name}</MatchName>")).count())
        .iter()
        .sum()
}

/// What a sound clip holds that only a picture or a title uses.
fn picture_only(setting: &str) -> bool {
    ["color.", "transform.", "titleStyle.", "keyframes."].iter().any(|m| setting.starts_with(m))
        && setting != "keyframes.volume"
        || ["opacity", "embeddedAudio"].contains(&setting)
}

#[test]
fn every_clip_setting_reaches_premiere_or_the_save_is_refused_by_name() {
    // Which clip this is, not a setting of it; the transition's own fields go with `transition`.
    let identity = [
        "id",
        "type",
        "mediaId",
        "premiereTrack",
        "premiereIndex",
        "linkGroup",
        "transitionDuration",
        "transitionBefore",
        "transitionMatchName",
    ];
    let base = original();
    // A title Premiere has: one saved and opened again.
    let mut with_title = base.clone();
    with_title["clips"].as_array_mut().unwrap().push(
        json!({"id": "t", "type": "title", "mediaId": null, "title": "Hello", "start": 0.0, "duration": 1.0, "track": 2}),
    );
    let titled = save(&with_title).unwrap();
    let title_at = titled["clips"].as_array().unwrap().iter().position(|c| c["type"] == "title").unwrap();
    // The clip under test in its project: Premiere's own, and one it does not have.
    let cut = |p: &Value, at: usize, cut_at: f64| {
        let cut = razored(p, at, cut_at);
        let new = cut["clips"].as_array().unwrap().iter().position(|c| c.get("premiereIndex").is_none()).unwrap();
        (cut, new)
    };
    let cases = [
        ("Premiere picture", (base.clone(), 0)),
        ("cut picture", cut(&base, 0, 2.0)),
        ("Premiere sound", (base.clone(), 1)),
        ("cut sound", cut(&base, 1, 5.4)),
        ("Premiere title", (titled.clone(), title_at)),
        ("cut title", cut(&titled, title_at, 0.5)),
    ];
    let mut written: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for (name, (project, at)) in &cases {
        let plain = save(project).unwrap_or_else(|e| panic!("{name}: the untouched clip is refused: {e}"));
        assert_eq!(plain["clips"].as_array().unwrap().len(), project["clips"].as_array().unwrap().len());
        let kind = project["clips"][*at]["type"].as_str().unwrap().to_owned();
        for (setting, mut value) in settings() {
            if identity.contains(&setting.as_str()) || (kind == "audio" && picture_only(&setting)) {
                continue;
            }
            // A title has no source, sound or speed; a picture has no lettering, and this one (a
            // still) no sound.
            let sound = ["volume", "keyframes.volume"].contains(&setting.as_str());
            let inert = match kind.as_str() {
                "title" => sound || ["speed", "reverse", "in", "embeddedAudio"].contains(&setting.as_str()),
                "video" => sound || setting == "embeddedAudio" || setting.starts_with("titleStyle."),
                _ => false,
            };
            let mut p = project.clone();
            let clip = p["clips"][*at].as_object_mut().unwrap();
            match setting.as_str() {
                "track" if kind == "audio" => value = json!(-2),
                "track" => value = json!(3),
                "in" if kind == "video" => value = json!(3600.5),
                "embeddedAudio" if name.starts_with("cut") => value = json!(true),
                "transition" => {
                    clip.insert("transitionDuration".into(), json!(0.2));
                    clip.insert("transitionBefore".into(), json!(0));
                }
                _ => {}
            }
            put(clip, &setting, &value);
            let start = clip["start"].as_f64().unwrap();
            match save(&p) {
                Err(e) => assert!(
                    {
                        in_words(&e, &setting);
                        e.contains("cannot be saved to Premiere yet")
                    } || e.contains("which Premiere has no transition for")
                        || e.contains("Premiere cannot")
                        || e.contains("Premiere export cannot")
                        || e.contains("Premiere title's")
                        || e.contains("nested Premiere sequence")
                        || e.contains("cannot size a transition"),
                    "{name} `{setting}`: refused for another reason: {e}"
                ),
                Ok(again) => {
                    let after = again["clips"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|c| c["type"] == kind.as_str() && (c["start"].as_f64().unwrap() - start).abs() < 1e-3)
                        .unwrap_or_else(|| panic!("{name} `{setting}`: the clip is gone"));
                    // Opening a project does not read a title's transition (the reference does not
                    // either), so what a title is given is told by the project written: it holds one
                    // more. That the title keeps it on every later save is tested below.
                    let attached = kind == "title" && setting == "transition" && effects(&p) > effects(project);
                    // Premiere's sound has nothing before it: its dip is the crossfade from nothing it
                    // sounds like. (The cut one follows a sound, and is refused.)
                    let fades_in = (*name, setting.as_str()) == ("Premiere sound", "audioTransition")
                        && after["transition"] == "dissolve"
                        && after["transitionBefore"].as_f64().unwrap_or(0.0) == 0.0;
                    if fades_in {
                        continue;
                    }
                    if attached || close(got(after, &setting), &value) {
                        written.entry(name).or_default().insert(setting);
                    } else {
                        assert!(
                            inert,
                            "{name} `{setting}`: saved without a word, but Premiere holds {} instead of {value}",
                            got(after, &setting)
                        );
                    }
                }
            }
        }
    }
    // What is written, so that a refusal of everything cannot pass for it.
    let picture = "color.brightness color.contrast color.exposure color.saturation color.temperature color.tint \
        duration enabled in keyframes.opacity keyframes.rotation keyframes.scale opacity reverse speed start track \
        transform.rotation transform.scale transform.x transform.y transition";
    let sound = "duration enabled fadeIn fadeOut in keyframes.volume reverse speed start track transition volume";
    for (name, expected) in
        [("Premiere picture", picture), ("cut picture", picture), ("Premiere sound", sound), ("cut sound", sound)]
    {
        let expected: BTreeSet<String> = expected.split_whitespace().map(str::to_owned).collect();
        assert_eq!(written[name], expected, "{name}");
    }
    for name in ["Premiere title", "cut title"] {
        // (Its grade comes back too, not only out.)
        for setting in [
            "title",
            "titleStyle.x",
            "titleStyle.fontSize",
            "titleStyle.align",
            "opacity",
            "start",
            "color.contrast",
            "color.exposure",
            "color.saturation",
        ] {
            assert!(written[name].contains(setting), "{name} `{setting}` is not written: {:?}", written[name]);
        }
    }
}

#[test]
fn sound_settings_on_a_clip_premiere_does_not_have_are_refused() {
    // A cut piece (which carries its clip's settings), a placed one and a pasted one, each right
    // after another clip, with some of its source unused for the crossfade.
    let mut base = original();
    base["clips"][1]["duration"] = json!(0.8008);
    let end = json!(base["clips"][1]["start"].as_f64().unwrap() + base["clips"][1]["duration"].as_f64().unwrap());
    let cut = razored(&base, 1, 5.4);
    let mut placed = base.clone();
    placed["clips"].as_array_mut().unwrap().push(json!({"id": "new", "type": "audio", "mediaId": "m2", "track": -1,
        "start": end, "duration": 0.5005, "in": 0.2002, "title": "", "volume": 100}));
    let mut pasted = base.clone();
    let mut copy = base["clips"][1].clone();
    for (k, v) in [("id", json!("copy")), ("start", end), ("duration", json!(0.5005)), ("in", json!(0.2002))] {
        copy[k] = v;
    }
    copy.as_object_mut().unwrap().retain(|k, _| !k.starts_with("premiere"));
    pasted["clips"].as_array_mut().unwrap().push(copy);
    for p in [&cut, &placed, &pasted] {
        save(p).expect("a plain clip is written");
        let with = |f: &dyn Fn(&mut Map<String, Value>)| {
            let mut p = p.clone();
            f(new_clip(&mut p));
            p
        };
        let set = |key: &'static str, value: Value| {
            with(&move |c| {
                c.insert(key.into(), value.clone());
            })
        };
        refused(&set("audioFx", json!({"boost": 6})), ": Boost cannot be saved to Premiere yet");
        refused(&set("audioFx", json!({"boost": 6, "comp": {"threshold": -20}})), ": Boost with other Sound effects");
        refused(&set("audioFx", json!({"comp": {"threshold": -20}})), ": Sound effects cannot");
        for map in ["left", "right", "mono", "swap"] {
            refused(&set("channelMap", json!(map)), ": Channels cannot");
        }
        refused(&set("audioTransition", json!("dip")), "Set its Sound transition");
        refused(&set("audioTransition", json!("later")), ": Sound transition cannot");
        // The transition itself as a dip, and a dissolve overridden to one: neither may come
        // back as a cut or a dissolve unsaid.
        refused(&set("transition", json!("fade")), "Set its Sound transition");
        refused(&set("transition", json!("native")), "transition of Premiere's own");
        let dissolve = |c: &mut Map<String, Value>| {
            c.insert("transition".into(), json!("dissolve"));
            c.insert("transitionDuration".into(), json!(0.2002));
            c.insert("transitionBefore".into(), json!(0.1001));
        };
        refused(
            &with(&|c| {
                dissolve(c);
                c.insert("audioTransition".into(), json!("dip"));
            }),
            "Set its Sound transition",
        );
        // Settings put back to their defaults are no settings.
        save(&set("channelMap", json!("stereo"))).unwrap();
        save(&set("audioTransition", json!("auto"))).unwrap();
        // A plain crossfade and plain fades are written.
        let again = |p: &Value| {
            let start = new_clip(&mut p.clone())["start"].as_f64().unwrap();
            save(p).unwrap()["clips"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["type"] == "audio" && (c["start"].as_f64().unwrap() - start).abs() < 1e-3)
                .unwrap()
                .clone()
        };
        let faded = again(&with(&|c| {
            c.insert("fadeIn".into(), json!(0.1001));
            c.insert("fadeOut".into(), json!(0.2002));
        }));
        assert!(close(&faded["fadeIn"], &json!(0.1001)) && close(&faded["fadeOut"], &json!(0.2002)), "{faded}");
        let crossed = again(&with(&dissolve));
        assert_eq!(crossed["transition"], "dissolve", "{crossed}");
        assert!(close(&crossed["transitionDuration"], &json!(0.2002)), "{crossed}");
        assert!(close(&crossed["transitionBefore"], &json!(0.1001)), "{crossed}");
    }
}

/// One whose parts are all at 0 dB sounds as its source: Premiere has all of it.
#[test]
fn a_separation_that_is_not_heard_does_not_block_a_save() {
    let mut p = original();
    p["clips"][1]["separate"] = json!({"into": "music"});
    save(&p).unwrap();
    p["clips"][1]["separate"]["bass"] = json!(-3);
    refused(&p, "The levels of its separated sound");
}

#[test]
fn held_and_eased_keys_and_clip_names_are_refused() {
    let base = original();
    for p in [base.clone(), razored(&base, 0, 2.0)] {
        let at = p["clips"].as_array().unwrap().len() - 1;
        let at = if p["clips"][at]["type"] == "video" { at } else { 0 };
        for curve in [json!({"interp": "hold"}), json!({"interp": "easeInOut"}), json!({"ease": true})] {
            let mut keyed = p.clone();
            let mut first = json!({"time": 0, "value": 20});
            first.as_object_mut().unwrap().extend(curve.as_object().unwrap().clone());
            keyed["clips"][at]["keyframes"] = json!({"opacity": [first.clone(), {"time": 1, "value": 80}]});
            refused(&keyed, "Opacity with a held or eased keyframe");
            // Not only on the first key.
            first["time"] = json!(1);
            keyed["clips"][at]["keyframes"] =
                json!({"opacity": [{"time": 0, "value": 80}, first.clone(), {"time": 1.5, "value": 60}]});
            refused(&keyed, "Opacity with a held or eased keyframe");
            // On the last key it leads nowhere.
            first["time"] = json!(1.5);
            keyed["clips"][at]["keyframes"] = json!({"opacity": [{"time": 0, "value": 80}, first]});
            save(&keyed).unwrap();
        }
        let mut named = p.clone();
        named["clips"][at]["title"] = json!("Interview");
        refused(&named, ": a changed Name cannot");
    }
}

#[test]
fn the_look_of_the_captions_is_refused_by_name() {
    let mut p = original();
    p["captionStyle"] = json!({"fontSize": 6});
    refused(&p, "The look of the captions cannot");
}

#[test]
fn a_new_premiere_project_refuses_what_it_would_drop_too() {
    // (No project of Premiere's to save back to: the command line's `premiere-save`.)
    let new = |extra: Value| {
        let mut clip = json!({"id": "t", "type": "title", "title": "Hello", "start": 0.5, "duration": 1, "track": 2});
        clip.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        json!({"name": "New", "fps": 25, "media": [], "clips": [clip]})
    };
    save(&new(json!({}))).expect("a plain title is written");
    refused(&new(json!({"effects": {"blend": "multiply"}})), "“Hello” (V2 at 00:00:00:13): Its picture effects cannot");
    refused(&new(json!({"colorLabel": "blue"})), ": Its colour label cannot");
    let secondary = json!([{"id": 1, "name": "Skin", "correction": {"exposure": 1}}]);
    refused(&new(json!({"color": {"secondaries": secondary}})), "Secondary corrections");
    refused(&new(json!({"color": {"vibrance": 20}})), ": Vibrance cannot");
    refused(
        &new(json!({"finish": {"blur": {"amount": 2}}})),
        ": Its flip, lens correction, luma key, blur, sharpening, mosaic, glow, vignette, grain or shadow cannot",
    );
    refused(&new(json!({"denoise": {"luma": 80}})), ": Its noise reduction cannot");
    // A look Premiere's title has no place for here is named; what is off or as it always is, is
    // nothing to lose.
    let style = json!({"box": true, "boxRadius": 2, "letterSpacing": 10, "fontWeight": 700, "strokeWidth": 2});
    let lost = ": its title style (a weight, a letter spacing, a box, a corner radius) cannot";
    refused(&new(json!({"titleStyle": style})), lost);
    let lines = json!({"lines": [{"name": "Name"}, {"size": 65}]});
    refused(&new(json!({"titleStyle": lines})), ": its title style (line sizes and weights) cannot");
    let idle = json!({"lines": [{"name": "Name"}, {}], "box": false, "boxRadius": 2, "letterSpacing": 0, "fontWeight": 400, "shadow": true});
    save(&new(json!({"titleStyle": idle}))).expect("a plain title is written");
}

/// How many transitions the saved project holds.
fn transitions_in(bytes: &[u8]) -> usize {
    let mut xml = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(bytes), &mut xml).expect("a gzip of XML");
    xml.matches("<VideoTransitionTrackItem ObjectID=").count()
}

/// A project with one title that has a dissolve into it, made by saving it new.
fn a_title_with_a_transition() -> Vec<u8> {
    let mut p = json!({"name": "T", "width": 1920, "height": 1080, "fps": 25, "clips": [], "media": []});
    p["clips"] = json!([{"id": "t", "type": "title", "mediaId": null, "title": "Hello", "start": 0.52, "duration": 1.0,
        "track": 2, "transition": "dissolve", "transitionDuration": 0.2, "transitionBefore": 0}]);
    let bytes = save_project(&p, &Roots::default()).expect("saves");
    assert_eq!(transitions_in(&bytes), 1, "the transition is written");
    bytes
}

/// What the editor holds of an opened project and saves back.
fn through_the_editor(bytes: &[u8]) -> Value {
    let mut p = open(bytes);
    splice_nleprojects::premiere::mark_cuts(&mut p);
    let project = model(&p);
    export_reference(&project)
}

#[test]
fn an_untouched_title_keeps_its_transition_and_the_reader_is_told_of_it() {
    let bytes = a_title_with_a_transition();
    let opened = open(&bytes);
    // (Opening shows what the reference shows: a title has no transition there.)
    assert_eq!(opened["clips"][0]["transition"], "none");
    let notes = splice_nleprojects::premiere::unseen_transitions(&opened);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("\"Hello\"") && notes[0].contains("transition in Premiere that Splice does not show"));
    for p in [opened.clone(), through_the_editor(&bytes)] {
        let again = save_project(&p, &Roots::default()).expect("saves");
        assert_eq!(transitions_in(&again), 1, "the title's transition is still there");
        // And once more: nothing is added or taken on later saves.
        let twice = save_project(&open(&again), &Roots::default()).expect("saves");
        assert_eq!(transitions_in(&twice), 1);
    }
    // A project whose titles have none says nothing.
    let plain = save_project(&json!({"name": "T", "width": 1920, "height": 1080, "fps": 25, "media": [],
        "clips": [{"id": "t", "type": "title", "mediaId": null, "title": "Hi", "start": 0.52, "duration": 1.0, "track": 2}]}),
        &Roots::default()).unwrap();
    assert!(splice_nleprojects::premiere::unseen_transitions(&open(&plain)).is_empty());
}

#[test]
fn a_title_given_a_transition_of_its_own_has_that_one_and_a_moved_one_is_refused_not_stripped() {
    let bytes = a_title_with_a_transition();
    // Given another style: replaced, not doubled.
    let mut given = open(&bytes);
    given["clips"][0]["transition"] = json!("fade");
    given["clips"][0]["transitionDuration"] = json!(0.3);
    given["clips"][0]["transitionBefore"] = json!(0);
    let saved = save_project(&given, &Roots::default()).expect("saves");
    assert_eq!(transitions_in(&saved), 1);
    // Moved with the transition that Splice does not show: refused, nothing taken away unseen.
    let mut moved = open(&bytes);
    moved["clips"][0]["start"] = json!(1.52);
    let e = save_project(&moved, &Roots::default()).expect_err("refused").message;
    assert!(
        e.contains("\"Hello\"") && e.contains("does not show") && e.contains("Save a Splice project instead"),
        "{e}"
    );
    assert!(!e.contains('`'), "{e}");
    // Put on the nearest frame by the opening, not by the user: saves, and keeps its transition.
    let mut snapped = open(&bytes);
    snapped["clips"][0]["start"] = json!(0.52 + 0.018);
    let saved = save_project(&snapped, &Roots::default()).expect("saves");
    assert_eq!(transitions_in(&saved), 1);
    assert_eq!(open(&saved)["clips"][0]["start"], open(&bytes)["clips"][0]["start"]);
    let mut other_track = open(&bytes);
    other_track["clips"][0]["track"] = json!(3);
    assert!(save_project(&other_track, &Roots::default()).is_err());
}
