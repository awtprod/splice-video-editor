//! The assistant's column: where it is at the first start, what it offers, how a message is
//! written, and what an answer looks like, in the running window.

mod common;

use std::sync::{Arc, Mutex};

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use common::stand::{Form, SOON, Says, Stand, asks, clips, talk_to, with_clips};
use egui::accesskit::Role;
use egui::{Key, Modifiers, Pos2, Rect};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::json;
use splice_app::agent::keys::{self, Keys, Store};
use splice_app::agent::service::Service;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::workspace;

type App = Harness<'static, SpliceApp>;

fn steps(h: &mut App) {
    (0..4).for_each(|_| h.step());
}

fn button(h: &mut App, label: &str) {
    h.get_by_role_and_label(Role::Button, label).click();
    steps(h);
}

/// The area of a panel.
fn area(h: &App, tab: Tab) -> Rect {
    let dock = &h.state().dock;
    let at = dock.find_tab(&tab).expect("there");
    dock.leaf(at.node_path()).expect("a leaf").viewport
}

/// At the first start the assistant is there from top to bottom, and the monitors and the
/// timeline have room to work in; one click takes it away for good.
#[test]
fn the_first_start_has_the_assistant_beside_a_usable_editor() {
    for size in [[1600.0, 960.0], [1280.0, 720.0]] {
        let dir = common::scratch(&format!("panel-first-{}", size[0]));
        let Some((mut app, rs)) = gpu_app(&dir) else { return };
        app.dock = workspace::layout(app.prefs.classic);
        app.agent.keys = Keys::with(Store::memory());
        let mut h = harness(app, Some(rs), size);
        steps(&mut h);
        step_until(&mut h, "what the keychain says", |a| !a.agent.keys.busy());
        steps(&mut h);
        shoot(&mut h, &format!("assistant-first-{}", size[0]));
        let a = area(&h, Tab::Assistant);
        assert!(a.width() >= 270.0 && a.height() > size[1] * 0.85, "{size:?}: {a:?}");
        let (p, t) = (area(&h, Tab::Program), area(&h, Tab::Timeline));
        assert!(p.width() >= 480.0 && p.height() >= 280.0, "{size:?}: {p:?}");
        assert!(t.width() >= 680.0 && t.height() >= 260.0, "{size:?}: {t:?}");
        button(&mut h, "Hide");
        assert!(!h.state().assistant_alone(), "a tab among others");
        assert!(h.state().dock.find_tab(&Tab::Assistant).is_some());
        drop(h);
        let again = common::app(&dir);
        assert!(!again.assistant_alone() && again.prefs.classic, "and so the next time");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// While the keychain is asked, which can take a while, there is no chat to be seen that then
/// turns into the settings: nothing can be written yet, and what is typed changes nothing. What
/// had been written is there again afterwards.
#[test]
fn nothing_is_asked_for_until_it_is_known_whether_there_is_a_key() {
    let dir = common::scratch("panel-key");
    for key in [None, keys::Key::new("sk-1")] {
        let ready = key.is_some();
        let mut app = with_clips(&dir);
        app.dock = workspace::with_assistant();
        let origin = app.prefs.assistant.at().unwrap().origin;
        let kept = Arc::new(Mutex::new(key.into_iter().map(|k| (origin.clone(), k)).collect()));
        app.agent.keys = Keys::with(Store::Memory(kept.clone()));
        app.agent.keys.patience = Some(LONG);
        app.agent.view.draft = "half a thought".into();
        // It does not answer while this is held.
        let answers = kept.lock().unwrap();
        app.show_assistant();
        let markers = app.doc.project().markers.clone();
        let mut h = harness(app, None, [1600.0, 960.0]);
        steps(&mut h);
        std::thread::sleep(std::time::Duration::from_millis(200));
        steps(&mut h);
        shoot(&mut h, "assistant-looks");
        assert!(looks(h.state_mut()));
        assert!(h.query_by_label("Looking for the key…").is_some());
        for not_yet in ["What should be done?", "Send", "New chat", "Hide", "Attach frame"] {
            assert_eq!(h.query_by_label(not_yet).is_some(), not_yet == "New chat", "{not_yet}");
        }
        press(&mut h, Modifiers::NONE, Key::M);
        type_text(&mut h, "m");
        steps(&mut h);
        assert_eq!(h.state().doc.project().markers, markers, "the timeline did not get it");
        drop(answers);
        step_until(&mut h, "what the keychain says", |a| !a.agent.keys.busy());
        steps(&mut h);
        assert!(h.query_by_label("Looking for the key…").is_none());
        assert_eq!(h.query_by_label("What should be done?").is_some(), ready);
        assert_eq!(h.query_by_role_and_label(Role::Button, "Hide").is_some(), !ready);
        assert_eq!(h.state().agent.view.draft, "half a thought");
        if ready {
            type_text(&mut h, " more");
            steps(&mut h);
            assert_eq!(h.state().agent.view.draft, "half a thought more", "the field has the keyboard");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Longer than a busy computer takes for a few frames.
const LONG: std::time::Duration = std::time::Duration::from_secs(3600);

fn looks(a: &mut SpliceApp) -> bool {
    a.assistant_missing().as_deref() == Some("Looking for the key…")
}

/// A keychain that does not answer, as with a service that hangs: where no key is needed there is
/// no waiting at all, otherwise the panel says so before long, with a way out of it, and an answer
/// that comes late is still taken.
#[test]
fn a_keychain_that_does_not_answer_leaves_a_way_out() {
    let dir = common::scratch("panel-silent");
    let mut app = with_clips(&dir);
    app.dock = workspace::with_assistant();
    let origin = app.prefs.assistant.at().unwrap().origin;
    let kept = Arc::new(Mutex::new([(origin, keys::Key::new("sk-1").unwrap())].into_iter().collect()));
    app.agent.keys = Keys::with(Store::Memory(kept.clone()));
    app.agent.keys.patience = Some(LONG);
    let held = kept.lock().unwrap();
    app.show_assistant();
    let mut h = harness(app, None, [1600.0, 960.0]);
    let until = |h: &mut App, what: &str, so: &dyn Fn(&mut SpliceApp) -> bool| {
        for _ in 0..200 {
            h.step();
            if so(h.state_mut()) {
                return steps(h);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("{what}: {:?}", h.state_mut().assistant_missing());
    };
    let there = |h: &App, label: &str| h.query_by_role_and_label(Role::Button, label).is_some();
    let silent = |a: &mut SpliceApp| a.assistant_missing().is_some_and(|m| m.contains("does not answer"));
    steps(&mut h);
    assert!(looks(h.state_mut()));
    h.state_mut().agent.keys.patience = None;
    until(&mut h, "it to be said", &silent);
    shoot(&mut h, "assistant-silent");
    assert!(h.query_by_label_contains("The system's keychain does not answer").is_some());
    assert!(there(&h, "Hide") && there(&h, "Settings") && there(&h, "Try again"));
    // The settings are reached, and left again.
    button(&mut h, "Settings");
    button(&mut h, "Done");
    assert!(there(&h, "Try again"));
    // Asked once more, it is waited for once more, and no longer.
    h.state_mut().agent.keys.patience = Some(LONG);
    button(&mut h, "Try again");
    assert!(looks(h.state_mut()));
    h.state_mut().agent.keys.patience = None;
    until(&mut h, "it to be said again", &silent);

    // Ollama is on this computer, and has no key.
    h.state_mut().prefs.assistant.service = Service::Ollama;
    h.state_mut().prefs.assistant.set_model("a-model");
    steps(&mut h);
    assert_eq!(h.state_mut().assistant_missing(), None);
    assert!(h.query_by_label("What should be done?").is_some());
    h.state_mut().prefs.assistant.service = Service::Claude;
    steps(&mut h);
    assert!(h.query_by_label("What should be done?").is_none());

    drop(held);
    until(&mut h, "the late answer", &|a| a.assistant_missing().is_none());
    assert!(h.query_by_label("What should be done?").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A chat as it goes: suggestions that fit the project, an answer's lists and times, what was
/// pointed at, and a message that waits its turn.
#[test]
fn a_chat_reads_well_and_goes_on_while_it_works() {
    let dir = common::scratch("panel-chat");
    let stand = Stand::start(
        Form::Claude,
        vec![
            Says::Answer(
                "## What I found\n\nThree clips, **all of the same take**:\n\n- `camera-a.mov` has a hard cut at 0:02.0\n- the last one ends at 6 s and is 2 s long\n\n1. Say which to keep.",
                vec![],
            ),
            Says::Answer("", vec![("add_marker", json!({ "at": 1.0, "name": "Here" }))]),
            Says::Answer("Marked.", vec![]),
            Says::Answer("And that too.", vec![]),
        ],
    );
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.dock = workspace::with_assistant();
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h);
    assert!(h.query_by_label_contains("Bring in the videos").is_some(), "an empty project");
    drop(h);

    let mut app = with_clips(&dir);
    app.dock = workspace::with_assistant();
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = harness(app, None, [1600.0, 960.0]);
    steps(&mut h);
    assert!(h.query_by_label_contains("Bring in the videos").is_none());
    assert!(h.query_by_label_contains("Cut the long pauses out.").is_some());
    let first: Vec<splice_model::ClipId> = clips(h.state(), "V1").iter().map(|c| c.as_str().into()).collect();
    h.state_mut().run(Command::Select(vec![first[0].clone()], SelectMode::Replace)).unwrap();
    steps(&mut h);
    button(&mut h, "What is in it?");
    press(&mut h, Modifiers::NONE, Key::Enter);
    step_until(&mut h, "the answer", |a| !a.agent.busy() && stand.asked().len() == 1);
    steps(&mut h);
    shoot(&mut h, "assistant-answer");
    assert!(h.query_by_label_contains("**").is_none() && h.query_by_label("What I found").is_some());
    // The place is a link, the length is none.
    h.get_by_role_and_label(Role::Link, "0:02.0").click();
    steps(&mut h);
    let at = h.state().doc.editor.time.as_secs_f64();
    assert!((at - 2.0).abs() < 0.03, "{at}");
    assert_eq!(h.query_all_by_role(Role::Link).count(), 2, "0:02.0 and 6");

    // Changes are asked about; meanwhile the next message is written, and waits.
    h.state_mut().agent.view.draft = "mark it".into();
    button(&mut h, "Send");
    step_until(&mut h, "the question", |a| !a.agent.asked().is_empty());
    h.state_mut().show_assistant();
    steps(&mut h);
    type_text(&mut h, "and then this");
    press(&mut h, Modifiers::NONE, Key::Enter);
    steps(&mut h);
    assert!(h.query_by_label("Next: and then this").is_some());
    shoot(&mut h, "assistant-asks");
    button(&mut h, "Apply");
    step_until(&mut h, "both answers", |a| !a.agent.busy() && stand.asked().len() == 4);
    let last = stand.asked()[3].1["messages"].as_array().unwrap().last().unwrap().to_string();
    assert!(last.contains("and then this"), "{last}");
    let _ = (SOON, std::fs::remove_dir_all(&dir));
}

/// After a stop, what was written meanwhile is not sent: it is in the field again.
#[test]
fn a_stop_gives_the_waiting_message_back() {
    let dir = common::scratch("panel-stop");
    let stand = Stand::start(Form::Claude, vec![Says::Hangs("Well")]);
    let mut app = with_clips(&dir);
    app.dock = workspace::with_assistant();
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = harness(app, None, [1600.0, 960.0]);
    h.state_mut().tell_assistant("go", false).unwrap();
    step_until(&mut h, "it to write", |a| a.agent.doing() == Some("Writing…"));
    h.state_mut().show_assistant();
    steps(&mut h);
    type_text(&mut h, "and more");
    press(&mut h, Modifiers::NONE, Key::Enter);
    steps(&mut h);
    button(&mut h, "Stop");
    assert!(!h.state().agent.busy());
    assert_eq!(h.state().agent.view.draft, "and more");
    assert_eq!(stand.asked().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// "Ask the assistant…" on a clip and on a gap: it is beside the message, and the model is told
/// which.
#[test]
fn what_was_clicked_goes_along_with_the_message() {
    let dir = common::scratch("panel-point");
    let stand = Stand::start(Form::Claude, vec![Says::Answer("I see.", vec![])]);
    let mut app = with_clips(&dir);
    // (Its tab is behind the inspector's here, and comes to the front.)
    app.dock = splice_app::app::default_layout();
    talk_to(&mut app, &stand, Form::Claude);
    let v1 = clips(&app, "V1");
    app.run(Command::Delete { ids: vec![v1[1].as_str().into()], ripple: false }).unwrap();
    let mut h = harness(app, None, [1600.0, 960.0]);
    h.state_mut().run(Command::Action(splice_app::keymap::Action::ZoomFit)).unwrap();
    steps(&mut h);
    let y = h.get_by_label("Lock V1").rect().center().y;
    for at in [1.0, 3.0] {
        let view = &h.state().timeline;
        let x = view.rect.min.x + view.x_of(splice_model::Time::from_secs_f64(at).unwrap());
        right_click(&mut h, Pos2::new(x, y));
        button(&mut h, "Ask the assistant…");
    }
    shoot(&mut h, "assistant-chips");
    let front = h.state_mut().dock.iter_leaves().any(|(_, l)| l.tabs.get(l.active.0) == Some(&Tab::Assistant));
    assert!(front, "ready to be written to");
    let about: Vec<String> = h.state().agent.view.about.iter().map(|a| a.label.clone()).collect();
    assert!(about[0].starts_with("“camera-a.mov” at") && about[1].starts_with("Gap on V1 at"), "{about:?}");
    asks(&mut h, "what is this?");
    let said = stand.asked()[0].1["messages"].to_string();
    assert!(said.contains("userPointsAt") && said.contains(&v1[0]) && said.contains("\\\"gap\\\""), "{said}");
    assert!(h.state().agent.view.about.is_empty(), "with that message only");
    let _ = std::fs::remove_dir_all(&dir);
}

fn right_click(h: &mut App, pos: Pos2) {
    h.event(egui::Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        let button = egui::PointerButton::Secondary;
        h.event(egui::Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    steps(h);
}
