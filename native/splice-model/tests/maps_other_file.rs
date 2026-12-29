//! Clicks and maps are of one film: a clip that shows another one's picture has none of them left.

use serde_json::json;
use splice_model::edit::Ids;
use splice_model::edit::attributes::{Attributes, paste_attributes};
use splice_model::edit::clipboard::copy_clips;
use splice_model::edit::multicam::switch_angle;
use splice_model::edit::ops::Ctx;
use splice_model::edit::replace::replace_clip;
use splice_model::maps::unclicked;
use splice_model::migrate::open_any;
use splice_model::schema::{Clip, Mask};
use splice_model::{MediaId, Time, ValidProject};

fn at(t: i64) -> Ctx<'static> {
    Ctx { time: Time::from_secs(t), selected: Some("c"), linking: true, block: None }
}

/// `c` with a magic mask of its own, one as a correction's window and a depth mask, `d` beside it.
fn project(media: &str) -> ValidProject {
    let map = json!({"id": "0123456789abcdef0123456789abcdef", "source": [0.0, 4.0]});
    let subject =
        json!({"shape": "subject", "map": map, "clicks": [{"time": 0, "x": 50, "y": 50, "keep": true, "object": 0}]});
    let video = |id: &str| json!({"id": id, "name": id, "src": format!("/{id}.mov"), "type": "video", "duration": 20});
    let angle = |id: &str| json!({"name": id, "mediaId": id, "offset": 0, "duration": 20});
    let p = json!({"name": "t", "width": 1920, "height": 1080, "fps": 25,
        "media": [video("a"), video("b"), {"id": "cams", "name": "cams", "src": "", "type": "video", "duration": 20,
            "multicam": {"sync": "start", "angles": [angle("a"), angle("b")]}}],
        "clips": [{"id": "c", "type": "video", "mediaId": media, "track": 1, "start": 0, "duration": 4, "in": 1,
                "effects": {"masks": [subject, {"shape": "depth", "map": map}, {"shape": "ellipse"}]},
                "color": {"brightness": 100, "contrast": 100, "saturation": 100, "secondaries": [{"id": 1, "window": subject}]}},
            {"id": "d", "type": "video", "mediaId": "b", "track": 2, "start": 0, "duration": 4, "in": 0}]});
    ValidProject::check(open_any(&p.to_string()).unwrap().project).unwrap()
}

fn all(c: &Clip) -> Vec<&Mask> {
    let own = c.effects.iter().flat_map(|e| e.masks.iter().flatten());
    own.chain(splice_model::secondary::list(c).iter().filter_map(|s| s.window.as_ref())).collect()
}

/// Whether what a clip's masks have of a film is all there (`false`: none of it is).
fn has_it(p: &ValidProject, id: &str) -> bool {
    let c = p.clip(id).unwrap();
    let all = all(c);
    assert_eq!(all.iter().map(|m| m.shape.as_str()).collect::<Vec<_>>(), ["subject", "depth", "ellipse", "subject"]);
    let there: Vec<bool> = all.iter().map(|m| m.map.is_some() || m.clicks.is_some()).collect();
    assert!(there == [true, true, false, true] || there == [false; 4], "{there:?}");
    assert_eq!(unclicked(c), if there[0] { 0 } else { 2 });
    there[0]
}

#[test]
fn a_replaced_shot_has_no_clicks_of_the_old_one() {
    let p = project("a");
    assert!(has_it(&p, "c"));
    let other = replace_clip(&p, "c", &MediaId::from("b"), at(0), &mut false).unwrap().unwrap();
    assert!(!has_it(&other, "c"));
    // The same film by another name in the bin is the same picture.
    let mut same = p.to_project();
    let again = splice_model::schema::Media { id: "a2".into(), ..(*same.media[0]).clone() };
    same.media.push(std::sync::Arc::new(again));
    let same = ValidProject::check(same).unwrap();
    let same = replace_clip(&same, "c", &MediaId::from("a2"), at(0), &mut false).unwrap().unwrap();
    assert!(has_it(&same, "c"));
}

#[test]
fn attributes_pasted_on_another_film_bring_no_clicks() {
    let p = project("a");
    let set = copy_clips(&p, &["c".into()], false).unwrap();
    let what = Attributes { effects: true, colour: true, ..Attributes::default() };
    let next = paste_attributes(&p, &set, &["d".into()], what, at(0)).unwrap().unwrap();
    assert!(!has_it(&next, "d") && has_it(&next, "c"));
}

#[test]
fn another_angle_has_no_clicks_of_the_one_before() {
    let p = project("cams");
    let made = switch_angle(&p, 1, false, at(2), &mut Ids::counter("n-")).unwrap().unwrap();
    assert!(!has_it(&made.project, "c"));
    // Cut there: the part before the cut shows the film they were made in.
    let made = switch_angle(&p, 1, true, at(2), &mut Ids::counter("n-")).unwrap().unwrap();
    assert!(made.cut && has_it(&made.project, "c") && !has_it(&made.project, &made.clip));
}
