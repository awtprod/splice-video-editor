//! Captions in the picture: where they stand, how they are broken into lines and made to fit,
//! when they show, that they are drawn only when asked for, and that an export writes what the
//! monitor shows.

mod common;

use serde_json::{Value, json};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions, ExportOptions};
use splice_model::Project;
use splice_testmedia as tm;

const W: u32 = 640;
const H: u32 = 360;

/// Two seconds of black at 24 a second, with these captions and this style for them.
fn project(captions: Value, style: Option<Value>) -> Project {
    let title = json!({"id": "t", "mediaId": null, "type": "title", "track": 4, "start": 0, "duration": 2, "in": 0,
        "title": ".", "titleStyle": {"fontSize": 2, "color": "#000000", "shadow": false}});
    let mut p = json!({"name": "captions", "width": W, "height": H, "fps": 24, "media": [], "clips": [title],
        "captions": captions});
    if let Some(s) = style {
        p["captionStyle"] = s;
    }
    splice_model::migrate::open_any(&p.to_string()).expect("project opens").project
}

fn said(text: &str) -> Value {
    json!([{"id": "c", "text": text, "start": 0, "duration": 1}])
}

struct Shot {
    px: Vec<f32>,
    notes: Vec<String>,
}

impl Shot {
    fn at(&self, x: u32, y: u32) -> [f32; 3] {
        let i = ((y * W + x) * 4) as usize;
        [self.px[i], self.px[i + 1], self.px[i + 2]]
    }

    /// Where pixels brighter than `than` are: left, top, right (past it), bottom (past it).
    fn over(&self, than: f32) -> Option<[u32; 4]> {
        let on = (0..H).flat_map(|y| (0..W).map(move |x| (x, y)));
        let on = on.filter(|(x, y)| self.at(*x, *y).iter().any(|v| *v > than));
        on.fold(None, |b: Option<[u32; 4]>, (x, y)| {
            let b = b.unwrap_or([x, y, x + 1, y + 1]);
            Some([b[0].min(x), b[1].min(y), b[2].max(x + 1), b[3].max(y + 1)])
        })
    }

    /// How many lines of text there are: groups of rows with anything bright.
    fn lines(&self) -> usize {
        let row = |y: u32| (0..W).any(|x| self.at(x, y)[0] > 0.5);
        (1..H).filter(|y| row(*y) && !row(y - 1)).count()
    }
}

struct Stage {
    engine: Engine,
    gpu: common::TestGpu,
}

impl Stage {
    fn new() -> Option<Stage> {
        let gpu = common::gpu()?;
        let mut engine = Engine::new(&gpu, EngineOptions::default());
        engine.set_captions(true);
        Some(Stage { engine, gpu })
    }

    fn shot(&mut self, p: &Project, frame: i64) -> Shot {
        let r = self.engine.render_frame(&self.gpu, p, frame, p.width, p.height, Strictness::Monitor);
        let (tex, _, report) = r.expect("renders");
        let (_, _, px) = splice_render::read_texture(&self.gpu, &tex).expect("read back");
        Shot { px, notes: report.notices.iter().map(ToString::to_string).collect() }
    }
}

/// White text without a box, in capitals that stand on the line.
fn bare() -> Value {
    json!({"fontSize": 5, "shadow": false})
}

/// A white box behind black text: what the captions take.
fn boxed(more: Value) -> Option<Value> {
    let mut s = json!({"fontSize": 5, "shadow": false, "color": "#000000", "box": true, "boxColor": "#ffffff",
        "boxOpacity": 100, "boxPadding": 1});
    s.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    Some(s)
}

#[test]
fn captions_show_from_their_start_to_their_end_and_only_when_asked_for() {
    let Some(mut s) = Stage::new() else { return };
    let cues = json!([{"id": "a", "text": "HELLO", "start": 0.25, "duration": 0.5},
        {"id": "b", "text": "THERE", "start": 0.5, "duration": 0.5}]);
    let p = project(cues, Some(bare()));
    let lines: Vec<usize> = [0, 5, 6, 11, 12, 17, 18, 23, 24].iter().map(|f| s.shot(&p, *f).lines()).collect();
    assert_eq!(lines, [0, 0, 1, 1, 2, 2, 1, 1, 0], "each to the frame, one under the other where both are on screen");
    let with = s.engine.titles_drawn();
    s.shot(&p, 7);
    assert_eq!(s.engine.titles_drawn(), with, "drawn once for all its frames");
    s.engine.set_captions(false);
    assert_eq!(s.shot(&p, 12).lines(), 0, "not when they are not asked for");
}

