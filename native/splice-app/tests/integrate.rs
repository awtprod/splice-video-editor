//! The application on the merged engines, through scripted interface sessions on the software
//! GPU (lavapipe/WARP): the program monitor through `splice-engine` with `splice-audio` as the
//! playback clock and meters, the export dialog (Cancel, then a file `ffprobe` reads), the AAF
//! turnover dialog, opening Premiere and Resolve projects and saving back to Premiere, and the
//! timeline's thumbnails, waveforms and engine notices.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{browse_to, gpu_app, harness, shoot, step_until};
use egui::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;
use splice_app::commands::{Command, SoundTarget};
use splice_app::dialogs::Dialog;
use splice_app::export::{ExportSettings, Mixdown, Span};
use splice_app::program::Drawn;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::ClipKind;
use splice_model::{FrameRate, Time};

/// These tests share one GPU (WARP on Windows is a CPU rasterizer): they run one at a time, so
/// a frame-time measurement never competes with another test's export.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn rate() -> FrameRate {
    FrameRate::new(24000, 1001).unwrap()
}

/// A sequence: the 1080p ProRes clip (picture and sound) `repeats` times on V1/A1, and the
/// tone on A2 from the start.
fn cut(app: &mut SpliceApp, m: &common::Media, repeats: usize) {
    app.run(Command::NewProject { name: "Integrate".into(), width: 1920, height: 1080, rate: rate() }).unwrap();
    app.run(Command::Import(vec![m.prores.clone(), m.tone.clone()])).unwrap();
    common::wait_probes(app);
    let a = common::media_id(app, &m.prores);
    let tone = common::media_id(app, &m.tone);
    app.run(Command::OpenSource(a)).unwrap();
    for _ in 0..repeats {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    // The tone along A2 for as long (each 2 s placement where the last ended).
    app.run(Command::OpenSource(tone)).unwrap();
    app.run(Command::SetTargets { picture: None, sound: SoundTarget::Track(2) }).unwrap();
    for i in 0..repeats {
        app.run(Command::Seek(rate().frames(48 * i as i64))).unwrap();
        app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    }
    app.run(Command::Seek(Time::ZERO)).unwrap();
}

fn click_menu(h: &mut Harness<'_, SpliceApp>, item: &str) {
    h.get_by_label("File").click();
    h.step();
    h.step();
    h.get_by_label(item).click();
    h.step();
    h.step();
}

fn click_button(h: &mut Harness<'_, SpliceApp>, label: &str) {
    // A new modal sizes itself invisibly on its first frame.
    h.step();
    h.step();
    h.get_by_role_and_label(Role::Button, label).click();
    h.step();
    h.step();
}

fn wait_app(h: &mut Harness<'_, SpliceApp>) {
    h.state_mut().wait_background(Duration::from_secs(120));
    h.step();
    h.step();
}

/// A mute of A2 while playing, as measured.
struct Mute {
    /// From the click to the engine being asked for the new mix (the interface's part), s.
    asked_after: Option<f64>,
    /// The engine's account of the switch (its own timeline and the device's).
    switch: Option<splice_audio::realtime::SwitchReport>,
    levels: splice_app::app::Levels,
    log: Vec<String>,
}

/// Clicks A2's Mute while playing and follows the change for 1.3 s.
fn mute_a2(h: &mut Harness<'_, SpliceApp>) -> Mute {
    let before = h.state().program.audio.mix_generations().map_or(0, |g| g.0);
    h.get_by_label("Mute A2").click();
    let muted = Instant::now();
    let mut asked_after: Option<f64> = None;
    let mut log = Vec::new();
    while muted.elapsed() < Duration::from_millis(1300) {
        h.step();
        let a = h.state();
        if asked_after.is_none() && a.program.audio.mix_generations().is_some_and(|(asked, _)| asked > before) {
            asked_after = Some(muted.elapsed().as_secs_f64());
        }
        // (Reading the meters here would take the peaks from the application's own meters.)
        let phases: Vec<String> = a.frame_stats.phases.iter().map(|(n, ms)| format!("{n} {ms:.1}")).collect();
        log.push(format!(
            "{:6.3}s | levels A1 {:.4} A2 {:.4} master {:?} | {} | frame: {}",
            muted.elapsed().as_secs_f64(),
            a.levels.tracks.get(&-1).copied().unwrap_or(0.0),
            a.levels.tracks.get(&-2).copied().unwrap_or(0.0),
            a.levels.master,
            a.program.audio.diagnostics(),
            phases.join(", ")
        ));
    }
    let switch = h.state().program.audio.last_switch().filter(|s| s.plan > before);
    Mute { asked_after, switch, levels: h.state().levels.clone(), log }
}

/// A mute is prompt when:
/// - it reaches the engine within 250 ms of the click (the interface's part);
/// - the engine's side of the switch is within 250 ms: from the request to the feeder handing
///   the first block of the muted mix to the ring, read from the very block the callback took.
///   Every engine stall is in it (the build, the render, the feeder picking the mix up); the
///   device's scheduling is not;
/// - it is presented (the callback takes that block) within 1 s of the request: a looser bound,
///   since a loaded runner can starve the device thread.
///
/// The callback's own lateness against its schedule (the runner's) is reported beside them and
/// never subtracted.
fn mute_check(m: &Mute) -> Result<String, String> {
    let asked = m.asked_after.ok_or("the mute never reached the engine")?;
    let s = m.switch.ok_or("the engine never switched to the muted mix")?;
    let handed = s.handed_after.as_secs_f64();
    let heard = s.heard_after.as_secs_f64();
    let shown = format!(
        "asked {:.1} ms after the click; engine side {:.1} ms (rendered {:.1} ms); heard {:.1} ms; device late {:.1} ms; {} underruns",
        asked * 1e3,
        handed * 1e3,
        s.rendered_after.map_or(f64::NAN, |r| r.as_secs_f64() * 1e3),
        heard * 1e3,
        s.device_late.as_secs_f64() * 1e3,
        s.underruns
    );
    if asked < 0.25 && handed < 0.25 && heard < 1.0 { Ok(shown) } else { Err(shown) }
}

#[test]
fn play_follows_the_sound_clock_with_meters_and_mute_is_heard_at_once() {
    let _serial = serial();
    let dir = common::scratch("int-play");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    // 12 s: long enough that playback is still running through the mute check, however slow
    // the screenshots between the steps are (WARP).
    cut(&mut app, &m, 6);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "the first engine frame", |a| a.program.last == Drawn::Picture);
    assert_eq!(h.state().program.renderer.name(), "render engine");
    // A cold first compile of the engine's pipelines is not what this measures (see
    // `the_interface_never_waits_for_the_first_play` for that): wait until it has warmed.
    step_until(&mut h, "the engine to warm", |a| a.program.renderer.warmed());
    h.state_mut().play_program(1.0);
    let started = Instant::now();
    let (mut followed, mut ticks) = (0, 0);
    // Per interface frame: when, the playhead, the clock the picture followed, where the
    // sound engine is, and the device's counters (printed if the check fails).
    let mut log = Vec::new();
    while started.elapsed() < Duration::from_millis(1500) {
        let began = Instant::now();
        h.step();
        let a = h.state();
        let now = started.elapsed().as_secs_f64();
        let clock = a.program.audio.clock();
        let phases: Vec<String> = a.frame_stats.phases.iter().map(|(n, ms)| format!("{n} {ms:.1}")).collect();
        log.push(format!(
            "{now:6.3}s playhead {:6.3} clock {:>7} heard {:>7} | {} | frame: {}",
            a.doc.editor.time.as_secs_f64(),
            clock.map_or("wall".to_string(), |c| format!("{:.3}", c.as_secs_f64())),
            a.program.audio.position().map_or("-".to_string(), |p| format!("{p:.3}")),
            a.program.audio.diagnostics(),
            phases.join(", ")
        ));
        if started.elapsed() > Duration::from_millis(400) {
            ticks += 1;
            if let Some(clock) = clock {
                // The playhead is what was heard when the frame began (this reading comes one
                // frame of the interface later: lavapipe frames take tens of milliseconds, more on
                // a busy machine).
                let behind = clock.as_secs_f64() - a.doc.editor.time.as_secs_f64();
                if (-0.01..began.elapsed().as_secs_f64().max(0.12) + 0.03).contains(&behind) {
                    followed += 1;
                }
            }
        }
    }
    let status = h.state().program.audio.status();
    println!("followed {followed} of {ticks} ticks; {status}");
    if !(ticks > 5 && followed * 10 >= ticks * 8) {
        println!("per frame:\n{}", log.join("\n"));
    }
    assert!(ticks > 5 && followed * 10 >= ticks * 8, "the picture follows the sound clock: {followed}/{ticks}");
    assert!(!status.contains("wall clock"), "{status}");
    let t = h.state().doc.editor.time.as_secs_f64();
    assert!((0.9..2.2).contains(&t), "about 1.5 s played: {t}");
    assert_eq!(h.state().program.last, Drawn::Picture);
    // Meters: both tracks and the master move.
    let levels = h.state().levels.clone();
    println!("levels {levels:?}");
    assert!(levels.tracks.get(&-1).is_some_and(|v| *v > 0.03), "A1 meter: {levels:?}");
    assert!(levels.tracks.get(&-2).is_some_and(|v| *v > 0.03), "A2 meter: {levels:?}");
    assert!(levels.master.iter().any(|v| *v > 0.03), "master meter: {levels:?}");
    shoot(&mut h, "int-01-playing");
    // Mute A2 by its header button while playing: its meter falls, A1's keeps going.
    let mute = mute_a2(&mut h);
    let levels = mute.levels.clone();
    let a2_silent = levels.tracks.get(&-2).is_none_or(|v| *v < 0.02);
    let a1_heard = levels.tracks.get(&-1).is_some_and(|v| *v > 0.03);
    let playing = h.state().transport.rate != 0.0;
    let prompt = mute_check(&mute);
    println!("the mute: {prompt:?}");
    if !(a2_silent && a1_heard && playing && prompt.is_ok()) {
        println!("after the mute, per frame:\n{}", mute.log.join("\n"));
    }
    assert!(playing, "playback was still running through the mute check");
    if let Err(e) = &prompt {
        panic!("the mute was not prompt: {e}");
    }
    assert!(levels.tracks.get(&-2).is_none_or(|v| *v < 0.02), "A2 silent once muted: {levels:?}");
    assert!(levels.tracks.get(&-1).is_some_and(|v| *v > 0.03), "A1 still heard: {levels:?}");
    h.state_mut().stop_program();
    // Scrubbing (a grain at the moved playhead) is checked in `tests/sound.rs`.
    shoot(&mut h, "int-02-stopped-meters");
}

