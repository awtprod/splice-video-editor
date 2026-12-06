//! Regressions from the first review of the editor (each failed before its fix): saving over a
//! reference project, autosave after redo, imports landing in the next project, folder relink,
//! stored source marks, placement selection, frame steps on variable frame rate media,
//! originals over proxies, shuttle and patching parity, and the program's audio clock.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use splice_app::commands::{Command, SelectMode, SoundTarget};
use splice_app::keymap::Action;
use splice_model::edit::Edge;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::{ClipKind, TrackKind};
use splice_model::{FrameRate, Time};

fn secs(s: f64) -> Time {
    Time::from_secs_f64(s).unwrap()
}

fn write_json(path: &Path, v: &serde_json::Value) {
    std::fs::write(path, serde_json::to_string_pretty(v).unwrap()).unwrap();
}

#[test]
fn saving_never_writes_over_the_reference_original() {
    let dir = common::scratch("rv-save-over");
    let m = common::media(&dir);
    let orig = dir.join("old.splice.json");
    write_json(
        &orig,
        &serde_json::json!({"name": "Old", "width": 1920, "height": 1080, "fps": 25,
            "media": [{"id": "a", "name": "A", "src": m.prores, "type": "video", "duration": 2.002}], "clips": []}),
    );
    let before = std::fs::read(&orig).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(orig.clone())).unwrap();
    let e = app.run(Command::SaveAs(orig.clone())).unwrap_err();
    assert!(e.contains("reference"), "{e}");
    common::settle(&mut app);
    assert_eq!(std::fs::read(&orig).unwrap(), before, "the original is untouched");
    // Save (no native path yet) asks where instead of writing anywhere.
    app.run(Command::Save).unwrap();
    common::settle(&mut app);
    assert_eq!(std::fs::read(&orig).unwrap(), before);
    assert!(app.dialog.is_some(), "Save of a migrated project opens Save As");
}

#[test]
fn redo_after_save_is_still_autosaved_and_recoverable() {
    let dir = common::scratch("rv-redo-autosave");
    let autosaves = dir.join("config").join("autosave");
    let path = dir.join("p.splice");
    {
        let mut app = common::app(&dir);
        app.run(Command::SaveAs(path.clone())).unwrap();
        common::settle(&mut app);
        app.run(Command::AddTrack(TrackKind::Video)).unwrap();
        assert!(app.doc.autosave_now().is_some());
        common::settle(&mut app);
        app.run(Command::Action(Action::Undo)).unwrap();
        app.run(Command::Save).unwrap();
        common::settle(&mut app);
        app.run(Command::Action(Action::Redo)).unwrap();
        assert!(app.doc.dirty());
        assert!(app.doc.autosave_now().is_some(), "the redone state is autosaved");
        common::settle(&mut app);
        std::mem::forget(app);
    }
    let found = splice_app::document::find_recoveries(&autosaves);
    assert_eq!(found.len(), 1, "{found:?}");
    let d = splice_app::document::Document::recover(&found[0]).unwrap();
    assert_eq!(splice_model::edit::project_ops::track_count(d.project(), TrackKind::Video), 5);
}

#[test]
fn an_import_in_flight_does_not_land_in_the_next_project() {
    let dir = common::scratch("rv-import-leak");
    let m = common::media(&dir);
    let batch = dir.join("batch");
    std::fs::create_dir_all(&batch).unwrap();
    for i in 0..24 {
        std::fs::copy(&m.tone, batch.join(format!("tone-{i:02}.wav"))).unwrap();
    }
    let mut app = common::app(&dir);
    app.run(Command::ImportFolder(batch.clone())).unwrap();
    let rate = FrameRate::whole(25).unwrap();
    app.run(Command::NewProject { name: "Next".into(), width: 1920, height: 1080, rate }).unwrap();
    common::settle(&mut app);
    std::thread::sleep(Duration::from_millis(300));
    common::settle(&mut app);
    assert!(app.doc.project().media.is_empty(), "{} items leaked into the new project", app.doc.project().media.len());
    assert!(app.source.media.is_none());
}

#[test]
fn folder_relink_matches_the_card_folder_and_asks_when_ambiguous() {
    let dir = common::scratch("rv-relink");
    let m = common::media(&dir);
    let root = dir.join("new-root");
    for card in ["A", "B"] {
        std::fs::create_dir_all(root.join(card)).unwrap();
        std::fs::copy(&m.h264, root.join(card).join("C0001.mp4")).unwrap();
        std::fs::copy(&m.h264, root.join(card).join("C0002.mp4")).unwrap();
    }
    let project = dir.join("cards.splice.json");
    write_json(
        &project,
        &serde_json::json!({"name": "Cards", "width": 1920, "height": 1080, "fps": 25, "media": [
            {"id": "a", "name": "A1", "src": "/old/root/A/C0001.mp4", "type": "video", "duration": 2},
            {"id": "b", "name": "B1", "src": "/old/root/B/C0001.mp4", "type": "video", "duration": 2},
            {"id": "x", "name": "X2", "src": "/old/root/X/C0002.mp4", "type": "video", "duration": 2}
        ], "clips": []}),
    );
    let mut app = common::app(&dir);
    app.run(Command::Open(project)).unwrap();
    app.run(Command::RelinkFolder(root.clone())).unwrap();
    common::settle(&mut app);
    let p = app.doc.project().clone();
    let src = |id: &str| PathBuf::from(&p.media_by_id(id).unwrap().src);
    assert_eq!(src("a"), root.join("A").join("C0001.mp4"));
    assert_eq!(src("b"), root.join("B").join("C0001.mp4"), "card B is not relinked to card A");
    assert_eq!(src("x"), PathBuf::from("/old/root/X/C0002.mp4"), "an ambiguous match is not guessed");
    match &app.dialog {
        Some(splice_app::dialogs::Dialog::RelinkChoices(choices)) => {
            assert_eq!(choices.len(), 1);
            assert_eq!(choices[0].candidates.len(), 2);
        }
        _ => panic!("the ambiguous item is offered for a choice"),
    }
}

