//! An editing session through the application's command layer (no window): new project,
//! import with background probing, source marks and track targets, insert and overwrite,
//! timeline edits, undo and redo, save, reopen equal; opening a reference project with the
//! colour rule; autosave and crash recovery; relinking; tracks.

mod common;

use splice_app::commands::{Command, SelectMode, SoundTarget};
use splice_app::keymap::Action;
use splice_model::edit::Edge;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::{ClipKind, MediaKind, TrackKind, TrackRef};
use splice_model::{FrameRate, Time};

fn secs(s: f64) -> Time {
    Time::from_secs_f64(s).unwrap()
}

#[test]
fn an_edit_session_saves_and_reopens_equal() {
    let dir = common::scratch("session");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Cut".into(), width: 1920, height: 1080, rate }).unwrap();
    app.run(Command::Import(vec![m.prores.clone(), m.h264.clone(), m.tone.clone()])).unwrap();
    common::wait_probes(&mut app);
    let p = app.doc.project().clone();
    assert_eq!(p.media.len(), 3, "three items imported");
    let a = common::media_id(&app, &m.prores);
    let tone = common::media_id(&app, &m.tone);
    let item = p.media_by_id(&a).unwrap();
    assert_eq!(item.kind, MediaKind::Video);
    assert_eq!(item.audio_channels, Some(1));
    assert_eq!(rate.frame_round(item.duration), 48, "2 s at 23.976 is 48 frames");
    assert_eq!(p.media_by_id(&tone).unwrap().kind, MediaKind::Audio);
    // Mark 12-36 in the source and overwrite at the start: a linked picture and sound pair.
    app.run(Command::OpenSource(a.clone())).unwrap();
    app.run(Command::SourceMark(Edge::Start, Some(rate.frames(12)))).unwrap();
    app.run(Command::SourceMark(Edge::End, Some(rate.frames(36)))).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    let p = app.doc.project().clone();
    assert_eq!(p.clips.len(), 2);
    let v = p.clips.iter().find(|c| c.kind == ClipKind::Video).unwrap().clone();
    assert_eq!((v.start, v.duration, v.source_in), (Time::ZERO, rate.frames(24), rate.frames(12)));
    assert!(v.link_group.is_some());
    assert_eq!(app.doc.editor.time, rate.frames(24), "the playhead moves to the end of the edit");
    // Insert the same range at the start, its sound on A2.
    app.run(Command::Seek(Time::ZERO)).unwrap();
    app.run(Command::SetTargets { picture: Some(1), sound: SoundTarget::Track(2) }).unwrap();
    app.run(Command::Action(Action::Insert)).unwrap();
    let p = app.doc.project().clone();
    assert_eq!(p.clips.len(), 4);
    assert!(p.clips.iter().any(|c| c.track == TrackRef::audio(2).unwrap()));
    let moved = p.clip(&v.id).unwrap();
    assert_eq!(moved.start, rate.frames(24), "insert pushed the first edit later");
    // The tone on A3, appended.
    app.run(Command::OpenSource(tone.clone())).unwrap();
    app.run(Command::SetTargets { picture: None, sound: SoundTarget::Track(3) }).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    assert_eq!(app.doc.project().clips.len(), 5);
    // Trim, razor, ripple delete, undo, redo.
    let before_trim = app.doc.project().clone();
    app.run(Command::Trim { id: v.id.clone(), edge: Edge::End, at: rate.frames(40), ripple: false, linked: true })
        .unwrap();
    assert_eq!(app.doc.project().clip(&v.id).unwrap().end(), rate.frames(40));
    app.run(Command::Razor { id: v.id.clone(), at: rate.frames(30), linked: true }).unwrap();
    assert_eq!(app.doc.project().clips.len(), 7, "the razor cut the picture and its sound");
    app.run(Command::Select(vec![v.id.clone()], SelectMode::Replace)).unwrap();
    app.run(Command::Action(Action::RippleDelete)).unwrap();
    assert_eq!(app.doc.project().clips.len(), 5);
    for _ in 0..3 {
        app.run(Command::Action(Action::Undo)).unwrap();
    }
    assert_eq!(app.doc.project(), &before_trim, "three undos return to before the trim");
    app.run(Command::Action(Action::Redo)).unwrap();
    assert_eq!(app.doc.project().clip(&v.id).unwrap().end(), rate.frames(40));
    // A locked track refuses edits and says why.
    app.run(Command::TrackLock(TrackRef::video(1).unwrap(), true)).unwrap();
    let e = app
        .run(Command::Trim { id: v.id.clone(), edge: Edge::End, at: rate.frames(44), ripple: false, linked: true })
        .unwrap_err();
    assert!(e.contains("Unlock"), "{e}");
    app.run(Command::TrackLock(TrackRef::video(1).unwrap(), false)).unwrap();
    // Inspector writes.
    let look =
        splice_model::edit::project_ops::ClipLook { opacity: Some(60.0), scale: Some(110.0), ..Default::default() };
    app.run(Command::SetLook(v.id.clone(), look)).unwrap();
    assert_eq!(app.doc.project().clip(&v.id).unwrap().opacity, Some(60.0));
    // Save, reopen, compare.
    assert!(app.doc.dirty());
    let path = dir.join("cut.splice");
    app.run(Command::SaveAs(path.clone())).unwrap();
    common::settle(&mut app);
    assert!(!app.doc.dirty());
    let saved = app.doc.project().clone();
    let mut again = common::app(&dir);
    again.run(Command::Open(path.clone())).unwrap();
    assert_eq!(again.doc.project(), &saved, "the reopened project equals the saved one");
    assert!(!again.doc.dirty());
    assert_eq!(again.prefs.recent.first().map(|p| p.file_name().unwrap().to_owned()), Some("cut.splice".into()));
}

