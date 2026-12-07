//! Adjustment clips: made from the Edit menu, the shortcut and a drag from the bins (each one
//! edit, above what it overlaps or on the track it is dropped on), and an adjustment clip's
//! masks as power windows on the program monitor (its grade inside, the picture outside, its
//! handles in the frame).

mod common;

use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, shoot};
use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::effects::Handle;
use splice_app::program::Drawn;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::{ClipKind, TrackRef};
use splice_model::{ClipId, FrameRate, Time};

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A 720p sequence with `media` once on V1 from the start, the playhead at the start.
fn one_clip(app: &mut SpliceApp, media: &std::path::Path) -> ClipId {
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Adjust".into(), width: 1280, height: 720, rate }).unwrap();
    app.run(Command::Import(vec![media.to_path_buf()])).unwrap();
    common::wait_probes(app);
    let id = common::media_id(app, media);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).map(|c| c.id.clone()).unwrap()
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
    h.step();
    h.step();
}

/// The adjustment clips, in the order made.
fn adjustments(app: &SpliceApp) -> Vec<(ClipId, TrackRef, Time)> {
    let p = app.doc.project();
    p.clips
        .iter()
        .filter(|c| p.media_of(c).is_some_and(|m| m.adjustment == Some(true)))
        .map(|c| (c.id.clone(), c.track, c.start))
        .collect()
}

#[test]
fn an_adjustment_clip_is_made_from_the_menu_the_shortcut_and_a_drag_each_one_edit() {
    let _serial = serial();
    let dir = common::scratch("adjust-make");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    app.prefs.snapping = false;
    let _clip = one_clip(&mut app, &m.prores);
    let mut h = harness(app, None, [1600.0, 1000.0]);
    for _ in 0..4 {
        h.step();
    }
    let depth = h.state().doc.editor.undo_depth();
    // The Edit menu: above the clip on V1, at the playhead, selected.
    h.get_by_label("Edit").click();
    h.step();
    h.step();
    h.get_all_by_label_contains("New adjustment clip").next().expect("the menu item").click();
    for _ in 0..3 {
        h.step();
    }
    let made = adjustments(h.state());
    assert_eq!(made.len(), 1, "one from the menu");
    assert_eq!(made[0].1, TrackRef::video(2).unwrap(), "above the clip it overlaps");
    assert_eq!(made[0].2, Time::ZERO, "at the playhead");
    assert_eq!(h.state().selection.iter().cloned().collect::<Vec<_>>(), vec![made[0].0.clone()], "selected");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one edit");
    let c = h.state().doc.project().clip(&made[0].0).cloned().unwrap();
    assert!((c.duration.as_secs_f64() - 5.0).abs() < 0.05, "five seconds: {:?}", c.duration);
    // The shortcut: above both.
    press(&mut h, Modifiers::CTRL | Modifiers::ALT, Key::A);
    let made = adjustments(h.state());
    assert_eq!(made.len(), 2, "one from the shortcut");
    assert_eq!(made[1].1, TrackRef::video(3).unwrap());
    // Dragged from the bins onto V4 at one second.
    {
        let s = h.state_mut();
        s.timeline.pps = 60.0;
        s.timeline.left = 0.0;
        s.timeline.top = 0.0;
    }
    h.step();
    let from = h.get_by_role_and_label(egui::accesskit::Role::Button, "Adjustment clip").rect().center();
    let p = h.state().doc.project().clone();
    let rows = splice_app::timeline::rows(&p);
    let tops = h.state().timeline.row_tops(&rows);
    let v4 = rows.iter().position(|l| *l == TrackRef::video(4).unwrap()).expect("V4 shows");
    let tl = h.state().timeline.rect;
    let to = Pos2::new(tl.min.x + h.state().timeline.x_of(Time::from_secs(1)), tl.min.y + tops[v4] + 10.0);
    drag(&mut h, from, to);
    let made = adjustments(h.state());
    assert_eq!(made.len(), 3, "one from the drag");
    assert_eq!(made[2].1, TrackRef::video(4).unwrap(), "on the track it was dropped on");
    assert!((made[2].2.as_secs_f64() - 1.0).abs() < 0.05, "at the drop time: {:?}", made[2].2);
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 3, "one edit each");
    // Its media item has no file, and is not offline for that.
    assert!(h.query_by_label_contains("(offline)").is_none(), "an adjustment clip's media is not offline");
    shoot(&mut h, "adj-01-made");
    for _ in 0..3 {
        h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    }
    assert!(adjustments(h.state()).is_empty(), "each undone");
    assert_eq!(h.state().doc.project().media.len(), 1, "its media item goes with it");
}

