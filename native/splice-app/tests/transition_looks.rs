//! The looks of a transition in the interface: push, slide, direction, a soft edge and a dip's
//! colour, from the inspector and the menu, each one undo step.

mod common;

use common::gui::{gpu_app, harness, press, shoot, type_text};
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;
use splice_app::commands::{Command, SelectMode, SoundTarget};
use splice_app::transitions::{self, TransitionEdit};
use splice_model::FrameRate;
use splice_model::edit::Edge;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::{Clip, ClipKind, Transition};
use splice_model::transition::TransitionStyle;

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Two shots cut together with half a second of unused footage on both sides of each.
fn cut(name: &str) -> Option<Harness<'static, SpliceApp>> {
    let rate = FrameRate::new(24000, 1001).unwrap();
    let dir = common::scratch(name);
    let m = common::media(&dir);
    let (mut app, rs) = gpu_app(&dir)?;
    app.run(Command::NewProject { name: "Cut".into(), width: 1280, height: 720, rate }).unwrap();
    app.run(Command::Import(vec![m.prores.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &m.prores);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::SetTargets { picture: Some(1), sound: SoundTarget::Track(1) }).unwrap();
    app.run(Command::SourceMark(Edge::Start, Some(rate.frames(12)))).unwrap();
    app.run(Command::SourceMark(Edge::End, Some(rate.frames(36)))).unwrap();
    for _ in 0..2 {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    app.run(Command::Select(Vec::new(), SelectMode::Replace)).unwrap();
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    h.step();
    let at = second(&h).start;
    h.state_mut().run(Command::Seek(at)).unwrap();
    h.step();
    Some(h)
}

fn second(h: &Harness<'_, SpliceApp>) -> Clip {
    let p = h.state().doc.project();
    p.clips.iter().filter(|c| c.kind == ClipKind::Video).max_by_key(|c| c.start).map(|c| (**c).clone()).unwrap()
}

fn name(h: &Harness<'_, SpliceApp>) -> String {
    transitions::shown(h.state().doc.project(), &second(h)).unwrap().name()
}

fn choose(h: &mut Harness<'_, SpliceApp>, list: &str, item: &str) {
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, list).click();
    h.step();
    h.step();
    h.get_all_by_label(item).last().expect("the entry").click();
    h.step();
    h.step();
}

#[test]
fn the_inspector_makes_every_look_in_one_step_each() {
    let _serial = serial();
    let Some(mut h) = cut("look-inspector") else { return };
    press(&mut h, Modifiers::COMMAND, Key::D);
    let id = second(&h).id;
    h.state_mut().run(Command::SelectTransition(Some(id.clone()))).unwrap();
    h.step();
    let depth = |h: &Harness<'_, SpliceApp>| h.state().doc.editor.undo_depth();
    for (list, item, now) in [
        ("Type", "Wipe", "Wipe left to right"),
        ("Direction", "Upwards", "Wipe bottom to top"),
        ("Type", "Push", "Push upwards"),
        ("Direction", "To the left", "Push to the left"),
        ("Type", "Slide", "Slide to the left"),
        ("Type", "Dip to white", "Dip to white"),
        ("Type", "Dip to a colour", "Dip to colour #c03030"),
        ("Type", "Dip to black", "Dip to black"),
        ("Type", "Wipe", "Wipe left to right"),
    ] {
        let d = depth(&h);
        choose(&mut h, list, item);
        assert_eq!((name(&h).as_str(), depth(&h)), (now, d + 1), "{list}: {item}");
        assert!(h.state().joins.note.is_none());
    }
    // A width is typed; a push has none to type.
    let d = depth(&h);
    h.get_by_label("Soft edge").click();
    h.step();
    h.step();
    press(&mut h, Modifiers::COMMAND, Key::A);
    type_text(&mut h, "25");
    press(&mut h, Modifiers::NONE, Key::Enter);
    h.step();
    assert_eq!((second(&h).transition_style.unwrap().softness, depth(&h)), (Some(25.0), d + 1));
    shoot(&mut h, "look-01-soft-wipe");
    choose(&mut h, "Type", "Push");
    assert!(h.query_by_label("Soft edge").is_none());
    assert_eq!(second(&h).transition_style.unwrap().softness, None);
    // The length and the alignment leave the look; removing the transition takes it.
    let look = second(&h).transition_style;
    for e in [TransitionEdit::Length(12), TransitionEdit::Align("start"), TransitionEdit::Span(3, 9)] {
        h.state_mut().run(Command::EditTransition(id.clone(), e)).unwrap();
        assert_eq!(second(&h).transition_style, look);
    }
    h.state_mut().run(Command::EditTransition(id, TransitionEdit::Remove)).unwrap();
    assert_eq!((second(&h).transition_style, second(&h).transition), (None, Some(Transition::None)));
    h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    assert_eq!(second(&h).transition_style, look);
}

#[test]
fn the_menu_adds_every_look_and_a_wrong_one_is_refused() {
    let _serial = serial();
    let Some(mut h) = cut("look-menu") else { return };
    let id = second(&h).id;
    let items = |h: &Harness<'_, SpliceApp>| transitions::menu_items(h.state().doc.project(), &id, Edge::Start);
    let labels: Vec<String> = items(&h).iter().map(|i| i.label.clone()).collect();
    assert_eq!(labels, ["Cross dissolve", "Wipe left to right", "Push", "Slide", "Dip to black", "Dip to white"]);
    for n in 0..labels.len() {
        // From no transition, and from the one before it.
        for from_none in [true, false] {
            let first = match from_none {
                true if second(&h).transition == Some(Transition::None) || second(&h).transition.is_none() => None,
                true => Some(Command::EditTransition(id.clone(), TransitionEdit::Remove)),
                false => Some(items(&h)[(n + 1) % labels.len()].command.clone()),
            };
            first.into_iter().for_each(|c| h.state_mut().run(c).unwrap());
            let (d, command) = (h.state().doc.editor.undo_depth(), items(&h)[n].command.clone());
            h.state_mut().run(command).unwrap();
            assert_eq!(h.state().doc.editor.undo_depth(), d + 1, "{}: one step", labels[n]);
            let on: Vec<usize> = (0..labels.len()).filter(|i| items(&h)[*i].current).collect();
            assert_eq!(on, [n], "{}", labels[n]);
            assert_eq!(second(&h).transition_duration, Some(h.state().doc.project().frame_rate.frames(24)));
        }
    }
    // The colour of a dip, as a script gives it, and what no file would take.
    let set = |h: &mut Harness<'_, SpliceApp>, s: TransitionStyle| {
        h.state_mut().run(Command::EditTransition(id.clone(), TransitionEdit::Style(Transition::Fade, s)))
    };
    set(&mut h, TransitionStyle { color: Some("#204060".into()), ..Default::default() }).unwrap();
    assert_eq!(name(&h), "Dip to colour #204060");
    let e = set(&mut h, TransitionStyle { color: Some("blue".into()), ..Default::default() }).unwrap_err();
    assert!(e.contains("#rrggbb"), "{e}");
    let e = set(&mut h, TransitionStyle { softness: Some(900.0), ..Default::default() }).unwrap_err();
    assert!(e.contains("0 to 100"), "{e}");
    assert_eq!(name(&h), "Dip to colour #204060");
    h.step();
    shoot(&mut h, "look-02-dip-colour");
}
