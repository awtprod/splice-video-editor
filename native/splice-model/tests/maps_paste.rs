//! Masks made from the picture where a clip has none of its own: pasted attributes leave them out and
//! say how many, and put the rest there.

use serde_json::{Value, json};
use splice_model::edit::attributes::{Attributes, paste_attributes, paste_what_fits};
use splice_model::edit::clipboard::copy_clips;
use splice_model::edit::ops::Ctx;
use splice_model::migrate::open_any;
use splice_model::{ClipId, Project, Time, ValidProject, maps, secondary};

const CTX: Ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };

fn opened(clips: Value) -> Result<ValidProject, String> {
    let file = json!({"name": "t", "width": 640, "height": 360, "fps": 25,
        "media": [{"id": "m", "name": "m", "src": "/m.mov", "type": "video", "duration": 20},
                  {"id": "n", "name": "n", "src": "/n.mov", "type": "video", "duration": 20},
                  {"id": "a", "name": "a", "src": "", "type": "video", "duration": 20, "adjustment": true}],
        "clips": clips});
    let p = open_any(&file.to_string()).map_err(|e| e.message)?.project;
    ValidProject::check(p).map_err(|e| e.message)
}

fn clip(id: &str, media: &str, track: u8, more: Value) -> Value {
    let mut c =
        json!({"id": id, "mediaId": media, "type": "video", "track": track, "start": 0, "duration": 4, "in": 0});
    if media.is_empty() {
        c = json!({"id": id, "type": "title", "track": track, "start": 0, "duration": 4, "in": 0, "text": "T"});
    }
    c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    c
}

fn map() -> Value {
    json!({"id": "0123456789abcdef0123456789abcdef", "source": [0, 4]})
}

/// Four masks of which two are of the picture, and three corrections of which one is.
fn dressed() -> Value {
    let key = |v: f64| json!([{"time": 0, "value": v}, {"time": 2, "value": v + 1.0}]);
    json!({
        "opacity": 0.5,
        "effects": {"masks": [
            {"shape": "depth", "map": map(), "near": 10},
            {"shape": "ellipse", "x": 40, "y": 50, "width": 30, "height": 30},
            {"shape": "subject", "map": map()},
            {"shape": "rectangle", "x": 60, "y": 50, "width": 20, "height": 20}
        ]},
        "keyframes": {"mask.0.near": key(1.0), "mask.1.x": key(41.0), "mask.2.feather": key(3.0),
                      "mask.3.x": key(61.0)},
        "color": {"secondaries": [
            {"id": 1, "window": {"shape": "depth", "map": map()}, "exposure": -1},
            {"id": 2, "window": {"shape": "ellipse", "x": 20, "y": 50, "width": 30, "height": 30}, "exposure": 1},
            {"id": 3, "saturation": 0.5}],
            "secondaryKeyframes": {"secondary.1.window.far": key(30.0), "secondary.2.exposure": key(0.5)}}
    })
}

#[test]
fn attributes_leave_out_masks_that_a_clip_has_no_picture_for() {
    let p = opened(json!([
        clip("c", "m", 1, dressed()),
        clip("same", "m", 2, json!({})),
        clip("other", "n", 3, json!({})),
        clip("layer", "a", 4, json!({})),
        clip("title", "", 5, json!({})),
    ]))
    .unwrap();
    let set = copy_clips(&p, &[ClipId::from("c")], false).unwrap();
    let what = Attributes { effects: true, colour: true, opacity: true, ..Default::default() };
    let to: Vec<ClipId> = ["same", "other", "layer", "title"].map(ClipId::from).into();
    let mut left = 0;
    let next = paste_what_fits(&p, &set, &to, what, CTX, &mut left).unwrap().unwrap();
    assert_eq!(left, 6, "three of the picture's on each of the two");
    assert_eq!(paste_attributes(&p, &set, &to, what, CTX).unwrap().unwrap().to_project(), next.to_project());
    let shapes = |p: &Project, id: &str| {
        let c = p.clips.iter().find(|c| c.id == *id).unwrap().clone();
        let masks = c.effects.iter().filter_map(|e| e.masks.as_ref()).flatten().map(|m| m.shape.clone());
        (masks.collect::<Vec<_>>(), secondary::list(&c).iter().map(|s| s.id).collect::<Vec<_>>())
    };
    let keys = |id: &str| {
        let c = next.clip(id).unwrap();
        let first = |l: &Vec<splice_model::schema::Keyframe>| l[0].value;
        let mut all: Vec<(String, f64)> = c.keyframes.iter().flatten().map(|(n, l)| (n.clone(), first(l))).collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    };
    let named = |l: &[(&str, f64)]| l.iter().map(|(n, v)| (n.to_string(), *v)).collect::<Vec<_>>();
    for id in ["same", "other"] {
        let of = vec!["depth".into(), "ellipse".into(), "subject".into(), "rectangle".into()];
        assert_eq!(shapes(&next, id), (of, vec![1, 2, 3]), "{id}");
        assert_eq!(keys(id).len(), 6, "{id}");
    }
    // The rest is there, each value still on its own mask.
    for id in ["layer", "title"] {
        assert_eq!(shapes(&next, id), (vec!["ellipse".into(), "rectangle".into()], vec![2, 3]), "{id}");
        assert_eq!(keys(id), named(&[("mask.0.x", 41.0), ("mask.1.x", 61.0), ("secondary.2.exposure", 0.5)]), "{id}");
        assert_eq!(next.clip(id).unwrap().opacity, Some(0.5), "{id}");
        assert!(!maps::has_picture(&next, next.clip(id).unwrap()));
    }
    // Only what was chosen counts.
    let mut left = 0;
    let motion = Attributes { opacity: true, ..Default::default() };
    paste_what_fits(&p, &set, &to, motion, CTX, &mut left).unwrap();
    assert_eq!(left, 0);
}

#[test]
fn a_title_and_an_adjustment_clip_take_no_such_mask() {
    for (media, who) in [("", "A title"), ("a", "An adjustment clip")] {
        for of in ["effects", "color"] {
            let own = match of {
                "effects" => json!({"effects": {"masks": [{"shape": "depth", "map": map()}]}}),
                _ => json!({"color": {"secondaries": [{"id": 1, "window": {"shape": "depth"}, "exposure": -1}]}}),
            };
            let why = opened(json!([clip("x", media, 1, own)])).unwrap_err();
            assert!(why.contains(who) && why.contains("no picture of its own"), "{why}");
        }
    }
}
