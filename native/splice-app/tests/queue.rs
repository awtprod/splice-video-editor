//! Delivery through the interface, on the software GPU: the render queue (jobs keep the project
//! as it was, one at a time, the write rule again when a job starts, cancel, retry, reveal, the
//! question before quitting drops them) and the Export dialog (presets, quality, bit rate and
//! size, the encoder named, Browse…, what is remembered).

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{browse_to, gpu_app, harness, shoot, step_until};
use egui::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::Command;
use splice_app::dialogs::Dialog;
use splice_app::export::{ExportSettings, Mixdown};
use splice_app::queue::State;
use splice_app::recipe::VideoRate;
use splice_model::FrameRate;
use splice_model::edit::ops::PlaceMode;

/// One software GPU: one test at a time.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The FFmpeg a test's preferences name: the one the tests make their media with, which CI does
/// not have on PATH (`None`: look there).
fn users_ffmpeg() -> Option<PathBuf> {
    std::env::var_os("SPLICE_TEST_FFMPEG").map(PathBuf::from)
}

/// `repeats` two-second clips in a small sequence.
fn cut(app: &mut SpliceApp, m: &common::Media, repeats: usize) {
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Delivery".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::Import(vec![m.prores.clone()])).unwrap();
    common::wait_probes(app);
    app.run(Command::OpenSource(common::media_id(app, &m.prores))).unwrap();
    for _ in 0..repeats {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
}

fn settings(dir: &Path, name: &str) -> ExportSettings {
    let mut s = ExportSettings::new(name, dir);
    s.preset = "prores_proxy".into();
    s
}

fn frames(path: &Path) -> String {
    splice_testmedia::ffprobe_json(&[
        "-v",
        "error",
        "-count_frames",
        "-select_streams",
        "v",
        "-show_entries",
        "stream=nb_read_frames",
        "-of",
        "csv=p=0",
        path.to_str().unwrap(),
    ])
    .trim()
    .trim_end_matches(',')
    .to_string()
}

fn steps(h: &mut Harness<'_, SpliceApp>, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

fn click(h: &mut Harness<'_, SpliceApp>, label: &str) {
    // A new modal sizes itself invisibly on its first frame.
    steps(h, 2);
    h.get_by_role_and_label(Role::Button, label).click();
    steps(h, 2);
}

fn open_export(h: &mut Harness<'_, SpliceApp>) {
    h.get_by_label("File").click();
    steps(h, 2);
    h.get_by_label("Export…").click();
    steps(h, 2);
}

fn dialog(h: &Harness<'_, SpliceApp>) -> ExportSettings {
    match &h.state().dialog {
        Some(Dialog::Export(s, _)) => (**s).clone(),
        _ => panic!("the export dialog is open"),
    }
}

fn states(a: &SpliceApp) -> Vec<State> {
    a.queue.jobs.iter().map(|j| j.state.clone()).collect()
}

fn all_done(a: &SpliceApp) -> bool {
    a.queue.unfinished() == 0
}

/// Steps frames until every export has ended. An export may be slow (Windows' software GPU
/// renders two or three frames a second), but not stand still: a minute without a new frame,
/// or a job starting or ending, fails.
fn exported(h: &mut Harness<'_, SpliceApp>, what: &str, mut seen: impl FnMut(&SpliceApp)) {
    let at = |a: &SpliceApp| (states(a), a.export.as_ref().map(|j| (j.progress(), j.stage())));
    let (mut last, mut moved) = (at(h.state()), Instant::now());
    while !all_done(h.state()) {
        h.step();
        seen(h.state());
        let now = at(h.state());
        if now != last {
            (last, moved) = (now, Instant::now());
        }
        assert!(moved.elapsed() < Duration::from_secs(60), "{what} stands still: {last:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn queued_exports_run_in_turn_and_keep_the_project_as_it_was() {
    let _serial = serial();
    let dir = common::scratch("queue-snapshot");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.record_opens = Some(Vec::new());
    cut(&mut app, &m, 1);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    // From the dialog: the first job starts, the second waits behind it.
    open_export(&mut h);
    let mut s = settings(&dir, "one");
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s.clone()), None));
    click(&mut h, "Add to queue");
    assert!(h.state().dialog.is_none(), "nothing covers the work");
    s.path = dir.join("one-again.mov");
    h.state_mut().queue_export(s).unwrap();
    // Editing goes on: a second clip, exported behind them, then another project altogether.
    h.state_mut().run(Command::Place(PlaceMode::Append)).unwrap();
    h.state_mut().queue_export(settings(&dir, "two")).unwrap();
    steps(&mut h, 2);
    let now = states(h.state());
    assert_eq!(now.iter().filter(|s| **s == State::Running).count(), 1, "one at a time: {now:?}");
    assert_eq!(now[2], State::Waiting);
    shoot(&mut h, "queue-01-running");
    let rate = FrameRate::new(25, 1).unwrap();
    h.state_mut().run(Command::NewProject { name: "Another".into(), width: 320, height: 240, rate }).unwrap();
    let mut most = 0;
    exported(&mut h, "the queue", |a| {
        most = most.max(states(a).iter().filter(|s| **s == State::Running).count());
    });
    assert_eq!(most, 1, "never two at once");
    let now = states(h.state());
    assert!(now.iter().all(|s| matches!(s, State::Done(..))), "{now:?}");
    assert!(h.state().dialog.is_none(), "a finished job covers nothing");
    assert_eq!(frames(&dir.join("one.mov")), "48", "the sequence as it was when queued");
    assert_eq!(frames(&dir.join("one-again.mov")), "48");
    assert_eq!(frames(&dir.join("two.mov")), "96");
    steps(&mut h, 2);
    shoot(&mut h, "queue-02-done");
    // Reveal opens the folder; Clear finished empties the list.
    h.get_all_by_role_and_label(Role::Button, "Show in folder").next().unwrap().click();
    steps(&mut h, 2);
    let opened = h.state().record_opens.clone().unwrap();
    assert_eq!(opened.len(), 1);
    assert!(splice_app::guard::same_file(Path::new(&opened[0]).join("one.mov").as_path(), &dir.join("one.mov")));
    click(&mut h, "Clear finished");
    assert!(h.state().queue.jobs.is_empty());
}

#[test]
fn a_waiting_job_never_writes_over_what_appeared_or_is_read_since() {
    let _serial = serial();
    let dir = common::scratch("queue-guard");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m, 1);
    app.queue_export(settings(&dir, "first")).unwrap();
    app.queue_export(settings(&dir, "second")).unwrap();
    // Two jobs never write one file, however it is named, nor one caption file.
    let e = app.queue_export(settings(&dir.join("..").join(dir.file_name().unwrap()), "second")).unwrap_err();
    assert!(e.contains("already writes"), "{e}");
    // The project's own media is refused when it is added.
    let mut own = settings(&dir, "x");
    own.path = m.prores.clone();
    own.replace = Some(m.prores.clone());
    assert!(app.queue_export(own).unwrap_err().contains("media file"));
    assert_eq!(app.queue.jobs.len(), 2);
    let out = dir.join("second.mov");
    std::fs::write(&out, b"someone else's file").unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    h.state_mut().show_tab(Tab::Queue);
    exported(&mut h, "the queue", |_| ());
    steps(&mut h, 2);
    let now = states(h.state());
    assert!(matches!(now[0], State::Done(..)), "{now:?}");
    assert!(
        matches!(&now[1], State::Failed(why, files) if why.contains("already exists") && files.len() == 1),
        "{now:?}"
    );
    assert_eq!(std::fs::read(&out).unwrap(), b"someone else's file", "nothing was replaced");
    shoot(&mut h, "queue-03-file-appeared");
    // Replacing it is the person's decision.
    click(&mut h, "Replace and retry");
    exported(&mut h, "the retry", |_| ());
    assert!(matches!(states(h.state())[1], State::Done(..)));
    assert_eq!(frames(&out), "48");
}

