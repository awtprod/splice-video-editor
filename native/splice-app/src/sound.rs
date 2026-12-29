//! Sound through `splice-audio`: the sequence's full mix played by the realtime engine, which is
//! the program's playback master clock.
//!
//! * [`MixAudio`] implements [`AudioMonitor`]. The first `play` starts a
//!   [`splice_audio::realtime::Engine`] on the chosen output device with a plan of the project;
//!   a changed project (an edit, mute, solo, an effect, a fader or pan move, a control being
//!   dragged) is handed over with `set_live`: levels and settings are taken up in the running mix,
//!   anything else is a new mix the feeder picks up at the position being heard.
//! * Play at 1× plays; any other rate shuttles (J/K/L, pitch following the rate); a playhead
//!   moved while paused plays a 60 ms scrub grain.
//! * [`MixAudio::clock`] is the timeline time being heard now: the engine adds the device's
//!   output latency, so the picture follows the sound. It is only offered while it is
//!   believable: once the device sounds from where playback started and while it keeps within
//!   half a second of the wall clock at the play rate. A device that does not pace itself (some
//!   virtual devices ask for samples as fast as they can), a stalled or lost one, or a feeder
//!   that failed hands the playhead back to the wall clock, and the status line says why.
//! * The loudness meter measures the samples the device was given at normal speed (the engine's
//!   tap), so it reads what the export's measurement does over the same stretch. It measures on
//!   a thread of its own ([`crate::loudness`]).
//! * When no output device can be opened the engine runs on a paced null device: playback,
//!   meters and the clock work, silently, and the status line says so.

use std::cell::Cell;
use std::sync::Arc;
use std::time::Instant;

use splice_audio::Layout;
use splice_audio::plan::{Plan, PlanOptions, TrackKey};
use splice_audio::realtime::{CpalDevice, Device, Engine, EngineOptions, Health, NullDevice};
use splice_audio::source::SourceProvider;
use splice_model::{Time, ValidProject};

use crate::engine::SharedBase;
use crate::program::{AudioMonitor, Loudness, Meters, RenderRequest};

/// Opens the output device named in the preferences (`None`: the default).
pub type DeviceOpener = Box<dyn Fn(Option<&str>) -> Result<Box<dyn Device>, String>>;

/// The default opener: the named (or default) device through `cpal`.
pub fn cpal_opener() -> DeviceOpener {
    Box::new(|name| {
        CpalDevice::open(name, None, None).map(|d| Box::new(d) as Box<dyn Device>).map_err(|e| e.to_string())
    })
}

/// An opener for a paced null device (tests, machines without sound).
pub fn null_opener(rate: u32, channels: usize) -> DeviceOpener {
    Box::new(move |_| Ok(Box::new(NullDevice::new(rate, channels, 512)) as Box<dyn Device>))
}

/// Output devices for the preferences: (name, description).
pub fn devices() -> Vec<(String, String)> {
    splice_audio::realtime::devices()
        .into_iter()
        .map(|d| {
            let desc = format!(
                "{} ({}, {} ch{})",
                d.name,
                d.host,
                d.max_channels,
                d.default_rate.map(|r| format!(", {r} Hz")).unwrap_or_default()
            );
            (d.name, desc)
        })
        .collect()
}

/// The trim (left, right) that takes a track planned at `from_gain`/`from_pan` to
/// `to_gain`/`to_pan`: the fader ratio times the change in stereo balance (unity in the centre,
/// the far side falling to silence). The exact pan law is applied when the change is planned.
/// `None` when it cannot be reached by scaling (the planned gain or a side is silent).
pub fn trim(from_gain: f64, from_pan: f64, to_gain: f64, to_pan: f64) -> Option<(f32, f32)> {
    let balance = |p: f64| ((1.0 - p / 100.0).clamp(0.0, 1.0), (1.0 + p / 100.0).clamp(0.0, 1.0));
    let (fl, fr) = balance(from_pan);
    let (tl, tr) = balance(to_pan);
    if from_gain <= 0.0 || (fl == 0.0 && tl > 0.0) || (fr == 0.0 && tr > 0.0) {
        return None;
    }
    let g = to_gain / from_gain;
    let side = |t: f64, f: f64| if f == 0.0 { 0.0 } else { t / f };
    Some(((g * side(tl, fl)) as f32, (g * side(tr, fr)) as f32))
}

