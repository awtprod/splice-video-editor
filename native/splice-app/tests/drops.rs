//! Files dragged from the system's file manager and dropped on the window: on a bin, on a
//! timeline track, and where the system does not say where.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::gui::{gpu_app, harness, shoot, step_until};
use egui::{Event, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::dialogs::Dialog;
use splice_app::keymap::Action;
use splice_model::schema::{ClipKind, TrackRef};
use splice_model::{FrameRate, Time};

#[derive(Debug)]
struct File(PathBuf);

impl egui::DroppedFile for File {
    fn path(&self) -> &Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        Err("the editor reads files itself".into())
    }
}

/// Files held over `at` for a frame, then let go there.
fn drop_files(h: &mut Harness<'_, SpliceApp>, files: &[&Path], at: Option<Pos2>) {
    let blind = at.is_none();
    let hover = files.iter().map(|f| egui::HoveredFile { path: Some(f.to_path_buf()), ..Default::default() });
    h.input_mut().hovered_files = hover.collect();
    h.state_mut().drops.blind = blind;
    if let Some(at) = at {
        h.event(Event::PointerMoved(at));
    }
    h.step();
    h.input_mut().hovered_files.clear();
    h.input_mut().dropped_files = files.iter().map(|f| Arc::new(File(f.to_path_buf())) as _).collect();
    h.step();
    h.input_mut().dropped_files.clear();
    h.step();
}

/// Everything dropped is in the project (or refused).
fn landed(h: &mut Harness<'_, SpliceApp>) {
    common::settle(h.state_mut());
    h.step();
    common::settle(h.state_mut());
    h.step();
    h.step();
}

fn in_bin(h: &Harness<'_, SpliceApp>, bin: Option<&str>) -> Vec<String> {
    let mut names: Vec<String> =
        h.state().doc.project().media.iter().filter(|m| m.bin.as_deref() == bin).map(|m| m.name.clone()).collect();
    names.sort();
    names
}

fn status(h: &Harness<'_, SpliceApp>) -> String {
    h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
}

/// Where a time on a track is on the screen.
fn on_track(h: &Harness<'_, SpliceApp>, lane: TrackRef, t: Time) -> Pos2 {
    let app = h.state();
    let rows = splice_app::timeline::rows(app.doc.project());
    let tops = app.timeline.row_tops(&rows);
    let r = rows.iter().position(|r| *r == lane).expect("the track is shown");
    app.timeline.rect.min + egui::vec2(app.timeline.x_of(t), tops[r] + app.timeline.height(lane) / 2.0)
}

/// (track, start, end) of the clips of a kind, in order.
fn clips(h: &Harness<'_, SpliceApp>, kind: ClipKind) -> Vec<(TrackRef, Time, Time)> {
    let p = h.state().doc.project();
    let mut v: Vec<_> = p.clips.iter().filter(|c| c.kind == kind).map(|c| (c.track, c.start, c.end())).collect();
    v.sort_by_key(|c| c.1);
    v
}

fn new_project(app: &mut SpliceApp, (width, height): (u32, u32)) {
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "A film".into(), width, height, rate }).unwrap();
}

#[test]
fn files_and_folders_dropped_on_a_bin_go_into_it() {
    let dir = common::scratch("drops-bins");
    let media = common::media(&dir);
    let card = dir.join("card");
    std::fs::create_dir_all(card.join("day two")).unwrap();
    std::fs::copy(&media.h264, card.join("one.mp4")).unwrap();
    std::fs::copy(&media.tone, card.join("day two").join("two.wav")).unwrap();
    let notes = dir.join("notes.txt");
    std::fs::write(&notes, "not media").unwrap();
    let mut app = common::app(&dir);
    new_project(&mut app, (1920, 1080));
    app.run(Command::AddBin("Rushes".into())).unwrap();
    app.run(Command::AddBin("Sound".into())).unwrap();
    app.bins.current = None;
    let mut h = harness(app, None, [1600.0, 960.0]);
    let depth = h.state().doc.editor.undo_depth();

    // On a bin's button: a folder with folders in it, a file, and one that is not media.
    let rushes = h.get_by_label("[Rushes]").rect().center();
    drop_files(&mut h, &[&card, &media.tone, &notes], Some(rushes));
    landed(&mut h);
    assert_eq!(in_bin(&h, Some("Rushes")), ["one.mp4", "tone.wav", "two.wav"]);
    assert_eq!(h.state().doc.project().media.len(), 3);
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one step");
    assert!(status(&h).contains("Imported 3 items") && status(&h).contains("1 file is not video"), "{}", status(&h));
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert!(h.state().doc.project().media.is_empty());

    // Elsewhere: into the bin that is open.
    h.state_mut().bins.current = Some("Sound".into());
    h.step();
    h.step();
    drop_files(&mut h, &[&media.tone], Some(egui::pos2(200.0, 900.0)));
    landed(&mut h);
    assert_eq!(in_bin(&h, Some("Sound")), ["tone.wav"]);
    assert!(status(&h).contains("Sound"), "{}", status(&h));

    // Where the system does not say where: into the open bin, whatever the pointer was last over.
    h.state_mut().bins.current = None;
    h.step();
    let rushes = h.get_by_label("[Rushes]").rect().center();
    h.event(Event::PointerMoved(rushes));
    h.step();
    drop_files(&mut h, &[&media.h264], None);
    landed(&mut h);
    assert_eq!(in_bin(&h, None), ["camera-b.mp4"]);
    assert!(status(&h).contains("does not say where"), "{}", status(&h));
    let track = on_track(&h, TrackRef::video(1).unwrap(), Time::ZERO);
    h.event(Event::PointerMoved(track));
    h.step();
    drop_files(&mut h, &[&media.h264], None);
    landed(&mut h);
    assert!(h.state().doc.project().clips.is_empty(), "nor is anything placed");

    // Nothing in it to import, a file that is broken, and a dialog in the way.
    let before = h.state().doc.project().clone();
    drop_files(&mut h, &[&notes], Some(rushes));
    landed(&mut h);
    assert!(status(&h).contains("1 file is not video"), "{}", status(&h));
    let broken = dir.join("broken.mov");
    std::fs::write(&broken, "nothing like it").unwrap();
    drop_files(&mut h, &[&broken], Some(rushes));
    landed(&mut h);
    assert!(splice_model::ValidProject::ptr_eq(&before, h.state().doc.project()));
    assert!(h.state().dialog.is_some(), "said in a dialog, as an import is");
    drop_files(&mut h, &[&media.tone], Some(rushes));
    landed(&mut h);
    assert!(splice_model::ValidProject::ptr_eq(&before, h.state().doc.project()), "not behind a dialog");
}

