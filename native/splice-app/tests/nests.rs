//! Nested sequences through scripted interface sessions on the software GPU: the selection
//! nested from the Edit menu's Nest… dialog (one edit, a picture and a linked sound clip in its
//! place, the same picture on the monitor), stepped into by double-clicking its clip and from
//! the bins, edited inside with its own undo history, saved while open (the whole project
//! written), stepped out of with Back or a breadcrumb level (one edit around it, undone and
//! redone), and the depth limit.

mod common;

use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, shoot};
use egui::{Event, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_model::edit::nest;
use splice_model::edit::ops::PlaceMode;
use splice_model::edit::project_ops::ClipLook;
use splice_model::schema::{ClipKind, TrackRef};
use splice_model::{ClipId, FrameRate, MediaId, Time};

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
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

fn monitor(h: &Harness<'_, SpliceApp>) -> (u32, u32, Vec<u8>) {
    let gpu = h.state().gpu.clone().unwrap();
    h.state().program.view.read_display(&gpu).unwrap()
}

/// How far apart two monitor pictures of one size are: the mean difference in display codes, and
/// the share of values more than 6 codes apart.
fn compare(a: &(u32, u32, Vec<u8>), b: &(u32, u32, Vec<u8>)) -> (f64, f64) {
    assert_eq!((a.0, a.1), (b.0, b.1));
    let d: Vec<u8> = a.2.iter().zip(&b.2).map(|(x, y)| x.abs_diff(*y)).collect();
    let mean = d.iter().map(|v| f64::from(*v)).sum::<f64>() / d.len() as f64;
    (mean, d.iter().filter(|v| **v > 6).count() as f64 / d.len() as f64)
}

fn mean(a: &(u32, u32, Vec<u8>)) -> f64 {
    a.2.chunks(4).map(|p| f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])).sum::<f64>() / (a.2.len() / 4) as f64
}

fn nests(app: &SpliceApp) -> Vec<MediaId> {
    app.doc.project().media.iter().filter(|m| nest::is_nest(m)).map(|m| m.id.clone()).collect()
}

/// A double-click at `at`.
fn double_click(h: &mut Harness<'_, SpliceApp>, at: Pos2) {
    // The harness gives the press and the release a frame each (a quarter second): the clicks
    // are half a second apart, so the double-click window is widened to match.
    h.ctx.options_mut(|o| o.input_options.max_double_click_delay = 1.0);
    h.event(Event::PointerMoved(at));
    h.step();
    for _ in 0..2 {
        h.event(Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        });
        h.event(Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        });
        h.step();
    }
    h.step();
    h.step();
}

/// The centre of clip `id` on the timeline.
fn clip_at(h: &mut Harness<'_, SpliceApp>, id: &ClipId) -> Pos2 {
    let p = h.state().doc.project().clone();
    let c = p.clip(id).cloned().unwrap();
    let rows = splice_app::timeline::rows(&p);
    let tops = h.state().timeline.row_tops(&rows);
    let row = rows.iter().position(|l| *l == c.track).expect("its track shows");
    let tl = h.state().timeline.rect;
    let mid = Time::from_secs_f64(c.start.as_secs_f64() + c.duration.as_secs_f64() / 2.0).unwrap();
    Pos2::new(tl.min.x + h.state().timeline.x_of(mid), tl.min.y + tops[row] + 10.0)
}