/// Blocks of sound rendered ahead, at least (32 × 256 frames: 170 ms at 48 kHz); the engine grows
/// the ring to the device's period (`realtime::ring_for_period`), so a mix change always enters
/// at a seam inside what is queued. A seek or play is heard at once whatever this is.
const RING_BLOCKS: usize = 32;

/// The furthest the device clock may be from the wall clock (at the play rate) and still lead.
const CLOCK_TOLERANCE: f64 = 0.5;
/// How long the picture waits at the start for the sound to be heard (building the mix,
/// opening and seeking its sources) before it plays on by the wall clock.
const STARTUP_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// The same for sound that joins a picture which plays already.
const JOINING_GRACE: std::time::Duration = std::time::Duration::from_millis(750);
/// How long sound that has been moved to the picture is left alone at least.
const RESYNC_REST: std::time::Duration = std::time::Duration::from_secs(1);
/// Why the picture plays on alone when that is over.
const NOT_STARTED: &str = "the sound did not start";

/// Playback in progress, for judging the device clock.
#[derive(Clone, Copy)]
struct Run {
    /// When play (or a resync) was asked for.
    since: Instant,
    from: f64,
    rate: f64,
    /// How long the picture is held for the sound.
    grace: std::time::Duration,
}

/// The realtime mixer as the program's sound (see the module documentation).
pub struct MixAudio {
    engine: Option<Engine>,
    /// The project the engine's plan was made from.
    planned: Option<ValidProject>,
    provider: Arc<dyn SourceProvider>,
    base: SharedBase,
    open: DeviceOpener,
    /// The output device chosen in the preferences.
    device: Option<String>,
    /// The engine runs on the silent null device (no output device opened).
    silent: Option<String>,
    enabled: bool,
    /// The rate the engine was last told while playing.
    playing: Option<f64>,
    run: Option<Run>,
    /// Why the device clock is not followed (set when it is judged).
    clock_note: Cell<Option<&'static str>>,
    /// When the sound was last moved back to the picture after the device lost time, and how long
    /// it is then left alone.
    resynced: Option<(Instant, std::time::Duration)>,
    /// When the sound was first heard moving after play or a resync, and where it was then:
    /// the clock is judged against the wall clock from that moment, not from the request (a
    /// sound takes a moment to start).
    sounding: Cell<Option<(Instant, f64)>>,
    error: Option<String>,
    /// The loudness of what was played.
    loudness: crate::loudness::Worker,
}

impl MixAudio {
    /// Sound on the device `open` makes; media resolved against the project folder in `base`.
    pub fn new(base: SharedBase, open: DeviceOpener) -> MixAudio {
        let provider = Arc::<crate::proxies::View>::default().sound(base.clone());
        MixAudio::with_provider(base, open, provider)
    }

    /// Sound reading its sources through `provider` (tests: slow or failing sources).
    pub fn with_provider(base: SharedBase, open: DeviceOpener, provider: Arc<dyn SourceProvider>) -> MixAudio {
        MixAudio {
            engine: None,
            planned: None,
            provider,
            base,
            open,
            device: None,
            silent: None,
            enabled: true,
            playing: None,
            run: None,
            clock_note: Cell::new(None),
            resynced: None,
            sounding: Cell::new(None),
            error: None,
            loudness: Default::default(),
        }
    }

    /// The project folder the media resolver uses.
    pub fn base(&self) -> &SharedBase {
        &self.base
    }

    /// The device and rate in use.
    pub fn device_name(&self) -> Option<String> {
        self.engine.as_ref().map(|e| format!("{} at {} Hz", e.device_name(), e.rate()))
    }

    /// The engine (tests and measurements).
    pub fn engine(&self) -> Option<&Engine> {
        self.engine.as_ref()
    }

    fn sample(&self, t: Time) -> i64 {
        let rate = self.engine.as_ref().map_or(48_000, Engine::rate);
        (t.as_secs_f64() * rate as f64).round() as i64
    }