fn marked_project(dir: &Path, m: &common::Media) -> PathBuf {
    let path = dir.join("marked.splice.json");
    write_json(
        &path,
        &serde_json::json!({"name": "Marks", "width": 1920, "height": 1080, "fps": 23.976,
            "media": [{"id": "a", "name": "A", "src": m.prores, "type": "video", "duration": 2.002, "audioChannels": 1,
                "sourceMarks": {"in": 0.5005, "out": 1.5015}}],
            "clips": []}),
    );
    path
}

#[test]
fn stored_source_marks_drive_the_cut_and_new_marks_are_stored() {
    let dir = common::scratch("rv-marks");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    app.run(Command::Open(marked_project(&dir, &m))).unwrap();
    common::settle(&mut app);
    app.run(Command::OpenSource("a".into())).unwrap();
    assert_eq!(app.source.mark_in, Some(secs(0.5005)), "the stored In is loaded");
    assert_eq!(app.source.mark_out, Some(secs(1.5015)));
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    let p = app.doc.project().clone();
    let v = p.clips.iter().find(|c| c.kind == ClipKind::Video).unwrap();
    assert_eq!((v.source_in, v.duration), (secs(0.5005), secs(1.001)), "the stored range is what is placed");
    // New marks are written to the media item (one undo step), as the reference does.
    app.run(Command::SourceMark(Edge::Start, Some(secs(0.2002)))).unwrap();
    let stored = app.doc.project().media_by_id("a").unwrap().source_marks.clone().unwrap();
    assert_eq!(stored.mark_in, Some(secs(0.2002)));
    assert_eq!(stored.mark_out, Some(secs(1.5015)));
    app.run(Command::Action(Action::Undo)).unwrap();
    app.frame_sync();
    assert_eq!(app.source.mark_in, Some(secs(0.5005)), "undo restores the monitor's marks");
}

#[test]
fn a_whole_clip_overwrite_selects_what_it_placed_and_moves_the_playhead() {
    let dir = common::scratch("rv-overwrite");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    app.run(Command::Import(vec![m.prores.clone()])).unwrap();
    common::settle(&mut app);
    let a = common::media_id(&app, &m.prores);
    app.run(Command::OpenSource(a.clone())).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    let first: Vec<_> = app.doc.project().clips.iter().map(|c| c.id.clone()).collect();
    assert_eq!(first.len(), 2);
    app.run(Command::Seek(Time::ZERO)).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    let p = app.doc.project().clone();
    assert_eq!(p.clips.len(), 2, "the overwrite replaced the whole pair");
    assert!(app.selection.iter().all(|id| !first.contains(id)) && app.selection.len() == 2, "{:?}", app.selection);
    assert_eq!(app.doc.editor.time, p.timeline_end(), "the playhead is at the end of the edit");
    let _ = SelectMode::Replace;
}

#[test]
fn frame_steps_follow_the_index_on_variable_frame_rate_media() {
    let dir = common::scratch("rv-vfr");
    let vfr = dir.join("vfr.mp4");
    splice_testmedia::numbered(
        &vfr,
        &splice_testmedia::Numbered {
            rate: "24",
            seconds: 1.0,
            // Six frames of 1/24 s, then frames of 1/12 s.
            pts: Some("(N + if(gte(N,6), N-6, 0))/24"),
            codec: &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "4"],
            ..Default::default()
        },
    );
    let mut app = common::app(&dir);
    app.run(Command::Import(vec![vfr.clone()])).unwrap();
    common::settle(&mut app);
    let id = common::media_id(&app, &vfr);
    app.run(Command::OpenSource(id)).unwrap();
    // Let the source's decoder open.
    for _ in 0..400 {
        app.source.update(None);
        if app.source.stream_ready() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(app.source.stream_ready());
    let dec = splice_media::VideoDecoder::open(&vfr, &Default::default()).unwrap();
    let index = dec.index().clone();
    let frame_of = |t: Time| {
        let (n, d) = t.as_ratio();
        index.frame_at(splice_media::Rational::new(n, d).unwrap())
    };
    app.focus = splice_app::app::Focus::Source;
    let mut seen = vec![frame_of(app.source.pos)];
    for _ in 0..10 {
        app.run(Command::Action(Action::StepForward)).unwrap();
        seen.push(frame_of(app.source.pos));
    }
    assert_eq!(seen, (0..=10).collect::<Vec<_>>(), "each step shows the next picture");
    app.run(Command::Action(Action::StepBack)).unwrap();
    assert_eq!(frame_of(app.source.pos), 9);
}

