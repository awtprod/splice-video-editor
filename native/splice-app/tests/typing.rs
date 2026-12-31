//! What is typed in a field and not yet taken when something else is clicked, asked for by a key
//! or closed: it is taken as when the field is left.

mod common;

use common::gui::{control, harness, press, type_text};
use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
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
    let at = control(h, label).rect().center();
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

/// The assistant may change the same clip while its field is typed in.
#[test]
fn a_title_is_kept_when_the_assistant_changes_the_clip_meanwhile() {
    use splice_app::agent::tools;
    let (mut h, one, two) = two_titles("typing-assistant", Tab::Inspector);
    fill(&mut h, "Text", "Typed over");
    let bigger = serde_json::json!({ "clips": [one.as_str()], "scale": 150 });
    tools::run(h.state_mut(), tools::named("set_picture").unwrap(), &bigger).map(|_| ()).unwrap();
    steps(&mut h, 3);
    let at = on_timeline(&h, &two);
    click_at(&mut h, at);
    assert_eq!((text(&h, &one), text(&h, &two)), ("Typed over".into(), "Two".into()));
    let scale = h.state().doc.project().clip(&one).unwrap().transform.as_ref().and_then(|t| t.scale);
    assert_eq!(scale, Some(150.0));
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

/// Also in the one redraw in which Ctrl+S has had the field left and its text is still to be taken.
#[test]
fn a_title_is_kept_when_another_clip_is_selected_while_it_is_saved() {
    let (mut h, one, two) = two_titles("typing-meanwhile-saved", Tab::Inspector);
    fill(&mut h, "Text", "Typed over");
    redraw(&mut h, Key::S, Modifiers::COMMAND, None);
    assert!(!h.ctx.text_edit_focused(), "left");
    h.state_mut().run(Command::Select(vec![two.clone()], SelectMode::Replace)).unwrap();
    steps(&mut h, 3);
    assert_eq!((text(&h, &one), text(&h, &two)), ("Typed over".into(), "Two".into()));
    assert!(saved(&mut h).contains("\"Typed over\""));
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

    // Undone, and the field looked at with nothing typed: the name is not written back.
    let first = on_timeline(&h, &ids[0].1);
    click_at(&mut h, first);
    press(&mut h, Modifiers::COMMAND, Key::Z);
    steps(&mut h, 2);
    let undone = |h: &App<'_>| (text(h, &ids[0].1), h.state().doc.editor.redo_depth());
    assert_eq!(undone(&h), (String::new(), 1));
    click(&mut h, "Name");
    click_at(&mut h, at);
    assert_eq!(undone(&h), (String::new(), 1), "nothing was typed");
}

/// Double-clicks marker `i`'s name.
fn open_marker(h: &mut App<'_>, i: usize) {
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
}

#[test]
fn a_marker_s_name_and_note_are_kept() {
    let (mut h, _, two) = two_titles("typing-marker", Tab::Markers);
    let open = open_marker;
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

/// Something the timeline would do: whether letters typed have become shortcuts shows in it.
fn timeline(h: &App<'_>) -> (Vec<(Time, Time)>, Time, bool) {
    let app = h.state();
    let clips = app.doc.project().clips.iter().map(|c| (c.start, c.duration)).collect();
    (clips, app.doc.editor.time, app.trim.is_some())
}

/// All of a key in one redraw: the harness makes one for each event it is given.
fn redraw(h: &mut App<'_>, key: Key, modifiers: Modifiers, text: Option<&str>) {
    let event = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
    let events = &mut h.input_mut().events;
    events.push(event(true));
    events.extend(text.map(|t| Event::Text(t.into())));
    events.push(event(false));
    h.step();
}

/// Ctrl+S, and letters in the redraws after it, the one in which the field is left first.
fn save_and_type_on(h: &mut App<'_>) {
    redraw(h, Key::S, Modifiers::COMMAND, None);
    redraw(h, Key::W, Modifiers::NONE, Some("w"));
    redraw(h, Key::T, Modifiers::NONE, Some("t"));
    redraw(h, Key::X, Modifiers::NONE, Some("x"));
    steps(h, 2);
}

fn change(h: &mut App<'_>) {
    h.state_mut().run(Command::AddTrack(splice_model::schema::TrackKind::Video)).unwrap();
    h.step();
    assert!(h.state().doc.dirty());
}

/// Saved with a field typed in: what was typed is in the file, and typing goes on in the field,
/// no letter lost and none a shortcut.
#[test]
fn typing_goes_on_after_a_save() {
    let (mut h, one, _) = two_titles("typing-on", Tab::Inspector);
    let before = timeline(&h);
    let leave = |h: &mut App<'_>| {
        press(h, Modifiers::NONE, Key::Escape);
        steps(h, 2);
    };
    fill(&mut h, "Text", "Typed ");
    save_and_type_on(&mut h);
    assert!(saved(&mut h).contains("\"Typed \""));
    assert!(h.ctx.text_edit_focused());
    leave(&mut h);
    assert_eq!(text(&h, &one), "Typed wtx");
    assert_eq!(timeline(&h), before);

    // A number, whose text is not selected again.
    fill(&mut h, "Size", "5");
    press(&mut h, Modifiers::COMMAND, Key::S);
    type_text(&mut h, "3");
    leave(&mut h);
    let style = h.state().doc.project().clip(&one).unwrap().title_style.clone().unwrap();
    assert_eq!(style["fontSize"].as_f64(), Some(53.0));

    // A line's first name puts another row above it.
    click(&mut h, "Line styles");
    fill(&mut h, "Name of line 1", "Place");
    save_and_type_on(&mut h);
    leave(&mut h);
    let style = h.state().doc.project().clip(&one).unwrap().title_style.clone().unwrap();
    assert_eq!(style["lines"][0]["name"], "Placewtx");
    assert_eq!((text(&h, &one), timeline(&h)), ("Typed wtx".into(), before.clone()));

    h.state_mut().show_tab(Tab::Captions);
    steps(&mut h, 2);
    fill(&mut h, "Caption text", "A line ");
    save_and_type_on(&mut h);
    assert!(saved(&mut h).contains("\"A line \""));
    leave(&mut h);
    assert_eq!((caption(&h), timeline(&h)), ("A line wtx".into(), before.clone()));

    // A marker's editor stays open for it, with the space at the end that the name is saved without.
    h.state_mut().show_tab(Tab::Markers);
    steps(&mut h, 2);
    open_marker(&mut h, 0);
    fill(&mut h, "Name", "Clap ");
    save_and_type_on(&mut h);
    assert!(saved(&mut h).contains("\"Clap\""));
    click(&mut h, "Save");
    steps(&mut h, 2);
    assert_eq!((marker(&h, 0).0, timeline(&h)), ("Clap wtx".into(), before));
    assert!(h.query_by_label("Cancel").is_none());
}

/// The prompts and lists that take the keyboard by themselves: a save is made at once and they go
/// on; the window closes (or asks) at the first press.
#[test]
fn a_prompt_that_takes_the_keyboard_holds_up_no_save_and_no_closing() {
    let dir = common::scratch("typing-rename");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let rate = FrameRate::whole(25).unwrap();
    app.run(Command::NewProject { name: "N".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::Import(vec![m.tone.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = app.doc.project().media[0].id.clone();
    app.run(Command::OpenSource(id.clone())).unwrap();
    app.run(Command::Place(splice_model::edit::ops::PlaceMode::Append)).unwrap();
    app.doc.save(Some(&dir.join("p.splice"))).unwrap();
    app.show_tab(Tab::Bins);
    let mut h = harness(app, None, [1600.0, 1300.0]);
    h.state_mut().bins.renaming = Some((id.clone(), String::new()));
    steps(&mut h, 3);
    type_text(&mut h, "one");
    change(&mut h);
    let before = timeline(&h);
    save_and_type_on(&mut h);
    common::settle(h.state_mut());
    assert!(!h.state().doc.dirty(), "saved while the prompt is open");
    assert_eq!(h.state().bins.renaming, Some((id.clone(), "onewtx".into())));
    assert_eq!(timeline(&h), before);
    // Closing asks at once; the prompt waits under the question.
    change(&mut h);
    ask_to_close(&mut h);
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(_))), "asked about it");
    press(&mut h, Modifiers::NONE, Key::Escape);
    steps(&mut h, 2);
    assert!(h.state().dialog.is_none());
    type_text(&mut h, "!");
    press(&mut h, Modifiers::NONE, Key::Enter);
    steps(&mut h, 2);
    assert_eq!(h.state().doc.project().media_by_id(&id).unwrap().name, "onewtx!");
    drop(h);

    // The list of typefaces.
    let (mut h, one, _) = two_titles("typing-typefaces", Tab::Inspector);
    click(&mut h, "Typeface");
    assert!(h.query_by_label("Search typefaces").is_some(), "the list is open");
    change(&mut h);
    let before = (timeline(&h), text(&h, &one));
    press(&mut h, Modifiers::COMMAND, Key::S);
    steps(&mut h, 2);
    common::settle(h.state_mut());
    assert!(!h.state().doc.dirty(), "saved while the list is open");
    assert!(h.query_by_label("Search typefaces").is_some(), "and it stays open");
    type_text(&mut h, "w");
    assert_eq!((timeline(&h), text(&h, &one)), before);
    change(&mut h);
    ask_to_close(&mut h);
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(_))), "asked about it");
}

