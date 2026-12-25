//! A title's style: what is taken, refused and read from a damaged project, a whole look put on
//! it, its look pasted on another title, and what is named when a file cannot carry it.

use serde_json::{Map, Value, json};
use splice_model::edit::attributes::{Attributes, paste_attributes};
use splice_model::edit::clipboard::copy_clips;
use splice_model::edit::ops::Ctx;
use splice_model::edit::titles::{STYLE, StyleOf, TitlePatch, clean_style, left_out, roll_name, set_title};
use splice_model::migrate::open_any;
use splice_model::{ClipId, Project, Time, ValidProject};

const CTX: Ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };

fn project(styles: &[Value]) -> ValidProject {
    let clip = |(i, s): (usize, &Value)| {
        json!({"id": format!("t{i}"), "mediaId": null, "type": "title", "track": i + 1, "start": 0, "duration": 4,
            "in": 0, "title": format!("Text {i}"), "titleStyle": s})
    };
    let clips: Vec<Value> = styles.iter().enumerate().map(clip).collect();
    let p = json!({"name": "t", "width": 1920, "height": 1080, "fps": 25, "media": [], "clips": clips});
    let p: Project = open_any(&p.to_string()).unwrap().project;
    ValidProject::check(p).unwrap()
}

fn style(p: &ValidProject, id: &str) -> Map<String, Value> {
    p.clip(id).unwrap().title_style.as_ref().and_then(Value::as_object).cloned().unwrap_or_default()
}

fn map(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap()
}

#[test]
fn every_part_of_a_look_takes_its_own_values_and_no_others() {
    let p = project(&[json!({})]);
    let good = [
        ("fontWeight", json!(650), json!(0)),
        ("fontStyle", json!("italic"), json!("slanted")),
        ("letterSpacing", json!(-20), json!(201)),
        ("lineSpacing", json!(50), json!(49)),
        ("shadow", json!(false), json!("no")),
        ("shadowColor", json!("#aabbcc"), json!("#abc")),
        ("shadowX", json!(-20), json!(-21)),
        ("shadowBlur", json!(20), json!(f64::MAX)),
        ("shadowOpacity", json!(0), json!(101)),
        ("box", json!(true), json!(1)),
        ("boxOpacity", json!(100), json!(-1)),
        ("boxPadding", json!(20), json!(null)),
        ("boxRadius", json!(3), json!([3])),
        ("fontFamily", json!("Some Font"), json!("  ")),
    ];
    for (key, yes, no) in good {
        let next = set_title(&p, "t0", &TitlePatch::one(key, yes.clone()), CTX).unwrap().unwrap();
        assert_eq!(style(&next, "t0")[key], yes, "{key}");
        assert!(set_title(&p, "t0", &TitlePatch::one(key, no.clone()), CTX).is_err(), "{key}: {no}");
    }
    assert!(set_title(&p, "t0", &TitlePatch::one("sparkle", 1), CTX).is_err(), "no such thing");
}

#[test]
fn damaged_values_of_a_project_read_as_the_plain_look_or_the_nearest() {
    let bad = map(json!({"fontSize": 1e300, "letterSpacing": "wide", "shadow": 7, "boxColor": "red", "boxOpacity": -5,
        "fontStyle": {}, "fontFamily": "", "align": "justify"}));
    let s = StyleOf::map(&bad);
    assert_eq!((s.number("fontSize"), s.number("letterSpacing"), s.number("boxOpacity")), (100.0, 0.0, 0.0));
    assert!(s.flag("shadow") && !s.flag("box"));
    assert_eq!((s.colour("boxColor"), s.choice("fontStyle"), s.choice("align")), ("#000000", "normal", "center"));
    assert_eq!(s.family(), "DM Sans");
    assert_eq!(s.number_or_none("shadowX"), None, "three pixels, not a percentage");
    assert!(clean_style(&bad).is_empty());
}