#[test]
fn originals_are_preferred_over_proxies_and_relative_paths_resolve() {
    let dir = common::scratch("rv-originals");
    let m = common::media(&dir);
    std::fs::create_dir_all(dir.join("media")).unwrap();
    std::fs::copy(&m.prores, dir.join("media").join("orig.mov")).unwrap();
    std::fs::copy(&m.h264, dir.join("proxy.mp4")).unwrap();
    let project = dir.join("proxies.splice.json");
    write_json(
        &project,
        &serde_json::json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "media": [
            {"id": "o", "name": "Orig", "src": dir.join("proxy.mp4"), "originalSrc": "media/orig.mov", "type": "video", "duration": 2},
            {"id": "f", "name": "Fallback", "src": dir.join("proxy.mp4"), "originalSrc": "/gone/orig.mov", "type": "video", "duration": 2}
        ], "clips": []}),
    );
    let mut app = common::app(&dir);
    app.run(Command::Open(project)).unwrap();
    let p = app.doc.project().clone();
    let o = app.resolve_media(p.media_by_id("o").unwrap()).expect("found");
    assert_eq!(o.path, dir.join("media").join("orig.mov"), "the original, resolved beside the project");
    assert!(!o.proxy);
    let f = app.resolve_media(p.media_by_id("f").unwrap()).expect("found");
    assert_eq!(f.path, dir.join("proxy.mp4"));
    assert!(f.proxy, "playing the proxy is marked as a fallback");
}

#[test]
fn shuttle_tops_out_at_four_times_and_picture_patching_stays_off() {
    let dir = common::scratch("rv-shuttle");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    app.run(Command::Import(vec![m.prores.clone(), m.h264.clone()])).unwrap();
    common::settle(&mut app);
    let a0 = common::media_id(&app, &m.prores);
    app.run(Command::OpenSource(a0)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.focus = splice_app::app::Focus::Program;
    app.run(Command::Seek(Time::ZERO)).unwrap();
    for _ in 0..4 {
        app.run(Command::Action(Action::ShuttleForward)).unwrap();
    }
    assert_eq!(app.transport.rate, 4.0, "J/K/L stop at 4x as in the reference");
    app.run(Command::Action(Action::ShuttleStop)).unwrap();
    let a = common::media_id(&app, &m.prores);
    let b = common::media_id(&app, &m.h264);
    app.run(Command::OpenSource(a)).unwrap();
    app.focus = splice_app::app::Focus::Source;
    for _ in 0..4 {
        app.run(Command::Action(Action::ShuttleForward)).unwrap();
    }
    assert_eq!(app.source.rate, 4.0);
    app.run(Command::Action(Action::ShuttleStop)).unwrap();
    app.run(Command::SetTargets { picture: None, sound: SoundTarget::Track(2) }).unwrap();
    app.run(Command::OpenSource(b)).unwrap();
    assert_eq!(app.source.picture_target, None, "the user's patching is kept");
}

/// An audio engine whose device clock runs at half speed: the program follows it.
struct HalfClock {
    started: Option<(std::time::Instant, Time)>,
}

impl splice_app::program::AudioMonitor for HalfClock {
    fn status(&self) -> String {
        "test clock".into()
    }
    fn play(&mut self, req: &splice_app::program::RenderRequest<'_>) {
        if self.started.is_none() {
            self.started = Some((std::time::Instant::now(), req.time));
        }
    }
    fn stop(&mut self) {
        self.started = None;
    }
    fn clock(&self) -> Option<Time> {
        self.started.map(|(i, t)| t + Time::from_secs_f64(i.elapsed().as_secs_f64() / 2.0).unwrap())
    }
}

#[test]
fn an_audio_clock_is_the_program_master_and_the_sound_preference_applies() {
    let dir = common::scratch("rv-clock");
    let mut app = common::app(&dir);
    app.replace_document(splice_app::document::Document::from_valid(splice_app::document::bench_project(20, None)));
    app.program.audio = Box::new(HalfClock { started: None });
    app.play_program(1.0);
    app.tick_transport();
    std::thread::sleep(Duration::from_millis(400));
    app.tick_transport();
    let t = app.doc.editor.time.as_secs_f64();
    assert!(t > 0.1 && t < 0.3, "the playhead follows the audio clock (0.2 s), not the wall clock (0.4 s): {t}");
    app.stop_program();
    // The Sound preference reaches the program's output too.
    let mut out = splice_app::sound::MixAudio::new(Default::default(), splice_app::sound::null_opener(48_000, 2));
    splice_app::program::AudioMonitor::set_enabled(&mut out, false);
    assert!(splice_app::program::AudioMonitor::status(&out).contains("off"));
}
