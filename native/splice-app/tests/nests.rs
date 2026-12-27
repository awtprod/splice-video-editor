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
    assert_eq!(h.state().doc.root_project().unwrap(), outside, "the whole project is unchanged by stepping in");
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

/// The ancestor's sequence id (`nest-id-5`) is what deriving one from the next media id (`id-5`)
/// would give: a nest made inside it must get ids of its own, and the edit must save.
#[test]
fn a_nest_made_inside_a_nest_never_reuses_an_id_of_the_project_and_its_edit_saves() {
    let _serial = serial();
    let dir = common::scratch("nests-ids");
    let path = dir.join("collision.splice");
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/sequence-id-collision.splice"), &path).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(path.clone())).unwrap();
    app.run(Command::EnterNest(MediaId::from("id-3".to_string()))).unwrap();
    app.run(Command::Select(vec![ClipId::from("id-2".to_string())], SelectMode::Replace)).unwrap();
    app.run(Command::Nest("INNER EDIT".into())).unwrap();
    // Every id in the whole project is still unique.
    let root = app.doc.root_project().expect("the open nest writes back");
    let mut seen = std::collections::HashSet::new();
    fn walk(p: &splice_model::schema::Project, seen: &mut std::collections::HashSet<String>) {
        for m in &p.media {
            assert!(seen.insert(m.id.as_str().to_string()), "media id {} twice", m.id.as_str());
            if let Some(s) = m.nested_sequence.as_ref().and_then(|v| v.as_str()) {
                assert!(seen.insert(s.to_string()), "sequence id {s} twice");
            }
            if let Some(n) = m.nested_project.as_deref() {
                walk(n, seen);
            }
        }
        for c in p.clips.iter() {
            assert!(seen.insert(c.id.as_str().to_string()), "clip id {} twice", c.id.as_str());
        }
    }
    walk(&root.to_project(), &mut seen);
    assert!(app.doc.dirty(), "the edit is unsaved");
    app.run(Command::Save).unwrap();
    common::settle(&mut app);
    assert!(!app.doc.dirty(), "saved");
    let mut again = common::app(&dir);
    again.run(Command::Open(path)).unwrap();
    let text = splice_model::migrate::save_native(&again.doc.project().to_project());
    assert!(text.contains("INNER EDIT"), "the nest made inside was saved");
    // And Back writes it back.
    app.run(Command::ExitNest(0)).unwrap();
    assert!(app.doc.nests.is_empty());
}