#[test]
fn a_job_is_cancelled_retried_and_removed_from_the_panel() {
    let _serial = serial();
    let dir = common::scratch("queue-cancel");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m, 2);
    app.queue_export(settings(&dir, "a")).unwrap();
    app.queue_export(settings(&dir, "b")).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h, 2);
    // The waiting one goes; the running one stops and leaves nothing.
    click(&mut h, "Remove");
    assert_eq!(h.state().queue.jobs.len(), 1);
    click(&mut h, "Cancel export");
    exported(&mut h, "the cancelled job", |_| ());
    assert_eq!(states(h.state()), [State::Cancelled]);
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("partial") || n == "a.mov")
        .collect();
    assert!(left.is_empty(), "{left:?}");
    click(&mut h, "Retry");
    exported(&mut h, "the retry", |_| ());
    assert!(matches!(states(h.state())[0], State::Done(..)));
    assert_eq!(frames(&dir.join("a.mov")), "96");
}

#[test]
fn quitting_says_which_exports_it_drops() {
    let _serial = serial();
    let dir = common::scratch("queue-quit");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m, 6);
    app.doc.save(Some(&dir.join("p.splice"))).unwrap();
    app.queue_export(settings(&dir, "a")).unwrap();
    app.queue_export(settings(&dir, "b")).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h, 2);
    h.state_mut().request_quit();
    steps(&mut h, 3);
    assert!(!h.state().close_now && !h.state().allow_close, "it asks first");
    h.get_by_label_contains("one is running and one is waiting");
    shoot(&mut h, "queue-04-quit");
    click(&mut h, "Keep working");
    assert!(h.state().dialog.is_none() && h.state().queue.unfinished() == 2, "both go on");
    // Through the unsaved-changes question too, and "Don't save" is forgotten on staying.
    h.state_mut().run(Command::AddTrack(splice_model::schema::TrackKind::Video)).unwrap();
    h.state_mut().request_quit();
    click(&mut h, "Don't save");
    assert!(matches!(h.state().dialog, Some(Dialog::QueueQuit)));
    click(&mut h, "Keep working");
    assert!(!h.state().discard_on_exit, "the unsaved work is protected again");
    h.state_mut().request_quit();
    click(&mut h, "Don't save");
    click(&mut h, "Quit and drop them");
    assert!(h.state().allow_close, "it closes");
    assert!(h.state().export.is_none() && h.state().queue.waiting() == 0);
    assert!(!dir.join("a.mov").exists() && !dir.join("b.mov").exists());
}

