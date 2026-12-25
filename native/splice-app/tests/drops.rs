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
use splice_app::commands::{Command, SelectMode};
use splice_app::dialogs::Dialog;
use splice_app::drops::{Do, Target};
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

    // Ctrl as the system tells it: a window without the keyboard hears nothing of it.
    // (The question about the sequence's size comes later.)
    h.state_mut().match_asked = Some(h.state().generation);
    let at = on_track(&h, v2, Time::ZERO);
    drop_files(&mut h, &[&media.h264], Some(at));
    landed(&mut h);
    assert_eq!(clips(&h, ClipKind::Video).len(), 1);
    let at = on_track(&h, v2, Time::ZERO);
    let ctx = h.ctx.clone();
    let mut raw = egui::RawInput::default();
    raw.hovered_files.push(egui::HoveredFile::default());
    let told = |ctrl: bool| -> splice_app::drops::Pointer { Box::new(move || Some(((at.x, at.y), ctrl))) };
    splice_app::drops::aim(&mut h.state_mut().drops, Some(&told(true)), &ctx, &mut raw);
    drop_files(&mut h, &[&media.h264], Some(at));
    splice_app::drops::aim(&mut h.state_mut().drops, Some(&told(false)), &ctx, &mut raw);
    landed(&mut h);
    let there = clips(&h, ClipKind::Video);
    assert!(there.len() == 2 && there[0].2 == there[1].1, "it made room: {there:?} {}", status(&h));

    // Behind a dialog nothing is taken.
    let before = h.state().doc.project().clone();
    h.state_mut().dialog = Some(Dialog::About);
    h.step();
    drop_files(&mut h, &[&media.h264], Some(at));
    landed(&mut h);
    assert!(splice_model::ValidProject::ptr_eq(&before, h.state().doc.project()), "placed behind a dialog");
    assert!(status(&h).contains("Close the open dialog"), "{}", status(&h));
    h.state_mut().dialog = None;
    h.step();
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert!(h.state().doc.project().clips.is_empty());
    h.state_mut().match_asked = None;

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

/// A drop looked at while another sequence was opened is not placed in that one.
#[test]
fn a_drop_is_not_placed_in_another_sequence_opened_meanwhile() {
    let dir = common::scratch("drops-other");
    let media = common::media(&dir);
    let mut app = common::app(&dir);
    new_project(&mut app, (320, 180));
    // (Nothing is asked about the sequence's size.)
    app.match_asked = Some(app.generation);
    let v1 = TrackRef::video(1).unwrap();
    let place = |s| Target { bin: None, place: Some((v1, Time::from_secs(s), false)) };
    let mut h = harness(app, None, [1600.0, 960.0]);
    h.state_mut().run(Command::Files(Do::Drop(vec![media.h264.clone()], place(0)))).unwrap();
    landed(&mut h);
    let all: Vec<_> = h.state().doc.project().clips.iter().map(|c| c.id.clone()).collect();
    assert!(!all.is_empty(), "{}", status(&h));
    h.state_mut().run(Command::Select(all, SelectMode::Replace)).unwrap();
    h.state_mut().run(Command::Nest("Inside".into())).unwrap();
    let nest = h.state().doc.project().media.iter().find(|m| splice_model::edit::nest::is_nest(m)).unwrap().id.clone();

    // Dropped on the outer sequence; the nested one is opened before the file has been looked at.
    h.state_mut().run(Command::Files(Do::Drop(vec![media.prores.clone()], place(20)))).unwrap();
    h.state_mut().run(Command::EnterNest(nest)).unwrap();
    let (clips, items) = (h.state().doc.project().clips.len(), h.state().doc.project().media.len());
    landed(&mut h);
    assert_eq!(h.state().doc.project().clips.len(), clips, "nothing in the sequence that is open");
    assert_eq!(h.state().doc.project().media.len(), items + 1, "the file is imported");
    assert!(status(&h).contains("placed 0: another sequence is open"), "{}", status(&h));

    // Dropped on the nested one, which stays open: placed there.
    h.state_mut().run(Command::Files(Do::Drop(vec![media.prores.clone()], place(20)))).unwrap();
    landed(&mut h);
    assert!(h.state().doc.project().clips.len() > clips, "{}", status(&h));
}

