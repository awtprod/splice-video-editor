//! What is typed in a field and not yet taken when something else is clicked, asked for by a key
//! or closed: it is taken as when the field is left.

mod common;

use common::gui::{harness, press, type_text};
use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::dialogs::Dialog;
use splice_app::keymap::Action;
use splice_model::edit::titles::TitlePatch;
use splice_model::schema::ClipKind;
use splice_model::{ClipId, FrameRate, Time};

type App<'a> = Harness<'a, SpliceApp>;

/// Two titles, "One" selected, "Two" from 6 s, saved in `p.splice`; `tab` in front.
fn two_titles(name: &str, tab: Tab) -> (App<'static>, ClipId, ClipId) {
    let dir = common::scratch(name);
    let mut app = common::app(&dir);
    let rate = FrameRate::whole(25).unwrap();
    app.run(Command::NewProject { name: "Typed".into(), width: 640, height: 360, rate }).unwrap();
    let mut ids = Vec::new();
    for (at, text) in [(0, "One"), (6, "Two")] {
        app.run(Command::NewTitle { at: Time::from_secs(at) }).unwrap();
        let at = Time::from_secs(at);
        let id = app.doc.project().clips.iter().find(|c| c.start == at).unwrap().id.clone();
        let patch = TitlePatch { text: Some(text.into()), ..Default::default() };
        app.run(Command::SetTitle(id.clone(), Box::new(patch))).unwrap();
        ids.push(id);
    }
    app.run(Command::AddCaption).unwrap();
    app.run(Command::Seek(Time::from_secs(1))).unwrap();
    app.run(Command::Action(Action::AddMarker)).unwrap();
    app.run(Command::Seek(Time::from_secs(3))).unwrap();
    app.run(Command::Action(Action::AddMarker)).unwrap();
    app.run(Command::Select(vec![ids[0].clone()], SelectMode::Replace)).unwrap();
    app.run(Command::Action(Action::ZoomFit)).unwrap();
    app.doc.save(Some(&dir.join("p.splice"))).unwrap();
    app.show_tab(tab);
    let mut h = harness(app, None, [1600.0, 1300.0]);
    steps(&mut h, 3);
    let two = ids.pop().unwrap();
    (h, ids.pop().unwrap(), two)
}

fn steps(h: &mut App<'_>, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

fn text(h: &App<'_>, id: &ClipId) -> String {
    h.state().doc.project().clip(id).unwrap().title.clone().unwrap_or_default()
}

fn caption(h: &App<'_>) -> String {
    h.state().doc.project().captions.as_ref().unwrap()[0].text.clone()
}

fn marker(h: &App<'_>, i: usize) -> (String, String) {
    let m = h.state().doc.project().markers.as_ref().unwrap()[i].clone();
    (m.name, m.note.unwrap_or_default())
}

fn depth(h: &App<'_>) -> usize {
    h.state().doc.editor.undo_depth()
}

/// The middle of a clip on the timeline.
fn on_timeline(h: &App<'_>, id: &ClipId) -> Pos2 {
    let app = h.state();
    let c = app.doc.project().clip(id).unwrap();
    let rows = splice_app::timeline::rows(app.doc.project());
    let r = rows.iter().position(|r| *r == c.track).unwrap();
    let t = c.start + Time::from_secs_f64(c.duration.as_secs_f64() / 2.0).unwrap();
    let y = app.timeline.row_tops(&rows)[r] + app.timeline.height(c.track) / 2.0;
    app.timeline.rect.min + egui::vec2(app.timeline.x_of(t), y)
}

/// A click as a hand makes it: the button is down for a few frames.
fn click_at(h: &mut App<'_>, pos: Pos2) {
    h.event(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        steps(h, 3);
    }
}

#[track_caller]
fn click(h: &mut App<'_>, label: &str) {
    let at = h.get_by_label(label).rect().center();
    click_at(h, at);
}

/// Types `value` over what the field labelled `label` holds, and stays in it.
#[track_caller]
fn fill(h: &mut App<'_>, label: &str, value: &str) {
    click(h, label);
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, value);
}

fn ask_to_close(h: &mut App<'_>) {
    h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.push(egui::ViewportEvent::Close);
    h.step();
    h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.clear();
    steps(h, 3);
}

/// What is in the project file.
fn saved(h: &mut App<'_>) -> String {
    common::settle(h.state_mut());
    std::fs::read_to_string(h.state().doc.path.clone().unwrap()).unwrap()
}

