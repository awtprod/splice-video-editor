//! Playing comfortably, through scripted interface sessions on the software GPU: the playback
//! resolution (its menu, playing against paused, what it must never touch), the count of dropped
//! frames, and the picture alone on a screen.

mod common;

use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, shoot, step_until};
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::Command;
use splice_app::export::{ExportSettings, Mixdown};
use splice_app::prefs::Prefs;
use splice_app::program::Drawn;
use splice_app::resolution::Resolution;
use splice_model::edit::ops::PlaceMode;
use splice_model::{FrameRate, Time};

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A 1080p sequence of the test ProRes clip.
fn one_clip(app: &mut SpliceApp, media: &std::path::Path) {
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Playback".into(), width: 1920, height: 1080, rate }).unwrap();
    app.run(Command::Import(vec![media.to_path_buf()])).unwrap();
    common::wait_probes(app);
    let id = common::media_id(app, media);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
}

/// Waits for the paused monitor to show the playhead's frame as it is asked for now.
fn settle(h: &mut Harness<'_, SpliceApp>) {
    for _ in 0..3 {
        h.step();
    }
    step_until(h, "the paused picture", |a| {
        a.program.last == Drawn::Picture && a.program.renderer.shown() == Some((a.doc.editor.time, false))
    });
}

fn monitor(h: &Harness<'_, SpliceApp>) -> Vec<u8> {
    let a = h.state();
    a.program.view.read_display(a.gpu.as_ref().unwrap()).unwrap().2
}

fn exported(h: &mut Harness<'_, SpliceApp>, name: &str) -> Vec<u8> {
    let dir = h.state().config_dir.clone();
    let out = dir.join(name);
    let mut s = ExportSettings::new(name, &dir);
    s.path = out.clone();
    s.mixdown = Mixdown::None;
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(h, "the export", |a| a.export.is_none());
    h.step();
    if let Some(close) = h.query_by_label("Close") {
        close.click();
        h.step();
        h.step();
    }
    let out = out.to_str().unwrap();
    splice_testmedia::ffmpeg_output(&["-i", out, "-frames:v", "12", "-f", "rawvideo", "-"])
}

#[test]
fn the_playback_resolution_is_for_the_monitor_only() {
    let _one = serial();
    let dir = common::scratch("resolution");
    let media = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    one_clip(&mut app, &media.prores);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    settle(&mut h);
    let whole = monitor(&h);
    let export = exported(&mut h, "whole.mov");
    assert_eq!(h.state().paused_resolution(), Resolution::Full);

    // The menu in the monitor's row: a quarter while playing.
    // (The clip's input colour is "Automatic" too, in the inspector on the right.)
    h.get_all_by_label("Automatic").min_by_key(|n| n.rect().left() as i32).expect("the menu").click();
    h.step();
    h.step();
    shoot(&mut h, "playback-resolution-menu");
    h.get_all_by_label("1/4").next().expect("the choice while playing").click();
    h.step();
    h.step();
    assert_eq!(h.state().prefs.playback_resolution, Resolution::Quarter);
    assert_eq!(Prefs::load(&h.state().config_dir).playback_resolution, Resolution::Quarter, "kept");
    settle(&mut h);
    assert!(monitor(&h) == whole, "paused, the monitor stays whole");

    h.state_mut().play_program(1.0);
    step_until(&mut h, "a quarter picture", |a| {
        a.program.renderer.halvings() == 2 && a.program.renderer.shown().is_some_and(|s| s.1)
    });
    let placed = h.state().program.last.clone();
    assert_eq!(placed, Drawn::Picture);
    h.state_mut().stop_program();
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    settle(&mut h);
    assert_eq!(h.state().program.renderer.halvings(), 0);
    assert!(monitor(&h) == whole, "and whole again once it stops");

    // Paused at a quarter too: less sharp, in the same place, and whole for the scopes.
    h.state_mut().run(Command::PausedResolution(Resolution::Quarter)).unwrap();
    settle(&mut h);
    step_until(&mut h, "a quarter picture at rest", |a| a.program.renderer.halvings() == 2);
    let small = monitor(&h);
    let (p, composed) = (h.state().doc.project(), h.state().program.view.composed);
    assert_eq!(composed, (p.width.div_ceil(4), p.height.div_ceil(4)), "less is composed, not just decoded");
    assert_eq!(small.len(), whole.len(), "the monitor keeps its size");
    assert!(small != whole);
    let mean =
        small.iter().zip(&whole).map(|(a, b)| u64::from(a.abs_diff(*b))).sum::<u64>() as f64 / whole.len() as f64;
    assert!(mean < 8.0, "the same picture, less sharp: {mean} on average");
    shoot(&mut h, "playback-paused-quarter");
    assert!(exported(&mut h, "quarter.mov") == export, "the export does not see the monitor's resolution");
    h.state_mut().show_tab(Tab::Scopes);
    settle(&mut h);
    step_until(&mut h, "the whole picture for the scopes", |a| {
        a.program.renderer.halvings() == 0 && a.program.renderer.scopes().is_some()
    });
}