#[test]
fn the_dialog_offers_presets_quality_and_a_size_and_remembers_them() {
    let _serial = serial();
    let dir = common::scratch("queue-dialog");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.prefs.ffmpeg = users_ffmpeg();
    cut(&mut app, &m, 2);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    open_export(&mut h);
    let preset = |h: &Harness<'_, SpliceApp>| h.get_by_role_and_label(Role::ComboBox, "Preset").value();
    steps(&mut h, 2);
    assert_eq!(preset(&h).as_deref(), Some("ProRes master"), "what was always the default");
    h.get_by_role_and_label(Role::ComboBox, "Preset").click();
    steps(&mut h, 2);
    h.get_by_label("YouTube and Vimeo, 1080p").click();
    steps(&mut h, 2);
    assert_eq!(preset(&h).as_deref(), Some("YouTube and Vimeo, 1080p"));
    // The list opens again (once with the encoder named beside it).
    let ctx = h.ctx.clone();
    step_until(&mut h, "the encoder check", |a| {
        splice_app::encoders::state("h264", a.prefs.ffmpeg.as_deref(), &ctx).is_some()
    });
    steps(&mut h, 2);
    h.get_by_role_and_label(Role::ComboBox, "Preset").click();
    steps(&mut h, 4);
    shoot(&mut h, "queue-06-presets-again");
    h.get_by_label("Review copy (small, up to 720p)");
    h.get_by_label("YouTube and Vimeo, 4K").click();
    steps(&mut h, 2);
    assert_eq!(dialog(&h).size, Some((3840, 2160)));
    h.get_by_role_and_label(Role::ComboBox, "Preset").click();
    steps(&mut h, 2);
    h.get_by_label("YouTube and Vimeo, 1080p").click();
    steps(&mut h, 2);
    let s = dialog(&h);
    assert_eq!((s.preset.as_str(), s.size), ("h264", Some((1920, 1080))));
    assert_eq!((s.quality, s.sound_rate), (VideoRate::Bits(16_000_000), 320_000));
    assert_eq!(s.path.extension().unwrap(), "mp4");
    // 4.004 s at 16.32 Mb/s.
    h.get_by_label("About 8 MB for 4 s");
    // The encoder is named, or how to get one is said, once it has been checked.
    let ctx = h.ctx.clone();
    step_until(&mut h, "the encoder check", |a| {
        splice_app::encoders::state("h264", a.prefs.ffmpeg.as_deref(), &ctx).is_some()
    });
    steps(&mut h, 2);
    let found = splice_app::encoders::find("h264", users_ffmpeg().as_deref());
    match &found {
        Ok(f) => {
            let tail = f.what[1..].to_string();
            h.get_by_label_contains(&tail);
        }
        Err(_) => {
            h.get_by_label_contains("install FFmpeg");
        }
    }
    shoot(&mut h, "queue-05-dialog");
    // A quality has no size beforehand, and the preset is no longer that one.
    h.get_by_role_and_label(Role::RadioButton, "Small file").click();
    steps(&mut h, 2);
    assert_eq!(dialog(&h).quality, VideoRate::Small);
    h.get_by_label_contains("Depends on the picture");
    assert_eq!(preset(&h).as_deref(), Some("Custom"));
    // Browse…: another folder and name, the format's extension added, the rest as it was.
    let folder = dir.join("deliveries");
    std::fs::create_dir_all(&folder).unwrap();
    click(&mut h, "Browse…");
    browse_to(&mut h, &folder);
    match &mut h.state_mut().dialog {
        Some(Dialog::File(b)) => {
            assert_eq!(b.name, "Delivery.mp4", "the file's own name is offered");
            b.name = "review v1.2".into();
        }
        _ => panic!("the file browser is open"),
    }
    click(&mut h, "Choose");
    let s = dialog(&h);
    assert_eq!(s.path.file_name().unwrap(), "review v1.2.mp4");
    assert_eq!((s.quality, s.size), (VideoRate::Small, Some((1920, 1080))), "nothing else changed");
    if found.is_err() {
        return;
    }
    click(&mut h, "Export");
    assert!(matches!(h.state().dialog, Some(Dialog::ExportRunning)));
    // Its progress need not cover the work.
    click(&mut h, "Keep editing");
    assert!(h.state().dialog.is_none());
    exported(&mut h, "the export", |_| ());
    let now = states(h.state());
    assert!(matches!(&now[0], State::Done(text, _) if text.contains("1920×1080")), "{now:?}");
    assert!(h.state().dialog.is_none(), "nothing pops up over the work");
    assert_eq!(frames(&folder.join("review v1.2.mp4")), "96");
    // Next time, and after a restart, the folder and the format are the last ones used.
    open_export(&mut h);
    let s = dialog(&h);
    assert_eq!((s.preset.as_str(), s.quality, s.sound_rate), ("h264", VideoRate::Small, 320_000));
    assert!(splice_app::guard::same_file(s.path.parent().unwrap(), &folder), "{}", s.path.display());
    let again = common::app(&dir);
    assert_eq!(again.prefs.last_export, h.state().prefs.last_export);
}