#[test]
fn files_dropped_on_a_track_are_placed_where_they_were_dropped() {
    let dir = common::scratch("drops-timeline");
    let media = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    new_project(&mut app, (1920, 1080));
    app.prefs.snapping = false;
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let frame = h.state().doc.project().frame_rate.frame();
    let (v1, v2) = (TrackRef::video(1).unwrap(), TrackRef::video(2).unwrap());
    let a2 = TrackRef::audio(2).unwrap();
    let depth = h.state().doc.editor.undo_depth();

    // Two clips at one second on V2: one after the other, the sound of the one that has some.
    let second = Time::from_secs_f64(1.001).unwrap();
    let at = on_track(&h, v2, second);
    h.input_mut().hovered_files = vec![egui::HoveredFile { path: Some(media.prores.clone()), ..Default::default() }];
    h.event(Event::PointerMoved(at));
    h.step();
    shoot(&mut h, "drops-over-a-track");
    drop_files(&mut h, &[&media.prores, &media.h264], Some(at));
    landed(&mut h);
    let near = |a: Time, b: Time| (a.as_secs_f64() - b.as_secs_f64()).abs() <= frame.as_secs_f64() * 1.5;
    let picture = clips(&h, ClipKind::Video);
    assert_eq!(picture.len(), 2, "{picture:?}");
    assert!(picture.iter().all(|c| c.0 == v2) && near(picture[0].1, second), "{picture:?}");
    assert_eq!(picture[0].2, picture[1].1, "one after the other");
    assert_eq!(clips(&h, ClipKind::Audio), [(a2, picture[0].1, picture[0].2)]);
    assert_eq!(h.state().selection.len(), 3, "what was placed is selected");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "imported and placed in one step");
    shoot(&mut h, "drops-placed");

    // With Ctrl what is there makes room, cut in two where need be.
    let inside = Time::from_secs_f64(picture[0].1.as_secs_f64() + 0.5).unwrap();
    let at = on_track(&h, v2, inside);
    h.event(Event::ModifiersChanged(egui::Modifiers::COMMAND));
    drop_files(&mut h, &[&media.h264], Some(at));
    h.event(Event::ModifiersChanged(egui::Modifiers::NONE));
    landed(&mut h);
    let made_room = clips(&h, ClipKind::Video);
    assert_eq!(made_room.len(), 4, "{made_room:?} {}", status(&h));
    let new = made_room[1];
    assert!(near(new.1, inside) && new.1 == made_room[0].2 && new.2 == made_room[2].1, "{made_room:?}");
    assert_eq!(new.2 - new.1, picture[1].2 - picture[1].1);
    assert_eq!(h.state().selection.len(), 1, "not the halves of the clip that was cut");
    assert_eq!(h.state().doc.editor.time, new.2, "the playhead goes on from the new clip");
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    let p = h.state().doc.project();
    assert!(p.clips.is_empty() && p.media.is_empty(), "undone together");

    // Sound on a picture track, or a locked track: imported, not placed, and said.
    let at = on_track(&h, v1, second);
    drop_files(&mut h, &[&media.tone], Some(at));
    landed(&mut h);
    assert_eq!((h.state().doc.project().media.len(), h.state().doc.project().clips.len()), (1, 0));
    assert!(status(&h).contains("audio track"), "{}", status(&h));
    let at = on_track(&h, TrackRef::audio(1).unwrap(), second);
    drop_files(&mut h, &[&media.tone], Some(at));
    landed(&mut h);
    assert_eq!(clips(&h, ClipKind::Audio).len(), 1);

    // The first picture in an empty sequence of another size: asked, as when placing a source.
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    let at = on_track(&h, v1, Time::ZERO);
    drop_files(&mut h, &[&media.h264], Some(at));
    common::settle(h.state_mut());
    step_until(&mut h, "the question", |a| matches!(a.dialog, Some(Dialog::MatchSequence(_))));
    h.step();
    shoot(&mut h, "drops-match");
}