#[test]
fn the_block_stands_at_the_margin_whatever_it_says() {
    let Some(mut s) = Stage::new() else { return };
    // 5 % is 18 pixels: one line's box is 1.2 × 18 and 3.6 above and below it.
    for (text, high) in [("x", 28.8), ("Hg", 28.8), ("Hg\nxx", 28.8 + 21.6)] {
        let b = s.shot(&project(said(text), boxed(json!({}))), 0).over(0.5).unwrap();
        assert!(b[3].abs_diff(H - 18) <= 1, "{text:?} ends 5 % up: {b:?}");
        assert!((f64::from(b[3] - b[1]) - high).abs() <= 1.5, "{text:?} {b:?}");
        assert!((b[0] + b[2]).abs_diff(W) <= 2, "{text:?} in the middle: {b:?}");
    }
    let place = |s: &mut Stage, more: Value| s.shot(&project(said("Hg"), boxed(more)), 0).over(0.5).unwrap();
    let b = place(&mut s, json!({"captionPlace": "top", "captionMargin": 10}));
    assert!(b[1].abs_diff(36) <= 1, "{b:?}");
    let b = place(&mut s, json!({"captionMargin": 20}));
    assert!(b[3].abs_diff(H - 72) <= 1, "{b:?}");
    // Left and right: at the edge of the action safe area, 5 % of the width.
    assert!(place(&mut s, json!({"align": "left"}))[0].abs_diff(32) <= 1);
    assert!(place(&mut s, json!({"align": "right"}))[2].abs_diff(W - 32) <= 1);
}

#[test]
fn long_lines_are_broken_and_never_leave_the_frame() {
    let Some(mut s) = Stage::new() else { return };
    let text = "HERE IS A LINE OF SIXTY OR SO CHARACTERS THAT HAS TO BE BROKEN";
    let lines = |s: &mut Stage, chars: u32, size: u32| {
        let mut style = bare();
        style["captionChars"] = chars.into();
        style["fontSize"] = size.into();
        let shot = s.shot(&project(said(text), Some(style)), 0);
        let ink = shot.over(0.2).unwrap();
        assert!(ink[0] >= 32 && ink[2] <= W - 32 && ink[1] >= 17 && ink[3] <= H - 17, "{chars} {size}: {ink:?}");
        assert!(shot.notes.is_empty(), "{:?}", shot.notes);
        (shot.lines(), ink[3] - ink[1])
    };
    assert_eq!(lines(&mut s, 100, 3).0, 1);
    assert_eq!(lines(&mut s, 42, 3).0, 2);
    assert_eq!(lines(&mut s, 20, 3).0, 4);
    // By the room there is, however many characters may be in one.
    let (n, _) = lines(&mut s, 100, 10);
    assert!((3..7).contains(&n), "{n}");
    // Too many of them for the frame are smaller.
    lines(&mut s, 10, 20);
    lines(&mut s, 100, 100);
}

#[test]
fn a_line_has_as_many_characters_as_there_is_room_for_unless_the_style_says_less() {
    let Some(mut s) = Stage::new() else { return };
    let text = "This line of a caption has 56 characters and has room in it";
    let mut lines = |style: Option<Value>| s.shot(&project(said(text), style), 0).lines();
    assert_eq!(lines(None), 1);
    let mut few = bare();
    few["captionChars"] = 42.into();
    assert_eq!(lines(Some(few)), 2);
}

#[test]
fn a_box_stays_within_the_frame_s_safe_width_too() {
    let Some(mut s) = Stage::new() else { return };
    // (One word, so that a line is as long as it can be.)
    for pad in [0, 4, 8] {
        let b = s.shot(&project(said(&"n".repeat(150)), boxed(json!({"boxPadding": pad}))), 0).over(0.5).unwrap();
        assert!((31..45).contains(&b[0]) && b[2] <= W - 31, "{pad}: {b:?}");
    }
}