/// Waits until the paused program monitor shows the playhead's frame of the current project.
fn settle(h: &mut Harness<'_, SpliceApp>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        h.step();
        let a = h.state();
        if a.program.last != Drawn::Waiting && a.program.renderer.shown() == Some((a.doc.editor.time, false)) {
            h.step();
            h.step();
            if h.state().program.last != Drawn::Waiting {
                return;
            }
        }
        assert!(Instant::now() < deadline, "the program monitor did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The monitor's display codes at frame fractions `(u, v)`.
fn at(h: &Harness<'_, SpliceApp>, u: f32, v: f32) -> [u8; 3] {
    let gpu = h.state().gpu.clone().unwrap();
    let (w, hh, px) = h.state().program.view.read_display(&gpu).unwrap();
    let (x, y) = (((u * w as f32) as u32).min(w - 1), ((v * hh as f32) as u32).min(hh - 1));
    let i = ((y * w + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2]]
}

fn grey(c: [u8; 3]) -> bool {
    c.iter().max().unwrap() - c.iter().min().unwrap() <= 6
}

#[test]
fn an_adjustment_clip_s_mask_windows_its_grade_on_the_monitor_and_its_handles_are_in_the_frame() {
    let _serial = serial();
    let dir = common::scratch("adjust-mask");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let _clip = one_clip(&mut app, &m.h264);
    // A grade that greys the picture, scaled and moved (its masks stay in the frame).
    app.run(Command::NewAdjustment { lane: None, at: Time::ZERO }).unwrap();
    let adj = adjustments(&app)[0].0.clone();
    let grey_grade = splice_model::schema::ClipColor { saturation: Some(0.0), ..Default::default() };
    app.run(Command::SetColour(adj.clone(), Some(Box::new(grey_grade)))).unwrap();
    app.run(Command::Select(vec![adj.clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Effects);
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    // Graded everywhere: the SMPTE bars' green (u 0.5) and blue (u 0.82) are grey.
    assert!(
        grey(at(&h, 0.5, 0.3)) && grey(at(&h, 0.82, 0.3)),
        "graded: {:?} {:?}",
        at(&h, 0.5, 0.3),
        at(&h, 0.82, 0.3)
    );
    // A rectangle mask from the panel: half the frame, centred. Green inside is grey, blue
    // outside keeps its colour.
    h.get_all_by_label_contains("Masks").next().expect("the masks group").click();
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label("+ Rectangle").click();
    h.step();
    h.step();
    settle(&mut h);
    let (inside, outside) = (at(&h, 0.5, 0.3), at(&h, 0.82, 0.3));
    println!("window: inside {inside:?}, outside {outside:?}");
    assert!(grey(inside), "graded inside the window: {inside:?}");
    assert!(!grey(outside) && outside[2] > 120, "the picture outside it: {outside:?}");
    shoot(&mut h, "adj-02-window");
    // Its corner handle is at the frame's three quarters, and dragging it in to 60 % of the
    // frame leaves the magenta bar (u 0.71) outside.
    let rect = h.state().program_rect.unwrap();
    let corner = h
        .state_mut()
        .mask_handles()
        .expect("the window's handles")
        .into_iter()
        .find(|(k, _)| *k == Handle::Size(1.0, 1.0))
        .unwrap()
        .1;
    let want = Pos2::new(rect.min.x + 0.75 * rect.width(), rect.min.y + 0.75 * rect.height());
    assert!(corner.distance(want) <= 2.0, "the handle at {corner:?}, the frame's corner of the window at {want:?}");
    let depth = h.state().doc.editor.undo_depth();
    let to = Pos2::new(rect.min.x + 0.65 * rect.width(), corner.y);
    drag(&mut h, corner, to);
    settle(&mut h);
    let c = h.state().doc.project().clip(&adj).cloned().unwrap();
    let width = c.effects.as_ref().and_then(|e| e.masks.as_ref()).map(|m| m[0].width.unwrap_or(50.0)).unwrap();
    assert!((width - 30.0).abs() <= 1.0, "dragged to 30 % wide: {width}");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one edit");
    let magenta = at(&h, 0.71, 0.3);
    assert!(!grey(magenta), "outside the narrower window: {magenta:?}");
    assert!(grey(at(&h, 0.5, 0.3)), "still graded inside");
    shoot(&mut h, "adj-03-window-dragged");
}