/// The mute check catches a slow engine wherever the feeder stalls: 400 ms on taking the new
/// plan (before the build), and 400 ms on picking up the built mix (after the render, before its
/// blocks reach the ring: what passed the render-time check at 504 ms heard). Each fails it.
#[test]
fn a_stalled_sound_feeder_fails_the_mute_check() {
    let _serial = serial();
    let dir = common::scratch("int-stalled-feeder");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m, 6);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "the first engine frame", |a| a.program.last == Drawn::Picture);
    step_until(&mut h, "the engine to warm", |a| a.program.renderer.warmed());
    h.state_mut().play_program(1.0);
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(600) {
        h.step();
    }
    for (place, stall) in [
        (
            "taking the new plan",
            &(|a: &SpliceApp| a.program.audio.stall_feeder_once(Duration::from_millis(400))) as &dyn Fn(&SpliceApp),
        ),
        ("picking up the built mix", &|a: &SpliceApp| a.program.audio.stall_pickup_once(Duration::from_millis(400))),
    ] {
        stall(h.state());
        // (A second click unmutes: a mix change all the same.)
        let before = h.state().program.audio.mix_generations().map_or(0, |g| g.0);
        let mut mute = mute_a2(&mut h);
        // A stalled change can take longer than the window to be heard on a loaded runner: wait
        // for it (the check already fails without it), so the delay can be attributed.
        let waited = Instant::now();
        while mute.switch.is_none() && waited.elapsed() < Duration::from_secs(3) {
            h.step();
            mute.switch = h.state().program.audio.last_switch().filter(|s| s.plan > before);
        }
        let result = mute_check(&mute);
        println!("with the feeder stalled {place}: {result:?}");
        let e = result.expect_err("a 400 ms feeder stall fails the check");
        let handed = mute.switch.map(|s| s.handed_after).expect("switched at last");
        assert!(handed >= Duration::from_millis(400), "the stall is on the engine's side ({place}): {e}");
    }
    h.state_mut().stop_program();
}

#[test]
fn the_interface_never_waits_for_the_first_play() {
    let _serial = serial();
    let dir = common::scratch("int-first-play");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m, 2);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    // Cold: the first play starts as soon as there is a picture, before the engine has warmed.
    step_until(&mut h, "the first engine frame", |a| a.program.last == Drawn::Picture);
    h.state_mut().play_program(1.0);
    let started = Instant::now();
    let mut worst = (0.0f64, String::new());
    let mut frames = 0;
    while started.elapsed() < Duration::from_millis(1500) {
        let t = Instant::now();
        h.step();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        frames += 1;
        if ms > worst.0 {
            let a = h.state();
            let phases: Vec<String> = a.frame_stats.phases.iter().map(|(n, ms)| format!("{n} {ms:.1}")).collect();
            worst = (ms, format!("at {:.3}s: {}", started.elapsed().as_secs_f64(), phases.join(", ")));
        }
    }
    println!("{frames} frames in the first play; slowest {:.1} ms {}", worst.0, worst.1);
    assert!(frames > 5, "the interface kept drawing: {frames} frames");
    assert!(worst.0 < 250.0, "an interface frame took {:.0} ms during the first play ({})", worst.0, worst.1);
    assert!(h.state().doc.editor.time > Time::ZERO, "it played");
}

/// A stall in the application would be there each time; one frame held up because the machine
/// (and the software GPU's threads) had other things to do is not.
#[test]
fn a_slow_source_never_stalls_the_interface() {
    let _serial = serial();
    let mut slowest = Vec::new();
    for _ in 0..3 {
        let Some((worst, phases)) = first_play_of_a_slow_source() else { return };
        slowest.push(phases);
        if worst < 250.0 {
            return;
        }
    }
    panic!("the interface waited for the program monitor each time: {slowest:#?}");
}

