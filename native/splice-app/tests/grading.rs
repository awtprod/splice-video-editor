//! The colour page's tone, vibrance and curves over hue, brightness and saturation, through
//! scripted interface sessions on the software GPU.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, type_text};
use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, KeyEdit, SelectMode};
use splice_app::grade;
use splice_app::input_colour::InputChoice;
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_model::edit::ops::PlaceMode;
use splice_model::grade::{CURVES, TONE};
use splice_model::schema::{Clip, ClipKind};
use splice_model::{ClipId, FrameRate, Time};
use splice_testmedia as tm;

type App<'a> = Harness<'a, SpliceApp>;

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The test picture: dark, middle and light grey, a weak and a strong colour.
const TILES: [[f64; 3]; 5] = [[0.12; 3], [0.5; 3], [0.9; 3], [0.4, 0.45, 0.5], [0.7, 0.2, 0.2]];

fn tiles(dir: &Path, name: &str, patches: &[[f64; 3]]) -> PathBuf {
    let path = dir.join(name);
    tm::chart(&path, patches, false, 96, "");
    path
}

/// A project with these files one after the other on V1, the first clip selected and the colour
/// page open.
fn opened<'a>(dir: &Path, files: &[PathBuf]) -> Option<(App<'a>, Vec<ClipId>)> {
    let (mut app, rs) = gpu_app(dir)?;
    let rate = FrameRate::new(24, 1).unwrap();
    let (width, height) = (tm::PATCH * TILES.len() as u32, tm::PATCH);
    app.run(Command::NewProject { name: "Grading".into(), width, height, rate }).unwrap();
    app.run(Command::Import(files.to_vec())).unwrap();
    common::wait_probes(&mut app);
    for f in files {
        let id = common::media_id(&app, f);
        app.run(Command::OpenSource(id)).unwrap();
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let mut clips: Vec<_> = app.doc.project().clips.iter().filter(|c| c.kind == ClipKind::Video).collect();
    clips.sort_by_key(|c| c.start);
    let clips: Vec<ClipId> = clips.into_iter().map(|c| c.id.clone()).collect();
    app.run(Command::Select(vec![clips[0].clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Colour);
    let mut h = harness(app, Some(rs), [1600.0, 1400.0]);
    settle(&mut h);
    Some((h, clips))
}

fn settle(h: &mut App<'_>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut still = 0;
    while still < 3 {
        h.step();
        let a = h.state();
        let there = a.program.last != Drawn::Waiting && a.program.renderer.shown() == Some((a.doc.editor.time, false));
        still = if there { still + 1 } else { 0 };
        assert!(Instant::now() < deadline, "the program monitor did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn point(h: &mut App<'_>, pos: Pos2, pressed: bool) {
    h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    h.step();
}

fn click_at(h: &mut App<'_>, pos: Pos2, times: usize) {
    // (A step of the harness is a quarter of a second.)
    h.ctx.options_mut(|o| o.input_options.max_double_click_delay = if times > 1 { 1.0 } else { 0.1 });
    h.event(Event::PointerMoved(pos));
    h.step();
    for _ in 0..times {
        point(h, pos, true);
        point(h, pos, false);
    }
    settle(h);
}

fn drag_with(h: &mut App<'_>, from: Pos2, to: Pos2, during: impl FnOnce(&mut App<'_>)) {
    h.event(Event::PointerMoved(from));
    h.step();
    point(h, from, true);
    for i in 1..=8 {
        h.event(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
    during(h);
    point(h, to, false);
    settle(h);
}

/// Scrolls the panel until the control is in view and still; where it is.
fn reveal(h: &mut App<'_>, role: Role, label: &str) -> egui::Rect {
    h.get_by_role_and_label(role, label).scroll_to_me();
    let (mut at, mut still) = (egui::Rect::NOTHING, 0);
    while still < 3 {
        h.step();
        let now = h.get_by_role_and_label(role, label).rect();
        still = if now == at { still + 1 } else { 0 };
        at = now;
    }
    at
}

fn enter(h: &mut App<'_>, label: &str, text: &str) {
    reveal(h, Role::SpinButton, label);
    h.get_by_role_and_label(Role::SpinButton, label).click();
    h.step();
    h.step();
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, text);
    press(h, Modifiers::NONE, Key::Enter);
    settle(h);
}

fn clip_of(h: &App<'_>, id: &ClipId) -> Clip {
    (**h.state().doc.project().clip(id).unwrap()).clone()
}

fn tone(h: &App<'_>, id: &ClipId, field: &str) -> Option<f64> {
    clip_of(h, id).color.as_ref().and_then(|c| c.tone(field))
}

fn depth(h: &App<'_>) -> usize {
    h.state().doc.editor.undo_depth()
}

/// The monitor's display codes in the middle of each tile.
fn shown(h: &App<'_>) -> Vec<[i32; 3]> {
    let gpu = h.state().gpu.clone().unwrap();
    let (w, hh, px) = h.state().program.view.read_display(&gpu).unwrap();
    let n = TILES.len() as u32;
    let at = |i: u32| (((hh / 2) * w + (2 * i + 1) * w / n / 2) * 4) as usize;
    (0..n).map(|i| [0, 1, 2].map(|c| i32::from(px[at(i) + c]))).collect()
}

#[test]
fn the_tones_are_typed_dragged_keyframed_and_shown() {
    let _serial = serial();
    let dir = common::scratch("grading-tone");
    let file = tiles(&dir, "a.mkv", &TILES);
    let Some((mut h, clips)) = opened(&dir, &[file]) else { return };
    let clip = &clips[0];
    let (plain, bare) = (shown(&h), clip_of(&h, clip).color);
    // Each of the five by its number, one step each; what it does is on the monitor.
    for (i, (field, label)) in TONE.iter().enumerate() {
        let before = depth(&h);
        enter(&mut h, label, "-80");
        assert_eq!((depth(&h), tone(&h, clip, field)), (before + 1, Some(-80.0)), "{label}");
        let now = shown(&h);
        // Highlights: light grey; shadows: dark; whites: light; blacks: dark; vibrance: the weak
        // colour, by its spread.
        let spread = |v: &[[i32; 3]]| v[3][2] - v[3][0];
        let moved =
            [plain[2][1] - now[2][1], plain[0][1] - now[0][1], plain[2][1] - now[2][1], plain[0][1] - now[0][1]];
        let much = if i < 4 { moved[i] } else { spread(&plain) - spread(&now) };
        assert!(much > 5, "{label}: {plain:?} {now:?}");
        h.state_mut().run(Command::Action(Action::Undo)).unwrap();
        settle(&mut h);
        assert_eq!(clip_of(&h, clip).color, bare, "{label}");
    }
    // Dragged, the monitor follows and the project does not until it is let go.
    let r = reveal(&mut h, Role::Slider, "Shadows");
    let at = |x: f32| pos2(r.min.x + 6.0 + (r.width() - 12.0) * x, r.center().y);
    let before = depth(&h);
    let id = clip.clone();
    let dark = plain[0][1];
    drag_with(&mut h, at(0.5), at(0.9), |h| {
        settle(h);
        assert!(shown(h)[0][1] > dark + 10, "{:?}", shown(h));
        assert_eq!(tone(h, &id, "shadows"), None);
    });
    let v = tone(&h, clip, "shadows").expect("set");
    assert!((70.0..90.0).contains(&v) && depth(&h) == before + 1, "{v}");
    // Keyframes, by the command any other caller has too.
    let key = |h: &mut App<'_>, edit| {
        h.state_mut().run(Command::Key { clip: id.clone(), prop: "shadows", edit }).unwrap();
        settle(h);
    };
    key(&mut h, KeyEdit::Animate(true));
    h.state_mut().run(Command::Seek(Time::from_secs_f64(1.0).unwrap())).unwrap();
    settle(&mut h);
    key(&mut h, KeyEdit::Value(-60.0));
    let keys: Vec<f64> = clip_of(&h, clip).keyframes.unwrap()["shadows"].iter().map(|k| k.value).collect();
    assert_eq!(keys, [v, -60.0]);
    assert!(shown(&h)[0][1] < dark - 5);
    // In a narrow panel the buttons of a row with keyframes wrap, and lie on no other row's.
    let size = h.ctx.content_rect().size();
    h.set_size(vec2(1366.0, 768.0));
    settle(&mut h);
    let whites = h.get_by_label("Animate whites").rect();
    for own in ["Previous shadows keyframe", "Remove the shadows keyframe at the playhead", "Next shadows keyframe"] {
        let own = h.get_by_label(own).rect();
        assert!(own.max.y <= whites.min.y + 0.5, "{own:?} over {whites:?}");
    }
    h.set_size(size);
    settle(&mut h);
    // A pasted grade brings them along.
    let copy = grade::copy_grade(&clip_of(&h, clip));
    assert_eq!(copy.keys.len(), 1);
    // Out of range is refused in words.
    let bad = splice_model::schema::ClipColor { vibrance: Some(300.0), ..Default::default() };
    let no = h.state_mut().run(Command::SetColour(id.clone(), Some(Box::new(bad)))).unwrap_err();
    assert!(no.contains("Vibrance is -100 to 100."), "{no}");
}

#[test]
fn the_curves_take_points_like_hue_against_saturation() {
    let _serial = serial();
    let dir = common::scratch("grading-curves");
    let file = tiles(&dir, "a.mkv", &TILES);
    let Some((mut h, clips)) = opened(&dir, &[file]) else { return };
    let clip = &clips[0];
    let plain = shown(&h);
    let points = |h: &App<'_>, field: &str| -> Vec<[f64; 2]> {
        clip_of(h, clip).color.and_then(|c| c.grade).and_then(|g| g.curve(field).cloned()).unwrap_or_default()
    };
    let labels = ["Hue vs hue", "Hue vs bright", "Bright vs sat", "Sat vs sat"];
    for (c, label) in CURVES.iter().zip(labels) {
        reveal(&mut h, Role::Button, label);
        h.get_by_role_and_label(Role::Button, label).click();
        settle(&mut h);
        let r = reveal(&mut h, Role::Image, &format!("Curve {label}"));
        let at = |x: f32, y: f32| pos2(r.min.x + r.width() * x, r.max.y - r.height() * y);
        // A click over the middle makes the two ends and a point; the line is where it was.
        let before = depth(&h);
        click_at(&mut h, at(0.4, 0.75), 1);
        let p = points(&h, c.field);
        let want = c.low + 0.75 * (c.high - c.low);
        assert!(p.len() == 3 && depth(&h) == before + 1, "{label}: {p:?}");
        assert!((p[1][0] - 0.4).abs() < 0.01 && (p[1][1] - want).abs() < 0.02 * (c.high - c.low), "{label}: {p:?}");
        assert!(p[0][1] == c.neutral && p[2][1] == c.neutral && p[0][0] == 0.0, "{label}: {p:?}");
        // Dragged to the bottom: one step, and the point stays between its neighbours.
        drag_with(&mut h, at(0.4, 0.75), at(0.6, 0.0), |_| {});
        let p = points(&h, c.field);
        assert!((p[1][0] - 0.6).abs() < 0.02 && (p[1][1] - c.low).abs() < 1e-6, "{label}: {p:?}");
        assert_eq!(depth(&h), before + 2);
        // It is on the monitor (the ends lie over red and the bright and strong parts).
        drag_with(&mut h, at(0.0, 0.5), at(0.0, 0.9), |_| {});
        drag_with(&mut h, at(0.999, 0.5), at(0.999, 0.9), |_| {});
        let now = shown(&h);
        let far = (0..5).flat_map(|i| (0..3).map(move |k| (i, k))).map(|(i, k)| (now[i][k] - plain[i][k]).abs()).max();
        assert!(far.unwrap() > 8, "{label}: {plain:?} {now:?}");
        // Double-clicked away; the last two go together.
        click_at(&mut h, at(0.6, 0.02), 2);
        assert_eq!(points(&h, c.field).len(), 2, "{label}");
        click_at(&mut h, at(0.01, 0.9), 2);
        assert_eq!(clip_of(&h, clip).color.unwrap().grade, None, "{label}: nothing left of it");
    }
}

/// An adjustment clip has them as any other.
#[test]
fn an_adjustment_clip_tones_what_is_under_it() {
    let _serial = serial();
    let dir = common::scratch("grading-adjustment");
    let file = tiles(&dir, "a.mkv", &TILES);
    let Some((mut h, clips)) = opened(&dir, &[file]) else { return };
    let plain = shown(&h);
    h.state_mut().run(Command::NewAdjustment { lane: None, at: Time::ZERO }).unwrap();
    settle(&mut h);
    let over = h.state().doc.project().clips.iter().find(|c| !clips.contains(&c.id)).unwrap().id.clone();
    h.state_mut().run(Command::Select(vec![over.clone()], SelectMode::Replace)).unwrap();
    settle(&mut h);
    enter(&mut h, "Shadows", "90");
    assert_eq!(tone(&h, &over, "shadows"), Some(90.0));
    assert!(shown(&h)[0][1] > plain[0][1] + 10, "{plain:?} {:?}", shown(&h));
}

/// The tiles dark, flat and through a warm filter.
fn spoilt() -> Vec<[f64; 3]> {
    TILES.iter().map(|p| [0, 1, 2].map(|c| p[c] * [0.68, 0.55, 0.44][c])).collect()
}

fn wait_for_balance(h: &mut App<'_>) {
    common::gui::step_until(h, "the search", |a| !a.colour.balance.busy());
    settle(h);
}

fn said(h: &App<'_>) -> (String, bool) {
    h.state().status.as_ref().map(|s| (s.text.clone(), s.error)).unwrap_or_default()
}

fn button(h: &mut App<'_>, label: &str) {
    reveal(h, Role::Button, label);
    h.get_by_role_and_label(Role::Button, label).click();
    h.step();
    h.step();
}

#[test]
fn auto_balance_is_one_step_and_can_be_stopped() {
    let _serial = serial();
    let dir = common::scratch("grading-auto");
    let file = tiles(&dir, "warm.mkv", &spoilt());
    let Some((mut h, clips)) = opened(&dir, std::slice::from_ref(&file)) else { return };
    let clip = &clips[0];
    // The user's own on top stays.
    let own = splice_model::schema::ClipColor {
        grade: serde_json::from_str(r#"{"gamma": [0, 0, 0.1, 0]}"#).unwrap(),
        ..Default::default()
    };
    h.state_mut().run(Command::SetColour(clip.clone(), Some(Box::new(own.clone())))).unwrap();
    settle(&mut h);
    let (was, before) = (clip_of(&h, clip), depth(&h));
    // Stopped, nothing is done.
    button(&mut h, "Auto balance");
    assert!(h.state().colour.balance.busy());
    button(&mut h, "Stop");
    assert!(!h.state().colour.balance.busy() && said(&h).0.starts_with("Stopped"), "{:?}", said(&h));
    assert_eq!((clip_of(&h, clip), depth(&h)), (was.clone(), before));
    // Let run: one step, greys are grey and the picture is brighter.
    button(&mut h, "Auto balance");
    wait_for_balance(&mut h);
    assert!(said(&h).0.starts_with("Balanced warm.mkv: exposure +"), "{:?}", said(&h));
    let color = clip_of(&h, clip).color.unwrap();
    assert!(color.exposure.unwrap() > 0.4 && color.temperature.unwrap() < -10.0, "{color:?}");
    assert_eq!((color.grade.clone(), depth(&h)), (own.grade, before + 1));
    // Again: nothing to do, no step.
    h.state_mut().run(Command::AutoColour(clip.clone())).unwrap();
    wait_for_balance(&mut h);
    assert!(said(&h).0.contains("nothing to change") && depth(&h) == before + 1, "{:?}", said(&h));
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert_eq!(clip_of(&h, clip), was);
    // A change of the clip meanwhile is not written over.
    h.state_mut().run(Command::AutoColour(clip.clone())).unwrap();
    h.state_mut().run(Command::Key { clip: clip.clone(), prop: "tint", edit: KeyEdit::Value(9.0) }).unwrap();
    wait_for_balance(&mut h);
    assert!(said(&h).1 && said(&h).0.contains("changed while"), "{:?}", said(&h));
    assert_eq!(clip_of(&h, clip).color.unwrap().exposure, None);
    // Nor when its file is read another way meanwhile.
    h.state_mut().run(Command::AutoColour(clip.clone())).unwrap();
    let item = common::media_id(h.state(), &file);
    let input = |space| Command::SetInput(vec![item.clone()], space);
    h.state_mut().run(input(InputChoice::Space("sony-slog3"))).unwrap();
    wait_for_balance(&mut h);
    assert!(said(&h).1 && said(&h).0.contains("changed while"), "{:?}", said(&h));
    assert_eq!(clip_of(&h, clip).color.unwrap().exposure, None);
    h.state_mut().run(input(InputChoice::Automatic)).unwrap();
    // It ends with the sequence it is in.
    h.state_mut().run(Command::Nest("Inside".into())).unwrap();
    let p = h.state().doc.project().clone();
    let nest = p.media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    let outer = p.clips.iter().find(|c| c.kind != ClipKind::Audio).unwrap().id.clone();
    h.state_mut().run(Command::AutoColour(outer)).unwrap();
    h.state_mut().run(Command::EnterNest(nest)).unwrap();
    assert!(!h.state().colour.balance.busy());
    h.state_mut().run(Command::ExitNest(0)).unwrap();
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    // What cannot be: in words, and nothing starts.
    h.state_mut().run(Command::Key { clip: clip.clone(), prop: "exposure", edit: KeyEdit::Animate(true) }).unwrap();
    let no = h.state_mut().run(Command::AutoColour(clip.clone())).unwrap_err();
    assert!(no.contains("keyframes of its exposure") && !h.state().colour.balance.busy(), "{no}");
    h.state_mut().run(Command::NewAdjustment { lane: None, at: Time::ZERO }).unwrap();
    let over = h.state().doc.project().clips.iter().find(|c| !clips.contains(&c.id)).unwrap().id.clone();
    let no = h.state_mut().run(Command::MatchColour { clip: clip.clone(), to: over }).unwrap_err();
    assert!(no.contains("keyframes of its exposure") || no.contains("no picture of its own"), "{no}");
}

#[test]
fn a_shot_is_matched_to_one_chosen_on_the_timeline() {
    let _serial = serial();
    let dir = common::scratch("grading-match");
    let files = [tiles(&dir, "warm.mkv", &spoilt()), tiles(&dir, "good.mkv", &TILES)];
    let Some((mut h, clips)) = opened(&dir, &files) else { return };
    let warm = shown(&h);
    h.state_mut().run(Command::Seek(Time::from_secs_f64(5.0).unwrap())).unwrap();
    settle(&mut h);
    let good = shown(&h);
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    settle(&mut h);
    let far = |a: &[[i32; 3]]| {
        (0..4).flat_map(|i| (0..3).map(move |c| (i, c))).map(|(i, c)| (a[i][c] - good[i][c]).abs()).max()
    };
    let before = depth(&h);
    for way in ["The clip after", "Choose on the timeline…"] {
        button(&mut h, "Match to");
        button(&mut h, way);
        if way.starts_with("Choose") {
            assert!(h.query_by_label("Click the clip to match to on the timeline.").is_some());
            h.state_mut().run(Command::Select(vec![clips[1].clone()], SelectMode::Replace)).unwrap();
            h.step();
        }
        assert!(h.state().colour.balance.busy(), "{way}: {:?}", said(&h));
        assert_eq!(h.state().primary_clip().as_ref(), Some(&clips[0]), "{way}: the selection is back");
        wait_for_balance(&mut h);
        assert!(said(&h).0.starts_with("Matched warm.mkv to good.mkv: "), "{:?}", said(&h));
        assert_eq!(depth(&h), before + 1, "{way}");
        assert!(far(&shown(&h)) < Some(16) && far(&warm) > Some(40), "{way}: {:?} for {good:?}", shown(&h));
        h.state_mut().run(Command::Action(Action::Undo)).unwrap();
        settle(&mut h);
    }
    // Given up.
    button(&mut h, "Match to");
    button(&mut h, "Choose on the timeline…");
    button(&mut h, "Cancel");
    h.state_mut().run(Command::Select(vec![clips[1].clone()], SelectMode::Replace)).unwrap();
    settle(&mut h);
    assert!(!h.state().colour.balance.busy());
    let no = h.state_mut().run(Command::MatchColour { clip: clips[0].clone(), to: clips[0].clone() }).unwrap_err();
    assert!(no.contains("another clip"), "{no}");
    // The one it is matched to is changed meanwhile: what was measured holds no longer.
    let to = clips[1].clone();
    h.state_mut().run(Command::MatchColour { clip: clips[0].clone(), to: to.clone() }).unwrap();
    h.state_mut().run(Command::Key { clip: to, prop: "exposure", edit: KeyEdit::Value(-2.0) }).unwrap();
    wait_for_balance(&mut h);
    assert!(said(&h).1 && said(&h).0.contains("to match to was changed"), "{:?}", said(&h));
    assert_eq!(clip_of(&h, &clips[0]).color.unwrap().exposure, None);
}

fn color(v: serde_json::Value) -> Option<Box<splice_model::schema::ClipColor>> {
    Some(Box::new(serde_json::from_value(v).unwrap()))
}

fn looks(h: &App<'_>) -> Vec<String> {
    h.state().prefs.grade_looks.iter().map(|l| l.name.clone()).collect()
}

fn invert() -> serde_json::Value {
    let data: Vec<f64> = (0..8).flat_map(|i| [1 - (i & 1), 1 - (i >> 1 & 1), 1 - (i >> 2)].map(f64::from)).collect();
    serde_json::json!({"size": 2, "data": data, "title": "Invert"})
}

#[test]
fn a_grade_is_saved_renamed_put_on_another_clip_and_removed() {
    let _serial = serial();
    let dir = common::scratch("grading-looks");
    let files = [tiles(&dir, "a.mkv", &TILES), tiles(&dir, "b.mkv", &TILES)];
    let Some((mut h, clips)) = opened(&dir, &files) else { return };
    let [a, b] = [&clips[0], &clips[1]];
    let refused = |h: &mut App<'_>, c: Command| h.state_mut().run(c).unwrap_err();
    let save = |clip: &ClipId, name: &str| Command::SaveLook { clip: clip.clone(), name: name.into() };
    let no = refused(&mut h, save(a, "Nothing"));
    assert!(no.contains("no grade to save"), "{no}");
    // Nor is a bypass alone one.
    let off = color(serde_json::json!({"grade": {"bypass": true}}));
    h.state_mut().run(Command::SetColour(a.clone(), off)).unwrap();
    let no = refused(&mut h, save(a, "Nothing"));
    assert!(no.contains("no grade to save"), "{no}");
    let graded = serde_json::json!({"vibrance": 40, "lut": invert(), "lutIntensity": 80,
        "grade": {"satSat": [[0, 1.5]], "bypass": true},
        "secondaries": [{"id": 2, "name": "Face", "window": {"shape": "ellipse"}, "correction": {"mosaic": 6}}]});
    // Its window follows a face of this file: another clip's look is without that.
    let mut graded = color(graded).unwrap();
    let window = graded.secondaries.as_mut().unwrap()[0].window.as_mut().unwrap();
    let still = |time| splice_model::track::Sample { time, at: [0.5, 0.5], scale: 1.0, rotation: 0.0 };
    let path = splice_model::track::Samples::new(&[still(0), still(41_667)]).unwrap();
    window.track = Some(splice_model::track::Track {
        file: "9-a-b".into(),
        scale: None,
        rotation: None,
        runs: vec![splice_model::track::Run { anchor: [0.5, 0.5], path }],
        moved: None,
        extra: Default::default(),
    });
    h.state_mut().run(Command::SetColour(a.clone(), Some(graded))).unwrap();
    h.state_mut().run(Command::Key { clip: a.clone(), prop: "shadows", edit: KeyEdit::Animate(true) }).unwrap();
    settle(&mut h);
    // By its button and a name typed.
    let steps = depth(&h);
    button(&mut h, "Save look…");
    type_text(&mut h, " Night ");
    press(&mut h, Modifiers::NONE, Key::Enter);
    settle(&mut h);
    assert_eq!((looks(&h), depth(&h)), (vec!["Night".to_string()], steps), "{:?}", said(&h));
    assert!(refused(&mut h, save(a, "  ")).contains("Name the look"));
    // Kept: another start of the program has it, and its LUT is a file beside the preferences.
    let config = h.state().config_dir.clone();
    let luts = |c: &Path| std::fs::read_dir(c.join("looks")).map_or(0, |d| d.count());
    let kept = splice_app::prefs::Prefs::load(&config);
    assert_eq!((kept.grade_looks.clone(), luts(&config)), (h.state().prefs.grade_looks.clone(), 1));
    let mut follows = kept.grade_looks[0].color.secondaries.iter().flatten().filter_map(|s| s.window.as_ref());
    assert!(follows.next().is_some_and(|w| w.track.is_none()), "no track of a file in the preferences");
    let without_data = serde_json::to_string(&kept).unwrap();
    assert!(!without_data.contains("\"data\"") && without_data.len() < 20_000, "{}", without_data.len());
    // Put on the other clip from the menu: the grade, its LUT and its keyframes; one step.
    h.state_mut().run(Command::Select(vec![b.clone()], SelectMode::Replace)).unwrap();
    settle(&mut h);
    button(&mut h, "Looks");
    button(&mut h, "Night");
    settle(&mut h);
    let (ca, cb) = (clip_of(&h, a).color.unwrap(), clip_of(&h, b).color.unwrap());
    assert_eq!(depth(&h), steps + 1, "{:?}", said(&h));
    assert_eq!(cb.lut.as_ref().unwrap().data, ca.lut.as_ref().unwrap().data);
    assert_eq!(grade::lut_title(cb.lut.as_ref().unwrap()), "Invert");
    assert!(cb.vibrance == Some(40.0) && cb.lut_intensity == Some(80.0));
    let mut untracked = ca.clone();
    splice_model::track::drop_windows(&mut untracked);
    assert!(cb.secondaries == untracked.secondaries && ca.secondaries != untracked.secondaries);
    assert_eq!(cb.grade.unwrap().bypass, None, "a look that is put on is seen");
    assert_eq!(clip_of(&h, b).keyframes.unwrap()["shadows"].len(), 1);
    // Renamed; not to a name that is taken.
    h.state_mut()
        .run(Command::SetColour(b.clone(), color(serde_json::json!({"exposure": 1, "lut": invert()}))))
        .unwrap();
    h.state_mut().run(save(b, "Day")).unwrap();
    assert_eq!(luts(&config), 1, "one LUT, one file");
    let rename = |from: &str, to: &str| Command::RenameLook { from: from.into(), to: to.into() };
    assert!(refused(&mut h, rename("Day", "Night")).contains("already"));
    button(&mut h, "Looks");
    button(&mut h, "Rename the look Day");
    press(&mut h, Modifiers::COMMAND, Key::A);
    type_text(&mut h, "Noon");
    press(&mut h, Modifiers::NONE, Key::Enter);
    settle(&mut h);
    assert_eq!(looks(&h), ["Night", "Noon"], "{:?}", said(&h));
    // Saved under the same name (the button says so) it is another one; the file goes with the last
    // look that has it.
    h.state_mut().run(Command::SetColour(b.clone(), color(serde_json::json!({"exposure": 2})))).unwrap();
    settle(&mut h);
    button(&mut h, "Save look…");
    type_text(&mut h, "Noon");
    h.step();
    button(&mut h, "Replace");
    settle(&mut h);
    assert_eq!((h.state().prefs.grade_looks[1].color.exposure, luts(&config)), (Some(2.0), 1));
    // Where the preferences cannot be written, that is said, and the LUT the ones on the disk name stays.
    let (file, aside) = (config.join("preferences.json"), config.join("aside.json"));
    std::fs::rename(&file, &aside).unwrap();
    std::fs::create_dir_all(file.join("in the way")).unwrap();
    let was = h.state().prefs.grade_looks.clone();
    for c in [Command::DeleteLook("Night".into()), rename("Night", "Dusk"), save(b, "Night"), save(a, "Other")] {
        let no = refused(&mut h, c);
        assert!(no.contains("could not be saved") && luts(&config) == 1, "{no}");
        assert_eq!(h.state().prefs.grade_looks, was, "what was not saved is not done later either");
    }
    std::fs::remove_dir_all(&file).unwrap();
    std::fs::rename(&aside, &file).unwrap();
    // Another window with the same settings: neither takes away what the other has saved.
    let mut other = splice_app::prefs::Prefs::load(&config);
    other.grade_looks.push(splice_app::grade_looks::GradeLook { name: "Theirs".into(), ..Default::default() });
    other.save(&config).unwrap();
    h.state_mut().save_prefs();
    assert_eq!(splice_app::prefs::Prefs::load(&config).grade_looks, other.grade_looks);
    other.grade_looks.pop();
    other.save(&config).unwrap();
    // Put over a covered face it says that this is visible now, and says it last.
    let mosaic =
        serde_json::json!({"secondaries": [{"id": 1, "correction": {"mosaic": 8}, "window": {"shape": "ellipse"}}]});
    h.state_mut().run(Command::SetColour(b.clone(), color(mosaic))).unwrap();
    h.state_mut().run(Command::ApplyLook(vec![b.clone()], "Noon".into())).unwrap();
    assert!(said(&h).1 && said(&h).0.contains("is visible now"), "{:?}", said(&h));
    h.step();
    button(&mut h, "Looks");
    button(&mut h, "Remove the look Night");
    settle(&mut h);
    assert_eq!((looks(&h), luts(&config)), (vec!["Noon".to_string()], 0));
    let no = refused(&mut h, Command::ApplyLook(vec![b.clone()], "Night".into()));
    assert!(no.contains("no look called Night"), "{no}");
    let no = refused(&mut h, Command::ApplyLook(vec![], "Noon".into()));
    assert!(no.contains("Select picture clips"), "{no}");
}

/// The largest LUT there can be, of values next to nothing, comes back from what is saved of it.
#[test]
fn a_saved_lut_is_never_too_large_to_read() {
    for v in [1e-20, 0.123_456_78, -3.123_456_7, 0.000_123_456_78, 0.0] {
        let n = 65usize.pow(3) * 3;
        let lut: splice_model::schema::Lut =
            serde_json::from_value(serde_json::json!({"size": 65, "data": vec![v; n]})).unwrap();
        let back = grade::parse_cube(&splice_app::grade_looks::cube_text("x", &lut, &[]), "x").unwrap();
        assert!(back.data.len() == n && back.data.iter().all(|b| *b as f32 == v as f32), "{v}: {}", back.data[0]);
    }
}

/// The cube of a grade does to a picture what the grade does.
#[test]
fn a_grade_is_written_as_a_cube_that_looks_the_same() {
    let _serial = serial();
    let dir = common::scratch("grading-cube");
    let files = [tiles(&dir, "a.mkv", &TILES), tiles(&dir, "b.mkv", &TILES)];
    let Some((mut h, clips)) = opened(&dir, &files) else { return };
    let [a, b] = [&clips[0], &clips[1]];
    let out = dir.join("grade.cube");
    let export = |clip: &ClipId, replace: Option<PathBuf>| Command::ExportCube(clip.clone(), out.clone(), replace);
    let no = h.state_mut().run(export(a, None)).unwrap_err();
    assert!(no.contains("no grade to export") && !out.exists(), "{no}");
    let hidden = serde_json::json!({"secondaries": [{"id": 1, "name": "Face", "correction": {"mosaic": 8},
        "window": {"shape": "ellipse", "x": 90, "y": 90, "width": 2, "height": 2}}]});
    h.state_mut().run(Command::SetColour(a.clone(), color(hidden.clone()))).unwrap();
    let no = h.state_mut().run(export(a, None)).unwrap_err();
    assert!(no.contains("only secondary corrections"), "{no}");
    let mut graded = serde_json::json!({"exposure": 0.3, "contrast": 112, "vibrance": 60, "highlights": -40, "shadows": 35,
        "lut": invert(), "lutIntensity": 30,
        "grade": {"gamma": [0.1, 0, -0.1, 0], "hueHue": [[0.0, 25], [0.5, -10]], "satSat": [[0, 1.3], [1, 0.8]]}});
    graded["secondaries"] = hidden["secondaries"].clone();
    h.state_mut().run(Command::SetColour(a.clone(), color(graded))).unwrap();
    settle(&mut h);
    let want = shown(&h);
    // Through the browser.
    button(&mut h, "Export .cube…");
    common::gui::browse_to(&mut h, &dir);
    h.get_by_label("Export").click();
    h.step();
    h.step();
    let (text, bad) = said(&h);
    let written = dir.join("a grade.cube");
    assert!(written.is_file() && !bad, "{text}");
    assert!(text.contains("WARNING: what the clip hides") && text.contains("secondary corrections (Face)"), "{text}");
    let head: String = std::fs::read_to_string(&written).unwrap().chars().take(600).collect();
    assert!(head.starts_with("# WARNING") && head.contains("LUT_3D_SIZE 33\n"), "{head}");
    // Read as a look on the clip without a grade it is the graded picture.
    h.state_mut().run(Command::LoadLut(b.clone(), written)).unwrap();
    h.state_mut().run(Command::Seek(Time::from_secs_f64(5.0).unwrap())).unwrap();
    settle(&mut h);
    let got = shown(&h);
    for (g, w) in got.iter().zip(&want) {
        assert!((0..3).all(|c| (g[c] - w[c]).abs() <= 3), "{got:?} for {want:?}");
    }
    // A file is replaced only when that was confirmed, and never one of the project's.
    h.state_mut().run(export(a, None)).unwrap();
    assert!(h.state_mut().run(export(a, None)).unwrap_err().contains("confirm to replace"));
    h.state_mut().run(export(a, Some(out.clone()))).unwrap();
    let media = Command::ExportCube(a.clone(), files[0].clone(), Some(files[0].clone()));
    assert!(h.state_mut().run(media).is_err());
    // Its keyframes and an input colour are said.
    for (at, v) in [(0.0, 0.0), (2.0, 1.0)] {
        h.state_mut().run(Command::Seek(Time::from_secs_f64(at).unwrap())).unwrap();
        let edit = if at == 0.0 { KeyEdit::Animate(true) } else { KeyEdit::Value(v) };
        h.state_mut().run(Command::Key { clip: a.clone(), prop: "exposure", edit }).unwrap();
    }
    let id = common::media_id(h.state(), &files[0]);
    let input = InputChoice::Space("sony-slog3");
    h.state_mut().run(Command::SetInput(vec![id], input)).unwrap();
    h.state_mut().run(export(a, Some(out.clone()))).unwrap();
    let text = said(&h).0;
    assert!(text.contains("grade at the playhead") && text.contains("input colour or LUT"), "{text}");
    // Also of a subclip, which has it from its parent.
    through_subclips(&mut h, &dir);
    h.state_mut().run(export(a, Some(out.clone()))).unwrap();
    assert!(said(&h).0.contains("input colour or LUT"), "{:?}", said(&h));

    // Nor is what an HDR file holds over white in it.
    let film = dir.join("hlg.mkv");
    tm::chart(&film, &TILES, false, 96, "color_trc=arib-std-b67:color_primaries=bt2020:colorspace=bt2020nc");
    let Some((mut h, clips)) = opened(&dir, &[film]) else { return };
    h.state_mut().run(Command::SetColour(clips[0].clone(), color(serde_json::json!({"highlights": -40})))).unwrap();
    h.state_mut().run(Command::ExportCube(clips[0].clone(), dir.join("hlg.cube"), None)).unwrap();
    assert!(said(&h).0.contains("not on the file's own HDR picture"), "{:?}", said(&h));
    through_subclips(&mut h, &dir);
    h.state_mut().run(Command::ExportCube(clips[0].clone(), dir.join("sub.cube"), None)).unwrap();
    assert!(said(&h).0.contains("not on the file's own HDR picture"), "{:?}", said(&h));
}

/// Has every clip play a subclip of its item, in the project opened anew.
fn through_subclips(h: &mut App<'_>, dir: &Path) {
    let mut p = serde_json::to_value(h.state().doc.project().to_project()).unwrap();
    let items = p["media"].as_array().unwrap().clone();
    for m in &items {
        let mut sub = m.clone();
        sub["id"] = serde_json::json!(format!("sub-{}", m["id"].as_str().unwrap()));
        sub["parentMediaId"] = m["id"].clone();
        sub.as_object_mut().unwrap().remove("inputColor");
        p["media"].as_array_mut().unwrap().push(sub);
    }
    for c in p["clips"].as_array_mut().unwrap() {
        c["mediaId"] = serde_json::json!(format!("sub-{}", c["mediaId"].as_str().unwrap()));
    }
    let file = dir.join("subclips.splice");
    std::fs::write(&file, p.to_string()).unwrap();
    h.state_mut().run(Command::Open(file)).unwrap();
    common::wait_probes(h.state_mut());
}