#[test]
fn a_whole_look_replaces_the_last_one_in_one_edit() {
    let p = project(&[json!({"color": "#ff0000", "box": true, "x": 10, "ofAnotherProgram": 5})]);
    let look = map(json!({"fontSize": 12, "boxRadius": "x", "ofAnotherProgram": 6}));
    let next = set_title(&p, "t0", &TitlePatch::look(&look), CTX).unwrap().unwrap();
    assert_eq!(Value::Object(style(&next, "t0")), json!({"ofAnotherProgram": 5, "fontSize": 12}));
    assert_eq!(next.clip("t0").unwrap().title.as_deref(), Some("Text 0"));
    let plain = set_title(&project(&[json!({"box": true})]), "t0", &TitlePatch::look(&Map::new()), CTX);
    assert_eq!(plain.unwrap().unwrap().clip("t0").unwrap().title_style, None);
}

#[test]
fn a_look_is_pasted_without_the_place_and_the_place_with_motion() {
    let p = project(&[json!({"color": "#00ff00", "box": true, "x": 20, "y": 30}), json!({"strokeWidth": 3, "x": 70})]);
    let set = copy_clips(&p, &[ClipId::from("t0")], false).unwrap();
    let paste = |what| {
        let next = paste_attributes(&p, &set, &[ClipId::from("t1")], what, CTX).unwrap().unwrap();
        assert_eq!(next.clip("t1").unwrap().title.as_deref(), Some("Text 1"));
        Value::Object(style(&next, "t1"))
    };
    let title = Attributes { title: true, ..Default::default() };
    assert_eq!(paste(title), json!({"color": "#00ff00", "box": true, "x": 70}));
    let motion = Attributes { motion: true, ..Default::default() };
    assert_eq!(paste(motion), json!({"strokeWidth": 3, "x": 20, "y": 30}));
    let both = Attributes { title: true, motion: true, ..Default::default() };
    assert_eq!(paste(both), json!({"color": "#00ff00", "box": true, "x": 20, "y": 30}));
}

#[test]
fn what_only_footage_has_is_not_pasted_on_a_title() {
    let p = json!({"name": "t", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "m", "name": "m.mp4", "src": "m.mp4", "type": "video", "duration": 20}],
        "clips": [
            {"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0, "speed": 2,
                "effects": {"key": {"color": "#0000ff", "similarity": 30}, "blend": "screen",
                    "stabilize": {"enabled": true, "smoothing": 50}}},
            {"id": "w", "mediaId": "m", "type": "video", "track": 1, "start": 8, "duration": 4, "in": 0},
            {"id": "t0", "mediaId": null, "type": "title", "track": 2, "start": 0, "duration": 4, "in": 0, "title": "A",
                "effects": {"key": {"color": "#00ff00", "similarity": 10}}}]});
    let p = ValidProject::check(open_any(&p.to_string()).unwrap().project).unwrap();
    let set = copy_clips(&p, &[ClipId::from("v")], false).unwrap();
    let what =
        Attributes { effects: true, speed: true, motion: true, opacity: true, colour: true, ..Default::default() };
    let next = paste_attributes(&p, &set, &[ClipId::from("t0"), ClipId::from("w")], what, CTX).unwrap().unwrap();
    let (title, picture) = (next.clip("t0").unwrap(), next.clip("w").unwrap());
    let fx = title.effects.clone().unwrap();
    assert!(fx.key.is_none() && fx.stabilize.is_none() && fx.blend.is_some(), "{fx:?}");
    assert_eq!(
        (title.speed, title.duration, title.ramp().is_some()),
        (p.clip("t0").unwrap().speed, p.clip("t0").unwrap().duration, false)
    );
    // A picture gets them.
    assert!(picture.effects.as_ref().is_some_and(|f| f.key.is_some()) && picture.speed != p.clip("w").unwrap().speed);
}

