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
    /// So often (a disk that has woken up is quick).
    times: std::sync::Mutex<u32>,
}

/// A reader that takes `delay` to be moved.
struct SlowSeek {
    inner: Box<dyn splice_audio::source::SourceReader>,
    delay: Duration,
}

impl splice_audio::source::SourceReader for SlowSeek {
    fn channels(&self) -> usize {
        self.inner.channels()
    }
    fn seek(&mut self, sample: i64) -> Result<(), splice_audio::Error> {
        if sample != self.inner.position() {
            std::thread::sleep(self.delay);
        }
        self.inner.seek(sample)
    }
    fn position(&self) -> i64 {
        self.inner.position()
    }
    fn read(&mut self, out: &mut [f32]) -> Result<(), splice_audio::Error> {
        self.inner.read(out)
    }
    fn layout(&self) -> splice_audio::layout::SourceLayout {
        self.inner.layout()
    }
}

/// Sources that take long to open once, and to be moved every time.
struct SlowAlways(Slow, Duration);

impl splice_audio::source::SourceProvider for SlowAlways {
    fn open(
        &self,
        media: &splice_model::schema::Media,
        stream: Option<usize>,
        rate: u32,
    ) -> Result<Option<Box<dyn splice_audio::source::SourceReader>>, splice_audio::Error> {
        let inner = self.0.open(media, stream, rate)?;
        Ok(inner.map(|inner| Box::new(SlowSeek { inner, delay: self.1 }) as _))
    }
}

