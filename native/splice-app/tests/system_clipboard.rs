//! Clips and text on the system clipboard (`src/system_clipboard.rs`): what a paste pastes,
//! text fields, and a program that hangs while it holds the clipboard. The system is played by
//! `Fake`; the real ones are tried with `examples/clipboard_peer.rs`.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::gui::{harness, press, type_text};
use egui::{Event, Key, Modifiers, PointerButton, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;
use splice_app::clip_menu::ClipDialog;
use splice_app::commands::{Command, SelectMode};
use splice_app::dialogs::Dialog;
use splice_app::keymap::Action;
use splice_app::system_clipboard::{Backend, Contents, LIMIT, Reply, SystemClipboard};
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::ClipKind;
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
const OTHER_WINDOW: &str = "Clips cannot be pasted between two Splice windows; these were copied in the other one. Paste again to paste this window's own.";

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
        assert_eq!((clips(&h), said(&h).as_str()), (n, OTHER_WINDOW), "{way}");
        desktop.copy(text(&format!("1 clip from Splice: camera-b.mov [clips {:016x}]", i + 90)));
        paste(&mut h);
        assert_eq!((clips(&h), said(&h).as_str()), (n, OTHER_WINDOW), "{way}, copied there again");
        paste(&mut h);
        n += 2;
        assert_eq!((clips(&h), said(&h).as_str()), (n, PASTED), "{way}, a second time");
        // The offer goes with the message.
        paste(&mut h);
        assert_eq!((clips(&h), said(&h).as_str()), (n, OTHER_WINDOW), "{way}, later");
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
    assert!(said(&h).starts_with("The program that holds the clipboard does not answer."), "{}", said(&h));

    // A click ends the wait: nothing is pasted where it goes.
    ctrl(&mut h, Key::V);
    type_text(&mut h, "?");
    let away = pos2(900.0, 300.0);
    h.event(Event::PointerMoved(away));
    for pressed in [true, false] {
        h.event(Event::PointerButton {
            pos: away,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    h.step();
    h.step();
    h.step();
    assert_eq!(h.state().bins.filter, "late, typed!?");
    desktop.answer();
    run_for(&mut h, Duration::from_millis(50));
    assert_eq!((h.state().bins.filter.as_str(), clips(&h)), ("late, typed!?", 4), "the late answer is dropped");
}
