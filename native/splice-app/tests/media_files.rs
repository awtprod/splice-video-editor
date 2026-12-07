//! The bins find their rows' files off the interface thread: drawing the list looks at no file,
//! and a file that goes missing turns its row offline (the worker looks again while it shows).

mod common;

use std::time::{Duration, Instant};

use common::gui::harness;
use egui::Event;
use splice_app::commands::Command;

#[test]
fn the_bins_list_looks_for_no_file_on_the_interface_thread_and_sees_a_file_go_missing() {
    let dir = common::scratch("bins-files");
    let m = common::media(&dir);
    let gone = dir.join("goes-missing.mov");
    std::fs::copy(&m.prores, &gone).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Import(vec![m.prores.clone(), m.h264.clone(), m.tone.clone(), gone.clone()])).unwrap();
    common::wait_probes(&mut app);
    let mut h = harness(app, None, [1600.0, 1000.0]);
    // The first answers come from the worker.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        h.step();
        let base = h.state().doc.base_dir().map(std::path::Path::to_path_buf);
        let items: Vec<_> = h.state().doc.project().media.clone();
        let known = items.iter().all(|it| h.state_mut().media_files.file(it, base.as_deref()).is_some());
        if known {
            break;
        }
        assert!(Instant::now() < deadline, "the worker never answered");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Forty redraws over the list, the pointer moving: no file looked at on this thread.
    let before = splice_app::document::resolved_on_this_thread();
    for i in 0..40 {
        h.event(Event::PointerMoved(egui::pos2(60.0 + (i % 9) as f32 * 20.0, 640.0 + (i % 4) as f32 * 20.0)));
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    let looked = splice_app::document::resolved_on_this_thread() - before;
    assert_eq!(looked, 0, "the interface thread looked for media files {looked} times over 40 redraws");
    // The file goes missing: its row turns offline within a recheck, found by the worker.
    std::fs::remove_file(&gone).unwrap();
    let item = h.state().doc.project().media.iter().find(|it| it.src.ends_with("goes-missing.mov")).cloned().unwrap();
    let deadline = Instant::now() + splice_app::media_files::RECHECK * 3;
    loop {
        h.step();
        let base = h.state().doc.base_dir().map(std::path::Path::to_path_buf);
        if h.state_mut().media_files.file(&item, base.as_deref()) == Some(None) {
            break;
        }
        assert!(Instant::now() < deadline, "the missing file's row never turned offline");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(splice_app::document::resolved_on_this_thread() - before, 0, "still none on this thread");
}