/// The slowest interface frame, in ms and in words, while a source is found slowly and played.
fn first_play_of_a_slow_source() -> Option<(f64, String)> {
    let dir = common::scratch("int-slow-source");
    let m = common::media(&dir);
    let (mut app, rs) = gpu_app(&dir)?;
    cut(&mut app, &m, 2);
    // Once playing, the engine's first look-up of a file takes a second (a slow disk, a slow
    // first open: what the first play met on the Windows runner).
    let inner = splice_app::engine::resolver(Default::default());
    let armed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let trigger = armed.clone();
    let slow: splice_engine::MediaResolver = std::sync::Arc::new(move |media| {
        if trigger.swap(false, std::sync::atomic::Ordering::AcqRel) {
            std::thread::sleep(Duration::from_secs(1));
        }
        inner(media)
    });
    app.program.renderer = Box::new(splice_app::engine::EngineRenderer::with_resolver(256, slow));
    app.program_force = true;
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let started = Instant::now();
    let (mut worst, mut slowest) = (0.0f64, String::new());
    let mut frames = 0;
    while started.elapsed() < Duration::from_millis(2500) {
        let t = Instant::now();
        h.step();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        frames += 1;
        if ms > worst {
            let phases = &h.state().frame_stats.phases;
            let phases: Vec<String> = phases.iter().map(|(n, ms)| format!("{n} {ms:.1}")).collect();
            (worst, slowest) =
                (ms, format!("frame {frames} at {:.3}s: {}", started.elapsed().as_secs_f64(), phases.join(", ")));
        }
        if frames == 10 {
            armed.store(true, std::sync::atomic::Ordering::Release);
            h.state_mut().play_program(1.0);
        }
    }
    println!("{frames} frames; slowest {worst:.1} ms ({slowest}); picture {:?}", h.state().program.last);
    assert_eq!(h.state().program.last, Drawn::Picture, "the picture came once the source was found");
    Some((worst, format!("{worst:.0} ms, {slowest}")))
}

/// The process ends right after the application, and the graphics driver's libraries with it: a
/// thread still drawing then crashes in them.
#[test]
fn nothing_is_drawn_any_more_once_the_application_is_gone() {
    use std::sync::atomic::{AtomicU8, Ordering};
    let _serial = serial();
    let dir = common::scratch("int-gone");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m, 2);
    let inner = splice_app::engine::resolver(Default::default());
    // The first look-up of a file takes a while: 1 while it does, 2 when it is over.
    let frame = std::sync::Arc::new(AtomicU8::new(0));
    let state = frame.clone();
    let slow: splice_engine::MediaResolver = std::sync::Arc::new(move |media| {
        if state.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            std::thread::sleep(Duration::from_millis(1500));
            state.store(2, Ordering::Release);
        }
        inner(media)
    });
    app.program.renderer = Box::new(splice_app::engine::EngineRenderer::with_resolver(256, slow));
    app.program_force = true;
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let started = Instant::now();
    while frame.load(Ordering::Acquire) == 0 {
        assert!(started.elapsed() < Duration::from_secs(30), "a frame is asked for");
        h.step();
    }
    drop(h);
    assert_eq!(frame.load(Ordering::Acquire), 2, "the frame that was being drawn is over");
    // (What finds files for the thread is held by it to its end.)
    assert_eq!(std::sync::Arc::strong_count(&frame), 1, "the thread that draws has ended");
}

/// The interface does not wait for a source that is still drawn, however it is left.
#[test]
fn leaving_a_slow_source_holds_nothing_up() {
    use std::sync::atomic::{AtomicU8, Ordering};
    let _serial = serial();
    let dir = common::scratch("int-leaves");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m, 1);
    let raw = splice_raw::fixtures::DngSpec { width: 480, height: 320, iso: Some(800), ..Default::default() };
    std::fs::create_dir_all(dir.join("raw")).unwrap();
    let raw = splice_raw::fixtures::write_sequence(&dir.join("raw"), "R", 2, &raw).unwrap()[0].clone();
    app.run(Command::Import(vec![raw.clone()])).unwrap();
    common::wait_probes(&mut app);
    let raw = common::media_id(&app, &raw);
    let film = app.doc.project().media.first().unwrap().id.clone();
    let rate = app.doc.project().frame_rate;
    let another = Command::NewProject { name: "Another".into(), width: 640, height: 360, rate };
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let mut frames = Vec::new();
    for leaves in [Command::OpenSource(film), Command::RemoveMedia(vec![raw.clone()]), another] {
        if h.state().doc.project().media_by_id(&raw).is_none() {
            h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
        }
        h.state_mut().run(Command::OpenSource(raw.clone())).unwrap();
        // 1 while the file is looked for, which it is until this says 2.
        let frame = std::sync::Arc::new(AtomicU8::new(0));
        let state = frame.clone();
        let slow: splice_engine::MediaResolver = std::sync::Arc::new(move |_| {
            let _ = state.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
            let since = Instant::now();
            while state.load(Ordering::Acquire) == 1 && since.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(2));
            }
            // (3: nobody let it go on.)
            let _ = state.compare_exchange(1, 3, Ordering::AcqRel, Ordering::Acquire);
            None
        });
        let source = h.state_mut().source.engine.as_mut().expect("the engine draws camera RAW");
        source.renderer = splice_app::engine::EngineRenderer::with_resolver(256, slow);
        h.state_mut().source.redraw_engine();
        let started = Instant::now();
        while frame.load(Ordering::Acquire) == 0 {
            assert!(started.elapsed() < Duration::from_secs(30), "a frame is asked for");
            h.step();
        }
        let (what, asked) = (format!("{leaves:?}"), Instant::now());
        h.state_mut().run(leaves).unwrap();
        // (Waiting would be for five seconds.)
        assert!(asked.elapsed() < Duration::from_secs(4), "{what} took {:?}", asked.elapsed());
        assert_eq!(frame.load(Ordering::Acquire), 1, "{what} did not wait for the frame");
        assert!(h.state().source.engine.is_none(), "{what}");
        frames.push(frame);
    }
    // The end of the program does.
    frames.iter().for_each(|f| f.store(2, Ordering::Release));
    drop(h);
    assert!(frames.iter().all(|f| std::sync::Arc::strong_count(f) == 1), "nothing draws any more");
}