/// Every timeline frame that passes is either shown or counted as dropped, however fast the
/// machine is, and the count starts again with the next playback.
#[test]
fn every_frame_that_passes_is_shown_or_counted_as_dropped() {
    let _one = serial();
    let dir = common::scratch("dropped");
    let media = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    one_clip(&mut app, &media.prores);
    let rate = app.doc.project().frame_rate;
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    settle(&mut h);
    h.state_mut().play_program(1.0);
    let shown = |a: &SpliceApp| {
        assert!(!matches!(a.program.last, Drawn::Unavailable(_)), "a frame was not drawn: {:?}", a.program.last);
        a.program.renderer.shown().filter(|s| s.1).map(|s| rate.frame_floor(s.0))
    };
    step_until(&mut h, "the first picture", |a| shown(a).is_some());
    let first = shown(h.state()).unwrap();
    let mut said = false;
    while h.state().transport.rate != 0.0 {
        // An interface that is held up now and then: frames pass unseen.
        std::thread::sleep(Duration::from_millis(100));
        h.step();
        let a = h.state();
        if let (Some(last), true) = (shown(a), a.transport.rate != 0.0) {
            let (seen, dropped) = (a.transport.shown, a.transport.dropped);
            assert_eq!(seen + dropped, (last - first + 1) as u64, "frame {last} from {first}: {seen} and {dropped}");
            said |= dropped > 0 && h.query_by_label_contains(" dropped").is_some();
        }
    }
    assert!(h.state().transport.dropped > 0, "ten steps a second cannot show 24 frames");
    assert!(said, "the monitor says so");
    // Switched off, it does not.
    h.state_mut().run(Command::ShowDropped(false)).unwrap();
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    h.state_mut().play_program(1.0);
    step_until(&mut h, "the next playback", |a| {
        if let Drawn::Unavailable(why) = &a.program.last {
            println!("a picture could not be drawn: {why}");
        }
        shown(a).is_some_and(|f| f < 12) && a.transport.shown > 0
    });
    // (Not compared with the first one's: that is short if its first picture came late.)
    let (t, last) = (&h.state().transport, shown(h.state()).unwrap());
    assert!(t.shown + t.dropped <= last as u64 + 1, "counted on: {} and {} at {last}", t.shown, t.dropped);
    assert!(h.query_by_label_contains(" dropped").is_none());
    h.state_mut().stop_program();
}

#[test]
fn the_picture_alone_on_a_screen_plays_and_leaves() {
    let _one = serial();
    let dir = common::scratch("full-screen");
    let media = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    one_clip(&mut app, &media.prores);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    settle(&mut h);
    press(&mut h, Modifiers::CTRL, Key::Backtick);
    step_until(&mut h, "the window", |a| a.full_screen.size().is_some());
    settle(&mut h);
    shoot(&mut h, "playback-full-screen");
    // Its keys are the editor's: Space plays, I marks, though the window has the focus.
    h.state().full_screen.press((Key::Space, None, Modifiers::NONE));
    step_until(&mut h, "playing", |a| a.transport.rate == 1.0);
    h.state().full_screen.press((Key::Space, None, Modifiers::NONE));
    step_until(&mut h, "stopped", |a| a.transport.rate == 0.0);
    h.state().full_screen.press((Key::I, None, Modifiers::NONE));
    step_until(&mut h, "the In mark", |a| a.doc.project().marks.as_ref().is_some_and(|m| m.mark_in.is_some()));
    press(&mut h, Modifiers::NONE, Key::Escape);
    let deadline = Instant::now() + Duration::from_secs(20);
    while h.state().full_screen.is_open() {
        assert!(Instant::now() < deadline, "Escape leaves");
        h.step();
    }
    assert_eq!(h.state().full_screen.size(), None);
    // The menu's way in, on a screen that is not there any more: it opens all the same.
    h.state_mut().run(Command::FullScreenOn(3)).unwrap();
    step_until(&mut h, "the window again", |a| a.full_screen.size().is_some());
    press(&mut h, Modifiers::CTRL, Key::Backtick);
    assert!(!h.state().full_screen.is_open(), "the same keys close it");
    // In a small editor its window is larger than the pane: one picture, made for the window.
    h.set_size(egui::vec2(700.0, 600.0));
    settle(&mut h);
    press(&mut h, Modifiers::CTRL, Key::Backtick);
    step_until(&mut h, "a small editor's window", |a| a.full_screen.size().is_some());
    settle(&mut h);
    let (alone, monitor) = (h.state().full_screen.size().unwrap(), h.state().program.view.size().unwrap());
    let pane = h.state().program_rect.unwrap().size();
    assert!(alone.0 as f32 > pane.x + 20.0, "{alone:?} in the window, {pane:?} in the pane");
    assert_eq!(monitor, alone, "the picture is made for the larger of the two");
}