/// The dialogs with fields likewise.
#[test]
fn a_dialog_holds_up_no_save_and_no_closing() {
    let rename = |clip: &ClipId| {
        Dialog::Clip(splice_app::clip_menu::ClipDialog::Rename { clip: clip.clone(), name: "x".into() })
    };
    type Open<'a> = &'a dyn Fn(&mut SpliceApp, &ClipId);
    let kinds: [Open<'_>; 6] = [
        &|app, one| app.dialog = Some(rename(one)),
        &|app, one| {
            let clip = one.clone();
            app.dialog = Some(Dialog::Clip(splice_app::clip_menu::ClipDialog::Speed {
                clip,
                percent: 50.0,
                reverse: false,
                error: None,
            }))
        },
        &|app, _| app.dialog = Some(Dialog::Nest { name: "x".into(), error: None }),
        &|app, _| app.run(Command::Action(Action::SequenceSettings)).unwrap(),
        &|app, _| app.open_export_dialog(),
        &|app, _| app.dialog = Some(Dialog::Preferences(Box::new(app.prefs.clone()))),
    ];
    for (i, open) in kinds.iter().enumerate() {
        let (mut h, one, _) = two_titles("typing-dialogs", Tab::Inspector);
        change(&mut h);
        open(h.state_mut(), &one);
        steps(&mut h, 3);
        let kind = |h: &App<'_>| h.state().dialog.as_ref().map(std::mem::discriminant);
        let (open, before) = (kind(&h), timeline(&h));
        assert!(open.is_some(), "{i}");
        press(&mut h, Modifiers::COMMAND, Key::S);
        steps(&mut h, 2);
        common::settle(h.state_mut());
        assert!(!h.state().doc.dirty() && kind(&h) == open, "{i}: saved, and the dialog is open still");
        if i == 0 {
            let typed = |h: &App<'_>| match &h.state().dialog {
                Some(Dialog::Clip(splice_app::clip_menu::ClipDialog::Rename { name, .. })) => name.clone(),
                _ => panic!("not open"),
            };
            save_and_type_on(&mut h);
            assert!(typed(&h).contains("wtx"), "{}", typed(&h));
        }
        // No other key goes to the timeline.
        press(&mut h, Modifiers::COMMAND, Key::Z);
        assert_eq!(timeline(&h), before, "{i}");
        change(&mut h);
        ask_to_close(&mut h);
        assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(_))), "{i}: asked about it");
        // Not from that question: it has a Save of its own.
        press(&mut h, Modifiers::COMMAND, Key::S);
        steps(&mut h, 2);
        assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(_))) && h.state().doc.dirty(), "{i}");
    }
}