impl splice_audio::source::SourceProvider for Slow {
    fn open(
        &self,
        media: &splice_model::schema::Media,
        stream: Option<usize>,
        rate: u32,
    ) -> Result<Option<Box<dyn splice_audio::source::SourceReader>>, splice_audio::Error> {
        let slow = {
            let mut left = self.times.lock().unwrap();
            let slow = *left > 0;
            *left = left.saturating_sub(1);
            slow
        };
        if slow {
            std::thread::sleep(self.delay);
        }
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
    let slow = std::sync::Arc::new(Slow { inner: media, delay: Duration::from_millis(700), times: u32::MAX.into() });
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
    let stats = |a: &SpliceApp| a.program.audio.engine_stats().expect("the sound engine runs");
    let before = stats(&app);
    let (asked_before, _) = app.program.audio.mix_generations().unwrap();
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
    // The drag's moves are realtime trims on the track: no new mix is built for them.
    let (asked_drag, _) = app.program.audio.mix_generations().unwrap();
    // The drag is heard before it is released: the fader at zero silences A1 within a few
    // device periods (the trim applies to the blocks rendered next; the ring holds 170 ms).
    let _ = app.program.audio.meters();
    let zero_at = Instant::now();
    app.preview_mix(1, MixPatch { gain: Some(0.0), pan: Some(0.0), ..Default::default() });
    let mut silenced = None;
    while zero_at.elapsed() < Duration::from_secs(2) && silenced.is_none() {
        // Each read covers what was heard since the one before.
        run_for(&mut app, Duration::from_millis(20));
        let m = app.program.audio.meters().unwrap();
        let a1 = m.tracks.iter().find(|(k, _)| *k == -1).map_or(0.0, |(_, v)| *v);
        if a1 < 1e-4 {
            silenced = Some(zero_at.elapsed());
        }
    }
    // The release: one edit, one new mix.
    app.run(Command::TrackGain(1, 40.0)).unwrap();
    let released = Instant::now();
    let mut switch = None;
    while released.elapsed() < Duration::from_secs(3) && switch.is_none() {
        run_for(&mut app, Duration::from_millis(10));
        switch = app.program.audio.last_switch().filter(|s| s.plan > asked_drag);
    }
    run_for(&mut app, Duration::from_millis(300));
    let after = stats(&app);
    let log = format!(
        "{frames} drag frames; mix changes asked during the drag {}; release {switch:?}; \
         the engine: switch underruns {} -> {}, switches {} -> {}, underruns {} -> {}, worst block {} us; \
         zero heard after {silenced:?}; {}",
        asked_drag - asked_before,
        before.switch_underruns,
        after.switch_underruns,
        before.switches,
        after.switches,
        before.underruns,
        after.underruns,
        after.worst_block_us,
        app.program.audio.diagnostics()
    );
    println!("{log}");
    assert_eq!(asked_drag, asked_before, "the drag built a new mix: {log}");
    let silenced = silenced.unwrap_or_else(|| panic!("the fader at zero was never heard: {log}"));
    assert!(silenced < Duration::from_millis(400), "the fader at zero took {silenced:?}: {log}");
    let switch = switch.unwrap_or_else(|| panic!("the release's mix was never heard: {log}"));
    // The release's mix repeats what the trim already plays (inaudible when it lands); it must
    // land promptly all the same, also on a slow host building it in a debug build.
    assert!(
        switch.heard_after < Duration::from_secs(1),
        "the release took {:?} to be heard: {log}",
        switch.heard_after
    );
    // What the change cost the device, by the engine's own account.
    assert_eq!(switch.underruns, 0, "the device ran dry between the release and its new mix: {log}");
    assert_eq!(after.switch_underruns, before.switch_underruns, "a mix change left the device without sound: {log}");
    // A smoke signal on everything else (a drag that starved the device ran it dry hundreds of
    // times: 279 before the realtime trims); a host's load costs a few.
    assert!(after.underruns - before.underruns <= 20, "the device ran out of sound during the drag: {log}");
    assert_eq!(
        app.doc.project().track_mix.as_ref().and_then(|m| m.get("-1")).and_then(|x| x.gain),
        Some(40.0),
        "the release is one edit"
    );
}

/// A source on a slow disk can take longer than anybody waits for a picture: it goes on by itself, is
/// not held again, and the sound joins it where it is.
#[test]
fn a_picture_goes_on_when_its_sound_takes_long_and_is_joined_by_it() {
    let (mut app, _control) = tone_app("snd-very-slow-start");
    let base: splice_app::engine::SharedBase = Default::default();
    let resolve = splice_app::engine::resolver(base.clone());
    let media = std::sync::Arc::new(splice_audio::source::MediaProvider::new(move |m| resolve(m)));
    let slow = std::sync::Arc::new(Slow { inner: media, delay: Duration::from_millis(4500), times: 1.into() });
    app.program.audio = Box::new(MixAudio::with_provider(base, splice_app::sound::null_opener(48_000, 2), slow));
    app.play_program(1.0);
    let (started, mut last, mut held, mut longest) = (Instant::now(), 0.0, Instant::now(), 0.0f64);
    let mut joined = None;
    while started.elapsed() < Duration::from_millis(7000) {
        app.tick_transport();
        let shown = app.doc.editor.time.as_secs_f64();
        assert!(shown >= last, "the picture went back from {last} to {shown}");
        if shown > last {
            let wait = held.elapsed().as_secs_f64();
            // (The first wait, for sound that would come soon, is meant.)
            if last > 0.0 {
                longest = longest.max(wait);
            } else {
                assert!(wait < 3.4, "the picture was held for {wait} s");
            }
            (last, held) = (shown, Instant::now());
        }
        if app.program.audio.clock().is_some() && shown > 0.0 {
            joined.get_or_insert(started.elapsed().as_secs_f64());
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    longest = longest.max(held.elapsed().as_secs_f64());
    println!("held for {longest:.2} s at most, joined after {joined:?} s, now at {last:.2} s");
    assert!(longest < 1.0, "held for {longest} s while playing");
    assert!(joined.is_some_and(|t| (4.4..6.5).contains(&t)), "the sound joined it after {joined:?} s");
    assert!((last - (started.elapsed().as_secs_f64() - 3.0)).abs() < 0.8, "it kept time from when it began: {last}");
    let heard = app.program.audio.position().unwrap();
    assert!((heard - last).abs() < 0.1, "together: heard {heard}, shown {last}");
    assert!(!app.program.audio.status().contains("wall clock"), "{}", app.program.audio.status());
}

/// Where every start of the sound takes longer than the picture waits for it, the picture is not
/// stopped every second for that.
#[test]
fn a_picture_whose_sound_is_always_late_is_seldom_held() {
    let (mut app, _control) = tone_app("snd-always-late");
    let base: splice_app::engine::SharedBase = Default::default();
    let resolve = splice_app::engine::resolver(base.clone());
    let media = std::sync::Arc::new(splice_audio::source::MediaProvider::new(move |m| resolve(m)));
    let slow = Slow { inner: media, delay: Duration::from_millis(3200), times: 1.into() };
    let slow = std::sync::Arc::new(SlowAlways(slow, Duration::from_millis(1100)));
    app.program.audio = Box::new(MixAudio::with_provider(base, splice_app::sound::null_opener(48_000, 2), slow));
    app.play_program(1.0);
    let (started, mut last, mut held, mut holds) = (Instant::now(), 0.0, Instant::now(), Vec::new());
    while started.elapsed() < Duration::from_millis(10500) {
        app.tick_transport();
        let shown = app.doc.editor.time.as_secs_f64();
        if shown > last {
            if last > 0.0 && held.elapsed() > Duration::from_millis(400) {
                holds.push((started.elapsed().as_secs_f64(), held.elapsed().as_secs_f64()));
            }
            (last, held) = (shown, Instant::now());
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    println!("held at {holds:.2?}");
    assert!((1..=4).contains(&holds.len()), "held at {holds:.2?}");
}

/// Sources whose next read or move takes this many milliseconds, once.
#[derive(Clone)]
struct SlowNext(std::sync::Arc<dyn splice_audio::source::SourceProvider>, std::sync::Arc<std::sync::atomic::AtomicU64>);

struct SlowNextReader(Box<dyn splice_audio::source::SourceReader>, std::sync::Arc<std::sync::atomic::AtomicU64>);

impl SlowNextReader {
    fn wait(&self) {
        std::thread::sleep(Duration::from_millis(self.1.swap(0, std::sync::atomic::Ordering::SeqCst)));
    }
}

impl splice_audio::source::SourceReader for SlowNextReader {
    fn channels(&self) -> usize {
        self.0.channels()
    }
    fn seek(&mut self, sample: i64) -> Result<(), splice_audio::Error> {
        self.wait();
        self.0.seek(sample)
    }
    fn position(&self) -> i64 {
        self.0.position()
    }
    fn read(&mut self, out: &mut [f32]) -> Result<(), splice_audio::Error> {
        self.wait();
        self.0.read(out)
    }
    fn layout(&self) -> splice_audio::layout::SourceLayout {
        self.0.layout()
    }
}

impl splice_audio::source::SourceProvider for SlowNext {
    fn open(
        &self,
        media: &splice_model::schema::Media,
        stream: Option<usize>,
        rate: u32,
    ) -> Result<Option<Box<dyn splice_audio::source::SourceReader>>, splice_audio::Error> {
        let inner = self.0.open(media, stream, rate)?;
        Ok(inner.map(|inner| Box::new(SlowNextReader(inner, self.1.clone())) as _))
    }
}

/// Plays on for `long` from now and says when, since then, the picture had stood still for longer
/// than 0.4 s once it had begun to move, and for how long.
fn holds(app: &mut SpliceApp, long: Duration) -> Vec<(f64, f64)> {
    let from = app.doc.editor.time.as_secs_f64();
    let (started, mut last, mut held, mut holds) = (Instant::now(), from, Instant::now(), Vec::new());
    while started.elapsed() < long {
        app.tick_transport();
        let shown = app.doc.editor.time.as_secs_f64();
        if shown != last {
            if (last - from).abs() > 0.1 && held.elapsed() > Duration::from_millis(400) {
                holds.push((held.duration_since(started).as_secs_f64(), held.elapsed().as_secs_f64()));
            }
            (last, held) = (shown, Instant::now());
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    holds
}

/// Backwards, too, a picture whose sound comes late is not stopped for it over and over before it is
/// there: where the sound was before says nothing about that.
#[test]
fn a_picture_going_backwards_is_not_held_for_sound_that_is_still_coming() {
    let (mut app, _control) = tone_app("snd-late-backwards");
    let base: splice_app::engine::SharedBase = Default::default();
    let resolve = splice_app::engine::resolver(base.clone());
    let media = std::sync::Arc::new(splice_audio::source::MediaProvider::new(move |m| resolve(m)));
    let slow = std::sync::Arc::new(Slow { inner: media, delay: Duration::from_millis(6000), times: 1.into() });
    app.program.audio = Box::new(MixAudio::with_provider(base, splice_app::sound::null_opener(48_000, 2), slow));
    app.run(Command::Seek(Time::from_secs_f64(7.9).unwrap())).unwrap();
    app.play_program(-1.0);
    let held = holds(&mut app, Duration::from_millis(8000));
    println!("held at {held:.2?}, now at {:.2}", app.doc.editor.time.as_secs_f64());
    // (Only where it is joined by the sound, if at all.)
    assert!(held.len() <= 1 && held.iter().all(|(at, _)| *at > 5.0), "held at {held:.2?}");
    assert!(app.doc.editor.time.as_secs_f64() < 4.5, "it went on");
}

/// The same where the sound had been further on when playing began again.
#[test]
fn a_picture_begun_again_further_back_is_not_held_for_sound_that_is_still_coming() {
    let (mut app, _control) = tone_app("snd-late-again");
    let base: splice_app::engine::SharedBase = Default::default();
    let resolve = splice_app::engine::resolver(base.clone());
    let media = std::sync::Arc::new(splice_audio::source::MediaProvider::new(move |m| resolve(m)));
    let wait = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let slow = std::sync::Arc::new(SlowNext(media, wait.clone()));
    app.program.audio = Box::new(MixAudio::with_provider(base, splice_app::sound::null_opener(48_000, 2), slow));
    app.run(Command::Seek(Time::from_secs_f64(5.0).unwrap())).unwrap();
    app.play_program(1.0);
    let begun = Instant::now();
    while app.program.audio.position().is_none_or(|p| p < 5.3) {
        assert!(begun.elapsed() < Duration::from_secs(20), "the sound does not begin");
        app.tick_transport();
        std::thread::sleep(Duration::from_millis(8));
    }
    app.stop_program();
    wait.store(6000, std::sync::atomic::Ordering::SeqCst);
    app.run(Command::Seek(Time::ZERO)).unwrap();
    app.play_program(1.0);
    let held = holds(&mut app, Duration::from_millis(8000));
    println!("held at {held:.2?}, now at {:.2}", app.doc.editor.time.as_secs_f64());
    assert!(held.len() <= 1 && held.iter().all(|(at, _)| *at > 5.0), "held at {held:.2?}");
    let (heard, shown) = (app.program.audio.position().unwrap(), app.doc.editor.time.as_secs_f64());
    assert!(shown > 3.5 && (heard - shown).abs() < 0.15, "together: heard {heard}, shown {shown}");
}
