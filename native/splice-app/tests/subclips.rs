//! Subclips through the interface: Ctrl+U on the source monitor's marks and on a timeline clip,
//! the dialog's edges and its restriction, the menus, and the assistant's tool.

mod common;

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use egui::{Event, Key, Modifiers, PointerButton};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::json;
use splice_app::app::SpliceApp;
use splice_app::commands::{Command, SelectMode};
use splice_app::keymap::Action;
use splice_model::edit::Edge;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::Media;
use splice_model::{FrameRate, Time};

fn film() -> FrameRate {
    FrameRate::new(24000, 1001).unwrap()
}

fn steps(h: &mut Harness<'_, SpliceApp>, n: usize) {
    (0..n).for_each(|_| h.step());
}

fn click(h: &mut Harness<'_, SpliceApp>, pos: egui::Pos2, button: PointerButton) {
    h.event(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    steps(h, 3);
}

fn choose(h: &mut Harness<'_, SpliceApp>, label: &str) {
    h.get_by_label(label).click();
    steps(h, 3);
}

fn named(app: &SpliceApp, name: &str) -> Media {
    app.doc.project().media.iter().find(|m| m.name == name).map(|m| (**m).clone()).unwrap_or_else(|| {
        let all: Vec<_> = app.doc.project().media.iter().map(|m| m.name.clone()).collect();
        panic!("{name} is not among {all:?}")
    })
}

/// Types over what the field named `label` holds.
fn retype(h: &mut Harness<'_, SpliceApp>, label: &str, text: &str) {
    h.get_by_label(label).click();
    h.step();
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, text);
    h.step();
}

#[test]
fn ctrl_u_makes_a_subclip_of_the_marks_and_its_edges_can_be_changed() {
    let dir = common::scratch("subclip-marks");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.run(Command::NewProject { name: "Sub".into(), width: 1920, height: 1080, rate: film() }).unwrap();
    app.run(Command::Import(vec![m.prores.clone()])).unwrap();
    common::wait_probes(&mut app);
    let file = common::media_id(&app, &m.prores);
    app.run(Command::OpenSource(file.clone())).unwrap();
    app.run(Command::SourceMark(Edge::Start, Some(film().frames(10)))).unwrap();
    app.run(Command::SourceMark(Edge::End, Some(film().frames(30)))).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h, 3);
    press(&mut h, Modifiers::COMMAND, Key::U);
    steps(&mut h, 3);
    shoot(&mut h, "subclip-dialog");
    // (The keyboard is in the name's field, all of it selected.)
    type_text(&mut h, "The answer");
    h.step();
    press(&mut h, Modifiers::NONE, Key::Enter);
    steps(&mut h, 3);
    assert!(h.state().dialog.is_none(), "made");
    let s = named(h.state(), "The answer");
    assert_eq!((s.subclip_in, s.subclip_out), (Some(film().frames(10)), Some(film().frames(30))));
    assert_eq!((s.parent_media_id.as_ref(), s.subclip_limits), (Some(&file), Some(true)));
    assert!(h.state().bins.selected.contains(&s.id), "the bins show it");

    // It plays from its own first frame, and what is placed of it stops at its edges.
    h.state_mut().run(Command::OpenSource(s.id.clone())).unwrap();
    assert_eq!(h.state().source.pos, film().frames(10));
    h.state_mut().run(Command::Place(PlaceMode::Append)).unwrap();
    step_until(&mut h, "its picture", |a| a.source.shown == Some(10));
    shoot(&mut h, "subclip-placed");
    let clip = h.state().doc.project().clips.get(0).unwrap().clone();
    assert_eq!((clip.media_id.as_ref(), clip.duration), (Some(&s.id), film().frames(20)));
    let trim = |at| Command::Trim { id: clip.id.clone(), edge: Edge::End, at, ripple: false, linked: true };
    let _ = h.state_mut().run(trim(film().frames(25)));
    assert_eq!(h.state().doc.project().clip(&clip.id).unwrap().duration, film().frames(20));

    // The bins' menu changes it: a later end, and no restriction.
    let row = h.get_by_label("video The answer").rect().center();
    click(&mut h, row, PointerButton::Secondary);
    choose(&mut h, "Edit subclip…");
    retype(&mut h, "End", "00:00:01:15");
    choose(&mut h, "Restrict trims to the subclip's edges");
    shoot(&mut h, "subclip-edit");
    choose(&mut h, "Save");
    let s = named(h.state(), "The answer");
    assert_eq!((s.subclip_out, s.subclip_limits), (Some(film().frames(40)), Some(false)));
    h.state_mut().run(trim(film().frames(36))).unwrap();
    let clip = h.state().doc.project().clip(&clip.id).unwrap().clone();
    assert_eq!((clip.media_id.as_ref(), clip.source_in), (Some(&file), film().frames(10)));
    assert_eq!((clip.duration, clip.title.as_deref()), (film().frames(36), Some("The answer")));
    // Three steps take all of it back.
    for _ in 0..4 {
        h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    }
    assert!(h.state().doc.project().clips.is_empty());
}

#[test]
fn a_timeline_clip_becomes_a_subclip_and_the_assistant_makes_and_changes_them() {
    let dir = common::scratch("subclip-clip");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    app.run(Command::NewProject { name: "Sub".into(), width: 1920, height: 1080, rate: film() }).unwrap();
    app.run(Command::Import(vec![m.prores.clone()])).unwrap();
    common::wait_probes(&mut app);
    let file = common::media_id(&app, &m.prores);
    app.run(Command::OpenSource(file.clone())).unwrap();
    app.run(Command::SourceMark(Edge::Start, Some(film().frames(5)))).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let clip = app.doc.project().clips.iter().find(|c| !c.track.is_audio()).unwrap().id.clone();
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    app.run(Command::Action(Action::FocusProgram)).unwrap();
    let mut h = harness(app, None, [1600.0, 960.0]);
    let p = h.state().doc.project().clone();
    let at = h.state().timeline.clip_center(&p, &clip).expect("in view");
    click(&mut h, at, PointerButton::Secondary);
    choose(&mut h, "Make subclip…");
    shoot(&mut h, "subclip-of-clip");
    press(&mut h, Modifiers::NONE, Key::Enter);
    steps(&mut h, 3);
    let s = named(h.state(), "camera-a.mov Subclip 1");
    assert_eq!(s.subclip_in, Some(film().frames(5)));

    let app = h.state_mut();
    let call = |app: &mut SpliceApp, args: serde_json::Value| {
        use splice_app::agent::tools::{Did, checked, named, run};
        let tool = named("set_subclip").expect("there");
        let args = checked(tool, &args)?;
        match run(app, tool, &args)? {
            Did::Said(s) => Ok::<_, String>(s),
            _ => panic!("it answers at once"),
        }
    };
    let said = call(app, json!({"of": file.as_str(), "from": 0.5, "to": 1.0, "name": "Hands"})).unwrap();
    let s = named(app, "Hands");
    assert!(said.contains(s.id.as_str()), "{said}");
    assert_eq!((s.subclip_in, Some(s.duration)), (Time::from_secs_f64(0.5), Time::from_secs_f64(0.5)));
    call(app, json!({"subclip": s.id.as_str(), "to": 1.5})).unwrap();
    assert_eq!(named(app, "Hands").subclip_out, Time::from_secs_f64(1.5));
    let why = call(app, json!({"subclip": s.id.as_str(), "from": 1.7})).unwrap_err();
    assert!(why.contains("after its start"), "{why}");
    assert!(call(app, json!({"name": "x"})).unwrap_err().contains("missing"));
}
