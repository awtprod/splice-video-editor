//! The program's sound as the playback clock: after the device stalls and recovers, sound and
//! picture are back together within a frame; a playhead moved while paused plays a grain there.

mod common;

use std::sync::Mutex;
use std::time::{Duration, Instant};

use splice_app::app::SpliceApp;
use splice_app::commands::{Command, SoundTarget};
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

/// Sources that take `delay` to open (a slow disk, a slow decoder start).
struct Slow {
    inner: std::sync::Arc<dyn splice_audio::source::SourceProvider>,
    delay: Duration,
}

impl splice_audio::source::SourceProvider for Slow {
    fn open(
        &self,
        media: &splice_model::schema::Media,
        stream: Option<usize>,
        rate: u32,
    ) -> Result<Option<Box<dyn splice_audio::source::SourceReader>>, splice_audio::Error> {
        std::thread::sleep(self.delay);
        self.inner.open(media, stream, rate)
    }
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
        if let Some(h) = heard
            && (h - shown).abs() <= rate().frame().as_secs_f64()
        {
            together += 1;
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

#[test]
fn while_the_sound_starts_slowly_the_picture_waits_for_it() {
    let (mut app, _control) = tone_app("snd-slow-start");
    let base: splice_app::engine::SharedBase = Default::default();
    let resolve = splice_app::engine::resolver(base.clone());
    let media = std::sync::Arc::new(splice_audio::source::MediaProvider::new(move |m| resolve(m)));
    let slow = std::sync::Arc::new(Slow { inner: media, delay: Duration::from_millis(700) });
    app.program.audio = Box::new(MixAudio::with_provider(base, splice_app::sound::null_opener(48_000, 2), slow));
    app.play_program(1.0);
    let started = Instant::now();
    let frame = rate().frame().as_secs_f64();
    let mut log = Vec::new();
    let mut bad = 0;
    while started.elapsed() < Duration::from_millis(2500) {
        app.tick_transport();
        let shown = app.doc.editor.time.as_secs_f64();
        let heard = app.program.audio.position().unwrap_or(0.0);
        let clock = app.program.audio.clock();
        let status = app.program.audio.status();
        // The picture never runs ahead of what is heard (nor far behind it), and never falls
        // back to the wall clock because the sound took a moment to start.
        if shown > heard + frame + 0.02 || heard > shown + 0.2 || status.contains("wall clock") {
            bad += 1;
        }
        log.push(format!(
            "{:6.3}s playhead {shown:6.3} heard {heard:6.3} clock {:?} | {status}",
            started.elapsed().as_secs_f64(),
            clock.map(|c| c.as_secs_f64())
        ));
        std::thread::sleep(Duration::from_millis(15));
    }
    if bad > 0 {
        println!("per tick:\n{}", log.join("\n"));
    }
    assert_eq!(bad, 0, "the picture ran apart from the sound while it started");
    let t = app.doc.editor.time.as_secs_f64();
    assert!(t > 1.2, "playback went on once the sound started: {t}");
}

#[test]
fn dragging_a_fader_while_playing_never_leaves_the_device_without_sound() {
    use splice_model::edit::project_ops::MixPatch;
    let (mut app, _control) = tone_app("snd-drag");
    app.play_program(1.0);
    run_for(&mut app, Duration::from_millis(600));
    let before = app.program.audio.underruns().expect("the sound engine runs");
    // A continuous 3-s drag of A1's fader and pan (as the header's controls do every frame),
    // then the release, which makes it one edit.
    let started = Instant::now();
    let mut frames = 0u32;
    while started.elapsed() < Duration::from_secs(3) {
        let phase = started.elapsed().as_secs_f64();
        let gain = 100.0 + 80.0 * (phase * 3.0).sin();
        let pan = 60.0 * (phase * 2.0).sin();
        app.preview_mix(1, MixPatch { gain: Some(gain), pan: Some(pan), ..Default::default() });
        app.tick_transport();
        frames += 1;
        std::thread::sleep(Duration::from_millis(8));
    }
    // The drag is heard before it is released: the fader at zero silences A1 at once.
    app.preview_mix(1, MixPatch { gain: Some(0.0), pan: Some(0.0), ..Default::default() });
    run_for(&mut app, Duration::from_millis(250));
    let _ = app.program.audio.meters();
    run_for(&mut app, Duration::from_millis(150));
    let silent = app.program.audio.meters().unwrap();
    let a1 = silent.tracks.iter().find(|(k, _)| *k == -1).map_or(0.0, |(_, v)| *v);
    assert!(a1 < 1e-4, "A1 with its fader dragged to zero: {a1}");
    app.run(Command::TrackGain(1, 40.0)).unwrap();
    run_for(&mut app, Duration::from_millis(300));
    let after = app.program.audio.underruns().unwrap();
    println!("{frames} drag frames; underruns {before} -> {after}; {}", app.program.audio.diagnostics());
    assert_eq!(after, before, "the device ran out of sound during the drag");
    assert_eq!(
        app.doc.project().track_mix.as_ref().and_then(|m| m.get("-1")).and_then(|x| x.gain),
        Some(40.0),
        "the release is one edit"
    );
}