#[test]
fn a_selection_is_nested_stepped_into_edited_saved_and_stepped_out_of() {
    let _serial = serial();
    let dir = common::scratch("nests");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.prefs.snapping = false;
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Show".into(), width: 1280, height: 720, rate }).unwrap();
    // Two clips: the camera with its sound, then the bars.
    app.run(Command::Import(vec![m.prores.clone(), m.h264.clone()])).unwrap();
    common::wait_probes(&mut app);
    for f in [&m.prores, &m.h264] {
        let id = common::media_id(&app, f);
        app.run(Command::OpenSource(id)).unwrap();
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    let path = dir.join("show.splice");
    app.run(Command::SaveAs(path.clone())).unwrap();
    common::settle(&mut app);
    app.run(Command::Seek(Time::from_secs(1))).unwrap();
    let before: Vec<ClipId> = app.doc.project().clips.iter().map(|c| c.id.clone()).collect();
    assert_eq!(before.len(), 3, "camera picture and sound, bars");
    app.run(Command::Select(before.clone(), SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Bins);
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    {
        let s = h.state_mut();
        s.timeline.pps = 120.0;
        s.timeline.left = 0.0;
        s.timeline.top = 0.0;
    }
    settle(&mut h);
    let picture = monitor(&h);
    let depth = h.state().doc.editor.undo_depth();
    // Edit → Nest…: named in its dialog.
    h.get_by_label("Edit").click();
    h.step();
    h.step();
    h.get_all_by_label_contains("Nest…").next().expect("the menu item").click();
    for _ in 0..3 {
        h.step();
    }
    assert!(h.query_by_label_contains("Nest selected clips").is_some(), "the dialog");
    h.get_by_label("Create nest").click();
    for _ in 0..3 {
        h.step();
    }
    assert!(h.query_by_label_contains("Nest selected clips").is_none(), "the dialog closed");
    let made = nests(h.state());
    assert_eq!(made.len(), 1, "one nest");
    let item = h.state().doc.project().media.iter().find(|x| x.id == made[0]).cloned().unwrap();
    assert_eq!(item.name, "Nested Sequence 1");
    assert_eq!(item.nested_project.as_ref().unwrap().clips.len(), 3, "the three clips inside");
    let p = h.state().doc.project().clone();
    assert!(before.iter().all(|id| p.clip(id).is_none()), "the clips went into it");
    let outer: Vec<_> = p.clips.iter().filter(|c| c.media_id.as_ref() == Some(&made[0])).cloned().collect();
    assert_eq!(outer.len(), 2, "a picture and a sound clip");
    assert_eq!(outer[0].track, TrackRef::video(1).unwrap());
    assert_eq!(outer[1].track, TrackRef::audio(1).unwrap());
    assert!(outer[0].link_group.is_some() && outer[0].link_group == outer[1].link_group, "linked");
    assert_eq!(outer[0].start, Time::ZERO);
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one edit");
    assert!(h.state().selection.contains(&outer[0].id), "the nest selected");
    settle(&mut h);
    let nested = monitor(&h);
    // The same picture: the nest is drawn at the sequence's size and then scaled to the monitor
    // (the camera is 1080p), so the test pattern's sharp edges differ a little; nothing else.
    let (mean_d, over) = compare(&picture, &nested);
    println!("the monitor before and after nesting: mean {mean_d:.3} codes, {over:.4} of values over 6");
    assert!(mean_d < 1.0 && over < 0.03, "the nest shows the same picture: mean {mean_d}, over 6 {over}");
    shoot(&mut h, "nest-01-made");
    // Stepped into by double-clicking its clip: its own sequence and history, the breadcrumb.
    let outside = h.state().doc.project().clone();
    let left_at = h.state().doc.editor.time;
    let at = clip_at(&mut h, &outer[0].id);
    double_click(&mut h, at);
    assert_eq!(h.state().doc.nests.len(), 1, "stepped in");
    assert_eq!(h.state().doc.project().name, "Nested Sequence 1");
    assert_eq!(h.state().doc.project().clips.len(), 3);
    assert_eq!(h.state().doc.editor.undo_depth(), 0, "its own history");
    assert!(h.query_by_label("Back").is_some() && h.query_by_label_contains("Depth 1/4").is_some(), "the breadcrumb");
    assert_eq!(h.state().doc.root_project(), outside, "the whole project is unchanged by stepping in");
    // An edit inside: the camera at half opacity. The monitor shows the nest's sequence.
    let cam = h.state().doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).unwrap().id.clone();
    h.state_mut().run(Command::SetLook(cam.clone(), ClipLook { opacity: Some(50.0), ..Default::default() })).unwrap();
    h.state_mut().run(Command::Seek(Time::from_secs(1))).unwrap();
    settle(&mut h);
    let inside = monitor(&h);
    println!("brightness: outside {:.1}, inside after the edit {:.1}", mean(&nested), mean(&inside));
    assert!(mean(&inside) < mean(&nested) * 0.7, "half opacity shows");
    assert!(h.state().doc.dirty(), "the project has unsaved work");
    shoot(&mut h, "nest-02-inside");
    // Saved while inside: the whole project, the edit in its nest.
    h.state_mut().run(Command::Save).unwrap();
    common::settle(h.state_mut());
    assert!(!h.state().doc.dirty(), "saved");
    assert_eq!(h.state().doc.nests.len(), 1, "still inside");
    let mut again = common::app(&dir);
    again.run(Command::Open(path.clone())).unwrap();
    let saved = again.doc.project().clone();
    assert_eq!(saved.name, "Show", "the main sequence was written");
    let inner = saved.media.iter().find(|x| x.id == made[0]).and_then(|x| x.nested_project.clone()).unwrap();
    assert_eq!(inner.clips.iter().find(|c| c.id == cam).unwrap().opacity, Some(50.0), "with the nest's edit");
    // Back: the main sequence as it was left, the nest written back as one edit there.
    h.get_by_label("Back").click();
    h.step();
    h.step();
    assert!(h.state().doc.nests.is_empty(), "stepped out");
    assert_eq!(h.state().doc.project().name, "Show");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 2, "the write-back is one edit");
    assert_eq!(h.state().doc.editor.time, left_at, "the playhead where it was left");
    assert!(!h.state().doc.dirty(), "the saved state");
    settle(&mut h);
    let back = monitor(&h);
    let (mean_d, over) = compare(&back, &inside);
    assert!(mean_d < 1.0 && over < 0.03, "the edit shows from outside: mean {mean_d}, over 6 {over}");
    shoot(&mut h, "nest-03-back");
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    let undone =
        h.state().doc.project().media.iter().find(|x| x.id == made[0]).and_then(|x| x.nested_project.clone()).unwrap();
    assert_eq!(undone.clips.iter().find(|c| c.id == cam).unwrap().opacity, None, "undone");
    h.state_mut().run(Command::Action(Action::Redo)).unwrap();
    // Stepped into from the bins (double-click its item), out by the breadcrumb's first level.
    h.state_mut().show_tab(Tab::Bins);
    h.step();
    let bins = h.state().panel_rects[&Tab::Bins];
    let row = h
        .get_all_by_label_contains("Nested Sequence 1")
        .map(|n| n.rect().center())
        .find(|c| bins.contains(*c))
        .expect("its row in the bins");
    double_click(&mut h, row);
    assert_eq!(h.state().doc.nests.len(), 1, "stepped in from the bins");
    let depth_inside = h.state().doc.editor.undo_depth();
    h.get_by_label("Show").click();
    h.step();
    h.step();
    assert!(h.state().doc.nests.is_empty(), "stepped out to the main sequence");
    assert_eq!(depth_inside, 0);
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 2, "nothing changed inside: no edit");
}

