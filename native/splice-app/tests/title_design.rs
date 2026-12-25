//! Designing titles through scripted interface sessions on the software GPU: any typeface of the
//! computer found by typing (the small test fonts of the engine, so that every machine has the
//! same), a style, a saved look and Splice's own, the shadow and the box, moving a title on the
//! program monitor with its snapping, its transform, keyframes and effects as any clip's, its
//! look pasted on another, and what an export says about a typeface that is not here.

mod common;

use std::path::Path;

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Vec2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use serde_json::{Map, Value, json};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, KeyEdit, SelectMode};
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_app::resolution::Resolution;
use splice_engine::fonts::{Fonts, fonts, use_fonts};
use splice_model::edit::titles::TitlePatch;
use splice_model::schema::{Clip, ClipKind};
use splice_model::{ClipId, FrameRate, Time};

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A 1280×720 project with one title (its text) on the monitor and selected, in the test fonts.
fn titled(name: &str, text: &str) -> Option<(Harness<'static, SpliceApp>, ClipId)> {
    use_fonts(Fonts::under(vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../splice-engine/tests/fonts")]));
    let dir = common::scratch(name);
    let (mut app, rs) = gpu_app(&dir)?;
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Titles".into(), width: 1280, height: 720, rate }).unwrap();
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    let id = clip_ids(&app)[0].clone();
    let patch = TitlePatch { text: Some(text.into()), y: Some(50.0), ..Default::default() };
    app.run(Command::SetTitle(id.clone(), Box::new(patch))).unwrap();
    app.show_tab(Tab::Inspector);
    let mut h = harness(app, Some(rs), [1600.0, 1300.0]);
    settle(&mut h);
    fonts().wait(std::time::Duration::from_secs(600)).expect("the test fonts are read");
    h.step();
    h.step();
    Some((h, id))
}

fn clip_ids(app: &SpliceApp) -> Vec<ClipId> {
    app.doc.project().clips.iter().filter(|c| c.kind == ClipKind::Title).map(|c| c.id.clone()).collect()
}

fn clip(h: &Harness<'_, SpliceApp>, id: &ClipId) -> Clip {
    (*h.state().doc.project().clip(id).cloned().unwrap()).clone()
}

fn style(h: &Harness<'_, SpliceApp>, id: &ClipId) -> Map<String, Value> {
    clip(h, id).title_style.and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

fn depth(h: &Harness<'_, SpliceApp>) -> usize {
    h.state().doc.editor.undo_depth()
}

/// Steps until the paused monitor shows the playhead's frame of the project as it is now.
fn settle(h: &mut Harness<'_, SpliceApp>) {
    h.step();
    step_until(h, "the program monitor", |a| {
        a.program.last != Drawn::Waiting && a.program.renderer.shown() == Some((a.doc.editor.time, false))
    });
    h.step();
    h.step();
}

/// The middle of the title's box on the monitor.
fn middle(h: &Harness<'_, SpliceApp>, id: &ClipId) -> Pos2 {
    let q = h.state().title_corners(id).expect("the title is on the monitor");
    q[0] + (q[2] - q[0]) / 2.0
}

fn pointer(h: &mut Harness<'_, SpliceApp>, to: Pos2, pressed: Option<bool>, modifiers: Modifiers) {
    h.event(Event::PointerMoved(to));
    if let Some(pressed) = pressed {
        h.event_modifiers(
            Event::PointerButton { pos: to, button: PointerButton::Primary, pressed, modifiers },
            modifiers,
        );
    }
    h.step();
}

/// A click. (Both halves in one step: the harness's clock moves a quarter second a frame.)
fn click_at(h: &mut Harness<'_, SpliceApp>, at: Pos2) {
    pointer(h, at, None, Modifiers::NONE);
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    }
    h.step();
    h.step();
}

/// Drags the title by `by` points on the monitor, `modifiers` held.
fn drag(h: &mut Harness<'_, SpliceApp>, id: &ClipId, by: Vec2, modifiers: Modifiers) {
    let from = middle(h, id);
    pointer(h, from, None, modifiers);
    h.step();
    pointer(h, from, Some(true), modifiers);
    for i in 1..=4 {
        pointer(h, from + by * (i as f32 / 4.0), None, modifiers);
    }
    settle(h);
    assert!((middle(h, id) - from).length() > by.length() / 2.0 - 8.0, "the monitor follows the drag");
    pointer(h, from + by, Some(false), modifiers);
    h.step();
    settle(h);
}

fn click(h: &mut Harness<'_, SpliceApp>, label: &str) {
    h.get_by_label(label).click();
    for _ in 0..3 {
        h.step();
    }
}

/// Brings the control labelled `label` into view and clicks it.
fn reveal(h: &mut Harness<'_, SpliceApp>, label: &str) {
    h.get_by_label(label).scroll_to_me();
    for _ in 0..4 {
        h.step();
    }
    click(h, label);
}

fn open_export(h: &mut Harness<'_, SpliceApp>) {
    click(h, "File");
    h.get_all_by_label_contains("Export").next().expect("the menu item").click();
    for _ in 0..3 {
        h.step();
    }
}

fn set_number(h: &mut Harness<'_, SpliceApp>, label: &str, text: &str) {
    reveal(h, label);
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, text);
    press(h, Modifiers::NONE, Key::Enter);
    h.step();
}

#[test]
fn a_typeface_is_found_by_typing_and_its_styles_offered() {
    let _serial = serial();
    let Some((mut h, id)) = titled("title-fonts", "Hello") else { return };
    let before = depth(&h);
    click(&mut h, "Typeface");
    // Every family is listed, the bundled ones first; typing leaves the ones with the words.
    assert!(h.query_by_label("IBM Plex Mono").is_some() && h.query_by_label("Splice Test Arabic").is_some());
    h.get_by_label("Search typefaces").focus();
    h.step();
    type_text(&mut h, "test SANS");
    h.step();
    assert!(h.query_by_label("Splice Test Arabic").is_none(), "searched");
    shoot(&mut h, "title-fonts");
    click(&mut h, "Splice Test Sans");
    assert_eq!(style(&h, &id)["fontFamily"], "Splice Test Sans");
    assert_eq!(depth(&h), before + 1, "one edit");
    // Its own weights and slants.
    click(&mut h, "Style");
    assert!(h.query_by_label("Bold").is_some() && h.query_by_label("Black").is_none());
    h.get_all_by_label("Italic").last().unwrap().click();
    h.step();
    h.step();
    let s = style(&h, &id);
    assert_eq!((&s["fontWeight"], &s["fontStyle"]), (&json!(400), &json!("italic")));
    assert_eq!(depth(&h), before + 2, "one edit for both");
    // A weight the family lacks is said to be drawn in the nearest.
    h.state_mut().run(Command::SetTitle(id.clone(), Box::new(TitlePatch::one("fontWeight", 900)))).unwrap();
    h.step();
    assert!(h.query_by_label_contains("has no Black Italic: its Italic is drawn").is_some());
    settle(&mut h);
    assert!(h.state().program.renderer.notices().iter().any(|n| n.to_string().contains("Splice Test Sans")));
}

#[test]
fn a_shadow_and_a_box_are_set_in_the_inspector() {
    let _serial = serial();
    let Some((mut h, id)) = titled("title-box", "Hello") else { return };
    let before = depth(&h);
    assert!(h.query_by_label("Box padding").is_none(), "only for a box");
    reveal(&mut h, "Box");
    set_number(&mut h, "Box padding", "4");
    set_number(&mut h, "Box corners", "2.5");
    set_number(&mut h, "Shadow softness", "1");
    set_number(&mut h, "Letter spacing", "20");
    let s = style(&h, &id);
    let of = |k: &str| s[k].as_f64().unwrap();
    assert_eq!((of("boxPadding"), of("boxRadius"), of("shadowBlur"), of("letterSpacing")), (4.0, 2.5, 1.0, 20.0));
    assert_eq!(depth(&h), before + 5, "one edit each");
    reveal(&mut h, "Shadow");
    assert_eq!(style(&h, &id)["shadow"], false);
    assert!(h.query_by_label("Shadow softness").is_none());
    settle(&mut h);
    shoot(&mut h, "title-box");
}

#[test]
fn a_look_is_saved_and_put_on_another_title_and_kept_for_the_next_session() {
    let _serial = serial();
    let Some((mut h, id)) = titled("title-looks", "Hello") else { return };
    // One of Splice's own.
    let before = depth(&h);
    click(&mut h, "Looks");
    click(&mut h, "Lower third");
    let s = style(&h, &id);
    assert_eq!((&s["box"], &s["align"], &s["x"]), (&json!(true), &json!("left"), &json!(10)));
    assert_eq!(clip(&h, &id).title.as_deref(), Some("Hello"), "the text stays");
    assert_eq!(depth(&h), before + 1, "one edit");
    // Changed, and saved under a name.
    h.state_mut().run(Command::SetTitle(id.clone(), Box::new(TitlePatch::one("boxColor", "#aa0000")))).unwrap();
    h.step();
    click(&mut h, "Save look…");
    // (The field has the keyboard: the name is not a row of shortcuts.)
    type_text(&mut h, "Interview");
    click(&mut h, "Save");
    assert_eq!(h.state().prefs.title_looks.len(), 1);
    assert_eq!(depth(&h), before + 2, "a look is not an edit of the project");
    let saved = style(&h, &id);
    // Plain takes everything off again; the saved one puts it back whole.
    click(&mut h, "Looks");
    click(&mut h, "Plain");
    assert!(style(&h, &id).is_empty());
    click(&mut h, "Looks");
    click(&mut h, "Interview");
    assert_eq!(style(&h, &id), saved);
    // Another session has it; removing it is kept too.
    let dir = h.state().config_dir.clone();
    assert_eq!(splice_app::prefs::Prefs::load(&dir).title_looks[0].name, "Interview");
    click(&mut h, "Looks");
    click(&mut h, "×");
    assert!(splice_app::prefs::Prefs::load(&dir).title_looks.is_empty());
}

#[test]
fn escape_leaves_the_name_of_a_look_and_the_title_selected() {
    let _serial = serial();
    let Some((mut h, id)) = titled("title-look-escape", "Hello") else { return };
    click(&mut h, "Save look…");
    type_text(&mut h, "My look");
    assert!(h.query_by_label("Name of the look").is_some());
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.step();
    h.step();
    assert!(h.query_by_label("Name of the look").is_none(), "cancelled");
    assert!(
        h.state().doc.editor.selected.as_ref() == Some(&id),
        "the key was the field's, not the shortcut that deselects"
    );
    // The next name starts empty.
    click(&mut h, "Save look…");
    type_text(&mut h, "Second");
    press(&mut h, Modifiers::NONE, Key::Enter);
    h.step();
    let names: Vec<&str> = h.state().prefs.title_looks.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Second"]);
    // Without the field Escape is the shortcut again.
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.step();
    assert!(h.state().doc.editor.selected.as_ref() != Some(&id));
}

#[test]
fn the_title_look_whose_cross_is_clicked_is_removed() {
    let _serial = serial();
    let Some((mut h, id)) = titled("title-look-remove", "Hello") else { return };
    let title = clip(&h, &id);
    for name in ["One", "Two", "Three"] {
        h.state_mut().save_title_look(&title, name).unwrap();
    }
    click(&mut h, "Looks");
    h.get_all_by_label("×").nth(1).expect("a cross beside each").click();
    h.step();
    h.step();
    let names: Vec<&str> = h.state().prefs.title_looks.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["One", "Three"]);
}