    /// Where relative media paths are found from.
    fn set_base(&self, base: Option<&std::path::Path>) {
        if let Ok(mut b) = self.base.write()
            && b.as_deref() != base
        {
            *b = base.map(std::path::Path::to_path_buf);
        }
    }

    /// Starts the engine for `project`, or hands it a plan of `project` if that changed.
    fn ensure(&mut self, project: &ValidProject) -> bool {
        if self.error.is_some() && self.planned.as_ref().is_some_and(|p| ValidProject::ptr_eq(p, project)) {
            return false;
        }
        if let Some(e) = &self.engine
            && self.planned.as_ref().is_some_and(|p| ValidProject::ptr_eq(p, project))
        {
            return e.error().is_none();
        }
        self.planned = Some(project.clone());
        let plan = match Plan::new(project, &PlanOptions::default()) {
            Ok(p) => Arc::new(p),
            Err(e) => {
                self.error = Some(e.to_string());
                return false;
            }
        };
        self.error = None;
        self.provider.coming(&plan);
        if let Some(e) = &self.engine {
            e.set_live(plan);
            return true;
        }
        let device = match (self.open)(self.device.as_deref()) {
            Ok(d) => {
                self.silent = None;
                d
            }
            Err(e) => {
                log::warn!("no sound device: {e}");
                self.silent = Some(e);
                Box::new(NullDevice::new(48_000, 2, 512))
            }
        };
        match Engine::start(
            plan,
            self.provider.clone(),
            device,
            EngineOptions { layout: Layout::Stereo, ring_blocks: RING_BLOCKS, fit_period: true },
        ) {
            Ok(e) => {
                log::info!(
                    "sound: {} at {} Hz{}",
                    e.device_name(),
                    e.rate(),
                    if self.silent.is_some() { " (silent)" } else { "" }
                );
                self.engine = Some(e);
                true
            }
            Err(e) => {
                self.error = Some(e.to_string());
                false
            }
        }
    }

    /// Hands what was played since the last call to the loudness meter: only what playback at
    /// normal speed sounded (not a scrub's grains).
    fn take_played(&mut self) {
        let Some(e) = &self.engine else { return };
        let mut samples = Vec::new();
        let (missed, starts) = e.take_heard(&mut samples);
        if self.playing == Some(1.0) && !(samples.is_empty() && missed == 0) {
            self.loudness.played(e.rate(), e.layout().channels(), samples, missed, starts);
        } else if !samples.is_empty() {
            self.loudness.passed_over();
        }
    }

    /// Chooses the output device (`None`: the default); takes effect from the next play.
    pub fn set_device(&mut self, name: Option<String>) {
        if self.device != name {
            self.take_played();
            self.device = name;
            self.engine = None;
            self.planned = None;
            self.playing = None;
            self.run = None;
        }
    }

    /// Plays from `at` at `rate`: the sound is stopped, moved there, and started again (the
    /// position is kept through a rate change).
    fn restart(&mut self, at: Time, rate: f64, grace: std::time::Duration) {
        self.take_played();
        let sample = self.sample(at);
        let Some(engine) = &self.engine else { return };
        engine.pause();
        engine.seek(sample);
        if rate == 1.0 {
            engine.play();
        } else {
            engine.set_rate(rate);
        }
        self.playing = Some(rate);
        self.run = Some(Run { since: Instant::now(), from: at.as_secs_f64(), rate, grace });
        self.sounding.set(None);
        self.clock_note.set(None);
    }

