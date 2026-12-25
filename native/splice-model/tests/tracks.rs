//! Tracks of masks and windows in the project: what is taken and refused, what both forms of a
//! project file keep, that edits of the clip leave them alone, and what a long one costs.

use serde_json::{Value, json};
use splice_model::edit::Ids;
use splice_model::edit::attributes::{Attributes, paste_attributes};
use splice_model::edit::clipboard::copy_clips;
use splice_model::edit::ops::{self, Ctx};
use splice_model::migrate::{export_reference, open_any, open_native, save_native};
use splice_model::schema::Clip;
use splice_model::track::{MAX_RUNS, MAX_SAMPLES, Run, Sample, Samples, Target, Track, drop_all};
use splice_model::{ClipId, Project, Time, ValidProject};

const CTX: Ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };

fn hand(frames: i64) -> Track {
    let of = |i: i64| {
        let w = |f: f64| (i as f64 * f).sin();
        Sample {
            time: i * 16_683,
            at: [0.5 + 0.1 * w(0.01) + 0.002 * w(1.3), 0.5 + 0.002 * w(1.7)],
            scale: 1.5 + 0.4 * w(0.004),
            rotation: 0.05 * w(0.02),
        }
    };
    let path = Samples::new(&(0..frames).map(of).collect::<Vec<_>>()).unwrap();
    Track {
        file: "9-a-b".into(),
        scale: Some(true),
        rotation: None,
        runs: vec![Run { anchor: [0.4, 0.5], path }],
        extra: Default::default(),
    }
}

/// A clip whose mask and whose correction's window both have `track`; one of the same file, one of
/// a part of it, one of another file.
fn file(track: &Value) -> Value {
    let mask = json!({"shape": "ellipse", "x": 40, "track": track});
    let media =
        |id: &str, src: &str| json!({"id": id, "name": id, "path": src, "src": src, "type": "video", "duration": 1000});
    let mut part = media("p", "/m.mp4");
    (part["parentMediaId"], part["subclipIn"], part["subclipOut"]) = (json!("m"), json!(2), json!(900));
    part["duration"] = json!(898);
    json!({"name": "t", "width": 1280, "height": 720, "fps": 25,
    "media": [media("m", "/m.mp4"), part, media("n", "/n.mp4")],
    "clips": [
        {"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 1,
            "effects": {"masks": [mask]}, "color": {"secondaries": [{"id": 3, "window": mask}]}},
        {"id": "b", "mediaId": "m", "type": "video", "track": 1, "start": 4, "duration": 8, "in": 0},
        {"id": "c", "mediaId": "p", "type": "video", "track": 1, "start": 12, "duration": 8, "in": 0},
        {"id": "d", "mediaId": "n", "type": "video", "track": 1, "start": 20, "duration": 8, "in": 0},
    ]})
}

fn open(track: &Value) -> Result<ValidProject, String> {
    let p = open_any(&file(track).to_string()).map_err(|e| e.message)?.project;
    ValidProject::check(p).map_err(|e| e.message)
}

const BOTH: [Target; 2] = [Target::Mask(0), Target::Window(3)];

fn tracks(c: &Clip) -> [Option<Track>; 2] {
    BOTH.map(|t| t.of(c).and_then(|m| m.track.clone()))
}

#[test]
fn both_forms_of_a_project_file_keep_them() {
    let mut value = serde_json::to_value(hand(100)).unwrap();
    value["later"] = json!({"kept": 1});
    let p = open(&value).unwrap();
    let had = tracks(p.clip("a").unwrap());
    let [Some(track), Some(other)] = &had else { panic!("{had:?}") };
    assert_eq!((track, track.runs[0].path.list().len()), (other, 100));
    assert_eq!(track.extra["later"], json!({"kept": 1}));
    assert_eq!(open_native(&save_native(&p)).unwrap(), *p, "the editor's own file");
    let out = export_reference(&p);
    assert_eq!(open_any(&out.to_string()).unwrap().project, *p, "the reference's, and back");
    // One that has none says nothing of it.
    let mut one = p.clip("a").unwrap().as_ref().clone();
    drop_all(&mut one);
    assert_eq!(tracks(&one), [None, None]);
    let none = open_any(&{
        let mut f = file(&json!({}));
        for mask in ["/clips/0/effects/masks/0", "/clips/0/color/secondaries/0/window"] {
            f.pointer_mut(mask).unwrap().as_object_mut().unwrap().remove("track");
        }
        f.to_string()
    });
    let none = none.unwrap().project;
    for text in [save_native(&none), export_reference(&none).to_string()] {
        assert!(text.contains("ellipse") && !text.contains("\"runs\"") && !text.contains("\"file\""), "{text}");
    }
}