#[test]
fn a_title_is_kept_when_another_clip_is_clicked() {
    let (mut h, one, two) = two_titles("typing-title", Tab::Inspector);
    let before = depth(&h);
    fill(&mut h, "Text", "Typed over");
    let at = on_timeline(&h, &two);
    click_at(&mut h, at);
    assert!(h.state().selection.contains(&two), "the other one is selected");
    assert_eq!((text(&h, &one), text(&h, &two)), ("Typed over".into(), "Two".into()));
    assert_eq!(depth(&h), before + 1, "one step");

    // A number typed goes the same way; and Escape goes on leaving the field with what is in it.
    fill(&mut h, "Size", "11");
    let at = on_timeline(&h, &one);
    click_at(&mut h, at);
    let size = |h: &App<'_>, id: &ClipId| {
        h.state().doc.project().clip(id).unwrap().title_style.as_ref().and_then(|s| s.get("fontSize")?.as_f64())
    };
    assert_eq!(size(&h, &two), Some(11.0));
    fill(&mut h, "Text", "Left by Escape");
    press(&mut h, Modifiers::NONE, Key::Escape);
    steps(&mut h, 2);
    assert_eq!(text(&h, &one), "Left by Escape");
    assert!(h.state().selection.contains(&one));

    // It is taken with the press: a clip that is dragged is never clicked.
    fill(&mut h, "Text", "Before a drag");
    let at = on_timeline(&h, &two);
    h.event(Event::PointerMoved(at));
    let pressed =
        Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE };
    h.event(pressed);
    steps(&mut h, 2);
    assert_eq!(text(&h, &one), "Before a drag");
    assert_eq!(h.state().inspector.clip.as_ref(), Some(&two));
    h.event(Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    steps(&mut h, 2);
    let at = on_timeline(&h, &one);
    click_at(&mut h, at);

    // Undone from the menu: what was typed is the step that goes.
    fill(&mut h, "Text", "Not wanted");
    click(&mut h, "Edit");
    let undo = h.get_all_by_label_contains("Undo").next().unwrap().rect().center();
    click_at(&mut h, undo);
    assert_eq!(text(&h, &one), "Before a drag");
}

/// Clips that something else selects (a drop that has been read) take the inspector too.
#[test]
fn a_title_is_kept_when_another_clip_is_selected_meanwhile() {
    let (mut h, one, two) = two_titles("typing-meanwhile", Tab::Inspector);
    fill(&mut h, "Text", "Typed over");
    h.state_mut().run(Command::Select(vec![two.clone()], SelectMode::Replace)).unwrap();
    steps(&mut h, 3);
    type_text(&mut h, ", and on");
    press(&mut h, Modifiers::NONE, Key::Escape);
    steps(&mut h, 3);
    assert_eq!((text(&h, &one), text(&h, &two)), ("Typed over, and on".into(), "Two".into()));
    assert_eq!(h.state().inspector.clip.as_ref(), Some(&two), "the inspector shows the other one now");
}

#[test]
fn what_is_typed_is_saved_and_asked_about_when_closing() {
    let (mut h, one, _) = two_titles("typing-save", Tab::Inspector);
    assert!(!h.state().doc.dirty());
    fill(&mut h, "Text", "Typed and saved");
    press(&mut h, Modifiers::COMMAND, Key::S);
    assert!(saved(&mut h).contains("Typed and saved"));
    steps(&mut h, 2);
    assert!(!h.state().doc.dirty());

    fill(&mut h, "Text", "Typed and closed");
    ask_to_close(&mut h);
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(_))), "asked about it");
    assert_eq!(text(&h, &one), "Typed and closed");
    h.state_mut().dialog = None;
    h.state_mut().run(Command::Save).unwrap();
    common::settle(h.state_mut());
    steps(&mut h, 2);

    fill(&mut h, "Text", "Typed before another project");
    press(&mut h, Modifiers::COMMAND, Key::O);
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(_))), "asked about it");
    assert_eq!(text(&h, &one), "Typed before another project");
}

