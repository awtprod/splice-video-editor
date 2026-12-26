//! File > RAW decoders…, and a `.braw` file imported before anything on the computer reads its
//! picture (in its own test binary: the settings folder's variable is process-wide).

mod common;

use common::gui::{browse_to, browser_listed, harness, shoot, step_until};

use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;
use splice_app::dialogs::Dialog;

fn ready(a: &SpliceApp) -> bool {
    matches!(&a.dialog, Some(Dialog::RawDecoders(w)) if w.ready())
}

#[test]
fn the_window_says_what_is_there_and_takes_a_path_and_a_braw_brings_its_sound() {
    let dir = common::scratch("raw-decoders");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    // SAFETY: set before the application starts; nothing else in this test binary touches the
    // environment.
    unsafe {
        std::env::set_var("SPLICE_DATA_DIR", &data);
        for v in ["SPLICE_BRAW_SDK", "SPLICE_RAW_DECODERS", "SPLICE_REDLINE"] {
            std::env::remove_var(v);
        }
    }
    // What FFmpeg finds in a .braw: a QuickTime file with sound it reads (and a picture it does not,
    // left out here).
    let clip = dir.join("A001_C001.braw");
    splice_testmedia::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=2:sample_rate=48000",
        "-ac",
        "2",
        "-c:a",
        "pcm_s24le",
        "-f",
        "mov",
        clip.to_str().unwrap(),
    ]);
    let info = splice_app::probe::probe(&clip).unwrap();
    assert_eq!((info.audio_channels, info.audio_rate), (2, 48000));
    assert!((info.duration.as_secs_f64() - 2.0).abs() < 0.01, "{:?}", info.duration);
    assert_eq!(info.raw.as_ref().map(|r| r.0.as_str()), Some("braw"));

    let mut h = harness(common::app(&dir), None, [1400.0, 900.0]);
    h.get_by_label("File").click();
    h.step();
    h.step();
    h.get_by_label("RAW decoders…").click();
    step_until(&mut h, "the decoders are looked for", ready);
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label("Blackmagic RAW (BRAW)");
    h.get_by_label("Install Blackmagic RAW, free from blackmagicdesign.com/support, or DaVinci Resolve: Splice finds its library by itself.");
    shoot(&mut h, "raw-decoders");

    // What is found on a slow computer comes into a window that is open: its buttons are where they
    // stay, and do not move away under the pointer.
    let list = |h: &mut egui_kittest::Harness<'_, SpliceApp>, mut l: Vec<_>| {
        if let Some(Dialog::RawDecoders(w)) = &mut h.state_mut().dialog {
            std::mem::swap(&mut w.found, &mut l);
        }
        for _ in 0..3 {
            h.step();
        }
        l
    };
    let found = list(&mut h, Vec::new());
    assert!(h.query_by_label("Choose for Blackmagic RAW (BRAW)").is_none());
    list(&mut h, found);
    let at = h.get_by_label("Choose for Blackmagic RAW (BRAW)").rect();
    for _ in 0..10 {
        h.step();
        assert_eq!(h.get_by_label("Choose for Blackmagic RAW (BRAW)").rect(), at);
    }

    // Something that is no decoder is refused where one looks.
    let text = dir.join("notes.txt");
    std::fs::write(&text, "x").unwrap();
    let choose = |h: &mut egui_kittest::Harness<'_, SpliceApp>, p: &std::path::Path| {
        h.get_by_label("Choose for Blackmagic RAW (BRAW)").click();
        h.step();
        browse_to(h, p.parent().unwrap());
        browser_listed(h);
        if let Some(Dialog::File(b)) = &mut h.state_mut().dialog {
            b.selected = [p.to_path_buf()].into();
        }
        h.step();
        h.get_by_label("Choose").click();
        h.step();
        step_until(h, "it is looked at", ready);
        h.step();
    };
    let program = dir.join(format!("braw-bridge{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
    choose(&mut h, &program);
    h.get_by_label(&format!("Ready: braw-bridge{}", std::env::consts::EXE_SUFFIX));
    assert!(std::fs::read_to_string(data.join("raw-decoders.json")).unwrap().contains("braw-bridge"));
    if cfg!(not(windows)) {
        choose(&mut h, &text);
        h.get_by_label_contains("does not have execute permission");
        h.get_by_label(&format!("Ready: braw-bridge{}", std::env::consts::EXE_SUFFIX));
    }
    h.get_by_label("Find by itself").click();
    h.step();
    step_until(&mut h, "looked for again", ready);
    h.step();
    assert!(h.query_by_label("Find by itself").is_none());
    h.get_by_label("Close").click();
    h.step();
    h.step();
    assert!(h.state().dialog.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}