/// Keys pressed in the full-screen window while the editor asks something are dropped: they are
/// not carried out behind its back once it is answered.
#[test]
fn keys_pressed_on_the_screen_behind_a_dialog_are_dropped() {
    let _one = serial();
    let dir = common::scratch("full-screen-dialog");
    let media = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    one_clip(&mut app, &media.prores);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    settle(&mut h);
    press(&mut h, Modifiers::CTRL, Key::Backtick);
    step_until(&mut h, "the window", |a| a.full_screen.size().is_some());
    let clips = h.state().doc.project().clips.len();
    h.state_mut().selection = h.state().doc.project().clips.iter().map(|c| c.id.clone()).collect();
    h.state_mut().dialog = Some(splice_app::dialogs::Dialog::Recover);
    h.step();
    for key in [Key::Delete, Key::Space, Key::I] {
        h.state().full_screen.press((key, None, Modifiers::NONE));
    }
    h.step();
    h.step();
    assert!(h.state().dialog.is_some(), "the dialog is still there");
    h.state_mut().dialog = None;
    for _ in 0..4 {
        h.step();
    }
    let a = h.state();
    assert_eq!((a.doc.project().clips.len(), a.transport.rate), (clips, 0.0));
    assert!(a.doc.project().marks.as_ref().is_none_or(|m| m.mark_in.is_none()));
    // From now on they count again.
    a.full_screen.press((Key::I, None, Modifiers::NONE));
    step_until(&mut h, "the In mark", |a| a.doc.project().marks.as_ref().is_some_and(|m| m.mark_in.is_some()));
}