#[test]
fn export_dialog_cancel_leaves_the_file_then_an_export_ffprobe_reads() {
    let _serial = serial();
    let dir = common::scratch("int-export");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m, 6);
    let out = dir.join("cut.mov");
    std::fs::write(&out, b"an earlier export").unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    click_menu(&mut h, "Export…");
    let Some(Dialog::Export(s, _)) = h.state_mut().dialog.take() else { panic!("the export dialog opens") };
    let mut s = *s;
    s.path = out.clone();
    s.preset = "prores_hq".into();
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s), None));
    h.step();
    h.step();
    shoot(&mut h, "int-03-export-dialog");
    click_button(&mut h, "Export");
    // The earlier file is replaced only once confirmed.
    assert!(
        matches!(&h.state().dialog, Some(Dialog::Export(_, Some(e))) if e.ends_with("already exists. Replace it?")),
        "asks before replacing"
    );
    shoot(&mut h, "int-03b-export-replace");
    click_button(&mut h, "Replace");
    assert!(matches!(h.state().dialog, Some(Dialog::ExportRunning)), "progress shows");
    click_button(&mut h, "Cancel");
    step_until(&mut h, "the cancelled export", |a| a.export.is_none());
    h.step();
    match &h.state().dialog {
        Some(Dialog::ExportDone(text, _, ok)) => {
            assert!(!ok && text.contains("cancelled"), "{text}");
        }
        _ => panic!("the end of the export is shown"),
    }
    assert_eq!(std::fs::read(&out).unwrap(), b"an earlier export", "a cancelled export leaves the file as it was");
    shoot(&mut h, "int-04-export-cancelled");
    h.state_mut().dialog = None;
    // One second (In to Out), ProRes Proxy, normalized to -23 LUFS under -1 dBTP, stereo.
    h.state_mut().focus = splice_app::app::Focus::Program;
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    h.state_mut().run(Command::Action(splice_app::keymap::Action::MarkIn)).unwrap();
    h.state_mut().run(Command::Seek(rate().frames(23))).unwrap();
    h.state_mut().run(Command::Action(splice_app::keymap::Action::MarkOut)).unwrap();
    let mut s = ExportSettings::new("cut", &dir);
    s.preset = "prores_proxy".into();
    s.path = out.clone();
    s.span = Span::InOut;
    s.loudness = Some(-23.0);
    s.ceiling = Some(-1.0);
    s.mixdown = Mixdown::Stereo;
    s.replace = Some(splice_app::guard::Leave::of(&out));
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(&mut h, "the export", |a| a.export.is_none());
    h.step();
    let (summary, warnings) = match &h.state().dialog {
        Some(Dialog::ExportDone(text, w, true)) => (text.clone(), w.clone()),
        Some(Dialog::ExportDone(text, _, false)) => panic!("the export failed: {text}"),
        _ => panic!("the export's report is shown"),
    };
    println!("{summary}\nwarnings: {warnings:?}");
    assert!(summary.contains("24 frames") && summary.contains("LUFS"), "{summary}");
    shoot(&mut h, "int-05-export-done");
    let probe = splice_testmedia::ffprobe_json(&[
        "-v",
        "error",
        "-count_frames",
        "-show_streams",
        "-of",
        "json",
        out.to_str().unwrap(),
    ]);
    let v: serde_json::Value = serde_json::from_str(&probe).unwrap();
    let streams = v["streams"].as_array().unwrap();
    let video = streams.iter().find(|s| s["codec_type"] == "video").expect("a picture stream");
    assert_eq!(video["codec_name"], "prores");
    assert_eq!((video["width"].as_u64(), video["height"].as_u64()), (Some(1920), Some(1080)));
    assert_eq!(video["nb_read_frames"].as_str(), Some("24"));
    assert_eq!(video["color_space"].as_str(), Some("bt709"));
    let audio = streams.iter().find(|s| s["codec_type"] == "audio").expect("a sound stream");
    assert_eq!((audio["sample_rate"].as_str(), audio["channels"].as_u64()), (Some("48000"), Some(2)));
    // The sound is the mix, not silence: its level is what the report says.
    let pcm = splice_testmedia::ffmpeg_output(&[
        "-v",
        "error",
        "-i",
        out.to_str().unwrap(),
        "-map",
        "0:a",
        "-f",
        "f32le",
        "-ac",
        "2",
        "-ar",
        "48000",
        "-",
    ]);
    let samples: Vec<f32> = pcm.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let peak = samples.iter().fold(0f32, |m, x| m.max(x.abs()));
    assert!(peak > 0.05 && peak < 0.9, "normalized sound under the ceiling: peak {peak}");
    // H.264 and HEVC: an encoder, or a clear message.
    match splice_app::encoders::find("h264", None) {
        Ok(found) => println!("H.264 here is encoded by {}", found.what),
        Err(note) => {
            println!("{note}");
            assert!(note.contains("hardware encoder") && note.contains("libx264") && note.contains("ProRes"), "{note}");
        }
    }
}

#[test]
fn aaf_turnover_from_the_dialog_linked_and_consolidated() {
    let _serial = serial();
    let dir = common::scratch("int-aaf");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    cut(&mut app, &m, 1);
    let aaf = dir.join("turnover.aaf");
    let mut h = Harness::builder()
        .with_size([1400.0, 900.0])
        .with_accessibility_check(false)
        .build_ui_state(|ui, app: &mut SpliceApp| app.frame(ui), app);
    h.step();
    click_menu(&mut h, "AAF turnover for sound…");
    let Some(Dialog::Aaf(s, _)) = h.state_mut().dialog.take() else { panic!("the AAF dialog opens") };
    let mut s = *s;
    s.path = aaf.clone();
    h.state_mut().dialog = Some(Dialog::Aaf(Box::new(s.clone()), None));
    h.step();
    h.step();
    click_button(&mut h, "Write AAF");
    wait_app(&mut h);
    let Some(Dialog::TurnoverDone(text)) = h.state().dialog.as_ref() else { panic!("the turnover report is shown") };
    let text = text.clone();
    println!("{text}");
    assert!(text.contains("turnover report"), "{text}");
    let data = std::fs::read(&aaf).unwrap();
    let file = splice_aaf::reader::Aaf::read(&data).expect("an AAF that reads back");
    let comp = splice_aaf::inspect::composition(&file).expect("its composition");
    let json = splice_aaf::inspect::to_json(&comp);
    let tracks = json["tracks"].as_array().map_or(0, Vec::len);
    assert!(tracks >= 2, "sound tracks in the AAF: {json}");
    // A file that came to be there after the name was chosen is not replaced.
    let late = dir.join("late.aaf");
    std::fs::write(&late, b"somebody's").unwrap();
    let project = h.state().doc.project().clone();
    let settings = splice_app::interchange::AafSettings { path: late.clone(), ..s.clone() };
    let e = splice_app::interchange::turnover(&project, None, &settings).unwrap_err();
    assert!(e.contains("appeared"), "{e}");
    assert_eq!(std::fs::read(&late).unwrap(), b"somebody's");
    // Consolidated with handles: mono WAVs beside it.
    h.state_mut().dialog = None;
    s.consolidate = true;
    s.handle_frames = 12;
    s.path = dir.join("consolidated").join("turnover.aaf");
    s.media_folder = splice_app::turnovers::sound_folder(&s.path);
    std::fs::create_dir_all(dir.join("consolidated")).unwrap();
    h.state_mut().run(Command::Turnover(Box::new(s))).unwrap();
    wait_app(&mut h);
    let wavs: Vec<PathBuf> = std::fs::read_dir(dir.join("consolidated").join("turnover Audio Files"))
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    assert!(!wavs.is_empty() && wavs.iter().all(|w| w.extension().is_some_and(|e| e == "wav")), "{wavs:?}");
    assert!(dir.join("consolidated").join("turnover.aaf").is_file());
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(name)
}

