//! Clips and text on the system clipboard (`src/system_clipboard.rs`): what a paste pastes,
//! text fields, and a program that hangs while it holds the clipboard. The system is played by
//! `Fake`; the real ones are tried with `examples/clipboard_peer.rs`.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::gui::{harness, press, type_text};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::clip_menu::ClipDialog;
use splice_app::commands::{Command, SelectMode};
use splice_app::dialogs::Dialog;
use splice_app::keymap::Action;
use splice_app::system_clipboard::{Backend, Contents, FIELD_LIMIT, LIMIT, Reply, SystemClipboard};
use splice_app::transitions;
use splice_model::edit::Edge;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::{ClipKind, Transition};
use splice_model::{FrameRate, Time};

struct Desktop {
    holds: Contents,
    /// The program holding it hangs: what is asked waits here.
    hangs: bool,
    asked: Vec<Reply>,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<Desktop>>);

impl Backend for Fake {
    fn put(&mut self, text: String) {
        let mut d = self.0.lock().unwrap();
        (d.holds, d.hangs) = (Contents::Text(text), false);
    }

    fn read(&mut self, reply: Reply) {
        let mut d = self.0.lock().unwrap();
        if d.hangs { d.asked.push(reply) } else { reply.send(d.holds.clone()) }
    }
}

impl Fake {
    fn holds(&self) -> Contents {
        self.0.lock().unwrap().holds.clone()
    }

    /// Another program copies.
    fn copy(&self, contents: Contents) {
        let mut d = self.0.lock().unwrap();
        (d.holds, d.hangs) = (contents, false);
    }

    fn hang(&self) {
        self.0.lock().unwrap().hangs = true;
    }

    /// It answers after all.
    fn answer(&self) {
        let mut d = self.0.lock().unwrap();
        d.hangs = false;
        for r in std::mem::take(&mut d.asked) {
            r.send(d.holds.clone());
        }
    }
}

fn text(s: &str) -> Contents {
    Contents::Text(s.into())
}

/// The editor with one clip, linked to its sound and selected, on a desktop with nothing copied.
fn editor(name: &str) -> (Harness<'static, SpliceApp>, Fake) {
    let dir = common::scratch(name);
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Clipboard".into(), width: 1920, height: 1080, rate }).unwrap();
    app.run(Command::Import(vec![m.prores.clone()])).unwrap();
    common::wait_probes(&mut app);
    app.run(Command::OpenSource(common::media_id(&app, &m.prores))).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Action(Action::FocusProgram)).unwrap();
    let mut h = harness(app, None, [1600.0, 960.0]);
    let fake = Fake(Arc::new(Mutex::new(Desktop { holds: Contents::Nothing, hangs: false, asked: Vec::new() })));
    let system = SystemClipboard::install(&h.ctx, fake.clone());
    h.state_mut().system = Some(system);
    select(&mut h);
    (h, fake)
}

fn select(h: &mut Harness<'_, SpliceApp>) {
    let id = h.state().doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).unwrap().id.clone();
    h.state_mut().run(Command::Select(vec![id], SelectMode::Replace)).unwrap();
    h.step();
}

fn clips(h: &Harness<'_, SpliceApp>) -> usize {
    h.state().doc.project().clips.len()
}

fn said(h: &Harness<'_, SpliceApp>) -> String {
    h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
}

fn ctrl(h: &mut Harness<'_, SpliceApp>, key: Key) {
    press(h, Modifiers::COMMAND, key);
    h.step();
}

fn end(h: &mut Harness<'_, SpliceApp>) {
    let end = h.state().doc.project().timeline_end();
    h.state_mut().run(Command::Seek(end)).unwrap();
    h.step();
}

/// Steps for `time`; the longest step.
fn run_for(h: &mut Harness<'_, SpliceApp>, time: Duration) -> Duration {
    let from = Instant::now();
    let mut longest = Duration::ZERO;
    while from.elapsed() < time {
        let step = Instant::now();
        h.step();
        longest = longest.max(step.elapsed());
        std::thread::sleep(Duration::from_millis(5));
    }
    longest
}

const PASTED: &str = "Pasted 2 clips.";
const PASTE_AGAIN: &str = "Clips cannot be pasted between two Splice windows; these were copied in the other one. Paste again to paste this window's own.";

