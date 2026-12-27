//! The timeline's In to Out range: the Out mark is stored as the end of the frame it marks, so the
//! exported range and the shaded range end there and not a frame later.

mod common;

use std::time::Duration;

use splice_app::commands::Command;
use splice_app::keymap::Action;
use splice_model::{FrameRate, Time};

fn app(name: &str) -> (splice_app::app::SpliceApp, std::path::PathBuf, FrameRate) {
    let dir = common::scratch(name);
    let mut app = common::app(&dir);
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Range".into(), width: 640, height: 360, rate }).unwrap();
    for s in [0, 4, 8] {
        app.run(Command::NewTitle { at: Time::from_secs(s) }).unwrap();
    }
    (app, dir, rate)
}

/// An In on frame 0 and an Out on frame 99 mark 100 frames.
fn mark(app: &mut splice_app::app::SpliceApp, rate: FrameRate) {
    app.run(Command::Seek(Time::ZERO)).unwrap();
    app.run(Command::Action(Action::MarkIn)).unwrap();
    app.run(Command::Seek(rate.frames(99))).unwrap();
    app.run(Command::Action(Action::MarkOut)).unwrap();
}

#[test]
fn the_out_mark_is_stored_as_the_end_of_its_frame() {
    let (mut app, _dir, rate) = app("range-stored");
    mark(&mut app, rate);
    let m = app.doc.project().marks.clone().unwrap();
    assert_eq!((m.mark_in, m.mark_out), (Some(Time::ZERO), Some(rate.frames(100))));
    assert_eq!(splice_app::timeline_io::marked_span(app.doc.project()), Some((Time::ZERO, rate.frames(100))));
}

#[test]
fn exporting_in_to_out_has_exactly_the_marked_frames() {
    let (mut app, dir, rate) = app("range-export");
    mark(&mut app, rate);
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let s = splice_app::timeline_io::TimelineExport {
        formats: vec!["fcpxml".into()],
        in_out: true,
        ..splice_app::timeline_io::TimelineExport::new("Range", &out)
    };
    app.run(Command::ExportTimeline(Box::new(s))).unwrap();
    app.wait_background(Duration::from_secs(60));
    let xml = std::fs::read_to_string(out.join("Range.fcpxml")).expect("the FCPXML");
    // 100 frames at 25 a second are 4 s; a frame more would be 101/25 s.
    assert!(xml.contains(r#"<sequence format="r1" duration="4s""#), "{xml}");
}

/// Go to Out goes to the frame the mark was made on, so marking there again changes nothing.
#[test]
fn go_to_out_goes_to_the_marked_frame() {
    let (mut app, _dir, rate) = app("range-go-out");
    mark(&mut app, rate);
    let marks = app.doc.project().marks.clone();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    app.run(Command::Action(Action::GoOut)).unwrap();
    assert_eq!(app.doc.editor.time, rate.frames(99));
    app.run(Command::Action(Action::MarkOut)).unwrap();
    assert_eq!(app.doc.project().marks, marks);
    app.run(Command::Action(Action::GoIn)).unwrap();
    assert_eq!(app.doc.editor.time, Time::ZERO);
}
