//! A title's style: what is taken, refused and read from a damaged project, a whole look put on
//! it, its look pasted on another title, and what is named when a file cannot carry it.

use serde_json::{Map, Value, json};
use splice_model::edit::attributes::{Attributes, paste_attributes};
use splice_model::edit::caption_style::{CAPTION_STYLE, caption_style, plain, set_caption_style};
use splice_model::edit::clipboard::copy_clips;
use splice_model::edit::ops::Ctx;
use splice_model::edit::titles::{LineStyle, STYLE, StyleOf, TitlePatch, clean_style, left_out, roll_name, set_title};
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
fn a_line_has_a_size_a_weight_and_a_name_and_says_nothing_more() {
    let p = project(&[json!({"fontSize": 9}), Value::Null]);
    let set = |p: &ValidProject, id: &str, v: Value| set_title(p, id, &TitlePatch::one("lines", v), CTX);
    let lines = json!([{"name": "Name"}, {"name": "Role", "size": 65, "weight": 400}]);
    let next = set(&p, "t0", lines.clone()).unwrap().unwrap();
    assert_eq!(style(&next, "t0")["lines"], lines);
    let read = |v: Value| StyleOf::map(&map(json!({ "lines": v }))).lines();
    let of = |name: &str, size: f64, weight: Option<f64>| LineStyle { name: name.into(), size, weight };
    assert_eq!(read(lines), [of("Name", 100.0, None), of("Role", 65.0, Some(400.0))]);
    let long = "n".repeat(41);
    for bad in [
        json!({"size": 50}),
        json!([5]),
        json!([{"size": 401}]),
        json!([{"size": "50"}]),
        json!([{"weight": 0}]),
        json!([{"weight": null}]),
        json!([{"name": long}]),
        json!([{"name": " a"}]),
        json!([{"colour": "#ffffff"}]),
        vec![json!({}); 21].into(),
    ] {
        assert!(set(&p, "t0", bad.clone()).is_err(), "{bad}");
    }
    // A damaged project reads as the nearest there is.
    assert_eq!(
        read(json!([{"size": 1e9, "weight": "x", "name": 5}, null])),
        [of("", 400.0, None), of("", 100.0, None)]
    );
    assert_eq!(read(json!([{"name": format!("\n{long}")}]))[0].name.len(), 40);
    assert_eq!(read(vec![json!({}); 500].into()).len(), 20);
    // None of them is no key, and a title that had nothing else is as it was.
    let next = set(&p, "t1", json!([{"size": 50}])).unwrap().unwrap();
    let back = set(&next, "t1", json!([])).unwrap().unwrap();
    assert_eq!(back.clip("t1"), p.clip("t1"));
    // What a file cannot carry is named where it shows, and a name alone does not.
    let named = |v: Value| left_out(&map(v), &[]);
    assert_eq!(named(json!({"lines": [{}, {"size": 65}]})), ["line sizes and weights"]);
    assert!(named(json!({"lines": [{"name": "Name"}, {}]})).is_empty());
    assert_eq!(named(json!({"lines": [{"size": 65}], "motion": "roll"})), ["a roll or crawl"], "a roll has none");
}

#[test]
fn the_captions_have_a_look_of_their_own_only_when_they_are_given_one() {
    let p = project(&[Value::Null]);
    let stored = |p: &ValidProject| p.extra.get(CAPTION_STYLE).cloned();
    let set = |p: &ValidProject, patch: TitlePatch| set_caption_style(p, Some(&patch), CTX);
    assert_eq!((stored(&p), caption_style(&p)), (None, plain()));
    let top = set(&p, TitlePatch::one("captionPlace", "top")).unwrap().unwrap();
    let mut whole = plain();
    whole.insert("captionPlace".into(), "top".into());
    assert_eq!(stored(&top), Some(Value::Object(whole)), "a whole look: what it does not say is a title's");
    // Putting it back, or asking for the plain look, leaves nothing in the project.
    let back = set(&top, TitlePatch::one("captionPlace", "bottom")).unwrap().unwrap();
    assert!(StyleOf::map(&caption_style(&back)).choice("captionPlace") == "bottom");
    let reset = set_caption_style(&top, None, CTX).unwrap().unwrap();
    assert!(reset.extra == p.extra && reset.clips == p.clips);
    // A title's look: all of it but where a title stands, its lines and how it moves.
    let look = map(json!({"fontSize": 7, "box": false, "x": 3, "y": 4, "lines": [{"size": 50}], "captionChars": 11}));
    let next = set(&top, TitlePatch::look(&look)).unwrap().unwrap();
    assert_eq!(stored(&next), Some(json!({"fontSize": 7, "box": false, "captionPlace": "top"})));
    for (key, bad) in [
        ("captionMargin", json!(4)),
        ("captionChars", json!(5)),
        ("captionPlace", json!("left")),
        ("x", json!(5)),
        ("motion", json!("roll")),
        ("lines", json!([])),
        ("fontSize", json!(0)),
    ] {
        assert!(set(&p, TitlePatch::one(key, bad)).is_err(), "{key}");
    }
    assert!(set_title(&p, "t0", &TitlePatch::one("captionPlace", "top"), CTX).is_err(), "a title has none");
    assert!(clean_style(&map(json!({"captionPlace": "top"}))).is_empty());
}