#[test]
fn the_title_on_top_is_the_one_picked() {
    let _serial = serial();
    let Some((mut h, below)) = titled("title-on-top", "Hello") else { return };
    h.state_mut().run(Command::NewTitle { at: Time::ZERO }).unwrap();
    let above = clip_ids(h.state()).into_iter().find(|c| *c != below).unwrap();
    let patch = TitlePatch { text: Some("Hello".into()), y: Some(50.0), ..Default::default() };
    h.state_mut().run(Command::SetTitle(above.clone(), Box::new(patch))).unwrap();
    let track = |h: &Harness<'_, SpliceApp>, id: &ClipId| clip(h, id).track.index();
    let (below, above) = if track(&h, &below) < track(&h, &above) { (below, above) } else { (above, below) };
    for first in [&below, &above] {
        h.state_mut().run(Command::Select(vec![first.clone()], SelectMode::Replace)).unwrap();
        settle(&mut h);
        let at = middle(&h, &above);
        assert!((at - middle(&h, &below)).length() < 2.0, "one is on the other");
        click_at(&mut h, at);
        assert!(h.state().selection.contains(&above) && !h.state().selection.contains(&below));
    }
}

#[test]
fn the_bundled_typefaces_have_their_styles_before_the_fonts_are_read() {
    let _serial = serial();
    let Some((mut h, id)) = titled("title-early-styles", "One\nTwo") else { return };
    let slow = Fonts::stuck(vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../splice-engine/tests/fonts")]);
    use_fonts(slow.clone());
    h.step();
    click(&mut h, "Line styles");
    let open = |h: &mut Harness<'_, SpliceApp>, label: &str| {
        let menu = |n: &egui_kittest::Node<'_>| n.accesskit_node().role() == egui::accesskit::Role::ComboBox;
        h.get_all_by_label(label).find(menu).expect("a menu").scroll_to_me();
        for _ in 0..4 {
            h.step();
        }
        h.get_all_by_label(label).find(menu).expect("a menu").click();
        for _ in 0..3 {
            h.step();
        }
        h.query_all_by_label("Reading this computer's fonts…").next().is_some()
    };
    assert!(open(&mut h, "Line 2"), "it says that these may not be all");
    click(&mut h, "Bold");
    assert_eq!(style(&h, &id)["lines"], json!([{}, {"weight": 700.0}]));
    assert!(open(&mut h, "Style"));
    click(&mut h, "Bold");
    assert_eq!(style(&h, &id)["fontWeight"], json!(700));
    slow.read_now();
    h.step();
    assert!(!open(&mut h, "Style"), "nothing to say any more");
}

