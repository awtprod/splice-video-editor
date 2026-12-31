//! The keyframe easing curve editor: a segment's easing written as the reference writes it
//! (`interp`, a custom bezier seeded with the ease in and out handles), a handle dragged on the
//! curve in one edit (`outHandle` on the segment's first key, nothing else), the engine
//! interpolating exactly the curve drawn, and speed keys eased through the speed ramp.

mod common;

use egui::{Event, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_model::edit::curves::{self, Point};
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::ClipKind;
use splice_model::{ClipId, FrameRate, Time};

fn rate() -> FrameRate {
    FrameRate::new(24000, 1001).unwrap()
}

/// A clip whose opacity goes from 100 % at its start to 0 % a second in.
fn faded(app: &mut SpliceApp, media: &std::path::Path) -> ClipId {
    app.run(Command::NewProject { name: "Ease".into(), width: 1280, height: 720, rate: rate() }).unwrap();
    app.run(Command::Import(vec![media.to_path_buf()])).unwrap();
    common::wait_probes(app);
    let id = common::media_id(app, media);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let clip = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).map(|c| c.id.clone()).unwrap();
    app.run(Command::Key { clip: clip.clone(), prop: "opacity", edit: splice_app::commands::KeyEdit::Animate(true) })
        .unwrap();
    app.run(Command::Seek(rate().frames(24))).unwrap();
    app.run(Command::Key { clip: clip.clone(), prop: "opacity", edit: splice_app::commands::KeyEdit::Value(0.0) })
        .unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Effects);
    clip
}

fn keys(h: &Harness<'_, SpliceApp>, clip: &ClipId, name: &str) -> Vec<Point> {
    let c = h.state().doc.project().clip(clip).cloned().unwrap();
    curves::ordered(&c.keyframes.as_ref().unwrap()[name].iter().map(Point::of).collect::<Vec<_>>())
}

fn steps(h: &mut Harness<'_, SpliceApp>, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

fn drag(h: &mut Harness<'_, SpliceApp>, from: Pos2, to: Pos2) {
    let m = Modifiers::NONE;
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: m });
    h.step();
    for i in 1..=8 {
        h.event(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
    h.event(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: m });
    steps(h, 2);
}

#[test]
fn a_custom_bezier_is_seeded_dragged_in_one_edit_and_the_engine_follows_the_curve_drawn() {
    let dir = common::scratch("easing-bezier");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = faded(&mut app, &m.prores);
    let mut h = common::gui::harness(app, None, [1600.0, 1200.0]);
    steps(&mut h, 3);
    h.get_all_by_label_contains("Keyframe easing").next().expect("the group").click();
    steps(&mut h, 4);
    // The opacity's one segment: linear, no handles to drag.
    assert!(h.query_by_label("Property").is_some(), "the property chooser");
    assert_eq!(h.state().effects.easing_key.as_deref().unwrap_or("opacity"), "opacity");
    assert!(h.query_by_label("Choose Custom bezier to drag the handles.").is_some());
    let before = keys(&h, &clip, "opacity");
    // Custom bezier: `interp` on the first key, the ease in and out handles seeded (the outgoing
    // on the first key, the incoming on the second), one edit.
    let depth = h.state().doc.editor.undo_depth();
    h.get_by_label("Easing").click();
    steps(&mut h, 2);
    h.get_by_label("Custom bezier").click();
    steps(&mut h, 3);
    let k = keys(&h, &clip, "opacity");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one edit");
    assert_eq!(k[0].interp.as_deref(), Some("bezier"));
    assert_eq!(k[0].out_handle, Some([0.42, 0.0]));
    assert_eq!(k[1].in_handle, Some([0.58, 1.0]));
    assert_eq!(
        (k[0].in_handle, k[1].out_handle, k[1].interp.clone()),
        (before[0].in_handle, before[1].out_handle, before[1].interp.clone())
    );
    assert_eq!(
        (k[0].time, k[0].value, k[1].time, k[1].value),
        (before[0].time, before[0].value, before[1].time, before[1].value)
    );
    common::gui::shoot(&mut h, "ease-01-bezier");
    // The outgoing handle dragged to (0.2, 0.9) of the curve's square: one edit, only it moves.
    let square = h.state().effects.easing_square.expect("the curve drawn");
    let out = h.state().effects.easing_handles.iter().find(|(o, _)| *o).expect("the outgoing handle").1;
    let to = Pos2::new(square.min.x + 0.2 * square.width(), square.max.y - 0.9 * square.height());
    let depth = h.state().doc.editor.undo_depth();
    drag(&mut h, out, to);
    let k = keys(&h, &clip, "opacity");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "a drag is one edit");
    let [x, y] = k[0].out_handle.expect("the outgoing handle");
    assert!((x - 0.2).abs() <= 0.01 && (y - 0.9).abs() <= 0.01, "dragged to ({x}, {y})");
    assert_eq!(k[1].in_handle, Some([0.58, 1.0]), "the other handle stays");
    common::gui::shoot(&mut h, "ease-02-dragged");
    // The engine's opacity at each frame of the segment is the curve the editor draws.
    let p = h.state().doc.project().clone();
    let mut worst = 0.0f64;
    for f in 0..=24 {
        let plan = splice_engine::plan_frame(&p, f, splice_engine::Strictness::Monitor).unwrap();
        let layer = plan.layers().find(|l| l.clip == clip).unwrap();
        let u = rate().frames(f).as_secs_f64() / k[1].time;
        let drawn = (k[0].value + (k[1].value - k[0].value) * curves::segment_progress(&k[0], &k[1], u)) / 100.0;
        worst = worst.max((layer.opacity - drawn).abs());
    }
    println!("engine against the curve drawn: worst {worst:e}");
    assert!(worst < 1e-9, "the engine's opacity is off the drawn curve by {worst}");
}

