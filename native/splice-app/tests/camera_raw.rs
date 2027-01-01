//! The settings of camera RAW clips through scripted interface sessions on the software GPU: a value
//! dragged, typed and undone, several clips, copied attributes, the white balance picker, formats
//! nothing reads, and proxies a project came with; looking at a clip changes nothing, in this section
//! and in the other panels' numbers. (Synthetic CinemaDNG files.)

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
use splice_app::dialogs::Dialog;
use splice_app::keymap::Action;
use splice_app::monitor::{GpuContext, MonitorView};
use splice_app::program::{Drawn, ProgramRenderer, RenderRequest};
use splice_app::sound_fx::FxTarget;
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

/// The control of that name (on the Colour page the section stands above the grade's own).
fn control<'a>(h: &'a App<'_>, role: Role, label: &'a str) -> egui_kittest::Node<'a> {
    h.get_all_by_role_and_label(role, label).next().unwrap()
}

/// Scrolls the panel until the control is in view and still.
fn reveal(h: &mut App<'_>, role: Role, label: &str) {
    control(h, role, label).scroll_to_me();
    let (mut at, mut still) = (egui::Rect::NOTHING, 0);
    while still < 3 {
        h.step();
        let now = control(h, role, label).rect();
        still = if now == at { still + 1 } else { 0 };
        at = now;
    }
}

/// Drags the slider `label` to a part of its length; `during` looks while it is held.
fn slide(h: &mut App<'_>, label: &str, to: f32, during: impl FnOnce(&mut App<'_>)) {
    reveal(h, Role::Slider, label);
    let r = control(h, Role::Slider, label).rect();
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
    control(h, Role::SpinButton, label).click();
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
    opened_with(dir, media, clips, json!({}))
}