#[test]
fn a_premiere_project_opens_read_only_and_saves_back_and_a_resolve_one_opens() {
    let _serial = serial();
    let dir = common::scratch("int-premiere");
    let prproj = dir.join("muting.prproj");
    std::fs::copy(fixture("13_track_mute.prproj"), &prproj).unwrap();
    let original = std::fs::read(&prproj).unwrap();
    let mut h = Harness::builder()
        .with_size([1400.0, 900.0])
        .with_accessibility_check(false)
        .build_ui_state(|ui, app: &mut SpliceApp| app.frame(ui), common::app(&dir));
    // Text from the file (warnings naming Premiere's own items) may hold characters the bundled
    // font lacks: the application draws a box for them, as it does in use.
    h.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    h.step();
    click_menu(&mut h, "Open Premiere project…");
    browse_to(&mut h, &dir);
    h.step();
    h.get_by_label("muting.prproj").click();
    h.step();
    click_button(&mut h, "Read");
    wait_app(&mut h);
    let Some(Dialog::ForeignPick(found, _)) = h.state().dialog.as_ref() else { panic!("its sequences are offered") };
    assert!(!found.sequences.is_empty(), "{found:?}");
    click_button(&mut h, "Open");
    wait_app(&mut h);
    let foreign = h.state().doc.foreign.clone().expect("opened from Premiere");
    assert_eq!(foreign.kind, splice_app::interchange::Kind::Premiere);
    assert!(h.state().doc.premiere_original().is_some());
    assert!(!h.state().doc.project().clips.is_empty());
    assert!(h.state().doc.path.is_none(), "read only: Save asks for a Splice file");
    assert!(h.state().doc.save_target(Some(&prproj)).is_err(), "Save never writes the Premiere project");
    if matches!(h.state().dialog, Some(Dialog::Notes(..))) {
        h.state_mut().dialog = None;
    }
    // Mute A1 and save back into the .prproj.
    let a1 = h.state().doc.project().track_mix.as_ref().and_then(|m| m.get("-1")).and_then(|x| x.mute) == Some(true);
    h.state_mut().run(Command::TrackMute(1, !a1)).unwrap();
    // An input colour stays here, and the save says so.
    let p = h.state().doc.project().clone();
    let m = p.clips.iter().find(|c| c.kind == ClipKind::Video).and_then(|c| p.media_of(c)).expect("a picture").clone();
    let slog3 = splice_app::input_colour::InputChoice::Space("sony-slog3-cine");
    h.state_mut().run(Command::SetInput(vec![m.id.clone()], slog3)).unwrap();
    // A mask with a track on it is no setting of Premiere's: with one, nothing is saved, by name.
    let before = h.state().doc.project().clone();
    let followed = common::follow_a_track(h.state_mut());
    h.state_mut().run(Command::SavePremiereNow).unwrap();
    wait_app(&mut h);
    let status = h.state().status.clone().unwrap();
    assert!(status.error && status.text.contains("Its picture effects cannot be saved to Premiere"), "{}", status.text);
    assert_eq!(std::fs::read(&prproj).unwrap(), original);
    h.state_mut().dialog = None;
    // What follows a track that is gone is saved where it stands, and that is what is said.
    let mut left = before.to_project();
    let i = left.clips.iter().position(|c| c.kind == ClipKind::Video && c.media_id.is_some()).unwrap();
    let home = splice_model::follow::Thing { at: [0.5; 2], size: 1.0, turn: 0.0 };
    let target = splice_model::track::Target::Mask(0);
    left.clips.make_mut(i).follow = Some(splice_model::follow::Follow::of("gone".into(), target, home, true, false));
    h.state_mut().doc.editor.replace_current(splice_model::ValidProject::check(left).unwrap());
    h.state_mut().run(Command::SavePremiere).unwrap();
    h.step();
    h.step();
    click_button(&mut h, "Save back");
    wait_app(&mut h);
    let status = h.state().status.clone().map(|s| (s.text, s.error)).unwrap_or_default();
    assert!(!status.1, "saved back: {}", status.0);
    let Some(Dialog::Notes(title, lost)) = h.state_mut().dialog.take() else { panic!("what Premiere does not get") };
    assert_eq!(title, "What Premiere does not get");
    assert_eq!(lost[0], format!("{}: its input colour (Sony S-Log3 / S-Gamut3.Cine); set it there.", m.name));
    assert!(lost.len() == 2 && lost[1].starts_with(&format!("“{followed}” at ")), "{lost:?}");
    assert!(lost[1].contains("it stands still there: ") && !lost[1].contains("keyframes"), "{lost:?}");
    assert_eq!(
        std::fs::read(splice_app::interchange::premiere_backup(&prproj)).unwrap(),
        original,
        "the original is kept"
    );
    assert_ne!(std::fs::read(&prproj).unwrap(), original);
    let reopened = splice_app::interchange::open(&prproj, foreign.index, None).unwrap();
    let muted = reopened.project.track_mix.as_ref().and_then(|m| m.get("-1")).and_then(|x| x.mute) == Some(true);
    assert_eq!(muted, !a1, "the mute reached the Premiere project");
    // A Resolve project opens too (read only; there is no saving back to Resolve).
    let drp = Path::new(env!("CARGO_MANIFEST_DIR")).join("../splice-nleprojects/tests/data/sample.drp");
    let copy = dir.join("sample.drp");
    std::fs::copy(&drp, &copy).unwrap();
    h.state_mut().run(Command::OpenForeign(copy.clone(), 0)).unwrap();
    wait_app(&mut h);
    let f = h.state().doc.foreign.clone().expect("opened from Resolve");
    assert_eq!(f.kind, splice_app::interchange::Kind::Resolve);
    assert!(h.state().doc.project().clips.iter().any(|c| c.kind == ClipKind::Video || c.kind == ClipKind::Audio));
    assert!(h.state_mut().run(Command::SavePremiere).is_err(), "not a Premiere project");
    assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&drp).unwrap(), "the .drp is only read");
}