/// With no encoder, the dialog refuses and stays open; nothing starts only to fail.
#[test]
fn an_export_with_no_encoder_is_refused_in_the_dialog() {
    let _serial = serial();
    let dir = common::scratch("queue-no-encoder");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m, 1);
    // Named, and not there: the one on PATH is not used instead.
    app.prefs.ffmpeg = Some(dir.join("no-such-ffmpeg"));
    if splice_app::encoders::find("h264", app.prefs.ffmpeg.as_deref()).is_ok() {
        println!("skipped: this computer has its own H.264 encoder");
        return;
    }
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    open_export(&mut h);
    let mut s = dialog(&h);
    s.preset = "h264".into();
    s.with_extension();
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s), None));
    let ctx = h.ctx.clone();
    step_until(&mut h, "the encoder check", |a| {
        splice_app::encoders::state("h264", a.prefs.ffmpeg.as_deref(), &ctx).is_some()
    });
    for button in ["Export", "Add to queue"] {
        click(&mut h, button);
        assert!(h.state().queue.jobs.is_empty(), "{button} started nothing");
        assert_eq!(dialog(&h).preset, "h264", "the dialog stays, as it was");
        h.get_by_label_contains("No encoder here can write this format");
    }
    shoot(&mut h, "queue-07-no-encoder");
}