#[test]
fn a_reference_project_keeps_its_look_through_the_colour_rule() {
    let dir = common::scratch("reference");
    let m = common::media(&dir);
    let v = serde_json::json!({
        "name": "Old", "width": 1920, "height": 1080, "fps": 23.976,
        "media": [
            {"id": "a", "name": "A", "src": "/media/linked/1/camera-a.mov", "path": m.prores, "type": "video", "duration": 2.002, "audioChannels": 1},
            {"id": "b", "name": "B", "src": "/media/linked/2/camera-b.mp4", "path": m.h264, "type": "video", "duration": 2.002},
            {"id": "c", "name": "C", "src": "/media/linked/3/x.mp4", "path": m.h264, "type": "video", "duration": 2.002, "colorMatrix": "bt709"}
        ],
        "clips": [{"id": "1", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 1.001, "in": 0}]
    });
    let file = dir.join("old.splice.json");
    std::fs::write(&file, serde_json::to_string(&v).unwrap()).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(file.clone())).unwrap();
    assert_eq!(app.doc.origin, splice_app::document::Origin::Reference);
    assert!(app.doc.path.is_none(), "saving a migrated project asks for a new name");
    assert!(app.doc.dirty());
    common::wait_probes(&mut app);
    let p = app.doc.project();
    let matrix = |id: &str| p.media_by_id(id).unwrap().color_matrix.clone();
    assert_eq!(matrix("a").as_deref(), Some("bt601"), "untagged: BT.601 as the reference read it");
    assert_eq!(matrix("b"), None, "tagged BT.709: the engine's reading is the reference's");
    assert_eq!(matrix("c").as_deref(), Some("bt709"), "an explicit colorMatrix is kept");
    assert_eq!(app.doc.editor.undo_depth(), 0, "the rule is part of opening, not an edit");
    // Saving writes the native format, which reopens equal.
    let native = dir.join("old.splice");
    app.run(Command::SaveAs(native.clone())).unwrap();
    common::settle(&mut app);
    let text = std::fs::read_to_string(&native).unwrap();
    assert!(text.contains("schemaVersion"));
    let mut again = common::app(&dir);
    again.run(Command::Open(native)).unwrap();
    assert_eq!(again.doc.project(), app.doc.project());
}