/// Work inside a nest that cannot be written back into the project stays unsaved and is never
/// lost: Save, Save As and Back refuse it, say that it is kept in recovery and what to do, and
/// recovery holds every open sequence as it is (the main one, and the open nest as its own
/// entry), offered back intact. Undoing the blocking edit lets it save again.
#[test]
fn work_that_cannot_be_written_back_is_kept_in_recovery_level_by_level() {
    let _serial = serial();
    let dir = common::scratch("nests-unmergeable");
    let path = dir.join("collision.splice");
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/sequence-id-collision.splice"), &path).unwrap();
    let before = std::fs::read(&path).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(path.clone())).unwrap();
    // Unsaved work in the main sequence too (a recovery file identical to the project file is
    // not offered: that state is on disk already).
    app.run(Command::NewTitle { at: Time::from_secs(20) }).unwrap();
    app.run(Command::EnterNest(MediaId::from("id-3".to_string()))).unwrap();
    // A sequence that is valid alone but nests its own ancestor (the same sequence id), as an
    // edit inside the nest.
    let ancestor = app.doc.nests[0].parent.project().media[0].clone();
    let mut child = app.doc.project().to_project();
    child.media.push(ancestor);
    let child = splice_model::ValidProject::check(child).expect("valid on its own");
    app.doc.editor.push_history(app.doc.project().clone());
    app.doc.editor.replace_current(child.clone());
    let main = app.doc.nests[0].parent.project().clone();
    assert!(app.doc.root_project().is_err(), "it does not write back");
    assert!(app.doc.dirty(), "unsaved");
    // Save, Save As and Back refuse, and say where the work is and what to do.
    for e in [
        app.run(Command::Save).unwrap_err(),
        app.run(Command::SaveAs(dir.join("elsewhere").join("x.splice"))).unwrap_err(),
        app.run(Command::SaveAs(dir.join("same.splice"))).unwrap_err(),
        app.run(Command::ExitNest(0)).unwrap_err(),
    ] {
        assert!(e.contains("kept in recovery") && e.contains("Undo the edit"), "the refusal says what to do: {e}");
    }
    assert_eq!(app.doc.nests.len(), 1, "still inside");
    // Back from the nest's breadcrumbs (a queued command): the refusal is an error dialog,
    // word for word what it says above.
    let said = app.run(Command::ExitNest(0)).unwrap_err();
    app.pending.push(Command::ExitNest(0));
    app.run_pending();
    match &app.dialog {
        Some(splice_app::dialogs::Dialog::Error(title, reason)) => {
            assert_eq!(title, "Could not step out of the nested sequence");
            assert_eq!(*reason, said, "the dialog says exactly what the refusal says");
        }
        _ => panic!("Back's refusal is shown in a dialog"),
    }
    app.dialog = None;
    app.errors.clear();
    common::settle(&mut app);
    assert_eq!(std::fs::read(&path).unwrap(), before, "the file keeps what it had");
    assert!(app.doc.dirty(), "still unsaved");
    // Recovery (as after a crash): the main project and the open nest, each its own entry.
    let found = splice_app::document::find_recoveries(&app.doc.autosave_dir);
    let mut levels: Vec<_> = found.iter().map(|e| e.info.level).collect();
    levels.sort();
    assert_eq!(levels, vec![0, 1], "the main project and the open nest: {found:?}");
    let session_jobs = app.doc.recovery_job();
    assert_eq!(session_jobs.len(), 2, "a session end keeps both too");
    // The next launch after a crash: the crash report is offered first, then every recovery
    // entry (the main project and the open nest), none hidden by the other.
    let logs = dir.join("config").join("logs");
    let report = splice_app::crashlog::write_report(&logs, "Splice crash report\n", true).unwrap();
    let next = SpliceApp::new(
        splice_app::Startup {
            project: None,
            config_dir: Some(dir.join("config")),
            no_recovery: false,
            audio: Some(splice_app::sound::null_opener(48_000, 2)),
            log_dir: None,
            alone: None,
        },
        None,
    );
    assert!(
        matches!(&next.dialog, Some(splice_app::dialogs::Dialog::Crashed(p, _)) if *p == report),
        "the crash first"
    );
    assert_eq!(next.recoveries.len(), 2, "both recovery entries are waiting behind it");
    let mut h = harness(next, None, [1400.0, 900.0]);
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label("Unsaved work from that session is offered next.");
    h.get_by_label("Close").click();
    for _ in 0..5 {
        h.step();
    }
    assert!(matches!(h.state().dialog, Some(splice_app::dialogs::Dialog::Recover)), "then the recovery offer");
    let offered: Vec<String> = h.state().recoveries.iter().map(|r| r.info.name.clone()).collect();
    assert!(offered.iter().any(|n| n.contains("Inside")), "the nest's own entry is offered: {offered:?}");
    for name in &offered {
        let name = if name.is_empty() { "Untitled" } else { name.as_str() };
        assert!(
            h.query_all_by_label_contains(&format!("Recover {name}")).count() >= 1,
            "{name} has its Recover button"
        );
    }
    drop(h);
    for e in &found {
        let d = splice_app::document::Document::recover(e).expect("offered back");
        if e.info.level == 0 {
            assert_eq!(*d.project(), main, "the main project as it was left");
            assert_eq!(e.info.project.as_deref(), Some(path.as_path()), "it names its file");
        } else {
            assert_eq!(*d.project(), child, "the open nest intact, the blocking edit included");
            assert!(e.info.project.is_none() && d.path.is_none(), "never saved over the main project's file");
            assert!(e.info.name.contains("Inside"), "named for the nest: {}", e.info.name);
        }
    }
    // Undo the blocking edit: it writes back and saves; the nest's recovery file goes.
    app.run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    assert!(app.doc.root_project().is_ok());
    app.run(Command::Save).unwrap();
    common::settle(&mut app);
    assert!(!app.doc.dirty(), "saved");
    app.run(Command::NewTitle { at: Time::from_secs(30) }).unwrap();
    app.doc.autosave_now();
    let left = splice_app::document::find_recoveries(&app.doc.autosave_dir);
    assert!(
        left.iter().all(|e| e.info.level == 0),
        "the nest's own recovery file is gone once it writes back: {left:?}"
    );
    app.run(Command::ExitNest(0)).unwrap();
}

/// A project with a title on the main timeline at 8 s and a nest holding another, the nest open
/// and edited.
fn main_and_open_nest(dir: &std::path::Path) -> SpliceApp {
    let mut app = common::app(dir);
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "MainShow".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::NewTitle { at: Time::from_secs(8) }).unwrap();
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    app.run(Command::Nest("InnerNest".into())).unwrap();
    let media = nests(&app)[0].clone();
    app.run(Command::EnterNest(media)).unwrap();
    let title = app.doc.project().clips.first().unwrap().id.clone();
    let patch = splice_model::edit::titles::TitlePatch { text: Some("edited inside".into()), ..Default::default() };
    app.run(Command::SetTitle(title, Box::new(patch))).unwrap();
    app
}