#[test]
fn the_timeline_shows_thumbnails_waveforms_and_engine_notices() {
    let _serial = serial();
    let dir = common::scratch("int-strips");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m, 2);
    // A clip property the engine does not draw, on the first clip: keyframes on a parameter it
    // has no use for (a name only this test uses, so the test does not depend on which effects
    // the engine renders: colour landed after it was written).
    let first = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).unwrap().id.clone();
    let mut p = app.doc.project().to_project();
    let i = p.clips.position(&first).unwrap();
    let mut v = serde_json::to_value(&**p.clips.get(i).unwrap()).unwrap();
    let zero = serde_json::to_value(Time::ZERO).unwrap();
    v["keyframes"] = serde_json::json!({"testOnly.neverRendered": [{"time": zero, "value": 1.0}]});
    let marked: splice_model::schema::Clip = serde_json::from_value(v).unwrap();
    p.clips.set(i, std::sync::Arc::new(marked));
    let graded = splice_model::ValidProject::check(p).unwrap();
    app.doc.editor.replace_current(graded);
    app.timeline.zoom_to_fit(app.doc.project().timeline_end());
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "thumbnails and a waveform", |a| a.strips.results >= 4 && a.strips.pending() == 0);
    for _ in 0..4 {
        h.step();
    }
    let (thumbs, wave_bytes) = h.state().strips.held();
    println!("thumbnails {thumbs}, waveform bytes {wave_bytes}");
    assert!(thumbs >= 2, "thumbnails made in the background: {thumbs}");
    assert!(wave_bytes > 0, "a waveform of the picture file's sound");
    let notes = h.state().timeline.notices.get(&first).cloned().unwrap_or_default();
    assert!(
        notes.iter().any(|n| n.contains("testOnly.neverRendered") && n.contains("not rendered yet")),
        "the clip is marked: {notes:?}"
    );
    // The program monitor's status line says so while that clip shows.
    h.state_mut().run(Command::Seek(rate().frames(5))).unwrap();
    step_until(&mut h, "the frame", |a| a.program.last == Drawn::Picture);
    h.step();
    assert!(!h.state().program.renderer.notices().is_empty(), "the frame's notices");
    // Idle: nothing more to draw once the strips are in.
    let results = h.state().strips.results;
    for _ in 0..10 {
        h.step();
    }
    assert_eq!(h.state().strips.results, results, "no work while idle");
    shoot(&mut h, "int-06-thumbnails-waveforms-notices");
}

/// The display value of an 8-bit R'G'B' signal code under the SDR viewing rule: BT.1886
/// (gamma 2.4) to light, then the sRGB curve a desktop display expects (zscale's 709 to sRGB).
fn display_code(signal: u8) -> f64 {
    let l = (signal as f64 / 255.0).powf(2.4);
    let e = if l <= 0.0031308 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
    e * 255.0
}

#[test]
fn the_program_monitor_shows_what_the_export_holds() {
    let _serial = serial();
    let dir = common::scratch("int-colour");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let r = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Bars".into(), width: 1280, height: 720, rate: r }).unwrap();
    app.run(Command::Import(vec![m.h264.clone()])).unwrap();
    common::wait_probes(&mut app);
    let bars = common::media_id(&app, &m.h264);
    app.run(Command::OpenSource(bars)).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    app.focus = splice_app::app::Focus::Program;
    app.run(Command::Seek(r.frames(5))).unwrap();
    app.run(Command::Action(splice_app::keymap::Action::MarkIn)).unwrap();
    app.run(Command::Action(splice_app::keymap::Action::MarkOut)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "the frame", |a| a.program.last == Drawn::Picture);
    h.step();
    let gpu = h.state().gpu.clone().unwrap();
    let (mw, mh, monitor) = h.state().program.view.read_display(&gpu).expect("the monitor's picture");
    // The same frame exported (10-bit ProRes, Rec. 709 video range), decoded to R'G'B' codes.
    let out = dir.join("frame.mov");
    let mut s = ExportSettings::new("frame", &dir);
    s.path = out.clone();
    s.span = Span::InOut;
    s.mixdown = Mixdown::None;
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(&mut h, "the export", |a| a.export.is_none());
    let rgb = splice_testmedia::ffmpeg_output(&[
        "-v",
        "error",
        "-i",
        out.to_str().unwrap(),
        "-frames:v",
        "1",
        "-vf",
        "scale=in_color_matrix=bt709:in_range=tv:out_range=pc:flags=accurate_rnd+full_chroma_int,format=rgb24",
        "-f",
        "rawvideo",
        "-",
    ]);
    let (ew, eh) = (1280usize, 720usize);
    assert_eq!(rgb.len(), ew * eh * 3);
    // The monitor fits the sequence into its view.
    let scale = (mw as f64 / ew as f64).min(mh as f64 / eh as f64);
    let (ox, oy) = ((mw as f64 - ew as f64 * scale) / 2.0, (mh as f64 - eh as f64 * scale) / 2.0);
    let ep = |x: usize, y: usize| -> [u8; 3] {
        let i = (y * ew + x) * 3;
        [rgb[i], rgb[i + 1], rgb[i + 2]]
    };
    let mp = |x: usize, y: usize| -> [u8; 3] {
        let i = (y * mw as usize + x) * 4;
        [monitor[i], monitor[i + 1], monitor[i + 2]]
    };
    let flat = |c: [u8; 3], others: &[[u8; 3]]| others.iter().all(|o| (0..3).all(|k| c[k].abs_diff(o[k]) <= 1));
    let mut compared = 0;
    let mut worst = (0.0f64, String::new());
    for gy in 1..12 {
        for gx in 1..20 {
            let (x, y) = (gx * ew / 20, gy * eh / 12);
            let e = ep(x, y);
            if !flat(e, &[ep(x - 6, y), ep(x + 6, y), ep(x, y - 6), ep(x, y + 6)]) {
                continue;
            }
            let (mx, my) = ((ox + (x as f64 + 0.5) * scale) as usize, (oy + (y as f64 + 0.5) * scale) as usize);
            let mc = mp(mx, my);
            if !flat(mc, &[mp(mx - 2, my), mp(mx + 2, my), mp(mx, my - 2), mp(mx, my + 2)]) {
                continue;
            }
            compared += 1;
            for k in 0..3 {
                let want = display_code(e[k]);
                let d = (mc[k] as f64 - want).abs();
                if d > worst.0 {
                    worst = (d, format!("at {x},{y}: monitor {mc:?}, export {e:?} -> display {:.1}", want));
                }
            }
        }
    }
    println!("compared {compared} flat points; worst {:.1} codes {}", worst.0, worst.1);
    assert!(compared >= 30, "enough flat areas to compare: {compared}");
    assert!(worst.0 <= 2.0, "the monitor differs from the export by {:.1} codes {}", worst.0, worst.1);
}