#[test]
fn tags_are_drawn_or_left_out_and_not_counted() {
    let Some(mut s) = Stage::new() else { return };
    let mut few = bare();
    few["captionChars"] = 12.into();
    let mut shot = |text: &str| {
        let shot = s.shot(&project(said(text), Some(few.clone())), 0);
        assert!(shot.notes.is_empty(), "{text}: {:?}", shot.notes);
        shot
    };
    let plain = shot("HELLO THERE");
    for same in [
        "<u>HELLO</u> THERE",
        "<font color=\"#ff0000\">HELLO THERE</font>",
        "{\\an2}HELLO <v Ann>THERE",
        "<i></i>HELLO THERE",
    ] {
        assert!(shot(same).px == plain.px, "{same}");
    }
    let broken = shot("HELLO THERES <i>YOU</i>");
    assert!(broken.lines() == 2 && broken.px == shot("HELLO THERES\n<i>YOU</i>").px, "12 characters, and no space");
    assert!(shot("I <3 YOU").px != shot("I 3 YOU").px, "an ordinary bracket is drawn");
    assert!(shot("{HELLO}").px != shot("HELLO").px);
    // How far the top of the letters is to the right of their foot.
    let lean = |shot: &Shot| {
        let [_, top, _, foot] = shot.over(0.5).unwrap();
        let left = |y: u32| (0..W).find(|x| shot.at(*x, y)[0] > 0.5).unwrap() as i32;
        left(top + 1) - left(foot - 2)
    };
    let slanted = shot("<i>HHH</i>");
    assert!(lean(&shot("HHH")) == 0 && (1..=5).contains(&lean(&slanted)), "{}", lean(&slanted));
    // To the end of the tag, over the end of a line; not into the next caption.
    let two = shot("<i>HHH\nHHH</i>");
    assert!(two.lines() == 2 && lean(&two) >= 1);
    let light = |s: &Shot| s.px.iter().sum::<f32>();
    assert!(light(&shot("<b>HHH</b>")) > light(&shot("HHH")) + 20.0);
    let next = json!([{"id": "a", "text": "<i>HHH", "start": 0, "duration": 1}, {"id": "b", "text": "HHH", "start": 0, "duration": 1}]);
    let next = s.shot(&project(next, Some(bare())), 0);
    let alone =
        s.shot(&project(json!([{"id": "a", "text": "<i>HHH</i>\nHHH", "start": 0, "duration": 1}]), Some(bare())), 0);
    assert!(next.px == alone.px);
    // In the second caption of a block they are where they were written.
    let next = json!([{"id": "a", "text": "HHH", "start": 0, "duration": 1}, {"id": "b", "text": "H<i>HH</i>", "start": 0, "duration": 1}]);
    let next = s.shot(&project(next, Some(bare())), 0);
    assert!(next.px == s.shot(&project(said("HHH\nH<i>HH</i>"), Some(bare())), 0).px);
    // What is heavier than bold already does not get lighter.
    let mut heavy = bare();
    heavy["fontWeight"] = 900.into();
    let mut heavy = |text: &str| s.shot(&project(said(text), Some(heavy.clone())), 0).px;
    assert!(heavy("<b>HHH</b>") == heavy("HHH") && heavy("HHH") != next.px);
    // Nothing to see is no caption.
    assert!(s.shot(&project(said("<i> </i>"), boxed(json!({}))), 0).over(0.1).is_none());
}

#[test]
fn a_caption_says_which_edge_it_stands_at() {
    let Some(mut s) = Stage::new() else { return };
    let cues = json!([{"id": "a", "text": "{\\an8}ABOVE", "start": 0, "duration": 1}, {"id": "b", "text": "BELOW", "start": 0, "duration": 1}]);
    let mut at = |cues: &Value, place: &str| {
        let b = s.shot(&project(cues.clone(), boxed(json!({"captionPlace": place}))), 0).over(0.5).unwrap();
        (b[1], b[3])
    };
    assert_eq!(at(&cues, "bottom"), (18, H - 18), "one at each edge");
    let (top, foot) = at(&cues, "top");
    assert!(top == 18 && foot < 100, "both at the top, one under the other: {foot}");
    let (top, foot) = at(&said("{\\an2}BELOW"), "top");
    assert!(top > 250 && foot == H - 18, "{top}");
}

