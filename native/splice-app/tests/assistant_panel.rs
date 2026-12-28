//! The assistant's column: where it is at the first start, what it offers, how a message is
//! written, and what an answer looks like, in the running window.

mod common;

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use common::stand::{Form, SOON, Says, Stand, asks, clips, talk_to, with_clips};
use egui::accesskit::Role;
use egui::{Key, Modifiers, Pos2, Rect};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::json;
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
        let mut h = harness(app, Some(rs), size);
        steps(&mut h);
        shoot(&mut h, &format!("assistant-first-{}", size[0]));
        let a = area(&h, Tab::Assistant);
        assert!(a.width() >= 270.0 && a.height() > size[1] * 0.85, "{size:?}: {a:?}");
        let (p, t) = (area(&h, Tab::Program), area(&h, Tab::Timeline));
        assert!(p.width() >= 480.0 && p.height() >= 280.0, "{size:?}: {p:?}");
        assert!(t.width() >= 680.0 && t.height() >= 260.0, "{size:?}: {t:?}");
        button(&mut h, "Hide");
        assert!(!h.state().assistant_alone(), "a tab among others");
        assert_eq!(h.state().dock.find_tab(&Tab::Assistant).is_some(), true);
        drop(h);
        let again = common::app(&dir);
        assert!(!again.assistant_alone() && again.prefs.classic, "and so the next time");
        let _ = std::fs::remove_dir_all(&dir);
    }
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