#[test]
fn a_caption_and_a_clip_s_name_are_kept() {
    let (mut h, _, two) = two_titles("typing-caption", Tab::Captions);
    fill(&mut h, "Caption text", "A line of speech");
    let at = on_timeline(&h, &two);
    click_at(&mut h, at);
    assert_eq!(caption(&h), "A line of speech");
    fill(&mut h, "Caption text", "Another");
    ask_to_close(&mut h);
    assert_eq!(caption(&h), "Another");
    drop(h);

    let dir = common::scratch("typing-name");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let rate = FrameRate::whole(25).unwrap();
    app.run(Command::NewProject { name: "Named".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::Import(vec![m.tone.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = app.doc.project().media[0].id.clone();
    app.run(Command::OpenSource(id)).unwrap();
    for _ in 0..2 {
        app.run(Command::Place(splice_model::edit::ops::PlaceMode::Append)).unwrap();
    }
    let mut ids: Vec<_> = app.doc.project().clips.iter().map(|c| (c.start, c.id.clone())).collect();
    ids.sort();
    app.run(Command::Action(Action::ZoomFit)).unwrap();
    app.run(Command::Select(vec![ids[0].1.clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Inspector);
    let mut h = harness(app, None, [1600.0, 1300.0]);
    steps(&mut h, 3);
    assert_eq!(h.state().doc.project().clip(&ids[0].1).unwrap().kind, ClipKind::Audio);
    fill(&mut h, "Name", "The first tone");
    let at = on_timeline(&h, &ids[1].1);
    click_at(&mut h, at);
    assert_eq!((text(&h, &ids[0].1), text(&h, &ids[1].1)), ("The first tone".into(), String::new()));
}

#[test]
fn a_marker_s_name_and_note_are_kept() {
    let (mut h, _, two) = two_titles("typing-marker", Tab::Markers);
    let open = |h: &mut App<'_>, i: usize| {
        let name = marker(h, i).0;
        let at = h.get_by_label(&name).rect().center();
        h.event(Event::PointerMoved(at));
        // (A step is a quarter of a second; three clicks in a second and a half are another thing.)
        h.ctx.options_mut(|o| o.input_options.max_double_click_delay = 0.6);
        steps(h, 6);
        for _ in 0..2 {
            for pressed in [true, false] {
                let modifiers = Modifiers::NONE;
                h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers });
            }
            h.step();
        }
        steps(h, 2);
    };
    open(&mut h, 0);
    fill(&mut h, "Name", "Applause");
    fill(&mut h, "Note", "too long");
    assert_eq!(marker(&h, 0), ("Marker 1".into(), String::new()), "from one field to the other");
    let at = on_timeline(&h, &two);
    click_at(&mut h, at);
    assert_eq!(marker(&h, 0), ("Applause".into(), "too long".into()));

    // Cancel is still Cancel.
    open(&mut h, 1);
    fill(&mut h, "Name", "Wrong");
    click(&mut h, "Cancel");
    steps(&mut h, 2);
    assert_eq!(marker(&h, 1).0, "Marker 2");
    assert!(h.query_by_label("Cancel").is_none());

    // From one marker to the other.
    open(&mut h, 0);
    fill(&mut h, "Note", "much too long");
    open(&mut h, 1);
    assert_eq!(marker(&h, 0), ("Applause".into(), "much too long".into()));

    // Looked at and left alone: open still, and no edit.
    let before = depth(&h);
    let at = on_timeline(&h, &two);
    click_at(&mut h, at);
    assert!(h.query_by_label("Cancel").is_some() && depth(&h) == before);
    // Typed, left by Escape, and the program closed.
    fill(&mut h, "Name", "Second");
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.state_mut().run(Command::Save).unwrap();
    common::settle(h.state_mut());
    ask_to_close(&mut h);
    assert_eq!(marker(&h, 1).0, "Second");
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(_))), "asked about it");
}

/// Undo and redo are for the edits while a menu or a button has the keyboard, and a field's own
/// while it is typed in.
#[test]
fn undo_works_while_a_menu_has_the_keyboard() {
    let (mut h, one, _) = two_titles("typing-menu", Tab::Inspector);
    let patch = TitlePatch { text: Some("Changed".into()), ..Default::default() };
    h.state_mut().run(Command::SetTitle(one.clone(), Box::new(patch))).unwrap();
    click(&mut h, "Edit");
    press(&mut h, Modifiers::NONE, Key::ArrowDown);
    steps(&mut h, 2);
    assert!(h.ctx.memory(|m| m.focused()).is_some(), "an entry of the menu has the keyboard");
    let open = |h: &App<'_>| h.query_by_label_contains("New title").is_some();
    assert!(open(&h));
    press(&mut h, Modifiers::COMMAND, Key::Z);
    assert_eq!(text(&h, &one), "One");
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
    assert_eq!(text(&h, &one), "Changed");
    // (Keys the menu itself goes by are not the timeline's.)
    let time = h.state().doc.editor.time;
    press(&mut h, Modifiers::NONE, Key::ArrowDown);
    assert_eq!(h.state().doc.editor.time, time);
    press(&mut h, Modifiers::NONE, Key::Escape);
    steps(&mut h, 3);

    fill(&mut h, "Text", "Typed");
    let before = depth(&h);
    press(&mut h, Modifiers::COMMAND, Key::Z);
    assert_eq!((text(&h, &one), depth(&h)), ("Changed".into(), before), "the field's own undo");
}
