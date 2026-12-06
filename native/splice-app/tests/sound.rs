//! The program's sound as the playback clock: after the device stalls and recovers, sound and
//! picture are back together within a frame; a playhead moved while paused plays a grain there.

mod common;

use std::sync::Mutex;
use std::time::{Duration, Instant};

use splice_app::app::SpliceApp;
use splice_app::commands::{Command, SoundTarget};
use splice_app::program::AudioMonitor;
use splice_app::sound::MixAudio;
use splice_audio::realtime::{Device, NullControl, NullDevice};
use splice_model::edit::ops::PlaceMode;
use splice_model::{FrameRate, Time};

fn rate() -> FrameRate {
    FrameRate::new(24000, 1001).unwrap()
}

/// An application playing the tone appended four times (8 s on A1) on a null device the test
/// can stall.
fn tone_app(name: &str) -> (SpliceApp, NullControl) {
    let dir = common::scratch(name);
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    app.run(Command::NewProject { name: "Tone".into(), width: 1280, height: 720, rate: rate() }).unwrap();
    app.run(Command::Import(vec![m.tone.clone()])).unwrap();
    common::wait_probes(&mut app);
    let tone = common::media_id(&app, &m.tone);
    app.run(Command::OpenSource(tone)).unwrap();
    app.run(Command::SetTargets { picture: None, sound: SoundTarget::Track(1) }).unwrap();
    for _ in 0..4 {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let device = NullDevice::new(48_000, 2, 512);
    let control = device.control();
    let slot = Mutex::new(Some(device));
    let opener: splice_app::sound::DeviceOpener =
        Box::new(move |_| slot.lock().unwrap().take().map(|d| Box::new(d) as Box<dyn Device>).ok_or("in use".into()));
    app.program.audio = Box::new(MixAudio::new(Default::default(), opener));
    (app, control)
}

fn run_for(app: &mut SpliceApp, d: Duration) {
    let until = Instant::now() + d;
    while Instant::now() < until {
        app.tick_transport();
        std::thread::sleep(Duration::from_millis(8));
    }
}

#[test]
fn after_the_device_stalls_and_recovers_sound_and_picture_are_together_again() {
    let (mut app, control) = tone_app("snd-stall");
    app.play_program(1.0);
    run_for(&mut app, Duration::from_millis(800));
    assert!(app.program.audio.clock().is_some(), "the sound leads: {}", app.program.audio.status());
    control.stall(true);
    run_for(&mut app, Duration::from_millis(1500));
    let during = app.program.audio.status();
    assert!(during.contains("wall clock"), "the picture went on by itself: {during}");
    control.stall(false);
    run_for(&mut app, Duration::from_millis(2000));
    // Back on the sound's clock, and the picture is what is heard.
    let mut together = 0;
    let mut samples = Vec::new();
    for _ in 0..20 {
        app.tick_transport();
        let shown = app.doc.editor.time.as_secs_f64();
        let heard = app.program.audio.clock().map(|t| t.as_secs_f64());
        if let Some(h) = heard {
            if (h - shown).abs() <= rate().frame().as_secs_f64() {
                together += 1;
            }
        }
        samples.push((shown, heard));
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = app.program.audio.status();
    assert!(together >= 18, "sound and picture within a frame after recovery: {samples:?} ({status})");
    assert!(!status.contains("wall clock"), "{status}");
    let t = app.doc.editor.time.as_secs_f64();
    assert!((3.5..5.2).contains(&t), "the picture kept time through the stall: {t}");
    app.stop_program();
}

#[test]
fn a_playhead_moved_while_paused_plays_a_grain_there() {
    let (mut app, _control) = tone_app("snd-scrub");
    app.play_program(1.0);
    run_for(&mut app, Duration::from_millis(300));
    app.stop_program();
    std::thread::sleep(Duration::from_millis(200));
    let _ = app.program.audio.meters();
    std::thread::sleep(Duration::from_millis(150));
    let quiet = app.program.audio.meters().unwrap();
    assert!(quiet.master.iter().all(|(p, _)| *p == 0.0), "nothing heard while paused: {quiet:?}");
    // Move the playhead to 5 s: the grain is heard there (the tone's level), not elsewhere.
    app.run(Command::Seek(Time::from_secs(5))).unwrap();
    app.scrub_now();
    std::thread::sleep(Duration::from_millis(200));
    let grain = app.program.audio.meters().unwrap();
    assert!(grain.master.iter().any(|(p, _)| *p > 0.05), "a grain was heard: {grain:?}");
    let at = app.program.audio.position().expect("the sound engine's position");
    assert!((at - 5.0).abs() < 0.2, "the grain played at the new playhead: {at}");
}