/// Timeline and AAF exports write the whole project whatever nest is open (the nest's edit
/// included), and the open nest alone only when chosen.
#[test]
fn interchange_exports_write_the_whole_project_while_a_nest_is_open() {
    let _serial = serial();
    let dir = common::scratch("nests-interchange");
    let mut app = main_and_open_nest(&dir);
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let export = |app: &mut SpliceApp, name: &str, this_sequence: bool| -> String {
        let s = splice_app::timeline_io::TimelineExport {
            formats: vec!["fcpxml".into()],
            this_sequence,
            ..splice_app::timeline_io::TimelineExport::new(name, &out)
        };
        app.run(Command::ExportTimeline(Box::new(s))).unwrap();
        app.wait_background(Duration::from_secs(60));
        std::fs::read_to_string(out.join(format!("{name}.fcpxml"))).expect("the FCPXML")
    };
    let whole = export(&mut app, "Whole", false);
    // The main sequence: 12 s long, its own title at 8 s (the FCPXML writer leaves a nest's
    // contents out, as on dev).
    assert!(whole.contains(r#"<sequence format="r1" duration="12s""#), "the main sequence: {whole}");
    assert!(whole.contains(r#"offset="3608s""#), "its title at 8 s: {whole}");
    let only = export(&mut app, "Only", true);
    assert!(only.contains(r#"duration="4s""#) && !only.contains("3608s"), "the nest alone when chosen: {only}");
    assert!(only.contains("edited inside"), "with its edit: {only}");
    // The AAF names its composition for what it turned over.
    let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    let has = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
    let turnover = |app: &mut SpliceApp, name: &str, this_sequence: bool| -> Vec<u8> {
        let mut s = splice_app::interchange::AafSettings::new(name, &out, FrameRate::new(25, 1).unwrap());
        s.this_sequence = this_sequence;
        let path = s.path.clone();
        app.run(Command::Turnover(Box::new(s))).unwrap();
        app.wait_background(Duration::from_secs(60));
        std::fs::read(path).expect("the AAF")
    };
    let aaf = turnover(&mut app, "whole", false);
    assert!(has(&aaf, &utf16("MainShow")) || has(&aaf, b"MainShow"), "the AAF is the main sequence");
    let aaf = turnover(&mut app, "only", true);
    assert!(!has(&aaf, &utf16("MainShow")) && !has(&aaf, b"MainShow"), "the nest alone when chosen");
    assert_eq!(app.doc.nests.len(), 1, "still inside");
}

/// The write rule protects every file the whole project reads while a nest is open: a source
/// only the main sequence uses still cannot be written over.
#[test]
fn a_nest_open_keeps_the_main_sequences_media_protected() {
    let _serial = serial();
    let dir = common::scratch("nests-guard");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Guarded".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::Import(vec![m.h264.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &m.h264);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::NewTitle { at: Time::from_secs(10) }).unwrap();
    app.run(Command::Nest(String::new())).unwrap();
    assert!(app.guard().check(&m.h264, None).is_err(), "protected outside");
    let nest = app.doc.project().media.iter().find(|x| nest::is_nest(x)).unwrap().id.clone();
    app.run(Command::EnterNest(nest)).unwrap();
    let src = m.h264.to_string_lossy().into_owned();
    assert!(app.doc.project().media.iter().all(|x| x.src != src), "the nest does not use it");
    let e = app.guard().check(&m.h264, None).expect_err("still protected inside the nest");
    assert!(e.contains("will not write over it"), "{e}");
    assert!(app.confirmed_destination(&m.h264, Some(&m.h264)).is_err(), "even with consent");
}

/// The nest collision fixture opened, its main sequence changed, its nest open, and a blocking
/// edit made in the nest through the editor (one undo step): a sequence valid alone that nests
/// its own ancestor.
fn open_and_break(dir: &std::path::Path) -> (SpliceApp, std::path::PathBuf) {
    let path = dir.join("collision.splice");
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/sequence-id-collision.splice"), &path).unwrap();
    let mut app = common::app(dir);
    app.run(Command::Open(path.clone())).unwrap();
    app.run(Command::NewTitle { at: Time::from_secs(20) }).unwrap();
    app.run(Command::EnterNest(MediaId::from("id-3".to_string()))).unwrap();
    break_nest(&mut app);
    (app, path)
}

/// One edit in the open nest that makes it nest its own ancestor.
fn break_nest(app: &mut SpliceApp) {
    let ancestor = app.doc.nests[0].parent.project().media[0].clone();
    app.edit(|p, ctx, _| {
        let mut next = p.to_project();
        next.media.push(ancestor.clone());
        splice_model::edit::commit(p, next, ctx)
    })
    .unwrap();
    assert!(app.doc.root_project().is_err(), "it does not write back");
}

/// A fresh application on the same settings folder that looks for recovery files (a restart).
fn restart(dir: &std::path::Path) -> SpliceApp {
    SpliceApp::new(
        splice_app::app::Startup {
            project: None,
            config_dir: Some(dir.join("config")),
            no_recovery: false,
            audio: Some(splice_app::sound::null_opener(48_000, 2)),
            log_dir: None,
            alone: None,
        },
        None,
    )
}

/// Undo makes the nest write back and Save removes its recovery files; Redo brings the
/// blocking edit back, and a refused Save says it is kept in recovery: after a kill, a restart
/// offers both levels, as they were.
#[test]
fn undo_save_redo_then_a_kill_still_offers_every_level_on_restart() {
    let _serial = serial();
    let dir = common::scratch("nests-redo-kill");
    let (mut app, path) = open_and_break(&dir);
    common::settle(&mut app);
    app.run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    assert!(app.doc.root_project().is_ok(), "writes back once undone");
    app.run(Command::Save).unwrap();
    common::settle(&mut app);
    assert!(
        splice_app::document::find_recoveries(&app.doc.autosave_dir).iter().all(|e| e.info.level == 0),
        "the save removed the nest's recovery file"
    );
    app.run(Command::Action(splice_app::keymap::Action::Redo)).unwrap();
    assert!(app.doc.root_project().is_err(), "the blocking edit is back");
    let e = app.run(Command::Save).unwrap_err();
    assert!(e.contains("kept in recovery"), "{e}");
    common::settle(&mut app);
    let levels: Vec<splice_model::ValidProject> =
        app.doc.nests.iter().map(|f| f.parent.project().clone()).chain([app.doc.project().clone()]).collect();
    // Killed: nothing runs on the way out.
    std::mem::forget(app);
    let again = restart(&dir);
    let mut offered: Vec<_> = again.recoveries.iter().map(|e| (e.info.level, e.clone())).collect();
    offered.sort_by_key(|(l, _)| *l);
    assert_eq!(offered.iter().map(|(l, _)| *l).collect::<Vec<_>>(), vec![0, 1], "both levels offered: {offered:?}");
    for (level, entry) in offered {
        let d = splice_app::document::Document::recover(&entry).unwrap();
        assert_eq!(*d.project(), levels[level as usize], "level {level} as it was");
    }
    assert!(path.is_file());
}

/// Random sessions of edits, blocking edits, undo, redo, saves, nesting, stepping in and out,
/// and kills. After every kill (writes settled, nothing run on the way out), a restart offers
/// every unsaved state: the whole project when it writes back (once the autosave timer has
/// run), and every open level, each as it was, the moment it does not (no timer).
#[test]
fn after_any_kill_every_unsaved_state_is_recoverable() {
    let _serial = serial();
    for seed in [0x5eed_u64, 0xbad_cafe, 0x0dd_ba11] {
        random_session(seed, 200);
    }
}

fn random_session(seed: u64, ops: usize) {
    use splice_app::keymap::Action;
    let dir = common::scratch(&format!("nests-random-{seed:x}"));
    let path = dir.join("collision.splice");
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/sequence-id-collision.splice"), &path).unwrap();
    let autosave = dir.join("config").join("autosave");
    let mut rng = seed;
    let mut next = move |n: u64| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng % n
    };
    let mut app = common::app(&dir);
    app.run(Command::Open(path.clone())).unwrap();
    let mut kills = 0;
    let mut kept_levels = 0;
    let mut log: Vec<String> = Vec::new();
    for i in 0..ops {
        // Weighted by the state, towards the transitions that matter: out of a blocking edit
        // (undo, save, kill), and back into one (redo, save).
        // 0-1 edit, 2 blocking edit, 3 undo, 4 redo, 5 save, 6 step in or nest, 7 step out, 8+ kill.
        // 9: undo, save and redo in a row (out of the blocking edit, saved, and back into it).
        const BLOCKED: [u64; 10] = [3, 3, 9, 9, 5, 8, 8, 0, 7, 4];
        const REDOABLE: [u64; 10] = [4, 4, 4, 5, 5, 5, 8, 0, 3, 2];
        let op = if !app.doc.nests.is_empty() && app.doc.root_project().is_err() {
            BLOCKED[next(10) as usize]
        } else if app.doc.editor.redo_depth() > 0 && next(2) == 0 {
            REDOABLE[next(10) as usize]
        } else {
            next(10)
        };
        let what = match op {
            0 | 1 => {
                let t = Time::from_secs(next(30) as i64);
                let _ = app.run(Command::NewTitle { at: t });
                "edit"
            }
            2 if !app.doc.nests.is_empty() && app.doc.root_project().is_ok() => {
                break_nest(&mut app);
                "blocking edit"
            }
            2 | 3 => {
                let _ = app.run(Command::Action(Action::Undo));
                "undo"
            }
            4 => {
                let _ = app.run(Command::Action(Action::Redo));
                "redo"
            }
            9 => {
                let _ = app.run(Command::Action(Action::Undo));
                let _ = app.run(Command::Save);
                common::settle(&mut app);
                let _ = app.run(Command::Action(Action::Redo));
                "undo, save, redo"
            }
            5 => {
                let _ = app.run(Command::Save);
                common::settle(&mut app);
                "save"
            }
            6 => {
                // Step into a nest on this level, if there is one.
                let p = app.doc.project().clone();
                let nest = p
                    .clips
                    .iter()
                    .filter_map(|c| c.media_id.clone())
                    .find(|m| p.media.iter().any(|x| &x.id == m && nest::is_nest(x)));
                match nest {
                    Some(m) => {
                        let _ = app.run(Command::EnterNest(m));
                        "step in"
                    }
                    None => {
                        if let Some(c) = p.clips.first().map(|c| c.id.clone()) {
                            let _ = app.run(Command::Select(vec![c], SelectMode::Replace));
                            let _ = app.run(Command::Nest(String::new()));
                        }
                        "nest"
                    }
                }
            }
            7 => {
                let depth = app.doc.nests.len().saturating_sub(1);
                let _ = app.run(Command::ExitNest(depth));
                "step out"
            }
            8.. => {
                // Kill. A whole project is kept by the autosave timer (its interval passes);
                // open nests that do not write back must already be kept, with no timer.
                let unmergeable = app.doc.root_project().is_err();
                if !unmergeable {
                    app.start_autosave();
                }
                common::settle(&mut app);
                let dirty = app.doc.dirty();
                let levels: Vec<splice_model::ValidProject> = app
                    .doc
                    .nests
                    .iter()
                    .map(|f| f.parent.project().clone())
                    .chain([app.doc.project().clone()])
                    .collect();
                let root = app.doc.root_project().ok();
                std::mem::forget(app);
                kills += 1;
                let again = restart(&dir);
                let offered: Vec<(u32, splice_model::ValidProject)> = again
                    .recoveries
                    .iter()
                    .map(|e| (e.info.level, splice_app::document::Document::recover(e).unwrap().project().clone()))
                    .collect();
                let on_disk = || splice_app::document::Document::open(&path).ok().map(|d| d.project().clone());
                let context = || format!("seed {seed:x}, op {i}, after: {}", log.join(", "));
                if dirty {
                    match &root {
                        Some(root) => assert!(
                            offered.iter().any(|(l, p)| *l == 0 && p == root) || on_disk().as_ref() == Some(root),
                            "the whole project is recoverable ({})",
                            context()
                        ),
                        None => {
                            kept_levels += 1;
                            for (l, level) in levels.iter().enumerate() {
                                assert!(
                                    offered.iter().any(|(ol, p)| *ol as usize == l && p == level),
                                    "level {l} of {} is offered as it was ({})",
                                    levels.len(),
                                    context()
                                );
                            }
                        }
                    }
                }
                // The user chooses: here, discard what was offered and open the file again.
                for e in &again.recoveries {
                    splice_app::document::remove_recovery(e);
                }
                if let Ok(rd) = std::fs::read_dir(&autosave) {
                    for f in rd.flatten() {
                        let _ = std::fs::remove_file(f.path());
                    }
                }
                app = again;
                app.run(Command::Open(path.clone())).unwrap();
                "kill"
            }
        };
        log.push(what.to_string());
        if log.len() > 12 {
            log.remove(0);
        }
    }
    println!("seed {seed:x}: {ops} ops, {kills} kills, {kept_levels} with open nests that did not write back");
    assert!(kills > 5, "the session was killed often enough: {kills}");
    assert!(kept_levels > 0, "some kills hit open nests that did not write back: {kept_levels}");
}