#[test]
fn a_paused_monitor_draws_a_title_again_once_the_fonts_are_read() {
    let _serial = serial();
    let Some((mut h, id)) = titled("title-late-fonts", "Hello") else { return };
    // (Fonts that are never read until the test says so.)
    let slow = Fonts::stuck(vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../splice-engine/tests/fonts")]);
    use_fonts(slow.clone());
    let patch = TitlePatch { font: Some("Splice Test Sans".into()), ..Default::default() };
    h.state_mut().run(Command::SetTitle(id.clone(), Box::new(patch))).unwrap();
    settle(&mut h);
    let waiting = |a: &SpliceApp| splice_engine::title::waiting(a.program.renderer.notices());
    assert!(waiting(h.state()), "drawn in DM Sans meanwhile, and said");
    // Nobody has to touch the window for it to look again: it asks for its next frame itself.
    let asks = |h: &Harness<'_, SpliceApp>| h.output().viewport_output.values().map(|v| v.repaint_delay).min().unwrap();
    // (Once nothing moves in it any more.)
    let idle = |h: &mut Harness<'_, SpliceApp>| {
        (0..200).map(|_| (h.step(), asks(h)).1).find(|d| *d > std::time::Duration::from_millis(20)).unwrap_or_default()
    };
    let soon = std::time::Duration::from_millis(100);
    // (The inspector, which waits for them too, has nothing to show.)
    h.state_mut().run(Command::Select(Vec::new(), SelectMode::Replace)).unwrap();
    assert!((1..=soon.as_millis()).contains(&idle(&mut h).as_millis()), "{:?}", asks(&h));
    // The export dialog does not know yet either, and says that, wherever the playhead is.
    let now = h.state().doc.editor.time;
    h.state_mut().run(Command::NewTitle { at: Time::from_secs(20) }).unwrap();
    h.state_mut().run(Command::Seek(Time::from_secs(10))).unwrap();
    h.state_mut().run(Command::Select(Vec::new(), SelectMode::Replace)).unwrap();
    settle(&mut h);
    assert!(idle(&mut h) > soon, "nothing on the monitor waits: {:?}", asks(&h));
    open_export(&mut h);
    h.step();
    h.step();
    assert!(h.query_all_by_label_contains("An export waits for them").next().is_some(), "in the export dialog");
    assert!(h.query_all_by_label_contains("not on this computer").next().is_none());
    assert!((1..=soon.as_millis()).contains(&idle(&mut h).as_millis()), "{:?}", asks(&h));
    h.state_mut().dialog = None;
    h.state_mut().run(Command::Seek(now)).unwrap();
    settle(&mut h);
    let before = h.state().title_corners(&id).unwrap();
    let (time, edits) = (h.state().doc.editor.time, depth(&h));
    slow.read_now();
    step_until(&mut h, "the title in its own font", |a| !waiting(a));
    settle(&mut h);
    let after = h.state().title_corners(&id).unwrap();
    assert!((after[1] - after[0]).length() != (before[1] - before[0]).length(), "another typeface, another width");
    assert_eq!((h.state().doc.editor.time, depth(&h)), (time, edits), "nobody touched anything");
    assert!(idle(&mut h) > soon, "it rests again: {:?}", asks(&h));
    open_export(&mut h);
    h.step();
    h.step();
    assert!(h.query_all_by_label_contains("this computer").next().is_none(), "nothing to say any more");
}

