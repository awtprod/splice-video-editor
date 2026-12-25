//! Background thumbnails and worker results: no request is lost when the queue overflows, a
//! trimmed clip's first thumbnail is its In point, and a worker that dies is reported.

mod common;

use std::time::{Duration, Instant};

use egui_kittest::Harness;
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::input_colour::Reading;
use splice_app::strips::Strips;
use splice_model::edit::Edge;
use splice_model::edit::ops::PlaceMode;
use splice_model::{FrameRate, Time};

#[test]
fn every_thumbnail_asked_for_is_made_even_past_the_queue_limit() {
    let dir = common::scratch("strips-queue");
    let m = common::media(&dir);
    let ctx = egui::Context::default();
    let mut strips = Strips::new(1);
    let times: Vec<Time> = (0..160).map(|i| Time::from_ratio_round(i * 12, 1000).unwrap()).collect();
    let made = |strips: &mut Strips| {
        times.iter().filter(|t| strips.thumb(&m.h264, &Reading::default(), **t, None, false).is_some()).count()
    };
    // Asked for every frame, as the timeline does, until all are made.
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut n = 0;
    while Instant::now() < deadline {
        strips.take(&ctx);
        n = made(&mut strips);
        if n == times.len() {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(n, times.len(), "thumbnails made ({} still waiting)", strips.pending());
    assert_eq!(strips.pending(), 0);
}

#[test]
fn a_trimmed_clips_first_thumbnail_is_its_in_point() {
    let dir = common::scratch("strips-trim");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let r = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Trim".into(), width: 1280, height: 720, rate: r }).unwrap();
    app.run(Command::Import(vec![m.h264.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &m.h264);
    app.run(Command::OpenSource(id)).unwrap();
    // In at 18 frames (0.75 s): the filmstrip's grid at this zoom is coarser than that.
    app.run(Command::SourceMark(Edge::Start, Some(r.frames(18)))).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    app.timeline.pps = 30.0;
    let mut h = Harness::builder()
        .with_size([1400.0, 900.0])
        .with_accessibility_check(false)
        .build_ui_state(|ui, app: &mut SpliceApp| app.frame(ui), app);
    for _ in 0..4 {
        h.step();
    }
    let want = Strips::key(&m.h264, &Reading::default(), r.frames(18), None, false);
    let keys = h.state().strips.keys();
    assert!(keys.contains(&want), "the first tile shows the In point (750 ms): {keys:?}");
    assert!(!keys.iter().any(|k| k.ms < want.ms), "nothing before the In point is asked for: {keys:?}");
}

#[test]
fn a_worker_that_dies_is_reported_not_waited_for_forever() {
    let job =
        splice_app::interchange::Job::spawn("a job that fails", || panic!("worker failure (expected by this test)"));
    let deadline = Instant::now() + Duration::from_secs(10);
    let outcome = loop {
        if let Some(o) = job.take() {
            break Some(o);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        matches!(outcome, Some(splice_app::interchange::Outcome::Failed(_))),
        "a dead worker is reported as failed"
    );
}