/// A marker's editor belongs to its project and its sequence, though another has a marker of the
/// same id.
#[test]
fn a_marker_s_editor_ends_with_its_project() {
    let (mut h, _, two) = two_titles("typing-marker-project", Tab::Markers);
    let dir = h.state().doc.path.clone().unwrap().parent().unwrap().to_path_buf();
    let other = std::fs::read_to_string(dir.join("p.splice")).unwrap().replace("Marker 1", "Chapter");
    std::fs::write(dir.join("q.splice"), other).unwrap();
    open_marker(&mut h, 0);
    fill(&mut h, "Name", "Typed in the first");
    h.state_mut().run(Command::Open(dir.join("q.splice"))).unwrap();
    common::settle(h.state_mut());
    steps(&mut h, 3);
    assert!(h.query_by_label("Cancel").is_none(), "the editor is closed");
    let at = on_timeline(&h, &two);
    click_at(&mut h, at);
    assert_eq!(marker(&h, 0).0, "Chapter");
    assert!(!h.state().doc.dirty());

    // The same in a nest, and out of it.
    h.state_mut().run(Command::Select(vec![two], SelectMode::Replace)).unwrap();
    h.state_mut().run(Command::Nest("Inner".into())).unwrap();
    steps(&mut h, 2);
    let nest = h.state().doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    open_marker(&mut h, 0);
    assert!(h.query_by_label("Cancel").is_some());
    h.state_mut().run(Command::EnterNest(nest)).unwrap();
    assert_eq!(h.state().markers.editing, None);
    h.state_mut().markers.editing = Some(("m".into(), String::new(), String::new()));
    h.state_mut().run(Command::ExitNest(0)).unwrap();
    assert_eq!(h.state().markers.editing, None);
}

