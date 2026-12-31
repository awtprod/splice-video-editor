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
use splice_model::edit::ops::{MarkerPatch, PlaceMode};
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

fn up(key: Key) -> Event {
    Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::COMMAND }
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
        for (answers, delay) in [("at once", None), ("after a while", Some(150)), ("never", None)] {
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
            if answers != "at once" {
                desktop.hang();
            }
            let from = Instant::now();
            // (The keys of the round before are let go: held down, the system sends their repeats,
            // which do not act.)
            let release = [Key::Home, Key::V].map(|key| Event::Key {
                key,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
            at_once(&mut h, release);
            at_once(&mut h, paste.into_iter().chain([home()]));
            if let Some(ms) = delay {
                run_for(&mut h, Duration::from_millis(ms));
                assert_eq!(clips(&h), n, "{way}, answered {answers}: it waits");
                desktop.answer();
            } else if answers == "never" {
                // (A paste from the menu is asked for some frames later, and a frame may be slow.)
                while clips(&h) == n {
                    assert!(from.elapsed() < LIMIT * 4, "{way}: the clips are pasted when no answer comes");
                    h.step();
                }
                assert!(from.elapsed() >= LIMIT, "{way}: it waits for an answer");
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
    let release =
        |key| Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE };
    // (Each key is let go before it is pressed again: held down, the system sends repeats, which do
    // not act.)
    at_once(&mut h, [Key::Home, Key::V, Key::End, Key::Escape].map(release));
    at_once(
        &mut h,
        [
            end.clone(),
            down(shift, Key::V),
            release(Key::V),
            release(Key::End),
            end,
            down(shift, Key::V),
            release(Key::V),
            home(),
        ],
    );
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

/// The project counts a text in UTF-16 units, in which most emoji are two: so do the fields, the
/// message and the check on saving.
#[test]
fn emoji_count_in_the_fields_as_they_do_in_the_project() {
    let (mut h, desktop) = editor("clipboard-emoji");
    // (The fonts have none.)
    h.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    let long = |limit: &str| {
        format!(
            "The text is too long: this field holds up to {limit} characters (most emoji count as two). Nothing was pasted."
        )
    };
    h.state_mut().run(Command::Action(Action::AddMarker)).unwrap();
    h.state_mut().show_tab(Tab::Markers);
    h.step();
    h.step();
    let id = h.state().doc.project().markers.as_ref().unwrap()[0].id.clone().unwrap();
    h.state_mut().markers.editing = Some((id.to_string(), String::new(), String::new()));
    h.step();
    h.step();
    for (field, limit, told) in [("Name", 500, "500"), ("Note", 4000, "4,000")] {
        h.get_by_label(field).click();
        h.step();
        h.state_mut().notify("");
        desktop.copy(text(&"😀".repeat(limit / 2 + 1)));
        ctrl(&mut h, Key::V);
        assert_eq!(said(&h), long(told), "{field}");
        desktop.copy(text(&"😀".repeat(limit / 2)));
        ctrl(&mut h, Key::V);
        // What is typed stops at the same place, and one letter fits in the place of an emoji.
        let typed = |h: &Harness<'_, SpliceApp>| {
            let e = h.state().markers.editing.clone().unwrap();
            if field == "Name" { e.1 } else { e.2 }
        };
        at_once(&mut h, [Event::Text("😀a".into())]);
        assert_eq!(typed(&h).chars().count(), limit / 2, "{field}");
        press(&mut h, Modifiers::NONE, Key::Backspace);
        at_once(&mut h, [Event::Text("ab😀".into())]);
        at_once(&mut h, [Event::Text("c".into())]);
        let full = format!("{}ab", "😀".repeat(limit / 2 - 1));
        assert!(typed(&h) == full, "{field}: {}", typed(&h));
        desktop.copy(text("😀"));
        ctrl(&mut h, Key::V);
        assert_eq!(said(&h), long(told), "{field}");
        // All of it replaced: to the last unit.
        ctrl(&mut h, Key::A);
        desktop.copy(text(&"n".repeat(limit)));
        ctrl(&mut h, Key::V);
        assert!(typed(&h) == "n".repeat(limit), "{field}: {}", said(&h));
        ctrl(&mut h, Key::A);
        desktop.copy(text(&full));
        ctrl(&mut h, Key::V);
    }
    let full = |limit: usize| format!("{}ab", "😀".repeat(limit / 2 - 1));
    let typed = h.state().markers.editing.clone().unwrap();
    assert!(typed.1 == full(500) && typed.2 == full(4000), "{} {}", typed.1, typed.2.len());
    h.get_by_label("Save").click_accesskit();
    h.step();
    h.step();
    let m = &h.state().doc.project().markers.as_ref().unwrap()[0];
    assert!(m.name == full(500) && m.note.as_deref() == Some(&full(4000)), "{}", said(&h));
    assert_eq!(h.state().markers.editing, None);

    // The title and the captions the same, to the last unit.
    let title =
        |n: usize| splice_model::edit::titles::TitlePatch { text: Some("😀".repeat(n)), ..Default::default() };
    let app = h.state_mut();
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    let id = app.doc.editor.selected.clone().unwrap();
    assert!(app.run(Command::SetTitle(id.clone(), Box::new(title(251)))).is_err());
    app.run(Command::SetTitle(id, Box::new(title(250)))).unwrap();
    app.run(Command::AddCaption).unwrap();
    let id = app.doc.project().captions.as_ref().unwrap()[0].id.clone().unwrap();
    let caption =
        |n: usize| splice_model::edit::captions::CaptionPatch { text: Some("😀".repeat(n)), ..Default::default() };
    assert!(app.run(Command::EditCaption(id.clone(), Some(Box::new(caption(2001))))).is_err());
    app.run(Command::EditCaption(id, Some(Box::new(caption(2000))))).unwrap();
}

/// What was typed stays in its field when it cannot be saved.
#[test]
fn a_refused_save_keeps_what_was_typed() {
    let (mut h, _) = editor("clipboard-refused");
    h.state_mut().run(Command::Action(Action::AddMarker)).unwrap();
    let marker = h.state().doc.project().markers.as_ref().unwrap()[0].id.clone().unwrap().to_string();
    let long = "n".repeat(501);
    h.state_mut().markers.editing = Some((marker.clone(), long.clone(), "note".into()));
    h.state_mut().show_tab(Tab::Markers);
    h.step();
    h.step();
    h.get_by_label("Save").click_accesskit();
    h.step();
    h.step();
    assert!(said(&h).contains("invalid markers"), "{}", said(&h));
    assert_eq!(h.state().markers.editing, Some((marker, long.clone(), "note".into())));

    // A field let go of: a title and a caption.
    h.state_mut().show_tab(Tab::Inspector);
    h.state_mut().run(Command::NewTitle { at: Time::ZERO }).unwrap();
    h.step();
    h.step();
    h.get_by_role_and_label(egui::accesskit::Role::MultilineTextInput, "Text").click();
    h.step();
    h.state_mut().inspector.title.text = Some(long.clone());
    h.get_by_label("Search").click();
    h.step();
    h.step();
    assert_eq!(said(&h), "A title has at most 500 characters.");
    assert_eq!(h.state().inspector.title.text, Some(long));

    h.state_mut().show_tab(Tab::Captions);
    h.state_mut().run(Command::AddCaption).unwrap();
    h.step();
    h.step();
    h.get_by_label("Caption text").click();
    h.step();
    let id = h.state().doc.project().captions.as_ref().unwrap()[0].id.clone().unwrap();
    let typed = Some((id, "c".repeat(4001)));
    h.state_mut().captions.text = typed.clone();
    h.get_by_label("Search").click();
    h.step();
    h.step();
    assert_eq!(said(&h), "A caption has at most 4000 characters.");
    assert_eq!(h.state().captions.text, typed);
}

/// A field's room for a paste is counted with what came before it in the same frame.
#[test]
fn a_paste_counts_what_was_typed_pasted_and_selected_in_the_same_frame() {
    let (mut h, desktop) = editor("clipboard-same-frame");
    h.state_mut().run(Command::Action(Action::AddMarker)).unwrap();
    h.state_mut().show_tab(Tab::Markers);
    h.step();
    h.step();
    let id = h.state().doc.project().markers.as_ref().unwrap()[0].id.clone().unwrap().to_string();
    h.state_mut().markers.editing = Some((id, String::new(), String::new()));
    h.step();
    h.step();
    h.get_by_label("Name").click();
    h.step();
    let name = |h: &Harness<'_, SpliceApp>| h.state().markers.editing.clone().unwrap().1;
    let paste = || down(Modifiers::COMMAND, Key::V);
    let same = |h: &mut Harness<'_, SpliceApp>, events: Vec<Event>| {
        h.state_mut().notify("");
        at_once(h, events);
        (0..4).for_each(|_| h.step());
        (name(h), said(h))
    };
    let all = || down(Modifiers::COMMAND, Key::A);
    desktop.copy(text(&"p".repeat(300)));
    // The second does not fit; what is typed after it does.
    assert_eq!(
        same(&mut h, vec![paste(), up(Key::V), paste(), Event::Text("x".into())]),
        ("p".repeat(300) + "x", too_long("500"))
    );
    // Selected first: all of it is replaced.
    assert_eq!(same(&mut h, vec![all(), paste()]), ("p".repeat(300), String::new()));
    desktop.copy(text(&"q".repeat(500)));
    assert_eq!(same(&mut h, vec![all(), paste()]), ("q".repeat(500), String::new()));
    let typed = vec![all(), Event::Text("xyz".into()), paste()];
    assert_eq!(same(&mut h, typed), ("xyz".into(), too_long("500")));
    // Pasted twice where there is room for two.
    desktop.copy(text("12"));
    assert_eq!(
        same(&mut h, vec![up(Key::V), paste(), up(Key::V), paste(), Event::Text("3".into())]),
        ("xyz12123".into(), String::new())
    );
}

/// Two fields clicked and typed in within one frame each get their own. (Plain egui loses all of
/// it: a frame has one place for its keys.)
#[test]
fn what_is_typed_between_two_clicks_in_one_frame_goes_to_the_first() {
    let (mut h, desktop) = editor("clipboard-two-clicks");
    h.state_mut().run(Command::Action(Action::AddMarker)).unwrap();
    h.state_mut().show_tab(Tab::Markers);
    h.step();
    h.step();
    let id = h.state().doc.project().markers.as_ref().unwrap()[0].id.clone().unwrap().to_string();
    let blank = MarkerPatch { name: Some(String::new()), ..Default::default() };
    h.state_mut().run(Command::EditMarker(id.clone(), Some(Box::new(blank)))).unwrap();
    h.state_mut().markers.editing = Some((id, String::new(), String::new()));
    h.step();
    h.step();
    let [search, name] = ["Search", "Name"].map(|l| h.get_by_label(l).rect().center());
    desktop.copy(text("p"));
    let typed = |s: &str| Event::Text(s.into());
    let mut events: Vec<Event> = click(search).collect();
    events.extend([typed("a"), down(Modifiers::COMMAND, Key::V), typed("b")]);
    events.extend(click(name));
    events.extend([typed("c"), down(Modifiers::COMMAND, Key::V), typed("d")]);
    events.extend(click(search));
    events.push(typed("e"));
    at_once(&mut h, events);
    (0..8).for_each(|_| h.step());
    assert_eq!(h.state().bins.filter, "apbe");
    // (The last click left the marker's: it is the marker's name now.)
    assert_eq!(h.state().doc.project().markers.as_ref().unwrap()[0].name, "cpd");
}

/// The keys that paste clips are a text field's while it has the keyboard: nobody is asked for
/// the clipboard, and what is typed next does not wait for an answer.
#[test]
fn the_keys_that_paste_clips_do_not_read_the_clipboard_for_a_text_field() {
    let (mut h, desktop) = editor("clipboard-field-keys");
    h.get_by_label("Search").click();
    h.step();
    desktop.copy(text("p"));
    desktop.hang();
    let keys = [Modifiers::COMMAND | Modifiers::SHIFT, Modifiers::COMMAND | Modifiers::ALT];
    at_once(&mut h, keys.map(|m| down(m, Key::V)).into_iter().chain([Event::Text("x".into())]));
    assert_eq!(desktop.0.lock().unwrap().asked.len(), 0);
    assert_eq!(h.state().bins.filter, "x");
}

/// Ctrl+V held down pastes once a frame however many repeats a slow frame brings, and no more once
/// it is let go; nor are the clips it would paste on the timeline.
#[test]
fn a_held_paste_key_stops_when_it_is_let_go() {
    let (mut h, desktop) = editor("clipboard-held-key");
    let paste = || down(Modifiers::COMMAND, Key::V);
    h.get_by_label("Search").click();
    h.step();
    desktop.copy(text("p"));
    for frame in 1..=10 {
        at_once(&mut h, [paste(), paste(), paste()]);
        assert_eq!(h.state().bins.filter.len(), frame);
    }
    at_once(&mut h, [paste(), up(Key::V)]);
    (0..4).for_each(|_| h.step());
    assert_eq!(h.state().bins.filter.len(), 11);
    // Pressed again, twice in one frame.
    at_once(&mut h, [paste(), up(Key::V), paste(), up(Key::V)]);
    (0..4).for_each(|_| h.step());
    assert_eq!(h.state().bins.filter.len(), 13);

    // The keys that paste clips, while the clipboard is waited for.
    h.state_mut().run(Command::Action(Action::FocusProgram)).unwrap();
    press(&mut h, Modifiers::NONE, Key::Escape);
    select(&mut h);
    ctrl(&mut h, Key::C);
    end(&mut h);
    desktop.hang();
    let insert = || down(Modifiers::COMMAND | Modifiers::SHIFT, Key::V);
    let before = clips(&h);
    at_once(&mut h, [insert(), insert(), insert()]);
    at_once(&mut h, [insert(), insert(), up(Key::V)]);
    desktop.answer();
    (0..6).for_each(|_| h.step());
    assert_eq!(clips(&h), before + 2, "{}", said(&h));
}

/// A one-line field that is full shows its end: all the letters it takes are drawn, and those
/// typed after a paste.
#[test]
fn the_end_of_a_full_field_is_drawn() {
    let (mut h, desktop) = editor("clipboard-full-field");
    h.get_by_label("Search").click();
    h.step();
    desktop.copy(text(&"m".repeat(FIELD_LIMIT)));
    ctrl(&mut h, Key::V);
    at_once(&mut h, [Event::Text("n".repeat(500))]);
    press(&mut h, Modifiers::NONE, Key::End);
    h.step();
    assert_eq!(h.state().bins.filter.len(), FIELD_LIMIT + 500);
    let shown = h.output().shapes.iter().any(|s| {
        let egui::Shape::Text(t) = &s.shape else { return false };
        let in_view = |g: &egui::epaint::text::Glyph| s.clip_rect.x_range().contains(t.pos.x + g.pos.x);
        t.galley.text().len() == FIELD_LIMIT + 500 && t.galley.rows[0].glyphs.last().is_some_and(in_view)
    });
    assert!(shown, "the last letter is in view");
}

/// The cursor stays behind what was put in when a text is shortened to the room there is.
#[test]
fn the_cursor_is_after_the_part_of_a_text_that_went_in() {
    let (mut h, _) = editor("clipboard-cursor");
    h.state_mut().run(Command::Action(Action::AddMarker)).unwrap();
    h.state_mut().show_tab(Tab::Markers);
    h.step();
    h.step();
    let id = h.state().doc.project().markers.as_ref().unwrap()[0].id.clone().unwrap().to_string();
    h.state_mut().markers.editing = Some((id, format!("ab{}", "c".repeat(496)), String::new()));
    h.step();
    h.step();
    h.get_by_label("Name").click();
    h.step();
    press(&mut h, Modifiers::NONE, Key::Home);
    press(&mut h, Modifiers::NONE, Key::ArrowRight);
    h.step();
    // Two of the four fit after the a; Backspace takes the second of them.
    at_once(&mut h, [Event::Text("1234".into())]);
    press(&mut h, Modifiers::NONE, Key::Backspace);
    h.step();
    let name = h.state().markers.editing.clone().unwrap().1;
    assert_eq!(&name[..5], "a1bcc", "{}", &name[..9]);
    assert_eq!(name.len(), 499);
}

/// The text of a title or caption that was refused is kept for it alone, not shown on, or put in
/// place of what is typed in, another.
#[test]
fn a_refused_text_does_not_show_on_another_title_or_caption() {
    let (mut h, _) = editor("clipboard-refused-other");
    h.state_mut().show_tab(Tab::Inspector);
    h.state_mut().run(Command::NewTitle { at: Time::ZERO }).unwrap();
    let first = h.state().doc.editor.selected.clone().unwrap();
    let at = h.state().doc.project().timeline_end();
    h.state_mut().run(Command::NewTitle { at }).unwrap();
    let second = h.state().doc.editor.selected.clone().unwrap();
    assert_ne!(first, second);
    h.step();
    h.step();
    let long = Some("n".repeat(501));
    let patch = splice_model::edit::titles::TitlePatch { text: long.clone(), ..Default::default() };
    assert!(h.state_mut().run(Command::SetTitle(first, Box::new(patch.clone()))).is_err());
    assert_eq!(h.state().inspector.title.text, None);
    assert!(h.state_mut().run(Command::SetTitle(second, Box::new(patch))).is_err());
    assert_eq!(h.state().inspector.title.text, long);

    let app = h.state_mut();
    app.run(Command::AddCaption).unwrap();
    app.run(Command::AddCaption).unwrap();
    let ids: Vec<String> = app.doc.project().captions.iter().flatten().map(|c| c.id.clone().unwrap()).collect();
    let patch = |n: usize| {
        let text = Some("c".repeat(n));
        Some(Box::new(splice_model::edit::captions::CaptionPatch { text, ..Default::default() }))
    };
    let typed = Some((ids[1].clone(), "being typed".to_string()));
    app.captions.text = typed.clone();
    assert!(app.run(Command::EditCaption(ids[0].clone(), patch(4001))).is_err());
    assert_eq!(app.captions.text, typed);
    app.captions.text = None;
    assert!(app.run(Command::EditCaption(ids[0].clone(), patch(4001))).is_err());
    assert_eq!(app.captions.text, Some((ids[0].clone(), "c".repeat(4001))));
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