#[test]
fn an_hdr_source_plays_on_the_sdr_monitor_and_exports_as_chosen() {
    let _serial = serial();
    let dir = common::scratch("int-hdr");
    let hdr = dir.join("pq.mov");
    splice_testmedia::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=1280x720:r=24000/1001:d=1",
        // FFmpeg's command line writes colour tags only when the frames carry them as well.
        "-vf",
        "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv",
        "-color_range",
        "tv",
        "-c:v",
        "prores_ks",
        "-profile:v",
        "3",
        "-pix_fmt",
        "yuv422p10le",
        "-color_primaries",
        "bt2020",
        "-color_trc",
        "smpte2084",
        "-colorspace",
        "bt2020nc",
        hdr.to_str().unwrap(),
    ]);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let r = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "HDR".into(), width: 1280, height: 720, rate: r }).unwrap();
    app.run(Command::Import(vec![hdr.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &hdr);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    app.run(Command::Seek(r.frames(5))).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    // The monitor is SDR: the HDR source is tone mapped and shown.
    step_until(&mut h, "the HDR frame", |a| a.program.last == Drawn::Picture);
    let tags = |file: &Path| -> (String, String) {
        let v: serde_json::Value = serde_json::from_str(&splice_testmedia::ffprobe_json(&[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_streams",
            "-of",
            "json",
            file.to_str().unwrap(),
        ]))
        .unwrap();
        let s = &v["streams"][0];
        (s["color_transfer"].as_str().unwrap_or("").into(), s["color_primaries"].as_str().unwrap_or("").into())
    };
    for (colour, want) in [
        (splice_app::export::Colour::Source, ("smpte2084", "bt2020")),
        (splice_app::export::Colour::Rec709, ("bt709", "bt709")),
    ] {
        let out = dir.join(format!("{colour:?}.mov"));
        let mut s = ExportSettings::new("hdr", &dir);
        s.path = out.clone();
        s.preset = "prores_hq".into();
        s.mixdown = Mixdown::None;
        s.colour = colour;
        h.state_mut().run(Command::Export(Box::new(s))).unwrap();
        step_until(&mut h, "the export", |a| a.export.is_none());
        h.step();
        if let Some(Dialog::ExportDone(text, _, ok)) = &h.state().dialog {
            assert!(*ok, "{colour:?}: {text}");
        }
        let got = tags(&out);
        assert_eq!((got.0.as_str(), got.1.as_str()), want, "{colour:?}");
    }
}

/// Steps until the monitor has settled (not waiting), then says whether it shows the playhead's
/// own frame, drawn paused.
fn settles_on_the_playhead(h: &mut Harness<'_, SpliceApp>) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        h.step();
        let a = h.state();
        let t = a.doc.editor.time;
        let shown = a.program.renderer.shown();
        if a.program.last != Drawn::Waiting && shown == Some((t, false)) {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!("playhead {:.3}s, monitor shows {shown:?} ({:?})", t.as_secs_f64(), a.program.last));
        }
    }
}

#[test]
fn after_pause_seek_or_step_the_monitor_shows_the_playheads_frame() {
    let _serial = serial();
    let dir = common::scratch("int-pause");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m, 6);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "the engine to warm", |a| a.program.last == Drawn::Picture && a.program.renderer.warmed());
    let mut wrong = Vec::new();
    for i in 0..24u64 {
        h.state_mut().play_program(1.0);
        let until = Instant::now() + Duration::from_millis(120 + (i * 37) % 260);
        while Instant::now() < until {
            h.step();
        }
        match i % 3 {
            0 => h.state_mut().stop_program(),
            1 => h.state_mut().run(Command::Seek(rate().frames(((i * 53) % 200) as i64))).unwrap(),
            _ => h.state_mut().run(Command::Action(splice_app::keymap::Action::StepForward)).unwrap(),
        }
        if let Err(e) = settles_on_the_playhead(&mut h) {
            wrong.push(format!("try {i}: {e}"));
        }
    }
    assert!(wrong.is_empty(), "the monitor did not show the playhead's frame:\n{}", wrong.join("\n"));
}

#[test]
fn a_clip_that_cannot_be_decoded_shows_black_never_an_older_picture() {
    let _serial = serial();
    let dir = common::scratch("int-broken");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    // The good clip, then a copy of it that will be damaged.
    let broken = dir.join("broken.mov");
    std::fs::copy(&m.prores, &broken).unwrap();
    app.run(Command::NewProject { name: "Broken".into(), width: 1920, height: 1080, rate: rate() }).unwrap();
    app.run(Command::Import(vec![m.prores.clone(), broken.clone()])).unwrap();
    common::wait_probes(&mut app);
    for f in [&m.prores, &broken] {
        let id = common::media_id(&app, f);
        app.run(Command::OpenSource(id)).unwrap();
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    // Damage it: the size is kept, the contents are not a movie any more.
    let len = std::fs::metadata(&broken).unwrap().len() as usize;
    std::fs::write(&broken, vec![0x5au8; len]).unwrap();
    app.run(Command::Seek(rate().frames(10))).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "the good clip", |a| a.program.last == Drawn::Picture);
    let gpu = h.state().gpu.clone().unwrap();
    let lit = |h: &Harness<'_, SpliceApp>| -> usize {
        let (_, _, px) = h.state().program.view.read_display(&gpu).unwrap();
        px.chunks(4).filter(|p| p[0] > 8 || p[1] > 8 || p[2] > 8).count()
    };
    assert!(lit(&h) > 1000, "the good clip is on the monitor");
    // Several good frames, so every texture the monitor draws into holds an old picture.
    for f in [11, 12, 13, 14, 15] {
        h.state_mut().run(Command::Seek(rate().frames(f))).unwrap();
        step_until(&mut h, "a good frame", |a| {
            a.program.last == Drawn::Picture && a.program.renderer.shown().is_some_and(|s| s.0 == rate().frames(f))
        });
    }
    // To the damaged clip (2 s on): nothing of the good picture may stay up.
    h.state_mut().run(Command::Seek(rate().frames(60))).unwrap();
    step_until(&mut h, "the damaged clip's frame", |a| {
        a.program.last != Drawn::Waiting && a.program.renderer.shown().is_some_and(|s| s.0 == rate().frames(60))
    });
    h.step();
    let left = lit(&h);
    println!("damaged clip: {:?}, {left} lit pixels", h.state().program.last);
    assert!(matches!(h.state().program.last, Drawn::Unavailable(_)), "{:?}", h.state().program.last);
    assert_eq!(left, 0, "an older picture stayed on the monitor");
    // A new project: none of the old project's picture.
    h.state_mut().run(Command::Seek(rate().frames(10))).unwrap();
    step_until(&mut h, "the good clip again", |a| a.program.last == Drawn::Picture);
    assert!(lit(&h) > 1000);
    h.state_mut().run(Command::NewProject { name: "Empty".into(), width: 1920, height: 1080, rate: rate() }).unwrap();
    for _ in 0..30 {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(lit(&h), 0, "the previous project's picture stayed on the monitor after New");
}

/// A Premiere project of a linked clip cut in two at frame 90 (29.97), the second piece 60 frames
/// long, with a transition of 20 frames centred on the cut of the picture and of the sound where
/// asked for.
fn cut_in_premiere(picture: bool, sound: bool) -> String {
    let seconds = |frames: i64| serde_json::json!(frames as f64 * 1001.0 / 30000.0);
    let made = std::fs::read(fixture("13_track_mute.prproj")).unwrap();
    let mut p = splice_nleprojects::premiere::open_project(&made, 1, &Default::default()).unwrap();
    let clips = p["clips"].as_array_mut().unwrap();
    for n in 0..clips.len() {
        let mut second = clips[n].clone();
        clips[n]["duration"] = seconds(90);
        let map = second.as_object_mut().unwrap();
        map.retain(|k, _| !k.starts_with("premiere"));
        let from = map["in"].as_f64().unwrap() + seconds(90).as_f64().unwrap();
        for (key, value) in [("start", seconds(90)), ("duration", seconds(60)), ("in", from.into())] {
            map.insert(key.into(), value);
        }
        map.insert("id".into(), format!("second-{n}").into());
        map.insert("linkGroup".into(), "second".into());
        let its = if map["type"] == "video" { picture } else { sound };
        if its {
            map.insert("transition".into(), "dissolve".into());
            map.insert("transitionDuration".into(), seconds(20));
            map.insert("transitionBefore".into(), seconds(10));
        } else if map["type"] == "audio" {
            map.insert("audioTransition".into(), "cut".into());
        }
        clips.push(second);
    }
    xml_of(&splice_nleprojects::premiere::save_project(&p, &Default::default()).unwrap())
}