/// Only what is typed is written: an editor that is open shows what an undo brings back.
#[test]
fn a_marker_s_editor_takes_back_no_undo() {
    let (mut h, _, two) = two_titles("typing-marker-undo", Tab::Markers);
    open_marker(&mut h, 0);
    fill(&mut h, "Name", "Applause");
    let at = on_timeline(&h, &two);
    click_at(&mut h, at);
    assert_eq!(marker(&h, 0).0, "Applause");
    open_marker(&mut h, 0);
    press(&mut h, Modifiers::COMMAND, Key::Z);
    steps(&mut h, 2);
    let undone = (marker(&h, 0).0, h.state().doc.editor.redo_depth());
    assert_eq!(undone, ("Marker 1".into(), 1));
    click_at(&mut h, at);
    assert_eq!((marker(&h, 0).0, h.state().doc.editor.redo_depth()), undone, "nothing was typed");
    let shown = |h: &App<'_>| h.state().markers.editing.clone().map(|e| (e.1, e.2)).unwrap();
    assert_eq!(shown(&h).0, "Marker 1");

    // The note alone is typed: the name comes back with a redo all the same.
    fill(&mut h, "Note", "loud");
    press(&mut h, Modifiers::NONE, Key::Escape);
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
    steps(&mut h, 2);
    assert_eq!(shown(&h), ("Applause".into(), "loud".into()));
    click_at(&mut h, at);
    assert_eq!(marker(&h, 0), ("Applause".into(), "loud".into()));
    assert_eq!(h.state().markers.editing, None);

    // Undone while another panel is in front of it, and saved from there.
    open_marker(&mut h, 0);
    h.state_mut().show_tab(Tab::Captions);
    press(&mut h, Modifiers::COMMAND, Key::Z);
    press(&mut h, Modifiers::COMMAND, Key::Z);
    press(&mut h, Modifiers::COMMAND, Key::S);
    steps(&mut h, 2);
    assert_eq!((marker(&h, 0), h.state().doc.editor.redo_depth()), (("Marker 1".into(), String::new()), 2));
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
    h.state_mut().markers.editing = None;
    h.state_mut().show_tab(Tab::Markers);
    steps(&mut h, 3);

    // Its Save with nothing typed closes it and is no edit.
    let before = depth(&h);
    open_marker(&mut h, 0);
    click(&mut h, "Save");
    steps(&mut h, 2);
    assert!(h.query_by_label("Cancel").is_none() && depth(&h) == before);
}

/// A correction's name: kept, saved and not taken to another project, as the others are.
#[test]
fn a_correction_s_name_is_kept_and_stays_in_its_project() {
    let (mut h, one, two) = two_titles("typing-correction", Tab::Colour);
    let clip = h.state().doc.project().clip(&one).unwrap().as_ref().clone();
    let mut with = clip;
    let named = splice_model::secondary::Secondary { name: Some("Skin".into()), ..Default::default() };
    splice_model::secondary::add(&mut with, named).unwrap();
    let grade = Box::new(splice_app::grade::copy_grade(&with));
    h.state_mut().run(Command::SetGrade(one.clone(), grade)).unwrap();
    h.state_mut().run(Command::Save).unwrap();
    common::settle(h.state_mut());
    // (The other groups folded away: the controls fit the panel.)
    for group in ["Basic", "Wheels", "Curves", "Look LUT"] {
        h.get_by_label(group).click();
        steps(&mut h, 4);
    }
    if h.query_by_label("Name").is_none() {
        h.get_by_label("Skin").click();
        steps(&mut h, 4);
    }
    let dir = h.state().doc.path.clone().unwrap().parent().unwrap().to_path_buf();
    std::fs::copy(dir.join("p.splice"), dir.join("q.splice")).unwrap();
    let name = |h: &App<'_>| {
        let c = h.state().doc.project().clip(&one).unwrap().clone();
        splice_model::secondary::list(&c)[0].name.clone().unwrap()
    };
    fill(&mut h, "Name", "Jacket");
    save_and_type_on(&mut h);
    assert!(saved(&mut h).contains("\"Jacket\""));
    let at = on_timeline(&h, &two);
    click_at(&mut h, at);
    assert_eq!(name(&h), "Jacketwtx");

    // Another project comes in while it is typed (read in the background, say).
    let at = on_timeline(&h, &one);
    click_at(&mut h, at);
    fill(&mut h, "Name", "Of the first");
    h.state_mut().run(Command::Open(dir.join("q.splice"))).unwrap();
    h.state_mut().run(Command::Select(vec![one.clone()], SelectMode::Replace)).unwrap();
    steps(&mut h, 3);
    press(&mut h, Modifiers::NONE, Key::Enter);
    let at = on_timeline(&h, &two);
    click_at(&mut h, at);
    assert_eq!(name(&h), "Skin");
    assert!(!h.state().doc.dirty());
}