#[test]
fn a_project_with_these_keys_is_the_same_after_it_is_saved_and_opened() {
    use splice_model::migrate::{export_reference, save_native};
    let p = project(&[json!({"lines": [{"name": "Name"}, {"size": 65}]})]);
    let p = set_caption_style(&p, Some(&TitlePatch::one("captionChars", 32)), CTX).unwrap().unwrap();
    for file in [save_native(&p), export_reference(&p).to_string()] {
        let again = open_any(&file).unwrap().project;
        assert_eq!(again.extra.get(CAPTION_STYLE), p.extra.get(CAPTION_STYLE));
        assert_eq!(again.clips[0].title_style, p.clips[0].title_style);
    }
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

/// A caption ends within a day of the start, whichever of its start and length is changed.
#[test]
fn a_caption_ends_within_a_day() {
    use splice_model::edit::captions::{CaptionPatch, add_caption, update_caption};
    let ctx = CTX;
    let secs = |s: f64| Time::from_secs_f64(s).unwrap();
    let p = project(&[]);
    let p = add_caption(&p, "c".into(), secs(10.0), ctx).unwrap().unwrap();
    let patch = |start: Option<f64>, duration: Option<f64>| CaptionPatch {
        text: None,
        start: start.map(secs),
        duration: duration.map(secs),
    };
    let late = update_caption(&p, "c", &patch(Some(86_000.0), Some(400.0)), ctx).unwrap().unwrap();
    assert!(update_caption(&late, "c", &patch(None, Some(1000.0)), ctx).is_err());
    assert!(update_caption(&late, "c", &patch(Some(86_200.0), None), ctx).is_err());
    assert!(add_caption(&p, "d".into(), secs(86_399.0), ctx).is_err());
}

/// A title has no footage before its start: its left edge goes wherever there is room, and what is
/// keyframed on it stays where it was.
#[test]
fn a_title_can_begin_earlier() {
    use splice_model::edit::Edge;
    use splice_model::edit::ops::{roll_edit, slide_clip, trim_edge, with_reference_rounding};
    let title = |id: &str, start: i64, duration: i64| {
        json!({"id": id, "mediaId": null, "type": "title", "track": 1, "start": start, "duration": duration,
            "in": 0, "title": id, "keyframes": {"opacity": [{"time": 0, "value": 0}, {"time": 1, "value": 100}]}})
    };
    let clips = [title("a", 0, 2), title("b", 5, 4), title("c", 9, 4)];
    let p = json!({"name": "t", "width": 1920, "height": 1080, "fps": 25, "media": [], "clips": clips});
    let p = ValidProject::check(open_any(&p.to_string()).unwrap().project).unwrap();
    let s = Time::from_secs;
    let is = |p: &ValidProject, id: &str| (p.clip(id).unwrap().start, p.clip(id).unwrap().duration);
    let trim = |p: &ValidProject, at, ripple| trim_edge(p, "b", Edge::Start, at, ripple, CTX);

    let q = trim(&p, s(3), false).unwrap().expect("longer");
    assert_eq!((is(&q, "b"), is(&q, "c")), ((s(3), s(6)), (s(9), s(4))));
    let up = |p: &ValidProject| {
        let b = p.clip("b").unwrap();
        let full = b.keyframes.as_ref().unwrap()["opacity"].iter().find(|k| k.value == 100.0);
        b.start + full.unwrap().time
    };
    assert_eq!((up(&p), up(&q)), (s(6), s(6)), "the fade ends when it did");
    // (Rippled: it keeps its place, and what follows moves on.)
    let r = trim(&p, s(3), true).unwrap().expect("longer");
    assert_eq!((is(&r, "b"), is(&r, "c")), ((s(5), s(6)), (s(11), s(4))));
    assert!(trim(&p, s(1), false).is_err(), "not over the title before it");
    // The cut between two titles, and a title between its neighbours, go both ways.
    let rolled = roll_edit(&p, "b", "c", s(7), CTX).unwrap().expect("rolled");
    assert_eq!((is(&rolled, "b"), is(&rolled, "c")), ((s(5), s(2)), (s(7), s(6))));
    let slid = slide_clip(&p, "b", Time::ZERO - s(2), CTX).unwrap().expect("slid");
    assert_eq!((is(&slid, "b"), is(&slid, "c")), ((s(3), s(4)), (s(7), s(6))));
    // The reference application's own rule is untouched.
    assert_eq!(with_reference_rounding(|| trim(&p, s(3), false)).unwrap(), None);
}
