//! What follows a track in a project file, and in edits that leave the track alone (`follow`).

use serde_json::{Value, json};
use splice_model::ValidProject;
use splice_model::edit::attributes::{Attributes, paste_attributes};
use splice_model::edit::clipboard::copy_clips;
use splice_model::edit::ops::Ctx;
use splice_model::follow::{Follow, all_of, mask_removed};
use splice_model::migrate::{ImportOptions, import_reference, open_native, save_native};
use splice_model::{Time, track::Target};

fn open(title: Value, mask: Value) -> Result<ValidProject, String> {
    let clip = |id: &str, track: i64, of: Value| {
        let mut c = json!({"id": id, "type": "video", "track": track, "start": 0, "duration": 4, "in": 0});
        c.as_object_mut().unwrap().extend(of.as_object().unwrap().clone());
        c
    };
    let v = json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "bins": [],
        "media": [{"id": "m", "name": "Film", "src": "/f.mov", "type": "video", "duration": 60, "fps": 25}],
        "clips": [
            clip("c", 1, json!({"mediaId": "m", "effects": {"masks": [{"shape": "ellipse"}, {"shape": "rectangle"}]}})),
            clip("d", 2, json!({"mediaId": "m", "effects": {"masks": [mask]}})),
            clip("t", 3, json!({"type": "title", "title": "Here", "transform": {"x": 5}, "follow": title})),
            clip("u", 4, json!({"type": "title", "title": "There"}))]});
    import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).map_err(|e| e.to_string())
}

fn on(mask: u64) -> Value {
    json!({"clip": "c", "mask": mask, "home": [0.4, 0.5, 0.2, 0.0], "scale": true})
}

fn plain() -> Value {
    json!({"shape": "ellipse"})
}

fn target(p: &splice_model::Project, id: &str) -> Vec<(Option<Target>, Target)> {
    all_of(p.clip(id).unwrap()).into_iter().map(|(w, f): (_, &Follow)| (w, f.target())).collect()
}

#[test]
fn what_follows_is_kept_in_the_file_and_what_cannot_be_is_refused() {
    let masked = json!({"shape": "ellipse", "follow": on(1)});
    let p = open(on(0), masked).expect("opens");
    assert_eq!(&open_native(&save_native(&p)).expect("reopens"), p.project());
    assert_eq!(target(&p, "t"), [(None, Target::Mask(0))]);
    assert_eq!(target(&p, "d"), [(Some(Target::Mask(0)), Target::Mask(1))]);
    for (bad, says) in [
        (json!({"mask": 0, "home": [0, 0, 1, 0]}), "which clip"),
        (json!({"clip": "c", "home": [0, 0, 1, 0]}), "one mask or one window"),
        (json!({"clip": "c", "mask": 0, "window": 1, "home": [0, 0, 1, 0]}), "one mask or one window"),
        (json!({"clip": "c", "mask": 0, "home": [0, 0, 0, 0]}), "a size above 0"),
        (json!({"clip": "c", "mask": 0, "home": [0, 0, 1]}), "a size above 0"),
        (json!({"clip": "c", "mask": 0, "home": [0, 0, 1, 0], "scale": 1}), "true or false"),
    ] {
        let e = open(bad.clone(), plain()).expect_err("refused");
        assert!(e.contains("follow") && e.contains(says), "{bad}: {e}");
    }
    let track = json!({"file": "x", "runs": [{"anchor": [0.5, 0.5], "path": "A"}]});
    let both = json!({"shape": "ellipse", "follow": on(0), "track": track});
    let e = open(on(0), both).expect_err("refused");
    assert!(e.contains("it can do one of them"), "{e}");
}

#[test]
fn a_mask_taken_out_renumbers_what_followed_a_later_one() {
    let p = open(on(1), json!({"shape": "ellipse", "follow": on(0)})).expect("opens");
    let mut q = p.to_project();
    mask_removed(&mut q, "c", 0);
    assert_eq!((target(&q, "t"), target(&q, "d")), (vec![(None, Target::Mask(0))], vec![]));
    let mut q = p.to_project();
    mask_removed(&mut q, "c", 1);
    assert_eq!((target(&q, "t"), target(&q, "d")), (vec![], vec![(Some(Target::Mask(0)), Target::Mask(0))]));
    let mut q = p.to_project();
    mask_removed(&mut q, "d", 0);
    assert_eq!(&q, p.project(), "another clip's");
}

#[test]
fn it_is_pasted_with_the_motion_to_what_can_follow_the_same() {
    let ctx = Ctx { time: Time::ZERO, selected: None, linking: true, block: None };
    let p = open(on(0), plain()).expect("opens");
    let set = copy_clips(&p, &["t".into()], true).expect("copies");
    let motion = Attributes { motion: true, ..Default::default() };
    let q = paste_attributes(&p, &set, &["u".into()], motion, ctx).expect("pastes").expect("changed");
    assert_eq!(q.clip("u").unwrap().follow, p.clip("t").unwrap().follow);
    // Not to the clip whose track it is: it would run away from itself.
    let q = paste_attributes(&p, &set, &["c".into()], motion, ctx).expect("pastes").expect("changed");
    assert!(q.clip("c").unwrap().follow.is_none() && q.clip("c").unwrap().transform.is_some());
}