/// The inspector stays with a clip for what is typed in it, not for a button that has the keyboard.
#[test]
fn the_inspector_follows_a_selection_when_a_button_has_the_keyboard() {
    let (mut h, one, two) = two_titles("typing-tab", Tab::Inspector);
    fill(&mut h, "Text", "Typed");
    press(&mut h, Modifiers::NONE, Key::Tab);
    steps(&mut h, 2);
    assert!(h.ctx.memory(|m| m.focused()).is_some() && !h.ctx.text_edit_focused(), "a button has it");
    assert_eq!(text(&h, &one), "Typed");
    h.state_mut().run(Command::Select(vec![two.clone()], SelectMode::Replace)).unwrap();
    steps(&mut h, 2);
    assert_eq!(h.state().inspector.clip.as_ref(), Some(&two));
}

/// The middle of the `i`th number field, scrolled into view.
fn number_at(h: &mut App<'_>, i: usize) -> Pos2 {
    h.get_all_by_role(Role::SpinButton).nth(i).unwrap().scroll_to_me();
    steps(h, 6);
    h.get_all_by_role(Role::SpinButton).nth(i).unwrap().rect().center()
}

/// A click in the field that is typed in, in the same redraw as a digit, begins nothing new.
#[test]
fn a_click_in_the_field_itself_is_no_step() {
    let (mut h, _, _) = two_titles("typing-same-field", Tab::Inspector);
    let at = number_at(&mut h, 0);
    click_at(&mut h, at);
    press(&mut h, Modifiers::COMMAND, Key::A);
    let before = depth(&h);
    type_text(&mut h, "1");
    assert_eq!(depth(&h), before + 1);
    for pressed in [true, false] {
        let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
        h.input_mut().events.push(Event::PointerButton { pos: at, button, pressed, modifiers });
    }
    h.input_mut().events.push(Event::Text("2".into()));
    steps(&mut h, 2);
    let last = |h: &App<'_>| h.state().doc.project().clone();
    let typed = last(&h);
    assert_eq!(depth(&h), before + 1, "still the one step");
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert_ne!(*last(&h), *typed);
    assert_eq!(depth(&h), before);
}

/// Types into every number field there is: `12` is one step to undo, not one for the `1` as well,
/// and typing in the same field again is another. How many of them made steps, of how many.
fn type_in_all(h: &mut App<'_>, id: &ClipId, tab: Tab) -> (usize, usize) {
    let fields = h.get_all_by_role(Role::SpinButton).count();
    let mut all = 0;
    for i in 0..fields {
        let was = h.state().doc.project().clone();
        let before = depth(h);
        for (n, (text, key)) in [("12", Key::Enter), ("23", Key::Escape)].into_iter().enumerate() {
            let at = number_at(h, i);
            click_at(h, at);
            let what = h.get_all_by_role(Role::SpinButton).nth(i).unwrap().accesskit_node().label();
            let what = format!("{tab:?} {i} {what:?}, {text}");
            if !h.ctx.text_edit_focused() {
                continue; // (Cannot be changed here.)
            }
            press(h, Modifiers::COMMAND, Key::A);
            for letter in text.chars() {
                type_text(h, &letter.to_string());
            }
            press(h, Modifiers::NONE, key);
            steps(h, 3);
            assert!(depth(h) <= before + n + 1, "{what}: {} steps", depth(h) - before);
            assert!(h.state().selection.contains(id), "{what}: still selected");
        }
        let made = depth(h) - before;
        all += usize::from(made > 0);
        for _ in 0..made {
            h.state_mut().run(Command::Action(Action::Undo)).unwrap();
        }
        steps(h, 2);
        assert_eq!(**h.state().doc.project(), *was, "{tab:?} {i}: undone");
    }
    (all, fields)
}