#[test]
fn what_a_file_leaves_out_is_named_once_and_only_when_it_shows() {
    let all: Vec<&str> = STYLE.iter().map(|s| s.0).collect();
    let full = map(json!({"fontWeight": 700, "shadowX": 1, "shadowY": 1, "boxPadding": 3, "strokeColor": "#ff0000"}));
    assert_eq!(left_out(&full, &[]), ["a weight", "a shadow offset"], "no box, no outline");
    assert!(left_out(&full, &all).is_empty());
    let off = map(json!({"shadow": false, "shadowBlur": 3, "fontWeight": 400.0, "color": "#FFFFFF"}));
    assert_eq!(left_out(&off, &[]), ["a shadow"]);
    assert!(left_out(&Map::new(), &[]).is_empty());
}

#[test]
fn a_title_that_moves_has_room_for_a_whole_roll_and_one_that_stands_has_not() {
    let p = project(&[json!({"motion": "roll", "x": 40}), json!({"x": 10, "color": "#112233"})]);
    let put = |p: &ValidProject, id: &str, patch: TitlePatch| set_title(p, id, &patch, CTX).map(|n| n.unwrap());
    let text = |t: String| TitlePatch { text: Some(t), ..Default::default() };
    // Two thousand lines, and 64 KB, of which a letter can be more than one byte.
    let long = put(&p, "t0", text(vec!["a"; 2000].join("\n"))).unwrap();
    assert!(put(&p, "t0", text(vec!["a"; 2001].join("\n"))).is_err());
    assert!(put(&p, "t0", text("é".repeat(32 << 10))).is_ok());
    assert!(put(&p, "t0", text("é".repeat((32 << 10) + 1))).is_err());
    assert!(put(&p, "t1", text("a".repeat(501))).is_err());
    // Both at once: what it is afterwards counts.
    let roll = TitlePatch { text: Some("a".repeat(501)), ..TitlePatch::one("motion", "crawlLeft") };
    assert!(put(&p, "t1", roll).is_ok());
    assert!(put(&long, "t0", TitlePatch::one("motion", "none")).is_err(), "too long to stand still");
    assert!(put(&long, "t0", TitlePatch::one("motion", "crawlRight")).is_ok());
    // A look put on it, or another title's pasted, leaves it moving.
    let look =
        put(&long, "t0", TitlePatch::look(&map(json!({"fontSize": 5, "motion": "none", "motionHold": 3})))).unwrap();
    assert_eq!(Value::Object(style(&look, "t0")), json!({"motion": "roll", "fontSize": 5}));
    let ids = |i: &str| [ClipId::from(i)];
    let what = Attributes { motion: true, title: true, ..Default::default() };
    let pasted = paste_attributes(&long, &copy_clips(&long, &ids("t1"), false).unwrap(), &ids("t0"), what, CTX);
    let pasted = pasted.unwrap().unwrap();
    assert_eq!(Value::Object(style(&pasted, "t0")), json!({"motion": "roll", "x": 10, "color": "#112233"}));
    // The formats that have no roll name it once, not its hold and its ease.
    let full = map(json!({"motion": "roll", "motionStart": true, "motionHold": 2, "motionGap": 9}));
    assert_eq!(left_out(&full, &[]), ["a roll or crawl"]);
    assert!(left_out(&map(json!({"motionHold": 2})), &[]).is_empty());
}

#[test]
fn a_roll_is_called_by_its_first_words() {
    let of = |text: &str, motion: &str| roll_name(text, Some(&json!({"motion": motion})));
    assert_eq!(of("\n \n# Cast\nRole\tName", "roll").as_deref(), Some("Cast"));
    assert_eq!(of("# Cast", "crawlLeft").as_deref(), Some("# Cast"), "a crawl has no headings");
    assert_eq!(of("Role\tName\nRole", "roll").as_deref(), Some("Role Name"));
    assert_eq!(of(&"é".repeat(61), "roll"), Some("é".repeat(60) + "…"));
    assert_eq!((of("", "roll").as_deref(), of("Cast", "none"), roll_name("Cast", None)), (Some(""), None, None));
}