#[test]
fn a_title_is_dragged_on_the_monitor_and_snaps() {
    let _serial = serial();
    let Some((mut h, id)) = titled("title-drag", "Hello") else { return };
    h.state_mut().run(Command::Select(Vec::new(), SelectMode::Replace)).unwrap();
    settle(&mut h);
    let rect = h.state().program_rect.unwrap();
    // The text stands on the middle of the frame; a click selects it and changes nothing.
    let before = depth(&h);
    let m = middle(&h, &id);
    click_at(&mut h, m);
    assert!(h.state().selection.contains(&id), "selected by a click");
    assert_eq!(depth(&h), before);
    // Away from any line: exactly as far as the pointer went, one edit.
    let by = vec2(60.0, 45.0);
    let at = |h: &Harness<'_, SpliceApp>| {
        let t = clip(h, &id).transform;
        let t = t.as_ref();
        (t.and_then(|t| t.x).unwrap_or(0.0), t.and_then(|t| t.y).unwrap_or(0.0))
    };
    drag(&mut h, &id, by, Modifiers::NONE);
    assert_eq!(depth(&h), before + 1, "one edit");
    let (x, y) = at(&h);
    let want = (f64::from(by.x / rect.width()) * 100.0, f64::from(by.y / rect.height()) * 100.0);
    assert!((x - want.0).abs() < 0.2 && (y - want.1).abs() < 0.2, "{x} {y} for {want:?}");
    assert_eq!(style(&h, &id)["y"].as_f64(), Some(50.0), "the anchor stays");
    // Back to near the middle: it snaps to it.
    drag(&mut h, &id, vec2(-57.0, -42.0), Modifiers::NONE);
    let q = middle(&h, &id) - rect.center();
    assert!(q.x.abs() < 1.0 && q.y.abs() < 1.0, "the middle of the frame: {q:?}");
    // With Alt it goes where it is put.
    drag(&mut h, &id, vec2(4.0, 5.0), Modifiers::ALT);
    let q = middle(&h, &id) - rect.center();
    assert!((q.x - 4.0).abs() < 1.0 && (q.y - 5.0).abs() < 1.0, "not snapped: {q:?}");
    // Its left edge snaps to the title safe area (a tenth of the frame in).
    let left = |h: &Harness<'_, SpliceApp>| h.state().title_corners(&id).unwrap()[0].x;
    let safe = rect.left() + rect.width() * 0.1;
    let to_safe = safe - left(&h) + 4.0;
    drag(&mut h, &id, vec2(to_safe, 0.0), Modifiers::NONE);
    assert!((left(&h) - safe).abs() < 1.0, "{} at {safe}", left(&h));
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    settle(&mut h);
    assert!((left(&h) - safe).abs() > 50.0, "undone at once");
    // Escape puts it back.
    let (n, m) = (depth(&h), middle(&h, &id));
    pointer(&mut h, m, None, Modifiers::NONE);
    h.step();
    pointer(&mut h, m, Some(true), Modifiers::NONE);
    pointer(&mut h, m + vec2(80.0, 0.0), None, Modifiers::NONE);
    press(&mut h, Modifiers::NONE, Key::Escape);
    pointer(&mut h, m + vec2(80.0, 0.0), Some(false), Modifiers::NONE);
    settle(&mut h);
    assert_eq!(depth(&h), n);
    assert!((middle(&h, &id) - m).length() < 1.0);
}