const OTHER_WINDOW: &str = "Clips cannot be pasted between two Splice windows; these were copied in the other one.";
const NO_ANSWER: &str =
    "The program that holds the clipboard has not handed over its text. Nothing was pasted; try again.";

fn too_long(limit: &str) -> String {
    format!("The text is too long: this field holds up to {limit} characters. Nothing was pasted.")
}

/// Keys and clicks that come to the editor in one frame.
fn at_once(h: &mut Harness<'_, SpliceApp>, events: impl IntoIterator<Item = Event>) {
    h.input_mut().events.extend(events);
    h.step();
}

fn down(modifiers: Modifiers, key: Key) -> Event {
    Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
}

fn click(pos: Pos2) -> impl Iterator<Item = Event> {
    [true, false].into_iter().map(move |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    })
}

/// The line about the copied clips, with the number of this copy.
fn line(desktop: &Fake) -> String {
    let Contents::Text(t) = desktop.holds() else { panic!("no line about the clips") };
    assert!(t.starts_with("2 clips from Splice: camera-a.mov [clips "), "{t}");
    t
}

/// A way to paste.
type Paste = fn(&mut Harness<'_, SpliceApp>);

const WAYS: [(&str, Paste); 3] = [
    ("Ctrl+V", |h| ctrl(h, Key::V)),
    ("Ctrl+Shift+V", |h| {
        press(h, Modifiers::COMMAND | Modifiers::SHIFT, Key::V);
        h.step();
        h.step();
    }),
    ("Edit > Paste", |h| {
        h.get_by_label("Edit").click();
        h.step();
        h.step();
        h.get_by_label_contains("Paste Ctrl+V").click();
        for _ in 0..4 {
            h.step();
        }
    }),
];

#[test]
fn cut_clips_paste_on_the_timeline_whatever_was_copied_since() {
    let (mut h, desktop) = editor("clipboard-since");
    ctrl(&mut h, Key::X);
    assert_eq!(clips(&h), 0);
    let ours = line(&desktop);
    let mut n = 0;
    for contents in [
        text("a name from a mail"),
        Contents::Nothing,
        // Not the line about another window's clips, however like it.
        text("2 clips from Splice: camera-b.mov"),
        text("2 clips from Splice: camera-b.mov [clips 12]"),
        text("two clips from Splice: camera-b.mov [clips 0123456789abcdef]"),
        text(&format!("He sent this:\n{ours}")),
        text(&format!("{ours} and more")),
        text(&format!("2 clips from Splice: these\n{ours}")),
        text(&ours),
    ] {
        desktop.copy(contents.clone());
        for (way, paste) in WAYS {
            h.state_mut().notify("");
            paste(&mut h);
            n += 2;
            assert_eq!((clips(&h), said(&h).as_str()), (n, PASTED), "{way}, {contents:?}");
        }
    }
    desktop.copy(text("a name from a mail"));
    select(&mut h);
    h.state_mut().run(Command::Action(Action::PasteAttributes)).unwrap();
    h.step();
    h.step();
    assert!(matches!(h.state().dialog, Some(Dialog::Clip(ClipDialog::Attributes { .. }))), "{}", said(&h));
}

#[test]
fn clips_of_another_window_are_refused_once_and_then_these_are_pasted() {
    let (mut h, desktop) = editor("clipboard-windows");
    ctrl(&mut h, Key::C);
    let first = line(&desktop);
    select(&mut h);
    ctrl(&mut h, Key::C);
    let ours = line(&desktop);
    assert_ne!(first, ours, "each copy has its own number");
    end(&mut h);
    let mut n = 2;
    // Each copy made in the other window is told of again.
    for (i, (way, paste)) in WAYS.into_iter().enumerate() {
        desktop.copy(text(&format!("1 clip from Splice: camera-b.mov [clips {i:016x}]")));
        paste(&mut h);
        assert_eq!((clips(&h), said(&h).as_str()), (n, PASTE_AGAIN), "{way}");
        desktop.copy(text(&format!("1 clip from Splice: camera-b.mov [clips {:016x}]", i + 90)));
        paste(&mut h);
        assert_eq!((clips(&h), said(&h).as_str()), (n, PASTE_AGAIN), "{way}, copied there again");
        paste(&mut h);
        n += 2;
        assert_eq!((clips(&h), said(&h).as_str()), (n, PASTED), "{way}, a second time");
        // The offer goes with the message.
        paste(&mut h);
        assert_eq!((clips(&h), said(&h).as_str()), (n, PASTE_AGAIN), "{way}, later");
    }
}

#[test]
fn text_goes_to_and_from_text_fields_and_clips_do_not_go_into_one() {
    let (mut h, desktop) = editor("clipboard-text");
    desktop.copy(text("a title\r\nfrom a script"));
    h.get_by_label("Search").click();
    h.step();
    ctrl(&mut h, Key::V);
    assert_eq!(h.state().bins.filter, "a title from a script");
    ctrl(&mut h, Key::A);
    ctrl(&mut h, Key::X);
    assert_eq!((h.state().bins.filter.as_str(), desktop.holds()), ("", text("a title from a script")));
    type_text(&mut h, "camera");

    // Clips copied: their line of text is for other programs.
    h.state_mut().run(Command::Action(Action::Copy)).unwrap();
    h.step();
    line(&desktop);
    ctrl(&mut h, Key::V);
    assert_eq!(h.state().bins.filter, "camera");
    assert_eq!(said(&h), "The clipboard holds clips: paste them on the timeline.");
    // Text copied in Splice does not take the clips' place either.
    ctrl(&mut h, Key::A);
    ctrl(&mut h, Key::C);
    assert_eq!(desktop.holds(), text("camera"));
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.step();
    end(&mut h);
    ctrl(&mut h, Key::V);
    assert_eq!((clips(&h), said(&h).as_str()), (4, PASTED));
}

#[test]
fn a_program_that_hangs_with_the_clipboard_holds_up_nothing() {
    let (mut h, desktop) = editor("clipboard-hangs");
    ctrl(&mut h, Key::C);
    end(&mut h);
    desktop.copy(text("copied since"));
    desktop.hang();
    let from = Instant::now();
    ctrl(&mut h, Key::V);
    // The frames go on; the arrow waits its turn.
    press(&mut h, Modifiers::NONE, Key::Home);
    let longest = run_for(&mut h, Duration::from_millis(300));
    assert!(longest < Duration::from_millis(250), "a frame took {longest:?}");
    assert_eq!(clips(&h), 2);
    assert!(h.state().doc.editor.time > Time::ZERO);
    while clips(&h) == 2 {
        assert!(from.elapsed() < LIMIT * 4, "the clips are pasted when no answer comes");
        h.step();
    }
    assert!(from.elapsed() >= LIMIT);
    h.step();
    assert_eq!(h.state().doc.editor.time, Time::ZERO, "Home came after the paste");

    // In a text field: what is typed after Ctrl+V comes after the text, answered late or not.
    h.get_by_label("Search").click();
    h.step();
    ctrl(&mut h, Key::V);
    type_text(&mut h, "typed");
    run_for(&mut h, Duration::from_millis(100));
    assert_eq!(h.state().bins.filter, "");
    desktop.copy(text("late, "));
    desktop.answer();
    run_for(&mut h, Duration::from_millis(50));
    assert_eq!(h.state().bins.filter, "late, typed");
    desktop.hang();
    ctrl(&mut h, Key::V);
    type_text(&mut h, "!");
    run_for(&mut h, LIMIT + Duration::from_millis(200));
    assert_eq!(h.state().bins.filter, "late, typed!");
    assert_eq!(said(&h), NO_ANSWER);

    // A click ends the wait: nothing is pasted where it goes.
    ctrl(&mut h, Key::V);
    type_text(&mut h, "?");
    let away = pos2(900.0, 300.0);
    h.event(Event::PointerMoved(away));
    click(away).for_each(|e| h.event(e));
    h.step();
    h.step();
    h.step();
    assert_eq!(h.state().bins.filter, "late, typed!?");
    desktop.answer();
    run_for(&mut h, Duration::from_millis(50));
    assert_eq!((h.state().bins.filter.as_str(), clips(&h)), ("late, typed!?", 4), "the late answer is dropped");
}

#[test]
fn a_window_without_clips_says_that_another_windows_cannot_be_pasted() {
    let (mut h, desktop) = editor("clipboard-none");
    desktop.copy(text("1 clip from Splice: camera-b.mov [clips 0123456789abcdef]"));
    for (way, paste) in WAYS {
        for time in ["once", "again"] {
            h.state_mut().notify("");
            paste(&mut h);
            assert_eq!((clips(&h), said(&h).as_str()), (2, OTHER_WINDOW), "{way}, {time}");
        }
    }
    // Any other text has nothing to do with clips.
    desktop.copy(text("a name from a mail"));
    ctrl(&mut h, Key::V);
    assert_eq!((clips(&h), said(&h).contains("window")), (2, false), "{}", said(&h));
}

#[test]
fn every_way_to_paste_clips_takes_effect_before_the_next_key() {
    let (mut h, desktop) = editor("clipboard-order");
    ctrl(&mut h, Key::C);
    let shift = Modifiers::COMMAND | Modifiers::SHIFT;
    let home = || down(Modifiers::NONE, Key::Home);
    let mut n = 2;
    for (way, by) in [("Ctrl+V", Some(Modifiers::COMMAND)), ("Ctrl+Shift+V", Some(shift)), ("Edit > Paste", None)] {
        for (answers, delay) in [("at once", None), ("after a while", Some(150)), ("never", Some(1100))] {
            end(&mut h);
            let at = h.state().doc.editor.time;
            h.state_mut().notify("");
            let paste: Vec<Event> = match by {
                Some(m) => vec![down(m, Key::V)],
                None => {
                    h.get_by_label("Edit").click();
                    h.step();
                    h.step();
                    let pos = h.get_by_label_contains("Paste Ctrl+V").rect().center();
                    at_once(&mut h, [Event::PointerMoved(pos)]);
                    click(pos).collect()
                }
            };
            desktop.copy(text("a name from a mail"));
            if delay.is_some() {
                desktop.hang();
            }
            at_once(&mut h, paste.into_iter().chain([home()]));
            if let Some(ms) = delay {
                run_for(&mut h, Duration::from_millis(ms));
                assert_eq!(clips(&h) == n, ms < 1000, "{way}, {answers}");
                desktop.answer();
            }
            for _ in 0..5 {
                h.step();
            }
            n += 2;
            assert_eq!((clips(&h), said(&h).as_str()), (n, PASTED), "{way}, answered {answers}");
            let last = h.state().doc.project().clips.iter().map(|c| c.start).max().unwrap();
            assert_eq!(last, at, "{way}, answered {answers}: where the playhead was");
            assert_eq!(h.state().doc.editor.time, Time::ZERO, "{way}, answered {answers}: Home came after it");
        }
    }

    // The look goes on the clip that is selected until Escape.
    select(&mut h);
    let alt = Modifiers::COMMAND | Modifiers::ALT;
    at_once(&mut h, [down(alt, Key::V), down(Modifiers::NONE, Key::Escape)]);
    for _ in 0..3 {
        h.step();
    }
    assert!(!said(&h).contains("Select"), "{}", said(&h));
    // Two in one frame are two pastes, and the keys around them keep their places.
    let end = down(Modifiers::NONE, Key::End);
    h.state_mut().dialog = None;
    at_once(&mut h, [end.clone(), down(shift, Key::V), end, down(shift, Key::V), home()]);
    for _ in 0..3 {
        h.step();
    }
    assert_eq!((clips(&h), h.state().doc.editor.time), (n + 4, Time::ZERO));
}

#[test]
fn keys_that_waited_come_before_those_pressed_since() {
    let (mut h, desktop) = editor("clipboard-held");
    h.get_by_label("Search").click();
    h.step();
    desktop.copy(text("0"));
    desktop.hang();
    at_once(&mut h, [down(Modifiers::COMMAND, Key::V), Event::Text("1".into())]);
    at_once(&mut h, [Event::Text("2".into())]);
    // The answer is there when the next key comes.
    desktop.answer();
    at_once(&mut h, [Event::Text("3".into()), down(Modifiers::COMMAND, Key::V), Event::Text("4".into())]);
    h.step();
    h.step();
    assert_eq!(h.state().bins.filter, "012304");
}

#[test]
fn a_text_too_long_for_a_field_is_not_pasted_and_the_limit_is_told() {
    let (mut h, desktop) = editor("clipboard-long");
    let filter = |h: &Harness<'_, SpliceApp>| h.state().bins.filter.chars().count();
    let long = |n: usize| text(&"ž".repeat(n));
    let field = "10,000";
    assert_eq!(FIELD_LIMIT, 10_000);
    h.get_by_label("Search").click();
    h.step();
    for contents in [long(FIELD_LIMIT + 1), Contents::TooLong] {
        desktop.copy(contents);
        ctrl(&mut h, Key::V);
        assert_eq!((filter(&h), said(&h)), (0, too_long(field)));
    }
    // What is there counts, unless it is replaced.
    desktop.copy(long(FIELD_LIMIT - 5));
    ctrl(&mut h, Key::V);
    assert_eq!(filter(&h), FIELD_LIMIT - 5);
    desktop.copy(long(5));
    ctrl(&mut h, Key::V);
    assert_eq!(filter(&h), FIELD_LIMIT);
    h.state_mut().notify("");
    desktop.copy(long(1));
    ctrl(&mut h, Key::V);
    assert_eq!((filter(&h), said(&h)), (FIELD_LIMIT, too_long(field)));
    ctrl(&mut h, Key::A);
    ctrl(&mut h, Key::V);
    assert_eq!((filter(&h), said(&h).as_str()), (1, ""), "what could not be pasted is no longer told");
    h.state_mut().notify("Saved.");
    ctrl(&mut h, Key::A);
    ctrl(&mut h, Key::V);
    assert_eq!((filter(&h), said(&h).as_str()), (1, "Saved."));
    // A picture is on the clipboard.
    desktop.copy(Contents::Nothing);
    ctrl(&mut h, Key::V);
    assert_eq!((filter(&h), said(&h).as_str()), (1, "No text could be read from the clipboard. Nothing was pasted."));

    // The timeline takes its clips however long the text copied since is.
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.step();
    select(&mut h);
    ctrl(&mut h, Key::C);
    end(&mut h);
    desktop.copy(Contents::TooLong);
    ctrl(&mut h, Key::V);
    assert_eq!((clips(&h), said(&h).as_str()), (4, PASTED));
}

#[test]
fn a_title_a_caption_and_a_marker_say_their_own_limits_instead_of_cutting_the_text() {
    let (mut h, desktop) = editor("clipboard-limits");
    h.state_mut().run(Command::NewTitle { at: Time::ZERO }).unwrap();
    h.step();
    h.step();
    h.get_by_role_and_label(egui::accesskit::Role::MultilineTextInput, "Text").click();
    h.step();
    ctrl(&mut h, Key::A);
    let title = |h: &Harness<'_, SpliceApp>| h.state().inspector.title.text.as_ref().map(|t| t.chars().count());
    desktop.copy(text(&"t".repeat(501)));
    ctrl(&mut h, Key::V);
    assert_eq!((title(&h), said(&h)), (None, too_long("500")));
    desktop.copy(text(&"t".repeat(500)));
    ctrl(&mut h, Key::V);
    assert_eq!(title(&h), Some(500));

    h.state_mut().show_tab(Tab::Captions);
    h.step();
    h.step();
    h.get_by_label("Add caption").click();
    h.step();
    h.step();
    h.get_by_label("Caption text").click();
    h.step();
    ctrl(&mut h, Key::A);
    let caption = |h: &Harness<'_, SpliceApp>| h.state().captions.text.as_ref().map(|(_, t)| t.chars().count());
    desktop.copy(text(&"c".repeat(4001)));
    ctrl(&mut h, Key::V);
    assert_eq!((caption(&h), said(&h)), (None, too_long("4,000")));
    desktop.copy(text(&"c".repeat(4000)));
    ctrl(&mut h, Key::V);
    assert_eq!(caption(&h), Some(4000));

    // A longer name or note would be refused on Save, and lost.
    h.state_mut().run(Command::Action(Action::AddMarker)).unwrap();
    h.state_mut().show_tab(Tab::Markers);
    h.step();
    h.step();
    let id = h.state().doc.project().markers.as_ref().unwrap()[0].id.clone().unwrap();
    h.state_mut().markers.editing = Some((id.to_string(), "Marker 1".into(), String::new()));
    h.step();
    h.step();
    for (field, limit, told) in [("Name", 500, "500"), ("Note", 4000, "4,000")] {
        h.get_by_label(field).click();
        h.step();
        ctrl(&mut h, Key::A);
        h.state_mut().notify("");
        desktop.copy(text(&"m".repeat(limit + 1)));
        ctrl(&mut h, Key::V);
        assert_eq!(said(&h), too_long(told), "{field}");
        desktop.copy(text(&"m".repeat(limit)));
        ctrl(&mut h, Key::V);
    }
    // (It is below the note, out of view.)
    h.get_by_label("Save").click_accesskit();
    h.step();
    h.step();
    let m = &h.state().doc.project().markers.as_ref().unwrap()[0];
    assert_eq!((m.name.len(), m.note.as_ref().map(String::len)), (500, Some(4000)), "{}", said(&h));
}

#[test]
fn number_fields_take_a_paste_and_delete_removes_a_selected_transition() {
    let (mut h, desktop) = editor("clipboard-numbers");
    let rate = FrameRate::new(24000, 1001).unwrap();
    // Two shots with unused footage around the cut, and a transition on it.
    h.state_mut().run(Command::SourceMark(Edge::Start, Some(rate.frames(12)))).unwrap();
    h.state_mut().run(Command::SourceMark(Edge::End, Some(rate.frames(36)))).unwrap();
    for _ in 0..2 {
        h.state_mut().run(Command::Place(PlaceMode::Append)).unwrap();
    }
    let p = h.state().doc.project();
    let last = |kind: ClipKind| p.clips.iter().filter(|c| c.kind == kind).max_by_key(|c| c.start).unwrap().id.clone();
    let (picture, sound) = (last(ClipKind::Video), last(ClipKind::Audio));
    h.state_mut().run(Command::AddTransition(picture.clone(), Transition::Dissolve)).unwrap();
    h.state_mut().run(Command::SelectTransition(Some(picture.clone()))).unwrap();
    h.step();
    let length = |h: &Harness<'_, SpliceApp>| {
        let p = h.state().doc.project();
        transitions::shown(p, p.clip(&picture).unwrap()).map(|s| rate.frame_round(s.length))
    };
    let paste = |h: &mut Harness<'_, SpliceApp>, label: &str, contents: &str| {
        desktop.copy(text(contents));
        h.get_by_role_and_label(egui::accesskit::Role::SpinButton, label).click();
        h.step();
        h.step();
        ctrl(h, Key::A);
        ctrl(h, Key::V);
        press(h, Modifiers::NONE, Key::Enter);
        h.step();
    };
    paste(&mut h, "Length", "10");
    assert_eq!(length(&h), Some(10));
    paste(&mut h, "Length", "a name from a mail");
    assert_eq!(length(&h), Some(10), "no number");

    // In the field, Delete is the field's.
    h.get_by_role_and_label(egui::accesskit::Role::SpinButton, "Length").click();
    h.step();
    h.step();
    press(&mut h, Modifiers::NONE, Key::Delete);
    assert_eq!((length(&h), &h.state().joins.selected), (Some(10), &Some(picture.clone())));
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.step();
    assert_eq!(length(&h), Some(10));

    // The sound effects of the last clip.
    h.state_mut().run(Command::Select(vec![sound.clone()], SelectMode::Replace)).unwrap();
    h.state_mut().show_tab(Tab::SoundFx);
    h.step();
    h.step();
    paste(&mut h, "Boost", "7.5\r\n");
    let fx = h.state().doc.project().clip(&sound).unwrap().audio_fx.clone();
    assert_eq!(fx.and_then(|fx| fx.boost), Some(7.5));

    // Clips copied, and a program that hangs with the clipboard: Delete does not wait for either.
    h.state_mut().run(Command::Action(Action::Copy)).unwrap();
    h.step();
    let before = clips(&h);
    h.state_mut().timeline.pps = 100.0;
    h.step();
    let (at, _) = h.state().transition_center(&picture).expect("drawn");
    h.event(Event::PointerMoved(at));
    h.step();
    for e in click(at) {
        at_once(&mut h, [e]);
    }
    h.step();
    assert_eq!(h.state().joins.selected, Some(picture.clone()));
    desktop.hang();
    press(&mut h, Modifiers::NONE, Key::Delete);
    assert_eq!((length(&h), clips(&h)), (None, before));
    ctrl(&mut h, Key::Z);
    assert_eq!(length(&h), Some(10));
}