#[test]
fn nests_go_four_levels_deep_and_no_deeper() {
    let _serial = serial();
    let dir = common::scratch("nests-deep");
    let mut app = common::app(&dir);
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Deep".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    for level in 1..=4 {
        app.run(Command::Nest(String::new())).unwrap();
        assert_eq!(nest::subtree_depth(&app.doc.project().to_project()), level, "level {level}");
    }
    let e = app.run(Command::Nest(String::new())).unwrap_err();
    assert!(e.contains("Maximum nesting depth is 4"), "refused: {e}");
    // Inside three of them, a nest of what is there would be the fifth level.
    for _ in 0..3 {
        let id = app.doc.project().clips.first().and_then(|c| c.media_id.clone()).unwrap();
        app.run(Command::EnterNest(id)).unwrap();
    }
    assert_eq!(app.doc.nests.len(), 3);
    let first = app.doc.project().clips.first().map(|c| c.id.clone()).unwrap();
    app.run(Command::Select(vec![first], SelectMode::Replace)).unwrap();
    assert!(app.run(Command::Nest(String::new())).unwrap_err().contains("Maximum nesting depth"));
    app.run(Command::ExitNest(0)).unwrap();
    assert!(app.doc.nests.is_empty());
    assert!(!app.doc.dirty() || app.doc.path.is_none());
}