#[test]
fn autosave_survives_a_crash_and_is_recovered() {
    let dir = common::scratch("recover");
    let autosaves = dir.join("config").join("autosave");
    let path = dir.join("p.splice");
    {
        let mut app = common::app(&dir);
        app.run(Command::SaveAs(path.clone())).unwrap();
        common::settle(&mut app);
        app.run(Command::AddTrack(TrackKind::Video)).unwrap();
        assert!(app.doc.dirty());
        let file = app.doc.autosave_now().expect("an autosave is written");
        assert!(file.exists());
        // The process "crashes": no clean exit, the autosave stays.
        std::mem::forget(app);
    }
    let found = splice_app::document::find_recoveries(&autosaves);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].info.project.as_deref().map(|p| p.file_name().unwrap().to_owned()), Some("p.splice".into()));
    let mut app = common::app(&dir);
    app.recoveries = found;
    app.run(Command::Recover(0)).unwrap();
    assert_eq!(splice_model::edit::project_ops::track_count(app.doc.project(), TrackKind::Video), 5);
    assert!(app.doc.dirty(), "recovered work is unsaved until saved");
    app.run(Command::Save).unwrap();
    common::settle(&mut app);
    assert!(splice_app::document::find_recoveries(&autosaves).is_empty(), "saving clears the autosave");
}

#[test]
fn offline_media_is_relinked_from_a_folder() {
    let dir = common::scratch("relink");
    let m = common::media(&dir);
    let moved = dir.join("moved");
    std::fs::create_dir_all(&moved).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Import(vec![m.h264.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &m.h264);
    std::fs::rename(&m.h264, moved.join("camera-b.mp4")).unwrap();
    assert!(splice_app::document::media_file(app.doc.project().media_by_id(&id).unwrap()).is_none(), "offline");
    app.run(Command::RelinkFolder(dir.clone())).unwrap();
    common::settle(&mut app);
    let item = app.doc.project().media_by_id(&id).unwrap().clone();
    assert_eq!(std::path::Path::new(&item.src), moved.join("camera-b.mp4"));
    assert!(splice_app::document::media_file(&item).is_some());
}

#[test]
fn tracks_bins_and_navigation() {
    let dir = common::scratch("tracks");
    let mut app = common::app(&dir);
    app.run(Command::AddTrack(TrackKind::Audio)).unwrap();
    assert_eq!(splice_model::edit::project_ops::track_count(app.doc.project(), TrackKind::Audio), 4);
    app.run(Command::RemoveTrack(TrackKind::Audio)).unwrap();
    app.run(Command::TrackMute(1, true)).unwrap();
    app.run(Command::TrackSolo(2, true)).unwrap();
    let mix = app.doc.project().track_mix.clone().unwrap();
    assert_eq!(mix["-1"].mute, Some(true));
    assert_eq!(mix["-2"].solo, Some(true));
    app.run(Command::AddBin("Interviews".into())).unwrap();
    app.bins.current = Some("Interviews".into());
    app.run(Command::AddBin("Day 1".into())).unwrap();
    assert_eq!(app.doc.project().bins.clone().unwrap(), vec!["Interviews".to_string(), "Interviews/Day 1".to_string()]);
    // A refused action leaves the project alone and reports why.
    let before = app.doc.project().clone();
    let e = app.run(Command::Action(Action::Lift)).unwrap_err();
    assert!(e.contains("Mark"), "{e}");
    assert_eq!(app.doc.project(), &before);
    // Marks through the keys, on the program.
    app.run(Command::Action(Action::MarkIn)).unwrap();
    assert_eq!(app.doc.project().marks.as_ref().and_then(|m| m.mark_in), Some(Time::ZERO));
    let _ = secs(0.0);
}