#[test]
fn an_animated_title_gets_a_keyframe_where_it_is_dragged() {
    let _serial = serial();
    let Some((mut h, id)) = titled("title-keys", "Hello") else { return };
    h.state_mut().run(Command::Key { clip: id.clone(), prop: "x", edit: KeyEdit::Animate(true) }).unwrap();
    h.state_mut().run(Command::Seek(Time::from_secs(2))).unwrap();
    settle(&mut h);
    let before = depth(&h);
    drag(&mut h, &id, vec2(70.0, 40.0), Modifiers::ALT);
    let c = clip(&h, &id);
    assert_eq!(depth(&h), before + 1, "one edit");
    let keys = &c.keyframes.as_ref().unwrap()["x"];
    assert_eq!(keys.len(), 2);
    assert_eq!((keys[0].value, keys[1].time), (0.0, Time::from_secs(2)));
    assert!(keys[1].value > 5.0);
    assert!(!c.keyframes.as_ref().unwrap().contains_key("y"), "y is not animated");
    assert!(c.transform.and_then(|t| t.y).unwrap() > 3.0);
}

#[test]
fn a_title_on_a_locked_track_is_not_moved() {
    let _serial = serial();
    let Some((mut h, id)) = titled("title-locked", "Hello") else { return };
    let track = clip(&h, &id).track;
    h.state_mut().run(Command::TrackLock(track, true)).unwrap();
    settle(&mut h);
    let (n, before) = (depth(&h), clip(&h, &id));
    let m = middle(&h, &id);
    pointer(&mut h, m, None, Modifiers::NONE);
    h.step();
    pointer(&mut h, m, Some(true), Modifiers::NONE);
    pointer(&mut h, m + vec2(90.0, 0.0), None, Modifiers::NONE);
    pointer(&mut h, m + vec2(90.0, 0.0), Some(false), Modifiers::NONE);
    h.step();
    settle(&mut h);
    assert_eq!((depth(&h), clip(&h, &id)), (n, before));
    assert!(h.state().status.as_ref().is_some_and(|s| s.text.to_lowercase().contains("unlock")), "the reason is said");
}