#[test]
fn easing_a_speed_key_goes_through_the_speed_ramp() {
    let dir = common::scratch("easing-speed");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = faded(&mut app, &m.prores);
    let c = app.doc.project().clip(&clip).cloned().unwrap();
    let span = c.duration.as_secs_f64();
    let keys0 = splice_model::edit::ramp::preset_ramp("speedUp", span).unwrap();
    app.run(Command::SetRamp(clip.clone(), Some(keys0))).unwrap();
    let ramped = app.doc.project().clip(&clip).cloned().unwrap().duration;
    let mut h = common::gui::harness(app, None, [1600.0, 1200.0]);
    steps(&mut h, 3);
    h.get_all_by_label_contains("Keyframe easing").next().expect("the group").click();
    steps(&mut h, 4);
    h.get_by_label("Property").click();
    steps(&mut h, 2);
    h.get_by_label("Speed").click();
    steps(&mut h, 3);
    // Its first segment eases in; made linear, the ramp plays the same source faster: shorter.
    h.get_by_label("Easing").click();
    steps(&mut h, 2);
    h.get_by_label("Linear").click();
    steps(&mut h, 3);
    let c = h.state().doc.project().clip(&clip).cloned().unwrap();
    let k = keys(&h, &clip, "speed");
    assert_eq!(k[0].interp.as_deref(), Some("linear"));
    println!("ramped {:.3} s, linear {:.3} s", ramped.as_secs_f64(), c.duration.as_secs_f64());
    assert!(c.duration < ramped, "the length follows the speed keys");
    let plays = curves::ramp_source(&k, c.duration.as_secs_f64());
    assert!((plays - span).abs() < 0.05, "the source span kept: {plays} of {span}");
}

#[test]
fn an_easing_edit_never_moves_a_key_off_its_exact_time() {
    // The second key a tick past frame 24 (a valid time): choosing Custom bezier once rebuilt
    // every key through the frame snap and moved it onto the frame.
    let dir = common::scratch("easing-times");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = faded(&mut app, &m.prores);
    let mut p = app.doc.project().to_project();
    let i = p.clips.position(&clip).unwrap();
    {
        let mut c = p.clips.make_mut(i);
        let k = c.keyframes.as_mut().unwrap().get_mut("opacity").unwrap();
        k[1].time = rate().frames(24) + Time::TICK;
    }
    app.doc.editor.replace_current(splice_model::ValidProject::check(p).unwrap());
    let exact = |app: &SpliceApp| {
        app.doc.project().clip(&clip).unwrap().keyframes.as_ref().unwrap()["opacity"]
            .iter()
            .map(|k| k.time)
            .collect::<Vec<_>>()
    };
    let before = exact(&app);
    assert_eq!(before[1], rate().frames(24) + Time::TICK);
    let mut h = common::gui::harness(app, None, [1600.0, 1200.0]);
    steps(&mut h, 3);
    h.get_all_by_label_contains("Keyframe easing").next().expect("the group").click();
    steps(&mut h, 4);
    h.get_by_label("Easing").click();
    steps(&mut h, 2);
    h.get_by_label("Custom bezier").click();
    steps(&mut h, 3);
    assert_eq!(keys(&h, &clip, "opacity")[0].interp.as_deref(), Some("bezier"));
    assert_eq!(exact(h.state()), before, "an easing edit moved a key");
    // And a handle drag.
    let square = h.state().effects.easing_square.expect("the curve drawn");
    let out = h.state().effects.easing_handles.iter().find(|(o, _)| *o).unwrap().1;
    drag(&mut h, out, Pos2::new(square.min.x + 0.3 * square.width(), square.max.y - 0.6 * square.height()));
    assert_eq!(exact(h.state()), before, "a handle drag moved a key");
}