#[test]
fn a_number_typed_is_one_step() {
    for (tab, least) in [(Tab::Inspector, 20), (Tab::Colour, 20), (Tab::Markers, 8), (Tab::Mixer, 12)] {
        let (mut h, one, _) = two_titles("typing-numbers", tab);
        let (all, fields) = type_in_all(&mut h, &one, tab);
        assert!(all >= least, "{tab:?}: {all} of {fields}");
    }
}

/// Those of a correction too, its wheels' among them.
#[test]
fn a_number_typed_in_a_correction_is_one_step() {
    let (mut h, one, _) = two_titles("typing-correction-numbers", Tab::Colour);
    let mut with = h.state().doc.project().clip(&one).unwrap().as_ref().clone();
    let named = splice_model::secondary::Secondary { name: Some("Skin".into()), ..Default::default() };
    splice_model::secondary::add(&mut with, named).unwrap();
    let grade = Box::new(splice_app::grade::copy_grade(&with));
    h.state_mut().run(Command::SetGrade(one.clone(), grade)).unwrap();
    steps(&mut h, 3);
    for group in ["Basic", "Wheels", "Curves", "Look LUT"] {
        h.get_by_label(group).click();
        steps(&mut h, 4);
    }
    if h.query_by_label("Name").is_none() {
        h.get_by_label("Skin").click();
        steps(&mut h, 4);
    }
    let of_it = h.get_all_by_role(Role::SpinButton).filter_map(|n| n.accesskit_node().label());
    assert_eq!(of_it.filter(|l| l.starts_with("Skin lift ")).count(), 4, "its wheels are there");
    let (all, fields) = type_in_all(&mut h, &one, Tab::Colour);
    assert!(fields > 25 && all >= fields - 3, "{all} of {fields}");
}