fn opened_with<'a>(dir: &Path, media: Value, clips: Value, more: Value) -> Option<App<'a>> {
    let mut v = json!({"name": "raw", "width": 480, "height": 320, "fps": 24, "media": media, "clips": clips});
    v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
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
    let r = control(&h, Role::Slider, "Exposure").rect();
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
    let r = control(&h, Role::Slider, "Exposure").rect();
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

fn status(h: &App<'_>) -> String {
    h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
}

/// Presses the slider `label` in the middle and drags it to a part of its length: it is held then.
fn grab(h: &mut App<'_>, label: &str, to: f32) -> Pos2 {
    reveal(h, Role::Slider, label);
    let r = control(h, Role::Slider, label).rect();
    let at = |x: f32| pos2(r.min.x + 6.0 + (r.width() - 12.0) * x, r.center().y);
    h.event(Event::PointerMoved(at(0.5)));
    h.step();
    point(h, at(0.5), true);
    for x in [0.55, to] {
        h.event(Event::PointerMoved(at(x)));
        h.step();
    }
    at(to)
}

#[test]
fn looking_at_a_clip_edits_nothing() {
    let _one = serial();
    let dir = common::scratch("raw-look");
    let a = sequence(&dir, "A001", &spec());
    // (0.3 as a library's 32-bit number, a third, more decimals than are shown, out of range.)
    let (third, single) = (1.0 / 3.0, f64::from(0.3f32));
    let files = [
        json!({"iso": 800, "exposure": single}),
        json!({"iso": 800, "exposure": f64::from(-0.7f32), "tint": 7.25}),
        json!({"iso": 25, "kelvin": 20000}),
        json!({}),
    ];
    let media: Vec<Value> =
        (0..4).map(|i| item(&format!("m{i}"), &a, "cinemadng", json!({"rawDefaults": files[i].clone()}))).collect();
    let mut clips: Vec<Value> = (0..4).map(|i| clip(&format!("c{i}"), &format!("m{i}"), f64::from(i) * 0.5)).collect();
    clips[3]["rawSettings"] = json!({"decodeUsing": "clip", "exposure": third, "tint": 7.25, "kelvin": 5601.5});
    let Some(mut h) = opened(&dir, media.into(), clips.into()) else { return };
    let before = h.state().doc.project().clone();
    for tab in [Tab::Inspector, Tab::Colour] {
        h.state_mut().show_tab(tab);
        for ids in [&["c0"][..], &["c1"], &["c2"], &["c3"], &["c0", "c1", "c2", "c3"]] {
            select(&mut h, ids);
            if tab == Tab::Inspector && ids == ["c0"] {
                h.get_by_label("Camera RAW  ·  CinemaDNG").click();
            }
            (0..20).for_each(|_| h.step());
            // Into every number and out again, with nothing typed; a touch of a handle's middle.
            for leave in [Key::Enter, Key::Escape] {
                for name in ["ISO", "Exposure", "White balance", "Tint"] {
                    // (With a star where the selected clips differ.)
                    let star = format!("{name} *");
                    let label = if h.query_all_by_label(&star).count() > 0 { &star } else { name };
                    reveal(&mut h, Role::SpinButton, label);
                    control(&h, Role::SpinButton, label).click();
                    h.step();
                    h.step();
                    press(&mut h, Modifiers::NONE, leave);
                    (0..3).for_each(|_| h.step());
                    if h.state().selection.is_empty() {
                        select(&mut h, ids);
                    }
                }
            }
            settle(&mut h);
            assert_eq!(depth(&h), 0, "{tab:?} {ids:?}: {:?}", h.state().doc.project().clips);
        }
    }
    assert!(ValidProject::ptr_eq(&before, h.state().doc.project()));
    // Taken back, the value is the file's own.
    select(&mut h, &["c0"]);
    slide(&mut h, "Exposure", 0.8, |_| {});
    enter(&mut h, "Exposure", "0.3");
    assert_eq!(raw_of(&h, "c0"), json!({"decodeUsing": "clip"}));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Goes into every number field in sight and leaves it again; returns their names.
fn into_every_number(h: &mut App<'_>, what: &str) -> Vec<String> {
    (0..10).for_each(|_| h.step());
    let n = h.get_all_by_role(Role::SpinButton).count();
    let mut names = Vec::new();
    for i in 0..n {
        let Some(field) = h.get_all_by_role(Role::SpinButton).nth(i) else { break };
        field.scroll_to_me();
        (0..6).for_each(|_| h.step());
        let Some(field) = h.get_all_by_role(Role::SpinButton).nth(i) else { break };
        let name = format!("{field:?}");
        field.click();
        h.step();
        press(h, Modifiers::NONE, Key::Enter);
        (0..2).for_each(|_| h.step());
        assert_eq!(depth(h), 0, "{what} {name}: {:?}", h.state().doc.project().clips);
        names.push(name);
    }
    names
}

fn click(h: &mut App<'_>, label: &str) {
    h.get_by_label(label).scroll_to_me();
    (0..6).for_each(|_| h.step());
    h.get_by_label(label).click();
    (0..12).for_each(|_| h.step());
}

/// The same fault in the panels beside it: grades, keys, looks and sounds with more decimals than
/// their fields show, or outside of them.
#[test]
fn looking_at_the_other_panels_numbers_edits_nothing() {
    let _one = serial();
    let dir = common::scratch("raw-others");
    let film = common::media(&dir).h264;
    let long = [0.012_345_6, 0.0, 0.0, 0.112_345_6];
    let mut c = clip("c", "f", 0.0);
    c.as_object_mut().unwrap().extend(
        json!({"opacity": 66.666_666, "volume": 33.333_333,
            "color": {"exposure": 1.0 / 3.0, "temperature": 12.345_678, "saturation": 101.234_5, "lutIntensity": 55.555_5,
                "lut": {"name": "l", "size": 2, "data": [0,0,0, 1,0,0, 0,1,0, 1,1,0, 0,0,1, 1,0,1, 0,1,1, 1,1,1]},
                "grade": {"pivot": 0.512_345_678, "lift": long},
                "secondaries": [{"id": 1, "correction": {"lift": long, "saturation": 88.123_456},
                    "qualifier": {"luma": {"low": 10.123_45, "high": 50.987_65}}}]},
            "audioFx": {"boost": 1.234_567,
                "eq": {"bands": [{"type": "peak", "freq": 1000.123, "q": 1.234_567, "gain": 3.456_789}]}},
            // (Its noise is known: measured meanwhile, it would go into the project, which is no edit.)
            "denoise": {"luma": 66.666_666, "color": 223.456_7, "noise": {"luma": 1.0, "lumaGrain": 45.0,
                "color": 1.0, "colorGrain": 40.0, "levels": [1.0, 1.0, 1.0, 1.0, 1.0]}},
            "effects": {"key": {"color": "#00ff00", "similarity": 20.5, "choke": 1.25},
                "crop": {"left": 10.123_456}}})
        .as_object()
        .unwrap()
        .clone(),
    );
    let media =
        json!([{"id": "f", "name": "f", "src": film.to_string_lossy(), "type": "video", "duration": 2, "fps": 24}]);
    // The mixer: a fader and a pan between their steps.
    let more = json!({"trackMix": {"-1": {"gain": 66.666_666, "pan": -12.345_6}}});
    let Some(mut h) = opened_with(&dir, media, json!([c]), more) else { return };
    assert!(!h.state().measuring_noise(&"c".into()));
    let before = h.state().doc.project().clone();
    for (tab, least) in [(Tab::Colour, 40), (Tab::Effects, 10), (Tab::Inspector, 8), (Tab::SoundFx, 6), (Tab::Mixer, 3)]
    {
        h.state_mut().show_tab(tab);
        select(&mut h, &["c"]);
        h.state_mut().secondaries.open = Some(1);
        if tab == Tab::SoundFx {
            h.state_mut().run(Command::OpenSoundFx(Some(FxTarget::Clip("c".into())))).unwrap();
        }
        if tab == Tab::Effects {
            ["Noise reduction  ·  on", "Chroma key  ·  on", "Crop  ·  on"].iter().for_each(|g| click(&mut h, g));
        }
        let names = into_every_number(&mut h, &format!("{tab:?}"));
        assert!(names.len() >= least, "{tab:?}: {names:#?}");
    }
    let now = h.state().doc.project();
    assert!(ValidProject::ptr_eq(&before, now), "{:#?}\n{:#?}", now.clips, now.media);
    // Dragged, also finely, they go in the steps they show.
    for label in ["%", "A1 pan", "Boost"] {
        h.state_mut().run(Command::OpenSoundFx(Some(FxTarget::Clip("c".into())))).unwrap();
        reveal(&mut h, Role::SpinButton, label);
        let at = control(&h, Role::SpinButton, label).rect().center();
        h.event(Event::PointerMoved(at));
        h.step();
        point(&mut h, at, true);
        for i in 1..=7 {
            h.event_modifiers(Event::PointerMoved(at + egui::vec2(9.0 * i as f32 - 2.0, 0.0)), Modifiers::SHIFT);
            h.step();
        }
        point(&mut h, at + egui::vec2(61.0, 0.0), false);
        settle(&mut h);
    }
    assert_eq!(depth(&h), 3);
    let p = h.state().doc.project();
    let mix = &p.track_mix.as_ref().unwrap()["-1"];
    let boost = p.clips[0].audio_fx.as_ref().unwrap().boost.unwrap();
    for (v, was) in [(mix.gain.unwrap(), 66.666_666), (mix.pan.unwrap(), -12.345_6), (boost * 10.0, 12.345_67)] {
        assert!((v - v.round()).abs() < 1e-9 && v > was, "{v} of {was}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// And in those of titles, captions and curves.
#[test]
fn looking_at_titles_captions_and_curves_edits_nothing() {
    let _one = serial();
    let dir = common::scratch("raw-titles");
    let film = common::media(&dir).h264;
    let media =
        json!([{"id": "f", "name": "f", "src": film.to_string_lossy(), "type": "video", "duration": 2, "fps": 24}]);
    let with = |mut c: Value, more: Value| {
        c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        c
    };
    let title = json!({"id": "t", "type": "title", "title": "One\nTwo", "track": 2, "start": 0, "duration": 1,
        "in": 0, "titleStyle": {"fontSize": 8.123_456, "x": 33.333_333, "shadowBlur": 1.234_567,
            "lines": [{"size": 120.123_4}, {"size": 80}]}});
    let key = |at: f64, value: f64| {
        json!({"time": at, "value": value, "interp": "bezier",
        "outHandle": [0.123_456, 0.234_567], "inHandle": [0.654_321, 0.876_543]})
    };
    let eased = with(clip("e", "f", 0.0), json!({"keyframes": {"opacity": [key(0.0, 90.0), key(0.4, 10.0)]}}));
    let ramped = with(
        clip("r", "f", 0.5),
        json!({"speed": 1.5, "keyframes": {"speed": [{"time": 0, "value": 133.333_333}, {"time": 0.5, "value": 166.666_667}]}}),
    );
    let more = json!({"captions": [{"id": "s", "text": "Hello", "start": 1.0 / 24.0, "duration": 1.0 / 3.0}]});
    let Some(mut h) = opened_with(&dir, media, json!([title, eased, ramped]), more) else { return };
    let before = h.state().doc.project().clone();
    for (tab, id, least) in
        [(Tab::Inspector, "t", 18), (Tab::Effects, "e", 6), (Tab::Effects, "r", 4), (Tab::Captions, "t", 4)]
    {
        h.state_mut().show_tab(tab);
        select(&mut h, &[id]);
        if id == "e" {
            click(&mut h, "Keyframe easing");
        }
        let names = into_every_number(&mut h, &format!("{tab:?} {id}"));
        assert!(names.len() >= least, "{tab:?} {id}: {names:#?}");
    }
    assert!(ValidProject::ptr_eq(&before, h.state().doc.project()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_jump_is_said_beside_the_buttons_and_a_reset_of_nothing_is_nothing() {
    let _one = serial();
    let dir = common::scratch("raw-jump");
    let file = sequence(&dir, "A001", &DngSpec { iso: Some(3200), ..spec() });
    let m = item("m", &file, "cinemadng", json!({"rawDefaults": {"iso": 3200}}));
    let Some(mut h) = opened(&dir, json!([m]), json!([clip("c", "m", 0.0)])) else { return };
    h.ctx.options_mut(|o| o.input_options.max_double_click_delay = 1.0);
    let camera = patches(&h);
    // In sight in both panels as they open, nothing scrolled.
    for tab in [Tab::Inspector, Tab::Colour] {
        h.state_mut().show_tab(tab);
        if tab == Tab::Inspector {
            section(&mut h, &["c"], "CinemaDNG");
        }
        settle(&mut h);
        let panel = h.state().panel_rects.iter().find(|(t, _)| **t == tab).unwrap().1.to_owned();
        let line = h.get_by_label_contains("2.0 stops brighter").rect();
        assert!(panel.contains_rect(line), "{tab:?}: {line} in {panel}");
        let buttons = h.get_by_label("This clip's").rect();
        assert!(line.top() >= buttons.bottom() && line.top() < buttons.bottom() + 12.0, "{line} {buttons}");
        shoot(&mut h, if tab == Tab::Colour { "raw-jump" } else { "raw-jump-inspector" });
    }

    // A touch of the handle, and a double click on it or beside it: nothing.
    let click = |h: &mut App<'_>, label: &str, x: f32, times: usize| {
        reveal(h, Role::Slider, label);
        let r = control(h, Role::Slider, label).rect();
        let at = pos2(r.min.x + 6.0 + (r.width() - 12.0) * x, r.center().y);
        h.event(Event::PointerMoved(at));
        h.step();
        for _ in 0..times {
            point(h, at, true);
            point(h, at, false);
        }
        settle(h);
    };
    for (label, x, times) in
        [("Exposure", 0.5, 1), ("Exposure", 0.5, 2), ("Exposure", 0.8, 2), ("Tint", 0.2, 2), ("ISO", 0.1, 2)]
    {
        click(&mut h, label, x, times);
        assert_eq!((raw_of(&h, "c"), depth(&h)), (Value::Null, 0), "{times} on {label} at {x}");
        assert!(far(&patches(&h), &camera) <= 1);
    }
    (0..6).for_each(|_| h.step());
    // One click beside it goes there, one step; a double click takes one value back, one step more.
    click(&mut h, "Exposure", 0.75, 1);
    let ev = raw_of(&h, "c")["exposure"].as_f64().unwrap();
    assert!((ev - 2.0).abs() < 0.3 && depth(&h) == 1, "{ev}");
    assert!(h.query_by_label_contains("stops brighter").is_none(), "it has happened");
    enter(&mut h, "Tint", "5");
    (0..6).for_each(|_| h.step());
    click(&mut h, "Exposure", 0.2, 2);
    assert_eq!((raw_of(&h, "c"), depth(&h)), (json!({"decodeUsing": "clip", "tint": 5.0}), 3));
    // Dragged and brought back is nothing either.
    enter(&mut h, "Exposure", "1");
    let r = control(&h, Role::Slider, "Exposure").rect();
    let steps = depth(&h);
    let at = |x: f32| pos2(r.min.x + 6.0 + (r.width() - 12.0) * x, r.center().y);
    h.event(Event::PointerMoved(at(0.625)));
    h.step();
    point(&mut h, at(0.625), true);
    for x in [0.9, 0.625] {
        h.event(Event::PointerMoved(at(x)));
        h.step();
    }
    point(&mut h, at(0.625), false);
    settle(&mut h);
    assert_eq!((raw_of(&h, "c")["exposure"].as_f64(), depth(&h)), (Some(1.0), steps));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_is_typed_is_understood_or_refused_and_arrow_keys_go_evenly() {
    let _one = serial();
    let dir = common::scratch("raw-typed");
    let file = sequence(&dir, "A001", &spec());
    let Some(mut h) = opened(&dir, json!([item("m", &file, "cinemadng", json!({}))]), json!([clip("c", "m", 0.0)]))
    else {
        return;
    };
    h.state_mut().show_tab(Tab::Colour);
    select(&mut h, &["c"]);
    for (label, key, text, is) in [
        ("Exposure", "exposure", "1,5", 1.5),
        ("White balance", "kelvin", "3200K", 3200.0),
        ("ISO", "iso", "12,800", 12_800.0),
        ("ISO", "iso", "1e9", 102_400.0),
        ("Tint", "tint", "-12.5", -12.5),
    ] {
        enter(&mut h, label, text);
        assert_eq!(raw_of(&h, "c")[key], is, "{text}");
    }
    let (now, steps) = (raw_of(&h, "c"), depth(&h));
    for text in ["nan", "inf", "abc", "--"] {
        h.state_mut().status = None;
        enter(&mut h, "ISO", text);
        assert_eq!((raw_of(&h, "c"), depth(&h)), (now.clone(), steps), "{text}");
        assert_eq!(status(&h), format!("“{text}” is no number."));
    }
    // Escape takes it back, here and in the fields of the secondaries and the sound.
    h.state_mut().status = None;
    reveal(&mut h, Role::SpinButton, "ISO");
    control(&h, Role::SpinButton, "ISO").click();
    h.step();
    press(&mut h, Modifiers::COMMAND, Key::A);
    "3200".chars().for_each(|c| type_text(&mut h, &c.to_string()));
    press(&mut h, Modifiers::NONE, Key::Escape);
    (0..4).for_each(|_| h.step());
    settle(&mut h);
    assert_eq!((raw_of(&h, "c"), depth(&h), status(&h)), (now, steps, String::new()));

    h.state_mut().run(Command::Raw(vec!["c".into()], Change::Reset)).unwrap();
    settle(&mut h);
    for (label, key, is) in [
        ("ISO", "iso", 1000.0),
        ("Exposure", "exposure", 0.2),
        ("White balance", "kelvin", 5700.0),
        ("Tint", "tint", 2.0),
    ] {
        reveal(&mut h, Role::Slider, label);
        control(&h, Role::Slider, label).focus();
        h.step();
        for _ in 0..if key == "iso" { 11 } else { 2 } {
            press(&mut h, Modifiers::NONE, Key::ArrowRight);
        }
        if key == "iso" {
            // (800, 810 … 890, 900, 910.)
            assert_eq!(raw_of(&h, "c")[key], 910.0);
            (0..9).for_each(|_| press(&mut h, Modifiers::NONE, Key::ArrowRight));
        }
        settle(&mut h);
        assert_eq!(raw_of(&h, "c")[key], is, "{label}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_locked_track_another_selection_and_another_file() {
    let _one = serial();
    let dir = common::scratch("raw-where");
    let file = sequence(&dir, "A001", &spec());
    let clips = json!([clip("c", "m", 0.0), clip("d", "m", 0.5)]);
    let Some(mut h) = opened(&dir, json!([item("m", &file, "cinemadng", json!({}))]), clips) else { return };
    h.state_mut().show_tab(Tab::Colour);
    select(&mut h, &["c"]);
    let camera = patches(&h);

    // The selection changes in mid-drag: the drag ends for both.
    let at = grab(&mut h, "Exposure", 0.8);
    settle(&mut h);
    assert!(far(&patches(&h), &camera) > 50 && h.state().raw.held.is_some());
    h.state_mut().run(Command::Select(vec!["d".into()], SelectMode::Replace)).unwrap();
    settle(&mut h);
    assert!(h.state().raw.held.is_none() && far(&patches(&h), &camera) <= 1);
    for x in [10.0, 25.0] {
        h.event(Event::PointerMoved(at - egui::vec2(x, 0.0)));
        h.step();
    }
    assert!(h.state().raw.held.is_none(), "the new clip is not dragged");
    point(&mut h, at, false);
    settle(&mut h);
    assert_eq!((raw_of(&h, "c"), raw_of(&h, "d"), depth(&h)), (Value::Null, Value::Null, 0));

    // On a locked track all of it is off from the start, and says why.
    use egui_kittest::kittest::NodeT as _;
    let off = |h: &App<'_>, role, label: &str| control(h, role, label).accesskit_node().is_disabled();
    let track = h.state().doc.project().clip("d").unwrap().track;
    for locked in [false, true] {
        h.state_mut().run(Command::TrackLock(track, locked)).unwrap();
        settle(&mut h);
        for (role, label) in [
            (Role::Button, "This clip's"),
            (Role::Slider, "ISO"),
            (Role::SpinButton, "Tint"),
            (Role::Button, "Pick a neutral"),
            (Role::CheckBox, "Highlight recovery"),
        ] {
            assert_eq!(off(&h, role, label), locked, "{label}");
        }
        assert_eq!(h.query_by_label("Unlock video track 1 before editing.").is_some(), locked);
    }
    h.state_mut().run(Command::TrackLock(track, false)).unwrap();

    // Another camera's file in its place: its name, and its picture, with nothing pressed.
    h.state_mut().run(Command::Seek(splice_model::Time::ZERO)).unwrap();
    settle(&mut h);
    h.get_by_label_contains("Splice Synthetic CinemaDNG");
    let dark = splice_raw::fixtures::DEFAULT_PATCHES.map(|p| p.map(|v| v * 0.3)).to_vec();
    sequence(&dir, "A001", &DngSpec { camera: "Another Camera".into(), patches: dark, ..spec() });
    step_until(&mut h, "the other camera", |a| {
        a.raw.facts(&file).and_then(|f| f.camera.as_deref()).is_some_and(|c| c.contains("Another Camera"))
    });
    settle(&mut h);
    h.get_by_label_contains("Another Camera");
    assert!(far(&patches(&h), &camera) > 30);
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

/// A click on a slider's rail may be half of a double click, so it is an edit a moment later: or at
/// once, when something else is done. What comes after it finds it done.
#[test]
fn what_comes_after_a_click_finds_it_done() {
    let _one = serial();
    let dir = common::scratch("raw-after-click");
    let file = sequence(&dir, "A001", &spec());
    let clips = json!([clip("c", "m", 0.0), clip("d", "m", 0.5)]);
    let Some(mut h) = opened(&dir, json!([item("m", &file, "cinemadng", json!({}))]), clips) else { return };
    // (Twelve frames: it surely still waits.)
    h.ctx.options_mut(|o| o.input_options.max_double_click_delay = 3.0);
    h.state_mut().show_tab(Tab::Colour);
    let own = dir.join("mine.splice");
    h.state_mut().run(Command::SaveAs(own.clone())).unwrap();
    common::settle(h.state_mut());
    select(&mut h, &["c"]);
    let click = |h: &mut App<'_>| {
        reveal(h, Role::Slider, "Exposure");
        let r = control(h, Role::Slider, "Exposure").rect();
        let at = pos2(r.min.x + 6.0 + (r.width() - 12.0) * 0.75, r.center().y);
        let before = depth(h);
        h.event(Event::PointerMoved(at));
        h.step();
        // (Far from the click before.)
        (0..14).for_each(|_| h.step());
        point(h, at, true);
        point(h, at, false);
        h.step();
        let now = (raw_of(h, "c"), &h.state().raw.held, depth(h), before, status(h));
        assert!(now.1.is_some() && now.2 == before, "it waits: {now:?}");
    };
    let exposure = |v: Value| v["exposure"].as_f64().is_some_and(|v| (v - 2.0).abs() < 0.3);

    // Undo takes back the click, not what was before it; redo has it.
    h.state_mut().run(Command::Raw(vec!["c".into()], Change::Iso(1600.0))).unwrap();
    let iso = raw_of(&h, "c");
    for before in [1, 0] {
        assert_eq!(depth(&h), before);
        let was = raw_of(&h, "c");
        click(&mut h);
        press(&mut h, Modifiers::COMMAND, Key::Z);
        h.step();
        assert_eq!((raw_of(&h, "c"), depth(&h)), (was, before));
        assert!(h.state().raw.held.is_none(), "it does not come back");
        h.state_mut().run(Command::Action(Action::Redo)).unwrap();
        assert!(exposure(raw_of(&h, "c")));
        (0..=before).for_each(|_| h.state_mut().run(Command::Action(Action::Undo)).unwrap());
        h.step();
    }
    assert_ne!(iso, Value::Null);

    // Whatever ends the project asks, as the click is not saved.
    type Close = fn(&mut App<'_>);
    let ways: [(&str, Close); 4] = [
        ("Quit", |h| h.state_mut().run(Command::Quit).unwrap()),
        ("File > Quit", |h| h.state_mut().request_quit()),
        ("File > New", |h| h.state_mut().ask_new_project()),
        ("the window", |h| {
            let id = egui::ViewportId::ROOT;
            h.input_mut().viewports.get_mut(&id).unwrap().events.push(egui::ViewportEvent::Close);
            h.step();
            h.input_mut().viewports.get_mut(&id).unwrap().events.clear();
        }),
    ];
    for (way, close) in ways {
        assert!(!h.state().doc.dirty(), "{way}");
        click(&mut h);
        close(&mut h);
        assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(_))), "{way}");
        assert!(exposure(raw_of(&h, "c")));
        h.state_mut().dialog = None;
        h.state_mut().run(Command::Action(Action::Undo)).unwrap();
        (0..3).for_each(|_| h.step());
    }

    // Another clip selected: it is the first one's.
    click(&mut h);
    select(&mut h, &["d"]);
    assert_eq!((exposure(raw_of(&h, "c")), raw_of(&h, "d"), depth(&h)), (true, Value::Null, 1));
    // Deleted: it is an edit of what was there, and nothing complains.
    click(&mut h);
    h.state_mut().run(Command::Action(Action::Delete)).unwrap();
    (0..3).for_each(|_| h.step());
    assert_eq!((h.state().doc.project().clips.len(), depth(&h), status(&h).contains("Select")), (1, 3, false));
    (0..2).for_each(|_| h.state_mut().run(Command::Action(Action::Undo)).unwrap());

    // Saved: it is in the file.
    select(&mut h, &["d"]);
    click(&mut h);
    press(&mut h, Modifiers::COMMAND, Key::S);
    common::settle(h.state_mut());
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&own).unwrap()).unwrap();
    let clips = saved["clips"].as_array().unwrap();
    assert!(clips.iter().all(|c| exposure(c["rawSettings"].clone())), "{clips:?}");
    assert!(!h.state().doc.dirty());
    let _ = std::fs::remove_dir_all(&dir);
}
