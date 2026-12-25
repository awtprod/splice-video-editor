//! Titles' looks and transforms in the exported timelines: what a format has a place for is in
//! the file and comes back, and the rest is named in the report. A title without any of it is
//! written and reported as before.

mod common;

use proptest::prelude::*;
use serde_json::{Value, json};
use splice_interchange::api::{self, Content};
use splice_interchange::media::MediaRoots;

fn project(style: Value, with: Value) -> Value {
    let mut title = json!({"id": "t", "mediaId": null, "type": "title", "track": 1, "start": 0, "duration": 4,
        "in": 0, "title": "Night train", "titleStyle": style});
    for (k, v) in with.as_object().unwrap() {
        title[k] = v.clone();
    }
    json!({"name": "titles", "width": 1920, "height": 1080, "fps": 25, "media": [], "clips": [title]})
}

/// The file `format` makes, its report, and the title read back.
fn through(p: &Value, format: &str) -> (String, String, Option<Value>) {
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    let options = json!({"formats": [format], "unknownTimecode": "zero", "startTimecode": 0});
    let exported = api::export_timeline(p, &options, &env).unwrap_or_else(|e| panic!("{format}: {}", e.message));
    let report = exported.to_json()["report"].as_str().unwrap_or_default().to_string();
    let suffix = if format == "xmeml" { ".xml" } else { format };
    let found = exported.files.iter().find_map(|(name, content)| match content {
        Content::Text(text) if name.ends_with(suffix) => Some((name.clone(), text.clone())),
        _ => None,
    });
    let Some((name, text)) = found else { return (String::new(), report, None) };
    let options = json!({"fps": 25, "width": 1920, "height": 1080});
    let back = api::import_timeline(&name, &text, &options, &env).unwrap_or_else(|e| panic!("{format}: {}", e.message));
    let title = back["clips"].as_array().and_then(|c| c.iter().find(|c| c["type"] == "title")).cloned();
    (text, report, title)
}

/// Where a title's anchor lands in the frame, percent of its height from the middle, right and
/// down.
fn lands(c: &Value) -> (f64, f64) {
    let n = |v: &Value, d: f64| v.as_f64().unwrap_or(d);
    let (tf, st) = (&c["transform"], &c["titleStyle"]);
    let aspect = 1920.0 / 1080.0;
    let (x, y) = ((n(&st["x"], 50.0) - 50.0) * aspect, n(&st["y"], 78.0) - 50.0);
    let (s, c) = n(&tf["rotation"], 0.0).to_radians().sin_cos();
    let k = n(&tf["scale"], 100.0) / 100.0;
    (k * (x * c - y * s) + n(&tf["x"], 0.0) * aspect, k * (x * s + y * c) + n(&tf["y"], 0.0))
}

fn close(a: &Value, b: f64) -> bool {
    a.as_f64().is_some_and(|a| (a - b).abs() < 0.01)
}

const PLAIN: &str = r##"{"fontFamily": "DM Sans", "fontSize": 8, "x": 50, "y": 78, "color": "#ffffff"}"##;

fn plain() -> Value {
    serde_json::from_str(PLAIN).unwrap()
}

fn dressed() -> Value {
    json!({"fontFamily": "Splice Test Sans", "fontSize": 10, "x": 20, "y": 30, "align": "left", "color": "#ffcc00",
        "fontWeight": 700, "fontStyle": "italic", "letterSpacing": 12, "lineSpacing": 140, "strokeWidth": 2,
        "shadowBlur": 2, "box": true, "boxOpacity": 40})
}

#[test]
fn a_plain_title_is_written_and_reported_as_before() {
    for format in ["fcpxml", "xmeml"] {
        let (text, report, _) = through(&project(plain(), json!({})), format);
        for new in ["fontFace", "bold=", "fontstyle", "adjust-transform scale", "Basic Motion"] {
            assert!(!text.contains(new), "{format}: {new}");
        }
        assert!(!report.contains("look is not all carried"), "{format}: {report}");
        // Settings of a shadow or box that is off are nothing lost.
        let mut off = plain();
        for (k, v) in [("shadow", json!(false)), ("shadowBlur", json!(4)), ("boxRadius", json!(3))] {
            off[k] = v;
        }
        let (_, report, _) = through(&project(off, json!({})), format);
        assert!(!report.contains("box") && !report.contains("softness"), "{format}: {report}");
    }
}