/// While frames drop, Automatic draws less, and says at what.
#[test]
fn automatic_draws_a_smaller_picture_while_frames_drop() {
    let _one = serial();
    let dir = common::scratch("automatic");
    let media = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    one_clip(&mut app, &media.prores);
    for _ in 0..3 {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    settle(&mut h);
    let whole = h.state().program.view.composed;
    h.state_mut().play_program(1.0);
    let deadline = Instant::now() + Duration::from_secs(60);
    while h.state().program.renderer.halvings() < 2 {
        assert!(Instant::now() < deadline, "it comes down");
        // An interface held up all the time: two frames of three pass unseen.
        std::thread::sleep(Duration::from_millis(120));
        h.step();
        if h.state().transport.rate == 0.0 {
            h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
            h.state_mut().play_program(1.0);
        }
    }
    h.step();
    let (p, a) = (h.state().doc.project(), h.state());
    let quarter = (p.width.div_ceil(4), p.height.div_ceil(4));
    assert!(quarter.0 < whole.0, "the pane is larger: {whole:?}");
    assert_eq!(a.program.view.composed, quarter, "less is drawn, not only said");
    assert!(h.query_by_label_contains("Automatic (1/").is_some());
    h.state_mut().stop_program();
}

/// Coming up again: not while drawing takes most of a picture's time on screen, though none is
/// dropped; a step once there is time to spare; and the whole picture with the next playback.
#[test]
fn automatic_draws_the_larger_picture_again_once_there_is_room() {
    let _one = serial();
    let dir = common::scratch("automatic-up");
    let media = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    one_clip(&mut app, &media.prores);
    for _ in 0..3 {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    app.run(Command::Seek(Time::ZERO)).unwrap();
    // While `slow`, looking up a file takes so long that every picture takes half its time on
    // screen (at a tenth of the speed: 417 ms), whatever the machine.
    let slow = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (inner, held) = (splice_app::engine::resolver(Default::default()), slow.clone());
    let last = std::sync::Mutex::new(Instant::now());
    let resolver: splice_engine::MediaResolver = std::sync::Arc::new(move |media| {
        let mut last = last.lock().unwrap();
        if held.load(std::sync::atomic::Ordering::Acquire) && last.elapsed() > Duration::from_millis(60) {
            std::thread::sleep(Duration::from_millis(200));
            *last = Instant::now();
        }
        inner(media)
    });
    app.program.renderer = Box::new(splice_app::engine::EngineRenderer::with_resolver(256, resolver));
    app.program.renderer.set_resolution(app.prefs.playback_resolution, app.prefs.paused_resolution);
    app.program_force = true;
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    settle(&mut h);
    let halvings = |h: &Harness<'_, SpliceApp>| h.state().program.renderer.halvings();
    h.state_mut().play_program(1.0);
    let deadline = Instant::now() + Duration::from_secs(60);
    while halvings(&h) < 2 {
        assert!(Instant::now() < deadline, "it comes down");
        std::thread::sleep(Duration::from_millis(120));
        h.step();
        if h.state().transport.rate == 0.0 {
            h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
            h.state_mut().play_program(1.0);
        }
    }
    let down = Instant::now();
    slow.store(true, std::sync::atomic::Ordering::Release);
    h.state_mut().stop_program();
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    h.state_mut().play_program(0.1);
    // The wait after coming down, and three smooth seconds (and the first half) twice over; and as
    // long as a computer without a graphics card needs to show some pictures.
    let mut shown = 0;
    while down.elapsed() < Duration::from_secs(17) || shown <= 10 {
        assert!(down.elapsed() < Duration::from_secs(90), "it does play: {shown}");
        h.step();
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(halvings(&h), 2, "no room: it stays, {:?} after coming down", down.elapsed());
        shown = shown.max(h.state().transport.shown);
    }
    slow.store(false, std::sync::atomic::Ordering::Release);
    step_until(&mut h, "a step up", |a| a.program.renderer.halvings() < 2);
    assert_eq!(halvings(&h), 1, "a step at a time");
    h.state_mut().stop_program();
}

/// The next playback starts at the whole picture, once the wait after coming down is over.
#[test]
fn automatic_tries_the_whole_picture_with_a_new_playback() {
    let _one = serial();
    let dir = common::scratch("automatic-new");
    let media = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    one_clip(&mut app, &media.prores);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    settle(&mut h);
    let halvings = |h: &Harness<'_, SpliceApp>| h.state().program.renderer.halvings();
    let again = |h: &mut Harness<'_, SpliceApp>| {
        h.state_mut().stop_program();
        h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
        settle(h);
        h.state_mut().play_program(1.0);
    };
    again(&mut h);
    let deadline = Instant::now() + Duration::from_secs(60);
    while halvings(&h) == 0 {
        assert!(Instant::now() < deadline, "it comes down");
        std::thread::sleep(Duration::from_millis(120));
        h.step();
        if h.state().transport.rate == 0.0 {
            again(&mut h);
        }
    }
    let down = Instant::now();
    h.state_mut().stop_program();
    let at = halvings(&h);
    while down.elapsed() < Duration::from_millis(10_500) {
        std::thread::sleep(Duration::from_millis(50));
        h.step();
    }
    again(&mut h);
    step_until(&mut h, "a picture of the new playback", |a| a.program.renderer.shown().is_some_and(|s| s.1));
    assert_eq!(halvings(&h), 0, "from {at} halvings");
    h.state_mut().stop_program();
}

/// What counts as room for a larger picture: drawn well within its time, by a session whose
/// decoders are ahead.
#[test]
fn there_is_room_only_while_the_decoders_are_ahead_and_the_drawing_is_quick() {
    let _one = serial();
    let dir = common::scratch("room");
    let media = common::media(&dir);
    let Some((mut app, _)) = gpu_app(&dir) else { return };
    one_clip(&mut app, &media.prores);
    let gpu = app.gpu.as_ref().unwrap().gpu.clone();
    let (p, target) = (app.doc.project(), splice_render::Compositor::target(&gpu, 480, 270).unwrap());
    let mut e = splice_engine::Engine::new(&gpu, splice_engine::EngineOptions::default());
    let mut s = splice_engine::PlaybackSession::new(splice_engine::SequenceId::Main, 1.0);
    s.hold_late = true;
    let quick = Duration::from_millis(1);
    s.render(&mut e, &gpu, p, Time::ZERO, &target).unwrap();
    assert!(!splice_app::engine::has_room(&s, quick, 0.04), "its decoder has only just started");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !s.is_ahead() {
        assert!(Instant::now() < deadline, "the decoder gets ahead");
        std::thread::sleep(Duration::from_millis(20));
        s.render(&mut e, &gpu, p, Time::ZERO, &target).unwrap();
    }
    assert!(splice_app::engine::has_room(&s, quick, 0.04));
    assert!(!splice_app::engine::has_room(&s, Duration::from_millis(20), 0.04), "half its time to draw it");
}