fn xml_of(project: &[u8]) -> String {
    String::from_utf8(splice_nleprojects::premiere::document::decompress(project).unwrap().0).unwrap()
}

/// What a Premiere project holds of the transitions of `kind` ("Audio", "Video"), but their ids.
fn premiere_transitions(xml: &str, kind: &str) -> Vec<String> {
    let (open, close) = (format!("<{kind}TransitionTrackItem ObjectID="), format!("</{kind}TransitionTrackItem>"));
    xml.split(&open)
        .skip(1)
        .map(|t| t.split(&close).next().unwrap().split_once("ClassID").unwrap().1.to_owned())
        .collect()
}

#[test]
fn a_sound_that_cuts_in_premiere_under_its_pictures_transition_opens_as_a_cut() {
    let file = common::scratch("int-premiere-cut").join("cut.prproj");
    for (name, crossfades) in
        [("AE.ADBE Cross Dissolve New", true), ("ADBE Wipe", true), ("AE.ADBE Dip To Black", false)]
    {
        std::fs::write(&file, cut_in_premiere(true, false).replace("AE.ADBE Cross Dissolve New", name)).unwrap();
        let opened = splice_app::interchange::open(&file, 1, None).unwrap().project;
        let second = |kind| opened.clips.iter().filter(|c| c.kind == kind).max_by_key(|c| c.start).unwrap();
        assert!(second(ClipKind::Video).transition.is_some());
        let sound = second(ClipKind::Audio);
        assert!(splice_audio::plan::sound_in(&opened, sound).unwrap().is_none(), "{name}: it cuts here too");
        let mut told = splice_model::schema::Clip::clone(sound);
        told.audio_transition = None;
        let heard = splice_audio::plan::sound_in(&opened, &told).unwrap().expect("it would follow the picture");
        assert_eq!(heard.crossfade, crossfades, "{name}");
    }
}

/// Every save of a different version leaves a copy of it beside the file (as many as the
/// editor keeps): this test saves hundreds over one file, and clears them as it goes.
fn forget_copies(file: &Path) {
    for n in 1..=splice_app::interchange::BACKUP_COPIES {
        let _ = std::fs::remove_file(splice_app::interchange::premiere_backup_numbered(file, n));
    }
}

#[test]
fn a_premiere_project_saved_back_untouched_keeps_every_transition() {
    const TICK: i64 = 254_016_000_000 * 1001 / 30000;
    let pictures = ["", "AE.ADBE Cross Dissolve New", "ADBE Wipe", "AE.ADBE Dip To Black", "AE.ADBE Film Dissolve"];
    let sounds = ["", "Constant Gain", "Constant Power", "Exponential Fade", "A Fade Splice Does Not Know"];
    // Start, end and the part before the cut, in frames: into the first clip, at the cut, and out
    // of the last clip. (60 of these frames in seconds are not the same number to the last bit
    // once they have been a `Time`.)
    let places = [(0, 60, 0), (80, 100, 10), (90, 150, 60)];
    let made: Vec<String> = (0..4).map(|n| cut_in_premiere(n & 1 != 0, n & 2 != 0)).collect();
    let set = |xml: &str, kind: &str, name: &str, (start, end, before): (i64, i64, i64)| {
        let (open, close) = (format!("<{kind}TransitionTrackItem ObjectID="), format!("</{kind}TransitionTrackItem>"));
        let (head, rest) = xml.split_once(&open).expect("one transition");
        let (its, tail) = rest.split_once(&close).unwrap();
        let mut its = its.to_owned();
        for (tag, value) in [
            ("Start", (start * TICK).to_string()),
            ("End", (end * TICK).to_string()),
            ("Alignment", (before * TICK).to_string()),
            ("DisplayName", name.to_owned()),
            ("MatchName", name.to_owned()),
            ("HasOutgoingClip", (start > 0).to_string()),
            ("HasIncomingClip", (end < 150).to_string()),
        ] {
            let (a, b) = its.split_once(&format!("<{tag}>")).unwrap();
            its = format!("{a}<{tag}>{value}</{tag}>{}", b.split_once(&format!("</{tag}>")).unwrap().1);
        }
        format!("{head}{open}{its}{close}{tail}")
    };
    let file = common::scratch("int-premiere-untouched").join("project.prproj");
    let mut marked = 0;
    for (picture, sound) in pictures.iter().flat_map(|p| sounds.map(|s| (*p, s))) {
        for (n, (at, under)) in places.iter().flat_map(|p| places.map(|s| (*p, s))).enumerate() {
            // (Without one of the two there is one place to try.)
            if (picture.is_empty() && n > 2) || (sound.is_empty() && n % 3 != 0) {
                continue;
            }
            let mut xml = made[usize::from(!picture.is_empty()) + 2 * usize::from(!sound.is_empty())].clone();
            if !picture.is_empty() {
                xml = set(&xml, "Video", picture, at);
            }
            if !sound.is_empty() {
                xml = set(&xml, "Audio", sound, under);
            }
            std::fs::write(&file, &xml).unwrap();
            let opened = splice_app::interchange::open(&file, 1, None).unwrap().project;
            marked += opened.clips.iter().filter(|c| c.audio_transition.is_some()).count();
            let what = format!("“{picture}” at {at:?} over “{sound}” at {under:?}");
            splice_app::interchange::save_premiere(&opened, &file, 1).unwrap_or_else(|e| panic!("{what}: {e}"));
            forget_copies(&file);
            let saved = xml_of(&std::fs::read(&file).unwrap());
            for (kind, one) in [("Audio", sound), ("Video", picture)] {
                let had = premiere_transitions(&xml, kind);
                assert_eq!(had.len(), usize::from(!one.is_empty()), "{what}");
                assert_eq!(premiere_transitions(&saved, kind), had, "{what}: {kind}");
            }
        }
    }
    assert!(marked > 20, "{marked} sounds that cut under their picture");

    // And every project Premiere made that the tests have.
    let mut seen = 0;
    for made in std::fs::read_dir(fixture("")).unwrap().map(|f| f.unwrap().path()) {
        if made.extension().is_none_or(|e| e != "prproj") {
            continue;
        }
        let sequences = splice_app::interchange::inspect(&made).unwrap().sequences.len();
        for index in 0..sequences.min(3) as i64 {
            let what = format!("{} {index}", made.file_name().unwrap().display());
            std::fs::copy(&made, &file).unwrap();
            let opened = splice_app::interchange::open(&file, index, None).unwrap().project;
            splice_app::interchange::save_premiere(&opened, &file, index).unwrap_or_else(|e| panic!("{what}: {e}"));
            forget_copies(&file);
            let [had, has] = [&made, &file].map(|f| xml_of(&std::fs::read(f).unwrap()));
            for kind in ["Audio", "Video"] {
                assert_eq!(premiere_transitions(&has, kind), premiere_transitions(&had, kind), "{what}: {kind}");
            }
            seen += 1;
        }
    }
    assert!(seen > 40, "{seen}");
}
