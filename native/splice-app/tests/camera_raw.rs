//! The settings of camera RAW clips through scripted interface sessions on the software GPU: a value
//! dragged, typed and undone, several clips, copied attributes, the white balance picker, formats
//! nothing reads, and proxies a project came with. (Synthetic CinemaDNG files.)

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};
use splice_app::app::{SpliceApp, Tab};
use splice_app::clipboard::ClipEdit;
use splice_app::commands::{Command, SelectMode};
use splice_app::keymap::Action;
use splice_app::monitor::{GpuContext, MonitorView};
use splice_app::program::{Drawn, ProgramRenderer, RenderRequest};
use splice_model::camera_raw::{Change, TRANSFORM};
use splice_model::edit::attributes::Attributes;
use splice_model::{ClipId, ValidProject};
use splice_raw::fixtures::{DngSpec, write_sequence};

type App<'a> = Harness<'a, SpliceApp>;

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn settle(h: &mut App<'_>) {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut still = 0;
    while still < 3 {
        h.step();
        let a = h.state();
        let there = a.program.last != Drawn::Waiting
            && a.program.renderer.shown() == Some((a.doc.editor.time, false))
            && a.raw.ready();
        still = if there { still + 1 } else { 0 };
        assert!(Instant::now() < deadline, "the program monitor did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn point(h: &mut App<'_>, pos: Pos2, pressed: bool) {
    h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    h.step();
}

fn click_at(h: &mut App<'_>, pos: Pos2) {
    h.event(Event::PointerMoved(pos));
    h.step();
    point(h, pos, true);
    point(h, pos, false);
}

/// Scrolls the panel until the control is in view and still.
fn reveal(h: &mut App<'_>, role: Role, label: &str) {
    h.get_by_role_and_label(role, label).scroll_to_me();
    let (mut at, mut still) = (egui::Rect::NOTHING, 0);
    while still < 3 {
        h.step();
        let now = h.get_by_role_and_label(role, label).rect();
        still = if now == at { still + 1 } else { 0 };
        at = now;
    }
}

/// Drags the slider `label` to a part of its length; `during` looks while it is held.
fn slide(h: &mut App<'_>, label: &str, to: f32, during: impl FnOnce(&mut App<'_>)) {
    reveal(h, Role::Slider, label);
    let r = h.get_by_role_and_label(Role::Slider, label).rect();
    let at = |x: f32| pos2(r.min.x + 6.0 + (r.width() - 12.0) * x, r.center().y);
    h.event(Event::PointerMoved(at(0.5)));
    h.step();
    point(h, at(0.5), true);
    for i in 1..=8 {
        h.event(Event::PointerMoved(at(0.5 + (to - 0.5) * i as f32 / 8.0)));
        h.step();
    }
    during(h);
    point(h, at(to), false);
    settle(h);
}

fn enter(h: &mut App<'_>, label: &str, text: &str) {
    reveal(h, Role::SpinButton, label);
    h.get_by_role_and_label(Role::SpinButton, label).click();
    h.step();
    h.step();
    press(h, Modifiers::COMMAND, Key::A);
    // (Key by key: that is not an edit a key.)
    text.chars().for_each(|c| type_text(h, &c.to_string()));
    press(h, Modifiers::NONE, Key::Enter);
    settle(h);
}

/// The monitor's display codes of the six patches (3 by 2).
fn patches(h: &App<'_>) -> Vec<[u8; 3]> {
    let gpu = h.state().gpu.clone().unwrap();
    let (w, hh, px) = h.state().program.view.read_display(&gpu).unwrap();
    let at = |(u, v): (f64, f64)| {
        let i = ((f64::from(hh) * v) as usize * w as usize + (f64::from(w) * u) as usize) * 4;
        [px[i], px[i + 1], px[i + 2]]
    };
    [0.25, 0.75].into_iter().flat_map(|v| [1.0 / 6.0, 0.5, 5.0 / 6.0].map(|u| at((u, v)))).collect()
}

fn far(a: &[[u8; 3]], b: &[[u8; 3]]) -> u8 {
    a.iter().flatten().zip(b.iter().flatten()).map(|(a, b)| a.abs_diff(*b)).max().unwrap()
}

fn raw_of(h: &App<'_>, id: &str) -> Value {
    serde_json::to_value(&h.state().doc.project().clip(id).unwrap().raw_settings).unwrap()
}

fn depth(h: &App<'_>) -> usize {
    h.state().doc.editor.undo_depth()
}

fn undo(h: &mut App<'_>) {
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    settle(h);
}

fn select(h: &mut App<'_>, ids: &[&str]) {
    let ids = ids.iter().map(|i| ClipId::from(*i)).collect();
    h.state_mut().run(Command::Select(ids, SelectMode::Replace)).unwrap();
    settle(h);
}

fn sequence(dir: &Path, name: &str, spec: &DngSpec) -> PathBuf {
    let d = dir.join(name);
    std::fs::create_dir_all(&d).unwrap();
    write_sequence(&d, name, 12, spec).unwrap()[0].clone()
}

fn item(id: &str, file: &Path, format: &str, more: Value) -> Value {
    let mut m = json!({"id": id, "name": file.file_name().unwrap().to_string_lossy(), "src": file.to_string_lossy(),
        "type": "video", "duration": 0.5, "raw": true, "rawFormat": format, "fps": 24, "width": 480, "height": 320});
    m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    m
}

fn clip(id: &str, media: &str, start: f64) -> Value {
    json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": start, "duration": 0.5, "in": 0})
}

/// The application with this project saved and opened, at the size of a small laptop's screen.
fn opened<'a>(dir: &Path, media: Value, clips: Value) -> Option<App<'a>> {
    let v = json!({"name": "raw", "width": 480, "height": 320, "fps": 24, "media": media, "clips": clips});
    let file = dir.join("raw.splice");
    std::fs::write(&file, v.to_string()).unwrap();
    let (mut app, rs) = gpu_app(dir)?;
    app.run(Command::Open(file)).unwrap();
    common::settle(&mut app);
    app.show_tab(Tab::Inspector);
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    settle(&mut h);
    Some(h)
}

/// Selects a RAW clip and opens its section in the inspector.
fn section(h: &mut App<'_>, ids: &[&str], format: &str) {
    select(h, ids);
    h.get_by_label(&format!("Camera RAW  ·  {format}")).click();
    for _ in 0..12 {
        h.step();
    }
    settle(h);
}

fn spec() -> DngSpec {
    DngSpec { width: 480, height: 320, iso: Some(800), ..Default::default() }
}

#[test]
fn a_value_is_on_the_monitor_while_it_is_dragged_and_one_edit_when_let_go() {
    let _one = serial();
    let dir = common::scratch("raw-drag");
    let file = sequence(&dir, "A001", &spec());
    let Some(mut h) = opened(&dir, json!([item("m", &file, "cinemadng", json!({}))]), json!([clip("c", "m", 0.0)]))
    else {
        return;
    };
    section(&mut h, &["c"], "CinemaDNG");
    h.get_by_label_contains("Developed by Splice");
    let camera = patches(&h);
    let steps = depth(&h);
    shoot(&mut h, "raw-inspector");

    slide(&mut h, "Exposure", 0.625, |h| {
        // (Its place is asked again: the note under it goes with the camera's look.)
        settle(h);
        let held = patches(h);
        assert!(held[0][1] > camera[0][1] + 20, "{held:?} {camera:?}");
        assert_eq!((raw_of(h, "c"), depth(h)), (Value::Null, steps), "it is no edit yet");
    });
    let s = raw_of(&h, "c");
    let ev = s["exposure"].as_f64().unwrap();
    assert!((ev - 1.0).abs() < 0.15 && (ev * 10.0).fract().abs() < 1e-6, "{s}");
    assert_eq!(s["decodeUsing"], "clip");
    assert_eq!(depth(&h), steps + 1, "one undo step");
    let up = patches(&h);
    assert!(up[0][1] > camera[0][1] + 20);

    // Typed: exactly that, one more step (not one a key).
    enter(&mut h, "ISO", "1250");
    assert_eq!(raw_of(&h, "c")["iso"], 1250.0);
    assert_eq!(depth(&h), steps + 2);
    // Out of range is the nearest in range.
    enter(&mut h, "White balance", "99999");
    assert_eq!(raw_of(&h, "c")["kelvin"], 15000.0);
    let warm = patches(&h);
    assert!(warm[0][0] > warm[0][2], "a higher colour temperature is warmer: {warm:?}");
    undo(&mut h);
    undo(&mut h);
    assert!(far(&patches(&h), &up) <= 1);
    undo(&mut h);
    assert_eq!((raw_of(&h, "c"), depth(&h)), (Value::Null, steps));
    assert!(far(&patches(&h), &camera) <= 1);

    // The clip's own values begin as the camera's; back to the camera's, they are gone.
    enter(&mut h, "Tint", "40");
    assert_eq!(raw_of(&h, "c"), json!({"decodeUsing": "clip", "tint": 40.0}));
    reveal(&mut h, Role::Button, "Camera's own");
    h.get_by_label("Camera's own").click();
    settle(&mut h);
    assert_eq!(raw_of(&h, "c"), Value::Null);
    enter(&mut h, "Tint", "40");
    reveal(&mut h, Role::Button, "Back to the camera's");
    h.get_by_label("Back to the camera's").click();
    settle(&mut h);
    assert_eq!(raw_of(&h, "c"), Value::Null);

    // The Colour page has them too.
    h.state_mut().show_tab(Tab::Colour);
    settle(&mut h);
    h.get_by_label("Camera RAW  ·  CinemaDNG");
    shoot(&mut h, "raw-colour");

    // On a small screen it scrolls, and nothing is wider than the panel.
    for (label, name) in
        [("Turn into the sequence's colours", "raw-colour-middle"), ("Highlight recovery", "raw-colour-end")]
    {
        if name == "raw-colour-middle" {
            h.state_mut().run(Command::Raw(vec!["c".into()], Change::Gamma("bmd_film_gen5".into()))).unwrap();
            settle(&mut h);
        }
        reveal(&mut h, Role::CheckBox, label);
        let panel = h.state().panel_rects.iter().find(|(t, _)| **t == Tab::Colour).unwrap().1.right();
        for r in [Role::Slider, Role::SpinButton] {
            assert!(h.get_all_by_role_and_label(r, "Tint").all(|n| n.rect().right() <= panel), "{r:?}");
        }
        assert!(
            h.get_all_by_role(Role::ComboBox).filter(|n| n.rect().left() > 1100.0).all(|n| n.rect().right() <= panel)
        );
        shoot(&mut h, name);
    }
    undo(&mut h);

    // Saved, and opened again.
    h.state_mut().show_tab(Tab::Inspector);
    settle(&mut h);
    enter(&mut h, "Exposure", "-1");
    let file = dir.join("again.splice");
    h.state_mut().run(Command::SaveAs(file.clone())).unwrap();
    common::settle(h.state_mut());
    let text = std::fs::read_to_string(&file).unwrap();
    let again = splice_model::migrate::open_any(&text).unwrap().project;
    assert_eq!(serde_json::to_value(&again.clips[0].raw_settings).unwrap(), raw_of(&h, "c"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_newest_of_many_values_is_what_stays_and_a_vanished_control_leaves_nothing() {
    let _one = serial();
    let dir = common::scratch("raw-many");
    let file = sequence(&dir, "A001", &spec());
    let Some(mut h) = opened(&dir, json!([item("m", &file, "cinemadng", json!({}))]), json!([clip("c", "m", 0.0)]))
    else {
        return;
    };
    section(&mut h, &["c"], "CinemaDNG");
    let camera = patches(&h);
    // Fast, up and down, with no time for a picture in between.
    reveal(&mut h, Role::Slider, "Exposure");
    let r = h.get_by_role_and_label(Role::Slider, "Exposure").rect();
    let at = |x: f32| pos2(r.min.x + 6.0 + (r.width() - 12.0) * x, r.center().y);
    h.event(Event::PointerMoved(at(0.5)));
    h.step();
    point(&mut h, at(0.5), true);
    let away = |h: &mut App<'_>| {
        for i in 0..60 {
            h.event(Event::PointerMoved(at((i % 9) as f32 / 9.0)));
            h.step();
        }
    };
    away(&mut h);
    h.event(Event::PointerMoved(at(0.7)));
    settle(&mut h);
    let last = patches(&h);
    let Some((_, Change::Exposure(v))) = h.state().raw.held.clone() else { panic!("held") };
    point(&mut h, at(0.7), false);
    settle(&mut h);
    assert_eq!(raw_of(&h, "c")["exposure"], v);
    assert_eq!(far(&patches(&h), &last), 0);
    undo(&mut h);
    enter(&mut h, "Exposure", &v.to_string());
    assert!(v > 1.0 && far(&patches(&h), &last) <= 1, "{v} {:?} {last:?}", patches(&h));
    undo(&mut h);
    assert!(far(&patches(&h), &camera) <= 1);
    reveal(&mut h, Role::Slider, "Exposure");
    let r = h.get_by_role_and_label(Role::Slider, "Exposure").rect();
    let at = r.center();
    h.event(Event::PointerMoved(at));
    h.step();
    point(&mut h, at, true);
    h.event(Event::PointerMoved(r.right_center()));
    settle(&mut h);
    assert!(h.state().raw.held.is_some() && far(&patches(&h), &camera) > 50);
    // The panel is gone before the button is up: what was held is no edit, and off the monitor.
    h.state_mut().show_tab(Tab::Effects);
    h.step();
    let steps = depth(&h);
    point(&mut h, at, false);
    settle(&mut h);
    assert!(h.state().raw.held.is_none());
    assert!(far(&patches(&h), &camera) <= 1);
    assert_eq!((raw_of(&h, "c"), depth(&h)), (Value::Null, steps));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn several_clips_change_together_and_attributes_are_pasted() {
    let _one = serial();
    let dir = common::scratch("raw-several");
    let a = sequence(&dir, "A001", &spec());
    let b = sequence(&dir, "B001", &DngSpec { iso: Some(1600), ..spec() });
    let film = common::media(&dir).h264;
    let red = dir.join("C001.R3D");
    std::fs::write(&red, [0u8; 512]).unwrap();
    let mut angle = clip("angle", "mc", 2.0);
    angle["multicamAngle"] = 1.into();
    let sub = json!({"id": "s", "name": "sub", "src": a.to_string_lossy(), "type": "video", "duration": 0.25,
        "parentMediaId": "a", "subclipIn": 0.125});
    let mut part = clip("part", "s", 2.5);
    part["duration"] = 0.25.into();
    let Some(mut h) = opened(
        &dir,
        json!([
            item("a", &a, "cinemadng", json!({"rawDefaults": {"iso": 800}})),
            item("b", &b, "cinemadng", json!({"rawDefaults": {"iso": 1600}})),
            item("r", &red, "r3d", json!({})),
            {"id": "f", "name": "f", "src": film.to_string_lossy(), "type": "video", "duration": 2, "fps": 24},
            {"id": "mc", "name": "mc", "src": "", "type": "video", "duration": 0.5,
             "multicam": {"angles": [{"mediaId": "f"}, {"mediaId": "b"}]}},
            sub,
        ]),
        json!([
            clip("one", "a", 0.0),
            clip("two", "b", 0.5),
            clip("film", "f", 1.0),
            clip("red", "r", 1.5),
            angle,
            part
        ]),
    ) else {
        return;
    };
    let before: ValidProject = h.state().doc.project().clone();
    section(&mut h, &["one", "two", "film", "angle", "part"], "CinemaDNG");
    let steps = depth(&h);
    h.get_by_label_contains("4 RAW clips");
    enter(&mut h, "Tint", "12");
    for id in ["one", "two", "angle", "part"] {
        assert_eq!(raw_of(&h, id), json!({"decodeUsing": "clip", "tint": 12.0}), "{id}: only what was changed");
    }
    assert_eq!((raw_of(&h, "film"), raw_of(&h, "red")), (Value::Null, Value::Null));
    assert_eq!(depth(&h), steps + 1);
    undo(&mut h);
    assert_eq!(h.state().doc.project().clips, before.clips);

    // One takes a colour space the other's format does not have: that one stays.
    let ids = vec![ClipId::from("one"), ClipId::from("red")];
    h.state_mut().run(Command::Raw(ids, Change::ColorSpace("bmd_wide_gamut_gen5".into()))).unwrap();
    assert_eq!(raw_of(&h, "one")["colorSpace"], "bmd_wide_gamut_gen5");
    assert_eq!(raw_of(&h, "red"), Value::Null);
    let said = h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    assert!(said.contains("1 of 2 RAW clips"), "{said}");
    undo(&mut h);

    // Copied attributes: the look, on another file, through the dialog.
    select(&mut h, &["one"]);
    enter(&mut h, "Exposure", "1.5");
    h.state_mut().run(ClipEdit::Copy(vec!["one".into()]).into()).unwrap();
    let what = Attributes { raw: true, ..Default::default() };
    h.state_mut().run(ClipEdit::Attributes(vec!["two".into(), "film".into()], what).into()).unwrap();
    // (It looks the same: at the ISO of the clip it is from.)
    assert_eq!(raw_of(&h, "two"), json!({"decodeUsing": "clip", "exposure": 1.5, "iso": 800.0}));
    assert_eq!(raw_of(&h, "film"), Value::Null);
    let label = "Camera RAW settings (ISO, exposure, white balance, colour space)";
    for (id, able) in [("two", true), ("film", false)] {
        select(&mut h, &[id]);
        h.state_mut().run(Command::Action(Action::PasteAttributes)).unwrap();
        h.step();
        h.step();
        use egui_kittest::kittest::NodeT as _;
        assert_eq!(!h.get_by_label(label).accesskit_node().is_disabled(), able, "{id}");
        h.get_by_label("Cancel").click();
        h.step();
        h.step();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_click_on_something_grey_sets_the_white_balance() {
    let _one = serial();
    let dir = common::scratch("raw-pick");
    // Filmed under a warm light: what is grey is not.
    let tint = |p: [f64; 3]| [p[0] * 1.35, p[1], p[2] * 0.6];
    let patches_of = splice_raw::fixtures::DEFAULT_PATCHES.map(tint).to_vec();
    let file = sequence(&dir, "A001", &DngSpec { patches: patches_of, ..spec() });
    let Some(mut h) = opened(&dir, json!([item("m", &file, "cinemadng", json!({}))]), json!([clip("c", "m", 0.0)]))
    else {
        return;
    };
    section(&mut h, &["c"], "CinemaDNG");
    let spread = |p: [u8; 3]| p.iter().max().unwrap() - p.iter().min().unwrap();
    assert!(spread(patches(&h)[0]) > 30, "{:?}", patches(&h));
    let steps = depth(&h);
    let pick = |h: &mut App<'_>, u: f32, v: f32| {
        if h.query_by_label("Pick a neutral").is_some() {
            reveal(h, Role::Button, "Pick a neutral");
            h.get_by_label("Pick a neutral").click();
        }
        settle(h);
        h.get_by_label("Click something grey or white…");
        let r = h.state().program_rect.unwrap();
        click_at(h, r.min + r.size() * egui::vec2(u, v));
        step_until(h, "the white balance", |a| a.raw.ready());
        settle(h);
    };
    pick(&mut h, 1.0 / 6.0, 0.25);
    let now = patches(&h);
    assert!(spread(now[0]) <= 3 && spread(now[5]) <= 3, "{now:?}");
    let s = raw_of(&h, "c");
    assert!(s["kelvin"].is_number() && s["tint"].is_number() && s["exposure"].is_null(), "{s}");
    assert_eq!(depth(&h), steps + 1);
    // It is put away once it has done its work.
    assert!(h.state().raw.picking.is_none());
    // Where the clip is smaller in the frame, what was clicked is what is there.
    undo(&mut h);
    let small = splice_model::edit::project_ops::ClipLook { scale: Some(50.0), ..Default::default() };
    h.state_mut().run(Command::SetLook("c".into(), small)).unwrap();
    settle(&mut h);
    pick(&mut h, 1.0 / 3.0, 0.375);
    assert_eq!(raw_of(&h, "c"), s, "the same patch, the same white balance");
    pick(&mut h, 0.1, 0.1);
    let said = h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    assert!(said.contains("inside the clip's picture"), "{said}");
    undo(&mut h);
    undo(&mut h);
    pick(&mut h, 1.0 / 6.0, 0.25);
    // A red thing is no grey, and says so; Escape puts the picker away.
    pick(&mut h, 0.5, 0.25);
    assert_eq!((raw_of(&h, "c"), depth(&h)), (s, steps + 1));
    let said = h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    assert!(said.contains("no grey"), "{said}");
    press(&mut h, Modifiers::NONE, Key::Escape);
    assert!(h.state().raw.picking.is_none());
    assert_eq!(h.state().primary_clip().as_deref(), Some("c"), "the clip stays selected");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_format_nothing_reads_and_an_older_proxy_say_so() {
    let _one = serial();
    let dir = common::scratch("raw-none");
    let nikon = dir.join("A001.NEV");
    std::fs::write(&nikon, [0u8; 512]).unwrap();
    let proxy = common::media(&dir).h264;
    let gone = dir.join("gone").join("B001.braw").to_string_lossy().into_owned();
    let old = item("p", &proxy, "braw", json!({"originalSrc": gone, "width": 1280, "height": 720}));
    let Some(mut h) = opened(
        &dir,
        json!([item("n", &nikon, "nraw", json!({})), old]),
        json!([clip("nev", "n", 0.0), clip("old", "p", 0.5)]),
    ) else {
        return;
    };
    section(&mut h, &["nev"], "Nikon N-RAW");
    h.get_by_label_contains("Nothing here reads this format");
    shoot(&mut h, "raw-no-decoder");
    // What is set is kept.
    enter(&mut h, "ISO", "640");
    assert_eq!(raw_of(&h, "nev"), json!({"decodeUsing": "clip", "iso": 640.0}));
    h.get_by_label("RAW decoders…").click();
    h.step();
    assert!(matches!(h.state().dialog, Some(splice_app::dialogs::Dialog::RawDecoders(_))));
    h.state_mut().dialog = None;

    h.state_mut().run(Command::Seek(splice_model::Time::from_secs_f64(0.5).unwrap())).unwrap();
    select(&mut h, &["old"]);
    h.get_by_label_contains("you see the proxy the project came with");
    let before = patches(&h);
    enter(&mut h, "Exposure", "2");
    assert_eq!(raw_of(&h, "old")["exposure"], 2.0);
    assert!(far(&patches(&h), &before) <= 1, "the proxy is a finished picture");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A monitor whose library did not take what the clip asks for.
struct Refusing;

impl ProgramRenderer for Refusing {
    fn name(&self) -> &'static str {
        "refusing"
    }
    fn render(&mut self, _: &GpuContext, _: &RenderRequest<'_>, _: &mut MonitorView) -> Drawn {
        Drawn::Picture
    }
    fn raw_refused(&self, _: &ClipId) -> Vec<&'static str> {
        vec!["iso", "tint"]
    }
}

#[test]
fn what_blackmagics_library_does_not_take_is_named() {
    let _one = serial();
    let dir = common::scratch("raw-refused");
    let gone = dir.join("B001.braw");
    let Some(mut h) = opened(&dir, json!([item("m", &gone, "braw", json!({}))]), json!([clip("c", "m", 0.0)])) else {
        return;
    };
    h.state_mut().program.renderer = Box::new(Refusing);
    h.state_mut().run(Command::Select(vec!["c".into()], SelectMode::Replace)).unwrap();
    h.step();
    h.get_by_label("Camera RAW  ·  Blackmagic RAW").click();
    for _ in 0..12 {
        h.step();
    }
    h.get_by_label("Blackmagic's library does not take this ISO and tint for this clip: the picture has the camera's.");
    assert!(h.query_all_by_label("ISO *").count() > 0 && h.query_all_by_label("Tint *").count() > 0);
    assert!(h.query_all_by_label("Exposure *").count() == 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_imported_camera_log_comes_out_in_the_sequences_colours() {
    let _one = serial();
    let dir = common::scratch("raw-import");
    let file = sequence(&dir, "A001", &spec());
    let Some((mut app, _)) = gpu_app(&dir) else { return };
    app.run(Command::Import(vec![file.clone()])).unwrap();
    common::wait_probes(&mut app);
    let m = app.doc.project().media.iter().find(|m| m.raw == Some(true)).cloned().expect("imported as RAW");
    assert_eq!(m.extra["rawDefaults"][TRANSFORM], true);
    let _ = std::fs::remove_dir_all(&dir);
}