#[test]
fn a_look_is_carried_or_named_in_the_report() {
    let p = project(dressed(), json!({}));
    let (_, report, back) = through(&p, "fcpxml");
    let style = &back.expect("a title")["titleStyle"];
    assert_eq!((&style["fontWeight"], &style["fontStyle"]), (&json!(700.0), &json!("italic")));
    let lost = "a letter spacing, a line spacing, an outline, a box, a box opacity left out";
    assert!(report.contains(lost), "{report}");
    assert!(report.contains("drop shadow is not carried"), "{report}");

    let (text, report, _) = through(&p, "xmeml");
    let at = text.find("<parameterid>fontstyle</parameterid>").expect("the style parameter");
    assert!(text[at..].contains("<value>4</value>"), "bold and italic");
    let lost = "a letter spacing, a line spacing, an outline, a shadow softness, a box, a box opacity left out";
    assert!(report.contains(lost), "{report}");
    let mut light = dressed();
    light["fontWeight"] = json!(300);
    let (_, report, _) = through(&project(light, json!({})), "xmeml");
    assert!(report.contains("a weight, "), "{report}");

    // OpenTimelineIO keeps the whole style beside the clip.
    let (_, _, back) = through(&p, "otio");
    let style = back.expect("a title")["titleStyle"].clone();
    for (k, v) in dressed().as_object().unwrap() {
        assert!(style[k] == *v || close(&style[k], v.as_f64().unwrap_or(f64::NAN)), "{k}: {} for {v}", style[k]);
    }
}