    fn judge(&self) -> Option<f64> {
        let engine = self.engine.as_ref()?;
        let run = self.run?;
        if engine.error().is_some() {
            self.clock_note.set(Some("playback stopped"));
            return None;
        }
        match engine.health() {
            Health::Ok => {}
            Health::Stalled => {
                self.clock_note.set(Some("the device stopped asking for sound"));
                return None;
            }
            Health::DeviceLost => {
                self.clock_note.set(Some("the device went away"));
                return None;
            }
            Health::StreamError => {
                self.clock_note.set(Some("the device reported an error"));
                return None;
            }
        }
        // (Asked first: the clock read after it is then the one of what was asked for. The other way
        // round, the old place could be taken for the new one.)
        let begun = engine.heard_since_asked();
        let heard = engine.clock_seconds();
        let Some((t0, h0)) = self.sounding.get() else {
            // Starting: the picture holds where playback starts until the sound is heard
            // moving from there in the play direction (then both go together).
            // (Until then the clock says where the sound was before it was asked to play here.)
            let moved = if begun { (heard - run.from) * run.rate.signum() } else { 0.0 };
            // Once the picture has gone on, sound that comes in now is behind it: [`Self::play`]
            // moves it to where the picture is.
            if self.clock_note.get() == Some(NOT_STARTED) {
                return None;
            }
            if moved > 0.002 && moved < CLOCK_TOLERANCE {
                self.sounding.set(Some((Instant::now(), heard)));
                self.clock_note.set(None);
                return Some(heard);
            }
            if run.since.elapsed() < run.grace {
                self.clock_note.set(None);
                return Some(run.from);
            }
            self.clock_note.set(Some(NOT_STARTED));
            return None;
        };
        let expected = h0 + t0.elapsed().as_secs_f64() * run.rate;
        if (heard - expected).abs() > CLOCK_TOLERANCE {
            // Not paced in real time (or it lost time): the wall clock leads.
            self.clock_note.set(Some("the device clock does not keep time"));
            return None;
        }
        self.clock_note.set(None);
        Some(heard)
    }
}

impl AudioMonitor for MixAudio {
    fn status(&self) -> String {
        if !self.enabled {
            return "sound: off (Preferences)".into();
        }
        if let Some(e) = self.error.as_ref().or(self.engine.as_ref().and_then(|e| e.error()).as_ref()) {
            return format!("sound: {e}");
        }
        let device = match (&self.engine, &self.silent) {
            (Some(_), Some(_)) => "no output device: silent".to_string(),
            (Some(e), None) => format!("{} Hz on {}", e.rate(), e.device_name()),
            (None, _) => return "sound: stopped".into(),
        };
        match (self.playing, self.clock_note.get()) {
            (Some(_), Some(why)) => format!("sound: {device}; picture on the wall clock ({why})"),
            (Some(r), None) if r != 1.0 => format!("sound: {device}, shuttle {r}×"),
            _ => format!("sound: {device}"),
        }
    }

    fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.take_played();
            self.engine = None;
            self.planned = None;
            self.playing = None;
            self.run = None;
        }
    }

    fn play(&mut self, req: &RenderRequest<'_>) {
        let rate = req.playing.unwrap_or(0.0);
        self.set_base(req.base);
        if !self.enabled || rate == 0.0 || !self.ensure(req.project) {
            return;
        }
        if self.playing == Some(rate) {
            // The picture went on by the wall clock (the device stalled, or lost time): once the
            // device is healthy again, the sound is moved to where the picture is, and only from
            // then is its clock followed again. Not at once again, and each time later: a device that
            // cannot keep time, or a disk that is slow at every start, would make both jump on and on.
            let healthy = self.engine.as_ref().is_some_and(|e| e.health() == Health::Ok && e.error().is_none());
            let due = self.resynced.is_none_or(|(t, rest)| t.elapsed() > rest);
            // Sound that never came is still being got ready. (Begun again now, it would hold the
            // picture for the same wait, over and over.)
            let coming = self.clock_note.get() == Some(NOT_STARTED)
                && self.engine.as_ref().is_some_and(|e| !e.heard_since_asked());
            if self.clock_note.get().is_some() && healthy && due && !coming {
                self.restart(req.time, rate, JOINING_GRACE);
                let rest = match self.resynced {
                    Some((t, rest)) if t.elapsed() < rest * 4 => (rest * 2).min(RESYNC_REST * 16),
                    _ => RESYNC_REST,
                };
                self.resynced = Some((Instant::now(), rest));
            }
            return;
        }
        self.restart(req.time, rate, STARTUP_GRACE);
        self.resynced = None;
    }

    fn seek(&mut self, req: &RenderRequest<'_>) {
        self.set_base(req.base);
        if !self.enabled || self.playing.is_some() || !self.ensure(req.project) {
            return;
        }
        let sample = self.sample(req.time);
        if let Some(e) = &self.engine {
            e.scrub(sample);
        }
    }

    fn stop(&mut self) {
        if let Some(e) = &self.engine {
            e.pause();
        }
        self.take_played();
        self.playing = None;
        self.run = None;
    }

    fn clock(&self) -> Option<Time> {
        self.playing?;
        self.judge().and_then(|s| Time::from_secs_f64(s.max(0.0)))
    }

    fn meters(&self) -> Option<Meters> {
        let e = self.engine.as_ref()?;
        let tracks: Vec<(TrackKey, f32)> = e.track_meters();
        Some(Meters { master: e.meters(), tracks })
    }

    fn loudness(&mut self) -> Option<Loudness> {
        self.take_played();
        self.loudness.shown()
    }

    fn measuring(&self) -> bool {
        self.loudness.busy()
    }

    fn reset_loudness(&mut self) {
        // What was played before now does not count.
        self.take_played();
        self.loudness.reset();
    }

    fn set_device(&mut self, name: Option<String>) {
        MixAudio::set_device(self, name);
    }

    fn position(&self) -> Option<f64> {
        self.engine.as_ref().map(Engine::clock_seconds)
    }

    fn preview_track(&mut self, track: u16, gain: f64, pan: f64) {
        let (Some(engine), Some(planned)) = (&self.engine, &self.planned) else { return };
        let mix = planned.track_mix.as_ref().and_then(|m| m.get(&format!("-{track}"))).cloned().unwrap_or_default();
        // Automated volume or pan replaces the fader: a trim against the fader would be wrong;
        // it is heard once the drag ends and the change is planned.
        if mix.keyframes.is_some() {
            return;
        }
        let (planned_gain, planned_pan) = (mix.gain.unwrap_or(100.0), mix.pan.unwrap_or(0.0));
        if let Some((l, r)) = trim(planned_gain, planned_pan, gain, pan) {
            engine.set_track_trim(-i32::from(track), l, r);
        }
    }

    fn underruns(&self) -> Option<u64> {
        self.engine.as_ref().map(|e| e.stats().underruns)
    }

    fn engine_stats(&self) -> Option<splice_audio::realtime::Stats> {
        self.engine.as_ref().map(Engine::stats)
    }

    fn last_switch(&self) -> Option<splice_audio::realtime::SwitchReport> {
        self.engine.as_ref().and_then(Engine::last_switch)
    }

    fn stall_feeder_once(&self, d: std::time::Duration) {
        if let Some(e) = &self.engine {
            e.stall_feeder_once(d);
        }
    }

    fn stall_pickup_once(&self, d: std::time::Duration) {
        if let Some(e) = &self.engine {
            e.stall_pickup_once(d);
        }
    }

    fn mix_generations(&self) -> Option<(u64, u64)> {
        self.engine.as_ref().map(Engine::plan_generations)
    }

    fn diagnostics(&self) -> String {
        let Some(e) = &self.engine else { return "no sound engine".into() };
        let s = e.stats();
        let (asked, heard) = e.plan_generations();
        format!(
            "{:?}, mix asked {asked} heard {heard}, callbacks {}, underruns {}, blocks {}, worst block {} us, latency {:.1} ms",
            e.health(),
            s.callbacks,
            s.underruns,
            s.blocks_rendered,
            s.worst_block_us,
            s.output_latency_ms
        )
    }
}

#[cfg(test)]
mod tests {
    use super::trim;

    #[test]
    fn fader_and_balance_trims() {
        assert_eq!(trim(100.0, 0.0, 50.0, 0.0), Some((0.5, 0.5)));
        assert_eq!(trim(50.0, 0.0, 100.0, 0.0), Some((2.0, 2.0)));
        // Panned fully left from the centre: the right side falls silent, the left is unity.
        assert_eq!(trim(100.0, 0.0, 100.0, -100.0), Some((1.0, 0.0)));
        // From half left back to the centre: the right side comes back up to unity.
        assert_eq!(trim(100.0, -50.0, 100.0, 0.0), Some((1.0, 2.0)));
        // Nothing to scale from: planned at zero, or a silent side brought back.
        assert_eq!(trim(0.0, 0.0, 100.0, 0.0), None);
        assert_eq!(trim(100.0, -100.0, 100.0, 0.0), None);
    }
}