#[test]
fn a_title_has_effects_and_guides_and_its_look_is_pasted() {
    let _serial = serial();
    let Some((mut h, id)) = titled("title-paste", "Hello") else { return };
    let look: Map<String, Value> =
        json!({"color": "#00ff00", "box": true, "fontSize": 14, "x": 30, "y": 20}).as_object().cloned().unwrap();
    h.state_mut().run(Command::SetTitle(id.clone(), Box::new(TitlePatch::look(&look)))).unwrap();
    // The effects of a picture, without the ones that need a source.
    h.state_mut().show_tab(Tab::Effects);
    h.step();
    h.step();
    assert!(h.query_by_label_contains("no effects").is_none());
    assert!(h.query_by_label("Crop").is_some() && h.query_by_label("Masks").is_some());
    assert!(h.query_by_label("Chroma key").is_none() && h.query_by_label("Stabilization").is_none());
    // The guides, from the Window menu.
    click(&mut h, "Window");
    click(&mut h, "Show title and action safe areas");
    assert!(h.state().safe_areas);
    // Paste attributes: the style without the anchor, or with it when motion is pasted.
    h.state_mut().run(Command::NewTitle { at: Time::ZERO }).unwrap();
    let other = clip_ids(h.state()).into_iter().find(|c| *c != id).unwrap();
    h.state_mut().run(Command::Select(vec![id.clone()], SelectMode::Replace)).unwrap();
    h.state_mut().run(Command::Action(Action::Copy)).unwrap();
    h.state_mut().run(Command::Select(vec![other.clone()], SelectMode::Replace)).unwrap();
    h.step();
    h.state_mut().run(Command::Action(Action::PasteAttributes)).unwrap();
    step_until(&mut h, "the paste dialog", |a| a.dialog.is_some());
    h.step();
    h.step();
    click(&mut h, "Motion (position, scale, rotation)");
    click(&mut h, "Paste");
    let s = style(&h, &other);
    assert_eq!((&s["color"], &s["box"], &s["fontSize"]), (&json!("#00ff00"), &json!(true), &json!(14)));
    assert!(!s.contains_key("x") && !s.contains_key("y"), "the anchor is motion: {s:?}");
    assert_eq!(clip(&h, &other).title.as_deref(), Some("Your title"), "the text stays");
}