#[test]
fn a_clip_s_matte_is_looked_at_without_captions() {
    let Some(mut s) = Stage::new() else { return };
    let p = project(said("HELLO"), Some(bare()));
    s.engine.set_matte_view(Some("other".into()));
    assert!(s.shot(&p, 0).over(0.1).is_none());
    s.engine.set_matte_view(None);
    assert!(s.shot(&p, 0).over(0.5).is_some());
    // Nor is what a correction selects.
    s.engine.set_selection_view(Some(("other".into(), 1)));
    assert!(s.shot(&p, 0).over(0.1).is_none());
    s.engine.set_selection_view(None);
}

#[test]
fn a_caption_longer_than_is_drawn_says_so() {
    let Some(mut s) = Stage::new() else { return };
    let cut = |s: &mut Stage, text: &str| {
        let notes = s.shot(&project(said(text), None), 0).notes;
        assert!(notes.iter().all(|n| n == "captions: a caption is too long to show whole; its end is left out"));
        !notes.is_empty()
    };
    assert!(!cut(&mut s, &"word ".repeat(100)[..499]));
    assert!(cut(&mut s, &"word ".repeat(101)));
    assert!(cut(&mut s, &"a\n".repeat(41)));
}

#[test]
fn an_imported_colour_is_kept_until_the_style_has_one() {
    let Some(mut s) = Stage::new() else { return };
    let cue = json!([{"id": "c", "text": "HHHH", "start": 0, "duration": 1, "fillColor": "#ff0000"}]);
    let colour = |s: &mut Stage, style: Option<Value>| {
        let shot = s.shot(&project(cue.clone(), style), 0);
        let of = |i: usize| (0..W * H).map(|n| shot.at(n % W, n / W)[i]).fold(0.0, f32::max) > 0.9;
        [of(0), of(1), of(2)]
    };
    assert_eq!(colour(&mut s, None), [true, false, false]);
    let mut style = bare();
    assert_eq!(colour(&mut s, Some(style.clone())), [true, false, false]);
    style["color"] = "#00ff00".into();
    assert_eq!(colour(&mut s, Some(style)), [false, true, false]);
}

#[test]
fn an_export_writes_what_the_monitor_shows_only_when_asked() {
    use splice_media::encode::VideoCodec;
    let Some(mut s) = Stage::new() else { return };
    let dir = tm::scratch("burned-captions");
    let cues = json!([{"id": "a", "text": "<i>Burned</i> in", "start": 0, "duration": 1},
        {"id": "b", "text": "{\\an8}Above", "start": 0, "duration": 1}]);
    let p = project(cues, None);
    let shown = s.shot(&p, 3);
    let mut export = |burn: bool| {
        let path = dir.join(format!("{burn}.mkv"));
        let mut o = ExportOptions::picture(VideoCodec::parse("ffv1_444").expect("a codec"));
        o.burn_captions = burn;
        s.engine.set_captions(!burn);
        // (A clip's matte being looked at is nothing to an export.)
        s.engine.set_matte_view(Some("other".into()));
        s.engine.set_selection_view(Some(("other".into(), 1)));
        splice_engine::export(&mut s.engine, &s.gpu, &p, &path, o).expect("exports");
        s.engine.set_matte_view(None);
        s.engine.set_selection_view(None);
        assert_eq!(s.engine.captions(), !burn, "as it was");
        let file = json!({"name": "check", "width": W, "height": H, "fps": 24,
            "media": [{"id": "m", "name": "out", "src": path, "type": "video", "duration": 2}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]});
        s.shot(&splice_model::migrate::open_any(&file.to_string()).unwrap().project, 3)
    };
    let (burned, clean) = (export(true), export(false));
    assert!(clean.over(0.02).is_none(), "none without");
    let far = burned.px.iter().zip(&shown.px).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(shown.over(0.9).is_some() && far < 0.02, "the same picture: {far}");
    let _ = std::fs::remove_dir_all(dir);
}