#[test]
fn a_number_typed_in_the_effects_is_one_step() {
    let dir = common::scratch("typing-effects");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "N".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::Import(vec![m.h264.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = app.doc.project().media[0].id.clone();
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(splice_model::edit::ops::PlaceMode::Append)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let id = app.doc.project().clips[0].id.clone();
    app.run(Command::Select(vec![id.clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Effects);
    let mut h = harness(app, None, [1600.0, 1300.0]);
    steps(&mut h, 3);
    let before = h.get_all_by_role(Role::SpinButton).count();
    for group in ["Crop", "Corner pin", "Blur", "Sharpen"] {
        h.get_all_by_label_contains(group).next().unwrap().scroll_to_me();
        steps(&mut h, 6);
        let at = h.get_all_by_label_contains(group).next().unwrap().rect().center();
        click_at(&mut h, at);
    }
    let (all, fields) = type_in_all(&mut h, &id, Tab::Effects);
    assert!(fields >= before + 12 && all >= fields - 2, "{all} of {fields}, {before} before");
}

/// Another control of the same clip, used without leaving the field first: a tap, whose press and
/// release come in one redraw, and a screen reader's click.
#[test]
fn what_is_done_beside_a_field_is_a_step_of_its_own() {
    for tap in [true, false] {
        let (mut h, one, _) = two_titles("typing-beside", Tab::Effects);
        let mut fx = splice_app::effects::ClipFx::of(h.state().doc.project().clip(&one).unwrap());
        fx.effects.get_or_insert_with(Default::default).crop = Some(Default::default());
        h.state_mut().run(Command::SetFx(one.clone(), Box::new(fx))).unwrap();
        steps(&mut h, 3);
        let others = h.get_all_by_role(Role::SpinButton).count();
        let group = h.get_all_by_label_contains("Crop").next().unwrap().rect().center();
        click_at(&mut h, group);
        let fields = h.get_all_by_role(Role::SpinButton).count();
        assert!(fields > others, "its numbers are there");
        let before = depth(&h);
        let at = number_at(&mut h, others);
        click_at(&mut h, at);
        press(&mut h, Modifiers::COMMAND, Key::A);
        type_text(&mut h, "1");
        type_text(&mut h, "2");
        assert_eq!(depth(&h), before + 1);
        let typed = h.state().doc.project().clone();
        let switch = h.get_by_role_and_label(Role::CheckBox, "Crop");
        if tap {
            let pos = switch.rect().center();
            h.event(Event::PointerMoved(pos));
            steps(&mut h, 2);
            for pressed in [true, false] {
                let button = PointerButton::Primary;
                let event = Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
                h.input_mut().events.push(event);
            }
        } else {
            switch.click_accesskit();
        }
        steps(&mut h, 3);
        assert_eq!(depth(&h), before + 2, "tap {tap}: a step of its own");
        h.state_mut().run(Command::Action(Action::Undo)).unwrap();
        assert_eq!(**h.state().doc.project(), *typed, "tap {tap}: the number is still there");
    }
}

/// On the ruler, at `secs`.
fn on_ruler(h: &App<'_>, secs: i64) -> Pos2 {
    let t = &h.state().timeline;
    t.rect.min + egui::vec2(t.x_of(Time::from_secs(secs)), 10.0)
}

/// An animated value typed at 1 s is a keyframe there and nowhere else, also when the playhead is
/// moved without Enter; what is then done to the clip is a step of its own.
#[test]
fn a_number_typed_is_a_keyframe_where_it_was_typed() {
    for (tab, label, prop) in [(Tab::Inspector, "Scale", "scale"), (Tab::Colour, "Exposure", "exposure")] {
        for (secs, enter) in [(3, true), (3, false), (8, false)] {
            let what = format!("{label}, to {secs} s, Enter {enter}");
            let (mut h, one, _) = two_titles("typing-key", tab);
            h.state_mut().run(Command::Seek(Time::from_secs(1))).unwrap();
            let animate = splice_app::commands::KeyEdit::Animate(true);
            h.state_mut().run(Command::Key { clip: one.clone(), prop, edit: animate }).unwrap();
            steps(&mut h, 3);
            let (was, before) = (h.state().doc.project().clone(), depth(&h));
            let named = |n: Option<String>| n.is_some_and(|n| n == label);
            let i = h.get_all_by_role(Role::SpinButton).position(|n| named(n.accesskit_node().label())).unwrap();
            let at = number_at(&mut h, i);
            click_at(&mut h, at);
            press(&mut h, Modifiers::COMMAND, Key::A);
            for letter in ["2", ".", "5"] {
                type_text(&mut h, letter);
            }
            if enter {
                press(&mut h, Modifiers::NONE, Key::Enter);
            }
            let at = on_ruler(&h, secs);
            click_at(&mut h, at);
            assert!(h.state().doc.editor.time > Time::from_secs(2), "{what}: the playhead moved");
            let clip = h.state().doc.project().clip(&one).unwrap().clone();
            let keys: Vec<_> = clip.keyframes.as_ref().unwrap()[prop].iter().map(|k| (k.time, &k.value)).collect();
            assert_eq!(keys.len(), 1, "{what}: {keys:?}");
            assert_eq!(keys[0].0, Time::from_secs(1), "{what}");
            assert_ne!(Some(&clip), was.clip(&one), "{what}");
            assert_eq!(depth(&h), before + 1, "{what}: one step");
            h.state_mut().run(Command::SetEnabled(one.clone(), false)).unwrap();
            assert_eq!(depth(&h), before + 2, "{what}: another one");
            for _ in 0..2 {
                h.state_mut().run(Command::Action(Action::Undo)).unwrap();
            }
            assert_eq!(**h.state().doc.project(), *was, "{what}: undone");
        }
    }
}

/// Escape closes the window in front of the panels and nothing else, whatever in it was clicked.
#[test]
fn escape_closes_the_window_in_front() {
    let (mut h, one, _) = two_titles("typing-windows", Tab::Inspector);
    let escape = |h: &mut App<'_>| {
        press(h, Modifiers::NONE, Key::Escape);
        steps(h, 2);
    };
    let open = |h: &App<'_>, title: &str| h.query_by_role_and_label(Role::Window, title).is_some();
    let windows: [(&str, Command); 6] = [
        ("Models", Command::Models(splice_app::models_ui::Do::Show)),
        (
            "Normalise volume",
            Command::Sound(splice_app::sound_jobs::Do::Show(splice_app::sound_jobs::Window::Normalise)),
        ),
        (
            "Duck music under speech",
            Command::Sound(splice_app::sound_jobs::Do::Show(splice_app::sound_jobs::Window::Duck)),
        ),
        ("Speech model", Command::Speech(splice_app::speech::Do::Show(splice_app::speech::Window::Model))),
        ("Captions from speech", Command::Speech(splice_app::speech::Do::Show(splice_app::speech::Window::Captions))),
        ("Record voice-over", Command::Voice(splice_app::voice::Do::Show(true))),
    ];
    for (title, show) in windows {
        h.state_mut().run(show).unwrap();
        steps(&mut h, 3);
        assert!(open(&h, title), "{title}");
        escape(&mut h);
        assert!(!open(&h, title), "{title} is closed");
        assert!(h.state().selection.contains(&one), "{title}: the clip is still selected");
    }
    // Two of them: one after the other, the one in front first; then the selection goes.
    h.state_mut().run(Command::Models(splice_app::models_ui::Do::Show)).unwrap();
    steps(&mut h, 3);
    h.state_mut().open_proxies();
    steps(&mut h, 3);
    assert!(open(&h, "Models") && open(&h, "Proxies"));
    escape(&mut h);
    assert!(open(&h, "Models") && !open(&h, "Proxies"), "the one opened last");
    escape(&mut h);
    assert!(!open(&h, "Models") && h.state().selection.contains(&one));
    escape(&mut h);
    assert!(h.state().selection.is_empty());

    // In front is the one that was clicked in last, whichever was opened first.
    h.state_mut().run(Command::Select(vec![one.clone()], SelectMode::Replace)).unwrap();
    h.state_mut().run(Command::Models(splice_app::models_ui::Do::Show)).unwrap();
    h.state_mut().open_proxies();
    steps(&mut h, 3);
    let front = |h: &App<'_>, title: &str| {
        let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::unique(Some(title)));
        h.ctx.memory(|m| m.layer_ids().filter(|l| l.order == egui::Order::Middle).last()) == Some(layer)
    };
    assert!(front(&h, "Proxies"));
    let [models, proxies] = ["Models", "Proxies"].map(|t| h.get_by_role_and_label(Role::Window, t).rect());
    let free = [models.left_top(), models.right_top(), models.left_bottom(), models.right_bottom()]
        .map(|c| c + (models.center() - c).normalized() * 8.0)
        .into_iter()
        .find(|p| !proxies.contains(*p))
        .expect("a corner of it can be seen");
    click_at(&mut h, free);
    assert!(front(&h, "Models"));
    escape(&mut h);
    assert!(!open(&h, "Models") && open(&h, "Proxies"));

    // Trim mode ends first.
    h.state_mut().run(Command::TrimMode(true)).unwrap();
    steps(&mut h, 2);
    escape(&mut h);
    assert!(h.state().trim.is_none() && open(&h, "Proxies"));
    escape(&mut h);
    assert!(!open(&h, "Proxies") && h.state().selection.contains(&one));

    // A list that is open in it closes first, and the clip stays selected.
    let level = splice_app::sound_jobs::Do::Show(splice_app::sound_jobs::Window::Normalise);
    h.state_mut().run(Command::Sound(level)).unwrap();
    steps(&mut h, 3);
    let list = h.get_by_role_and_label(Role::ComboBox, "as for").rect().center();
    click_at(&mut h, list);
    assert!(egui::Popup::is_any_open(&h.ctx));
    escape(&mut h);
    assert!(!egui::Popup::is_any_open(&h.ctx) && open(&h, "Normalise volume"));
    assert!(h.state().selection.contains(&one), "still selected");
    // The key's eyedropper does not stand in the way where its tab is behind another; in hand, it is put
    // away first.
    h.state_mut().effects.picking = true;
    steps(&mut h, 2);
    escape(&mut h);
    assert!(!open(&h, "Normalise volume") && h.state().selection.contains(&one));
    let level = splice_app::sound_jobs::Do::Show(splice_app::sound_jobs::Window::Normalise);
    h.state_mut().run(Command::Sound(level)).unwrap();
    h.state_mut().show_tab(Tab::Effects);
    h.state_mut().effects.picking = true;
    steps(&mut h, 3);
    escape(&mut h);
    assert!(!h.state().effects.picking && open(&h, "Normalise volume"));
    assert!(h.state().selection.contains(&one), "still selected");
    escape(&mut h);
    assert!(!open(&h, "Normalise volume"));
}