#[test]
fn damaged_ones_are_refused_with_the_reason() {
    let good = serde_json::to_value(hand(3)).unwrap();
    let path = |t: &Value| t["runs"][0]["path"].as_str().unwrap().to_string();
    let run = good["runs"][0].clone();
    let with = |f: &dyn Fn(&mut Value)| {
        let mut t = good.clone();
        f(&mut t);
        open(&t).err().unwrap_or_default()
    };
    type Change<'a> = Box<dyn Fn(&mut Value) + 'a>;
    let (runs, half) = (vec![run.clone(); MAX_RUNS + 1], path(&good)[..5].to_string());
    let cases: Vec<(Change, &str)> = vec![
        (Box::new(|t| *t = json!([1])), "not an object"),
        (Box::new(|t| t["file"] = json!("")), "which file"),
        (Box::new(|t| t["file"] = json!("f".repeat(65))), "which file"),
        (Box::new(|t| t["file"] = json!(7)), "which file"),
        (Box::new(|t| t["scale"] = json!("yes")), "scale must be true or false"),
        (Box::new(|t| t["rotation"] = json!(1)), "rotation must be true or false"),
        (Box::new(|t| t["runs"] = json!([])), "1 to 1000 runs"),
        (Box::new(|t| t["runs"] = json!(runs)), "1 to 1000 runs"),
        (Box::new(|t| t["runs"] = json!([run, run])), "not in order"),
        (Box::new(|t| t["runs"][0]["anchor"] = json!([0.5])), "needs an anchor"),
        (Box::new(|t| t["runs"][0]["anchor"] = json!([0.5, 101])), "needs an anchor"),
        (Box::new(|t| t["runs"][0]["path"] = json!(null)), "needs a path"),
        (Box::new(|t| t["runs"][0]["path"] = json!("")), "is empty"),
        (Box::new(|t| t["runs"][0]["path"] = json!(half)), "in the middle of a sample"),
        (Box::new(|t| t["runs"][0]["path"] = json!("not a path")), "is not one"),
        (Box::new(|t| t["runs"][0]["path"] = json!("9".repeat(20))), "too large"),
    ];
    for (change, says) in cases {
        let said = with(&*change);
        assert!(said.contains(says) && said.contains("track"), "wanted {says:?}, got {said:?}");
    }
    // The editor's own file is held to the same.
    let text = save_native(&open(&good).unwrap());
    let bad = text.replace(&path(&good), "!");
    assert_ne!(bad, text);
    assert!(open_native(&bad).is_err());
}

#[test]
fn a_track_has_only_so_many_samples_in_all() {
    let still = |from: i64, count: usize| {
        let of = |i| Sample { time: from + 50 * i as i64, at: [0.5; 2], scale: 1.0, rotation: 0.0 };
        Samples::new(&(0..count).map(of).collect::<Vec<_>>())
    };
    assert!(still(0, MAX_SAMPLES + 1).unwrap_err().contains("more than 648000 samples"));
    let half = MAX_SAMPLES / 2;
    let of = |second: usize| {
        let runs = [(0, half), (90_000_000, second)];
        let runs = runs.map(|(from, count)| Run { anchor: [0.5; 2], path: still(from, count).unwrap() });
        open(&json!(Track {
            file: "f".into(),
            scale: None,
            rotation: None,
            runs: runs.into(),
            extra: Default::default()
        }))
    };
    assert!(of(half).is_ok());
    assert!(of(half + 1).unwrap_err().contains("more than 648000 samples"));
}

#[test]
fn edits_of_the_clip_leave_them_as_they_were() {
    let p = open(&serde_json::to_value(hand(200)).unwrap()).unwrap();
    let a = p.clip("a").unwrap();
    let was = tracks(a);
    let mut left = a.as_ref().clone();
    let two = Time::from_secs_f64(2.0).unwrap();
    let right = ops::split_clip_at(&p, &mut left, two, &p, &mut Ids::default()).unwrap().unwrap();
    assert_eq!((tracks(&left), tracks(&right)), (was.clone(), was.clone()), "split");
    let fast = ops::set_clip_speed(&p, "a", 2.0, CTX).unwrap().unwrap();
    assert_eq!(tracks(fast.clip("a").unwrap()), was, "sped up");
}

#[test]
fn a_track_is_pasted_only_on_the_same_files_picture() {
    let p = open(&serde_json::to_value(hand(200)).unwrap()).unwrap();
    let was = tracks(p.clip("a").unwrap());
    let set = copy_clips(&p, &[ClipId::from("a")], false).unwrap();
    let to = ["b", "c", "d"].map(ClipId::from);
    let what = Attributes { colour: true, effects: true, ..Default::default() };
    let pasted = paste_attributes(&p, &set, &to, what, CTX).unwrap().unwrap();
    let of = |p: &Project, id: &str| tracks(p.clip(id).unwrap());
    assert_eq!(of(&pasted, "b"), was);
    assert_eq!(of(&pasted, "c"), was, "a part of the same file");
    assert_eq!(of(&pasted, "d"), [None, None], "another file");
    assert!(BOTH.iter().all(|t| t.of(pasted.clip("d").unwrap()).is_some()), "their masks are there");
}

/// Ten minutes at 60 frames a second: what opening, saving, and an edit beside it cost. (Bounds
/// for a debug build on a busy machine; the numbers are printed.)
#[test]
fn a_long_track_is_no_burden() {
    let time = |what: &str, most: f64, f: &mut dyn FnMut()| {
        let mut best = f64::MAX;
        for _ in 0..5 {
            let t = std::time::Instant::now();
            f();
            best = best.min(t.elapsed().as_secs_f64() * 1000.0);
        }
        println!("{what}: {best:.3} ms");
        assert!(best < most, "{what}: {best} ms");
    };
    let long = serde_json::to_value(hand(36_000)).unwrap();
    let p = open(&long).unwrap();
    let text = save_native(&p);
    println!("two tracks of 36,000 frames: {} KB", text.len() / 1024);
    assert!(text.len() < 2 * 36_000 * 9 + 4000);
    time("saving", 200.0, &mut || drop(save_native(&p)));
    time("opening", 2000.0, &mut || drop(open_native(&text).unwrap()));
    // An edit copies the clip, not its samples.
    let was = tracks(p.clip("a").unwrap());
    let mut next = None;
    time("an edit of the clip", 1000.0, &mut || next = ops::set_clip_speed(&p, "a", 2.0, CTX).unwrap());
    let now = tracks(next.unwrap().clip("a").unwrap());
    let at = |t: &[Option<Track>; 2]| t[0].as_ref().unwrap().runs[0].path.list().as_ptr();
    assert_eq!(at(&was), at(&now), "the same samples in memory");
}