#[test]
fn a_moved_scaled_and_turned_title_comes_back_where_it_was() {
    let with = json!({"transform": {"x": 10, "y": -5, "scale": 150, "rotation": 90}});
    let p = project(dressed(), with);
    let (text, _, back) = through(&p, "fcpxml");
    let back = back.expect("a title");
    let tf = &back["transform"];
    assert!(close(&tf["scale"], 150.0) && close(&tf["rotation"], 90.0), "{tf}\n{text}");
    let (a, b) = (lands(&p["clips"][0]), lands(&back));
    assert!((a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01, "{a:?} {b:?}");

    let (text, report, _) = through(&p, "xmeml");
    assert!(text.contains("Basic Motion") && report.contains("Basic Motion filter"), "{report}");
    let (_, _, back) = through(&p, "otio");
    assert!(close(&back.expect("a title")["transform"]["scale"], 150.0));
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_title_anywhere_comes_back_where_it_was(
        anchor in (0.0..100.0f64, 0.0..100.0f64),
        at in (-60.0..60.0f64, -60.0..60.0f64),
        scale in 10.0..400.0f64,
        rotation in -180.0..180.0f64,
        plain in any::<bool>(),
    ) {
        let mut style = self::plain();
        (style["x"], style["y"]) = (json!(anchor.0), json!(anchor.1));
        let (scale, rotation) = if plain { (100.0, 0.0) } else { (scale, rotation) };
        let with = json!({"transform": {"x": at.0, "y": at.1, "scale": scale, "rotation": rotation}});
        let p = project(style, with);
        let (_, _, back) = through(&p, "fcpxml");
        let back = back.expect("a title");
        let (a, b) = (lands(&p["clips"][0]), lands(&back));
        prop_assert!((a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01, "{a:?} {b:?}: {back}");
        let tf = |k: &str, d: f64| back["transform"][k].as_f64().unwrap_or(d);
        prop_assert!((tf("scale", 100.0) - scale).abs() < 0.01, "{back}");
        prop_assert!((tf("rotation", 0.0) - rotation).abs() < 0.01, "{back}");
        let st = |k: &str| back["titleStyle"][k].as_f64().unwrap();
        prop_assert!((0.0..=100.0).contains(&st("x")) && (0.0..=100.0).contains(&st("y")), "{back}");
    }
}

#[test]
fn a_scale_a_title_cannot_have_is_said() {
    let p = project(plain(), json!({"transform": {"x": 0, "y": 0, "scale": 200, "rotation": 0}}));
    let (text, _, _) = through(&p, "fcpxml");
    assert!(text.contains(r#"scale="2 2""#), "{text}");
    for (scale, said) in [("2 2", false), ("9 9", true), ("2 3", true)] {
        let text = text.replace(r#"scale="2 2""#, &format!(r#"scale="{scale}""#));
        let back = opened("t.fcpxml", &text);
        let warned = back["compatibilityWarnings"].to_string().contains("its scale");
        assert_eq!(warned, said, "{scale}: {}", back["compatibilityWarnings"]);
    }
}

/// The project `text` makes.
fn opened(name: &str, text: &str) -> Value {
    let options = json!({"fps": 25, "width": 1920, "height": 1080});
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    api::import_timeline(name, text, &options, &env).unwrap_or_else(|e| panic!("{}", e.message))
}

#[test]
fn a_title_too_far_off_the_frame_is_said_to_come_back_nearer() {
    let (text, _, _) = through(&project(plain(), json!({})), "fcpxml");
    assert!(text.contains(r#"position="0 -28""#), "{text}");
    let back = opened("t.fcpxml", &text.replace(r#"position="0 -28""#, r#"position="700 -28""#));
    assert!(close(&back["clips"][0]["transform"]["x"], 100.0), "{back}");
    assert!(back["compatibilityWarnings"].to_string().contains("was set to 100"), "{back}");
    // A place that is no number is the frame's edge, as in the reference, and no movement.
    let back = opened("t.fcpxml", &text.replace(r#"position="0 -28""#, r#"position="0 inf""#));
    assert!(close(&back["clips"][0]["titleStyle"]["x"], 50.0) && back["clips"][0]["transform"].is_null(), "{back}");
}

#[test]
fn a_title_whose_movement_cannot_be_read_opens_without_it() {
    let keys = json!([{"time": 0, "value": 0}, {"time": 2, "value": 100}]);
    let with = json!({"transform": {"x": 10, "y": 0, "scale": 100, "rotation": 0}, "keyframes": {"rotation": keys}});
    let (text, _, _) = through(&project(plain(), with), "xmeml");
    for (from, to) in [("<in>0</in>", "<in>1e</in>"), ("<when>0</when>", "<when>abc</when>")] {
        assert!(text.contains(from), "{text}");
        let back = opened("t.xml", &text.replace(from, to));
        let title = &back["clips"][0];
        assert_eq!(title["title"], "Night train", "{back}");
        assert!(title["transform"].is_null() && title["keyframes"].is_null(), "{back}");
        assert!(back["compatibilityWarnings"].to_string().contains("could not be read (<"), "{back}");
    }
}

#[test]
fn a_moved_and_faded_title_comes_back_from_final_cut_7() {
    let keys = json!([{"time": 0, "value": 0}, {"time": 2, "value": 100}]);
    let with = json!({"transform": {"x": 10, "y": -5, "scale": 150, "rotation": 90}, "opacity": 40,
        "keyframes": {"rotation": keys}});
    let (_, _, back) = through(&project(plain(), with.clone()), "xmeml");
    let back = back.expect("a title");
    for (k, v) in with["transform"].as_object().unwrap() {
        assert!(close(&back["transform"][k], v.as_f64().unwrap()), "{k}: {back}");
    }
    assert!(close(&back["opacity"], 40.0), "{back}");
    assert!(close(&back["keyframes"]["rotation"][1]["value"], 100.0), "{back}");
    // The format has no place for the anchor. The reference's words for every title say so.
    let mut style = plain();
    (style["x"], style["y"]) = (json!(20), json!(30));
    let (_, report, _) = through(&project(style, json!({})), "xmeml");
    assert!(report.contains("position may differ") && !report.contains("left out"), "{report}");
}

#[test]
fn animated_movement_that_is_not_carried_is_said() {
    let keys = json!([{"time": 0, "value": 0}, {"time": 2, "value": 100}]);
    let p = project(plain(), json!({"keyframes": {"x": keys, "opacity": keys}}));
    let (text, report, _) = through(&p, "fcpxml");
    assert!(report.contains("animated position, scale and rotation are not carried"), "{report}");
    assert_eq!(text.matches("<adjust-transform").count(), 1, "{text}");
    assert!(text.contains("adjust-blend"));
    let (_, report, _) = through(&project(plain(), json!({"keyframes": {"opacity": keys}})), "fcpxml");
    assert!(!report.contains("animated position"), "{report}");
}

#[test]
fn a_credit_roll_is_carried_by_otio_and_named_elsewhere() {
    let lines: Vec<String> = (0..700).map(|i| format!("Role {i}\tSomebody {i}")).collect();
    let mut style = plain();
    for (k, v) in
        [("motion", json!("roll")), ("motionEnd", json!(true)), ("motionHold", json!(2)), ("motionGap", json!(6))]
    {
        style[k] = v;
    }
    let text = lines.join("\n");
    let p = project(style.clone(), json!({"title": text}));
    let (_, _, back) = through(&p, "otio");
    let back = back.unwrap();
    assert!(back["title"] == json!(text), "all of the text");
    for (k, v) in style.as_object().unwrap() {
        let got = &back["titleStyle"][k];
        assert!(got == v || got.as_f64().is_some_and(|g| Some(g) == v.as_f64()), "{k}: {got} for {v}");
    }
    for format in ["fcpxml", "xmeml"] {
        let (file, report, _) = through(&p, format);
        assert!(file.contains("Somebody 699"), "{format}: all of the text");
        assert!(report.contains("not all carried: a roll or crawl left out"), "{format}: {report}");
        assert!(report.contains("Role 0 Somebody 0 (V") && !report.contains("Somebody 1"), "a short name: {report}");
        assert!(!report.contains("Role 0\tSomebody"), "on one line: {report}");
        // A roll that begins with blank lines and a heading is called by its first words.
        let p = project(style.clone(), json!({"title": "\n\n# Cast\nRole\tSomebody"}));
        let (file, report, _) = through(&p, format);
        assert!(!report.contains("Title (V") && !report.contains("\"\""), "{report}");
        let name = if format == "xmeml" { "<name>Cast</name>" } else { "name=\"Cast\"" };
        assert!(report.contains("Cast (V") && file.contains(name), "{format}: {report}");
    }
    // Blank lines and tabs at either end are part of it, but of nothing that stands still.
    let ends = "\n\n\tSomebody\nRole\t\n\n";
    let title = |style: Value| through(&project(style, json!({"title": ends})), "otio").2.unwrap()["title"].clone();
    assert_eq!((title(style.clone()), title(plain())), (json!(ends), json!("Somebody\nRole")));
    // A title that stands still is cut where the reference cuts it.
    let (_, _, still) = through(&project(plain(), json!({"title": text})), "otio");
    assert_eq!(still.unwrap()["title"].as_str().unwrap().chars().count(), 2000);
}

#[test]
fn line_styles_are_carried_by_otio_and_named_elsewhere_with_every_line_of_the_text() {
    let mut style = plain();
    style["lines"] = json!([{"name": "Name"}, {"name": "Role", "size": 65, "weight": 400}]);
    let p = project(style.clone(), json!({"title": "Ada\nEngineer"}));
    let (_, _, back) = through(&p, "otio");
    let lines = back.unwrap()["titleStyle"]["lines"].clone();
    assert_eq!((&lines[0]["name"], lines[1]["size"].as_f64()), (&json!("Name"), Some(65.0)));
    for format in ["fcpxml", "xmeml"] {
        let (file, report, _) = through(&p, format);
        assert!(
            file.contains("Ada\nEngineer") || file.contains("Ada&#13;Engineer") || file.contains("Ada&#10;Engineer")
        );
        assert!(report.contains("not all carried: line sizes and weights left out"), "{format}: {report}");
    }
}

#[test]
fn the_look_of_the_captions_is_named_only_where_there_is_one() {
    const LOOK: &str = "How the captions look is not exported";
    for format in ["fcpxml", "xmeml", "otio"] {
        let mut p = project(plain(), json!({}));
        p["captions"] = json!([{"id": "a", "text": "One", "start": 0, "duration": 1},
            {"id": "b", "text": "Two", "start": 1, "duration": 1}]);
        assert!(!through(&p, format).1.contains(LOOK), "{format}");
        p["captionStyle"] = json!({"fontSize": 6});
        assert_eq!(through(&p, format).1.matches(LOOK).count(), 1, "{format}");
        p["captions"] = json!([]);
        assert!(!through(&p, format).1.contains(LOOK), "{format}: there are none");
    }
}