#[test]
fn an_export_warns_of_a_typeface_that_is_not_here() {
    let _serial = serial();
    let Some((mut h, id)) = titled("title-missing", "Hello") else { return };
    open_export(&mut h);
    h.step();
    h.step();
    assert!(h.query_all_by_label_contains("not on this computer").next().is_none());
    press(&mut h, Modifiers::NONE, Key::Escape);
    let patch = TitlePatch { font: Some("Fancy Script".into()), ..Default::default() };
    h.state_mut().dialog = None;
    h.state_mut().run(Command::SetTitle(id.clone(), Box::new(patch))).unwrap();
    h.step();
    assert!(h.query_by_label_contains("Fancy Script is not on this computer").is_some(), "in the inspector");
    open_export(&mut h);
    h.step();
    h.step();
    let said = "Titles use typefaces that are not on this computer: Fancy Script. They are drawn in DM Sans.";
    assert!(h.query_by_label(said).is_some(), "in the export dialog");
    assert_eq!(style(&h, &id)["fontFamily"], "Fancy Script", "the name is kept");
}

/// A paused monitor at a quarter: a title's box is where it is on the whole picture, and a drag
/// moves it as far.
#[test]
fn a_title_is_dragged_the_same_on_a_reduced_monitor() {
    let _serial = serial();
    let mut ends = Vec::new();
    for resolution in [Resolution::Full, Resolution::Quarter] {
        let Some((mut h, id)) = titled(&format!("title-drag-{}", resolution.label().replace('/', "-")), "Hello") else {
            return;
        };
        h.state_mut().run(Command::PausedResolution(resolution)).unwrap();
        settle(&mut h);
        step_until(&mut h, "that resolution", |a| a.program.renderer.halvings() == resolution.halvings());
        let before = h.state().title_corners(&id).unwrap();
        let from = middle(&h, &id);
        drag(&mut h, &id, vec2(61.0, 43.0), Modifiers::NONE);
        let moved = middle(&h, &id) - from;
        assert!((moved - vec2(61.0, 43.0)).length() < 1.5, "{}: moved by {moved:?}", resolution.label());
        let after = h.state().title_corners(&id).unwrap();
        ends.push([before, after]);
    }
    let far = ends[0].iter().flatten().zip(ends[1].iter().flatten()).map(|(a, b)| (*a - *b).length());
    assert!(far.fold(0.0, f32::max) < 1.0, "{ends:?}");
}