/// The bit rate and quality chosen reach the file, through whichever encoder is here.
#[test]
fn the_rates_chosen_reach_the_file() {
    let _serial = serial();
    let dir = common::scratch("queue-rates");
    let m = common::media(&dir);
    let Some((mut app, _rs)) = gpu_app(&dir) else { return };
    app.prefs.ffmpeg = users_ffmpeg();
    if let Err(why) = splice_app::encoders::find("h264", app.prefs.ffmpeg.as_deref()) {
        println!("skipped: {why}");
        return;
    }
    cut(&mut app, &m, 1);
    let mut export = |name: &str, quality: VideoRate, mixdown: Mixdown, sound_rate: u32| -> PathBuf {
        let mut s = ExportSettings::new(name, &dir);
        s.preset = "h264".into();
        s.with_extension();
        s.size = Some((1280, 720));
        (s.quality, s.mixdown, s.sound_rate) = (quality, mixdown, sound_rate);
        let out = s.path.clone();
        app.queue_export(s).unwrap();
        while !all_done(&app) {
            app.take_export();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(app.queue.jobs.last().unwrap().state, State::Done(..)), "{:?}", states(&app));
        out
    };
    let size = |p: &Path| std::fs::metadata(p).unwrap().len();
    let high = size(&export("high", VideoRate::High, Mixdown::None, 0));
    let small = size(&export("small", VideoRate::Small, Mixdown::None, 0));
    assert!(high * 10 > small * 13, "High is larger than Small file: {high} and {small} bytes");
    let slow = size(&export("slow", VideoRate::Bits(500_000), Mixdown::None, 0));
    let fast = size(&export("fast", VideoRate::Bits(3_000_000), Mixdown::None, 0));
    assert!(fast > slow * 2, "the bit rate is what was asked: {slow} and {fast} bytes");
    let rate = |p: &Path| -> f64 {
        let args = ["-v", "error", "-select_streams", "a", "-show_entries", "stream=bit_rate", "-of", "csv=p=0"];
        let args: Vec<&str> = args.into_iter().chain([p.to_str().unwrap()]).collect();
        splice_testmedia::ffprobe_json(&args).trim().trim_end_matches(',').parse().unwrap()
    };
    let (low, full) = (
        rate(&export("sound-low", VideoRate::Small, Mixdown::Stereo, 128_000)),
        rate(&export("sound-full", VideoRate::Small, Mixdown::Stereo, 320_000)),
    );
    assert!(low < 150_000.0 && full > low * 1.3, "the sound's bit rate is what was asked: {low} and {full}");
}

/// A layout saved before the queue had a panel keeps its arrangement and gains the panel.
#[test]
fn an_older_layout_gains_the_queue_panel() {
    let mut old = splice_app::app::default_layout();
    let at = old.find_tab(&Tab::Queue).unwrap();
    old.remove_tab(at);
    let mixer = old.find_tab(&Tab::Mixer).unwrap();
    old.set_active_tab(mixer).unwrap();
    let dir = common::scratch("queue-layout");
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::write(dir.join("config/layout.ron"), ron::to_string(&old).unwrap()).unwrap();
    let app = common::app(&dir);
    assert!(app.dock.find_tab(&Tab::Queue).is_some());
    let mixer = app.dock.find_tab(&Tab::Mixer).unwrap();
    let kept = format!("{:?}", app.dock[mixer.surface][mixer.node].get_leaf().unwrap().active);
    assert_eq!(kept, format!("{:?}", mixer.tab), "the arrangement is the saved one, not the default");
}