/// Hundreds of files take their places in one go: about as long as a few edits, not one each.
#[test]
fn many_files_are_placed_in_one_edit() {
    let dir = common::scratch("drops-many");
    let media = common::media(&dir);
    let card = dir.join("card");
    std::fs::create_dir_all(&card).unwrap();
    const FILES: usize = 1000;
    for i in 0..FILES {
        std::fs::hard_link(&media.tone, card.join(format!("take {i:04}.wav"))).unwrap();
    }
    let mut app = common::app(&dir);
    new_project(&mut app, (320, 180));
    let mut h = harness(app, None, [1600.0, 960.0]);
    let place = Target { bin: None, place: Some((TrackRef::audio(1).unwrap(), Time::ZERO, false)) };
    h.state_mut().run(Command::Files(Do::Drop(vec![card], place))).unwrap();
    let mut longest = std::time::Duration::ZERO;
    let start = std::time::Instant::now();
    while h.state().doc.project().clips.is_empty() {
        assert!(start.elapsed().as_secs() < 300, "{}", status(&h));
        let now = std::time::Instant::now();
        h.step();
        longest = longest.max(now.elapsed());
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let p = h.state().doc.project();
    let mut placed = clips(&h, ClipKind::Audio);
    placed.sort_by_key(|c| c.1);
    assert_eq!((p.media.len(), placed.len()), (FILES, FILES));
    assert!(placed.windows(2).all(|w| w[0].2 == w[1].1), "one after another");
    let name = |c: &splice_model::schema::Clip| p.media_of(c).map(|m| m.name.clone()).unwrap_or_default();
    let mut names: Vec<_> = p.clips.iter().map(|c| (c.start, name(c))).collect();
    names.sort();
    assert!(names.windows(2).all(|w| w[0].1 < w[1].1), "in the order of their names");

    // One edit in the project they made, for what this machine needs.
    let all: Vec<_> = p.media.iter().map(|m| m.id.clone()).collect();
    let how = splice_model::edit::ops::Placement {
        mode: splice_model::edit::ops::PlaceMode::Append,
        track: Some(-1),
        audio_track: None,
        marks: None,
        at: None,
    };
    let ctx = splice_model::edit::ops::Ctx { time: Time::ZERO, selected: None, linking: true, block: None };
    let one = (0..5)
        .map(|i| {
            let now = std::time::Instant::now();
            splice_model::edit::ops::place_source(p, &all[i], &how, ctx, &mut Default::default()).unwrap();
            now.elapsed()
        })
        .max()
        .unwrap();
    println!("longest frame {longest:?}, one edit {one:?}");
    assert!(longest < one * (FILES as u32 / 4), "a frame of {longest:?}, where an edit takes {one:?}");
}

/// Of hundreds of clips with pictures only those in view are looked at for what cannot be drawn,
/// at the drop and at an edit after it.
#[test]
fn a_redraw_looks_only_at_the_clips_in_view() {
    let dir = common::scratch("drops-pictures");
    let media = common::media(&dir);
    let card = dir.join("card");
    std::fs::create_dir_all(&card).unwrap();
    const FILES: usize = 400;
    for i in 0..FILES {
        std::fs::hard_link(&media.h264, card.join(format!("shot {i:04}.mp4"))).unwrap();
    }
    let mut app = common::app(&dir);
    new_project(&mut app, (320, 180));
    // (Nothing is asked about the sequence's size.)
    app.match_asked = Some(app.generation);
    let mut h = harness(app, None, [1600.0, 960.0]);
    let place = Target { bin: None, place: Some((TrackRef::video(1).unwrap(), Time::ZERO, false)) };
    h.state_mut().run(Command::Files(Do::Drop(vec![card], place))).unwrap();
    step_until(&mut h, "the clips", |a| !a.doc.project().clips.is_empty());
    for _ in 0..5 {
        h.step();
    }
    let shots = clips(&h, ClipKind::Video);
    assert_eq!(shots.len(), FILES, "{}", status(&h));
    let looked = h.state().timeline.notices.plans;
    assert!(looked > 0 && looked < 60, "{looked} plans after the drop");

    // One in view goes: the others are as they were.
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    h.state_mut().timeline.left = 0.0;
    h.state_mut().timeline.pps = 40.0;
    h.step();
    let before = h.state().timeline.notices.plans;
    assert!(h.state().timeline.drawn > 10, "many are in view: {}", h.state().timeline.drawn);
    let id = h.state().doc.project().clips.iter().find(|c| !c.track.is_audio() && c.start == Time::ZERO).unwrap();
    let id = id.id.clone();
    h.state_mut().run(Command::Select(vec![id.clone()], SelectMode::Replace)).unwrap();
    h.state_mut().run(Command::Action(Action::Delete)).unwrap();
    for _ in 0..5 {
        h.step();
    }
    assert_eq!(clips(&h, ClipKind::Video).len(), FILES - 1);
    assert_eq!(h.state().timeline.notices.plans, before, "plans after an edit");
}

/// More clips in view than one redraw looks at: the next ones go on, and then it rests. Clips
/// that come into view later are looked at too.
#[test]
fn every_clip_in_view_gets_its_mark() {
    let dir = common::scratch("drops-marks");
    let mut app = common::app(&dir);
    let mut p = splice_app::document::bench_project(3000, None).to_project();
    for i in 0..p.clips.len() {
        let mut c = p.clips[i].as_ref().clone();
        let keys = serde_json::json!({"testOnly.neverRendered": [{"time": Time::ZERO, "value": 1.0}]});
        c.keyframes = serde_json::from_value(keys).unwrap();
        p.clips.set(i, std::sync::Arc::new(c));
    }
    app.doc.editor.replace_current(splice_model::ValidProject::check(p).unwrap());
    app.timeline.pps = 14.0;
    let mut h = harness(app, None, [2560.0, 1600.0]);
    let marks = |h: &Harness<'_, SpliceApp>| {
        let a = h.state();
        let marked = a.doc.project().clips.iter().filter(|c| a.timeline.notices.get(&c.id).is_some()).count();
        (marked, a.timeline.notices.plans)
    };
    let mut before = 0;
    for left in [0.0, 170.0] {
        h.state_mut().timeline.left = left;
        h.step();
        h.step();
        // The redraws the timeline asked for. (Without a graphics card the monitor always does.)
        for _ in 0..60 {
            if h.ctx.repaint_causes().iter().any(|c| c.file.ends_with("timeline.rs")) {
                h.step();
            }
        }
        let (marked, plans) = marks(&h);
        assert!(marked > before + 250 && marked == plans, "{marked} marks after {before}, {plans} plans");
        for _ in 0..10 {
            h.step();
        }
        assert_eq!(marks(&h), (marked, plans), "none was left, and it rests");
        before = marked;
    }
}

/// What was going on in a project does not stay on the status line of the next.
#[test]
fn a_drop_given_up_for_another_project_is_not_said_to_go_on() {
    let dir = common::scratch("drops-gone");
    let media = common::media(&dir);
    let mut app = common::app(&dir);
    new_project(&mut app, (320, 180));
    let mut h = harness(app, None, [1600.0, 960.0]);
    h.state_mut().run(Command::Files(Do::Drop(vec![media.h264.clone()], Target::default()))).unwrap();
    assert!(status(&h).contains("Importing"), "{}", status(&h));
    new_project(h.state_mut(), (640, 360));
    landed(&mut h);
    assert!(h.state().doc.project().media.is_empty());
    assert!(!status(&h).contains("Importing"), "{}", status(&h));
    // What went wrong is still to be read.
    h.state_mut().notify_failure("The disk is full.");
    new_project(h.state_mut(), (320, 180));
    h.step();
    assert!(status(&h).contains("disk is full"), "{}", status(&h));
}
