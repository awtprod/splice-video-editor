//! The mix: output samples for any range, block by block.
//!
//! Signal flow (the reference's, `render_movie._audio_events` and `_program_bus`):
//!
//! ```text
//! event:  source (at the output rate) → its separated parts at their levels → reverse →
//!         channels (mono, stereo, channel map, mono track) → speed (WSOLA or varispeed) →
//!         clip effects → level × envelope → pan → nested output-stage pans
//! track:  Σ events → track effects (on the track's sum) → 5.1 route
//! master: Σ tracks → master EQ, compressor and limiter → 5.1 fold-down → output layout
//! ```
//!
//! A clip with an echo, a reverb or a limiter (native) runs them after its level and pan and
//! before the track's fader:
//!
//! ```text
//! event:  … → clip effects → clip level × envelope → pan → echo, reverb, limiter → track fader
//!         → nested output-stage pans
//! ```
//!
//! **Tails.** Such an event lasts past its clip by its effects' tail: their input is silence from
//! the clip's end on, and what they still give is mixed into the track.
//!
//! **Delay.** Effects that need to look ahead (pitch, limiter) give their sound late by a fixed
//! number of samples. An event asks its source for sound that much earlier; the tracks are lined up with the one
//! that is latest, and the whole mix runs ahead of its output by the tracks' and the master's
//! delay. Nothing is heard late, in playback or in an export.
//!
//! **Changes while playing.** [`Mixer::retune`] takes a plan that differs only in levels, pans
//! and effect settings in place: effects keep their state and old and new cross-fade over 10 ms.
//!
//! Reading is sequential: a block that follows the previous one continues every state (effects,
//! stretch, decoder). Any other position resets and pre-rolls: the mix is run silently from
//! `options.preroll` before the position, so effects and stretches have settled; an event that
//! started before the pre-roll starts its stateful processing at the pre-roll point (offline
//! export from the start is exact; see the crate README for what a seek changes).

use std::collections::BTreeMap;
use std::sync::Arc;

use splice_model::schema::ChannelMap;

use crate::dsp::fx::{FxChain, FxSettings, fade_part, fade_samples};
use crate::dsp::stretch::{StretchSource, Stretcher};
use crate::layout::{self, Layout, Route};
use crate::plan::{self, Event, Plan, Speed, TrackKey};
use crate::source::{SourceProvider, SourceReader};
use crate::{Error, time_to_sample};

/// Frames processed at a time inside the mixer.
pub const BLOCK: usize = 1024;

/// Which master processing runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Master {
    /// EQ and compressor (the program).
    #[default]
    Full,
    /// EQ only (stems: linear, so stems still sum to the mix).
    EqOnly,
    /// None (track isolations).
    Off,
}

/// A gain left and right for each track.
type Trims = BTreeMap<TrackKey, (f32, f32)>;

/// How the mixer renders.
#[derive(Debug, Clone)]
pub struct MixerOptions {
    /// Output sample rate.
    pub rate: u32,
    /// The program's layout: stereo or 5.1 mix the tracks in that layout; mono mixes in stereo
    /// and folds down.
    pub layout: Layout,
    /// Mix in 5.1 and deliver its stereo fold-down (the reference's `5.1-downmix`).
    pub fold_51: bool,
    pub master: Master,
    /// Frames of mix run (and discarded) before a non-sequential position.
    pub preroll: usize,
    /// A source that cannot be opened or read fails the render (exports). Off, it is silenced
    /// and named in [`Mixer::warnings`] (playback).
    pub strict: bool,
}

impl Default for MixerOptions {
    fn default() -> MixerOptions {
        MixerOptions {
            rate: crate::DEFAULT_RATE,
            layout: Layout::Stereo,
            fold_51: false,
            master: Master::Full,
            preroll: 0,
            strict: false,
        }
    }
}

impl MixerOptions {
    /// The layout the tracks are summed in.
    fn mix_layout(&self) -> Layout {
        if self.fold_51 || self.layout == Layout::Surround51 { Layout::Surround51 } else { Layout::Stereo }
    }

    /// The layout the mixer outputs.
    pub fn output_layout(&self) -> Layout {
        if self.fold_51 { Layout::Stereo } else { self.layout }
    }
}

/// The input of an event: source frames in playing order (reversed for a reversed clip),
/// already in the event's channels (mono or stereo), windowed.
pub struct SpanReader {
    reader: Box<dyn SourceReader>,
    /// Media sample of input 0 (forward), or one past the media sample of input 0 (reverse).
    anchor: i64,
    reverse: bool,
    /// Event channels (1 or 2).
    channels: usize,
    map: ChannelMap,
    track_mono: bool,
    src_channels: usize,
    fold: layout::Fold,
    /// Input frames `lo..lo + len`, planar per event channel.
    lo: i64,
    buf: [Vec<f32>; 2],
    raw: Vec<f32>,
    parts: Option<Parts>,
}

/// The parts a source was taken apart into, mixed as their levels say: the source's own frame at the
/// level of everything else, and each part at how far its level is from that. So with all of them at one
/// level nothing of the parts is heard, and at 0 dB the sound is the source's, to the bit.
struct Parts {
    /// What [`SourceProvider::open_parts`] gives.
    reader: Box<dyn SourceReader>,
    /// Gains now and after the ramp, of each part and of everything else, and how long that takes yet.
    gains: Vec<f32>,
    to: Vec<f32>,
    ramp: usize,
    raw: Vec<f32>,
    /// How much the parts were there on the last frame heard (`None`: none was), and how much more they can
    /// be on the next: they come in over 10 ms, whichever way the clip is played.
    there: Option<f32>,
    rise: f32,
}

impl Parts {
    fn new(reader: Box<dyn SourceReader>, gains: &[f32], channels: usize, rate: u32) -> Result<Parts, Error> {
        let given = reader.channels();
        if gains.is_empty() || given != (gains.len() - 1) * channels + 1 {
            return Err(Error::Source(format!("a source's {} parts come in {given} channels", gains.len())));
        }
        let rise = 1.0 / fade_samples(rate) as f32;
        let (gains, to) = (gains.to_vec(), gains.to_vec());
        Ok(Parts { reader, gains, to, ramp: 0, raw: Vec::new(), there: None, rise })
    }

    /// Whether the source's frames are heard as they are.
    fn silent(&self) -> bool {
        self.ramp == 0 && self.gains.iter().all(|g| *g == 1.0)
    }

    /// Reads the parts of `frames` frames from media sample `first` on, unless they are not heard.
    fn read(&mut self, first: i64, frames: usize) -> Result<(), Error> {
        if self.silent() {
            return Ok(());
        }
        self.raw.resize(frames * self.reader.channels(), 0.0);
        if self.reader.position() != first {
            self.reader.seek(first)?;
        }
        self.reader.read(&mut self.raw)
    }

    /// Frame `i` of those read, `own` in the source; the ramp goes on by one frame.
    #[inline]
    fn mix(&mut self, i: usize, own: (f32, f32)) -> (f32, f32) {
        if self.silent() {
            return own;
        }
        let wide = self.reader.channels();
        let count = self.gains.len() - 1;
        let channels = (wide - 1) / count.max(1);
        let frame = &self.raw[i * wide..][..wide];
        let (rest, there) = (self.gains[count], frame[wide - 1]);
        let there = self.there.map_or(there, |was| there.min(was + self.rise));
        self.there = Some(there);
        let one = |own: f32, c: usize| {
            let parts: f32 = (0..count).map(|p| (self.gains[p] - rest) * frame[p * channels + c]).sum();
            own + there * ((rest - 1.0) * own + parts)
        };
        let mixed = (one(own.0, 0), one(own.1, channels - 1));
        if self.ramp > 0 {
            let left = self.ramp as f32;
            self.gains.iter_mut().zip(&self.to).for_each(|(g, to)| *g += (to - *g) / left);
            self.ramp -= 1;
            if self.ramp == 0 {
                self.gains.copy_from_slice(&self.to);
            }
        }
        mixed
    }
}

impl SpanReader {
    fn new(
        reader: Box<dyn SourceReader>,
        anchor: i64,
        reverse: bool,
        map: ChannelMap,
        track_mono: bool,
    ) -> Result<SpanReader, Error> {
        let src_channels = reader.channels().max(1);
        let fold = reader.layout().fold()?;
        if fold.coeffs.len() != src_channels {
            return Err(Error::Source(format!(
                "a source reports {src_channels} channels and a layout of {}",
                fold.coeffs.len()
            )));
        }
        let mono_src = fold.mono;
        let channels = if mono_src || track_mono { 1 } else { 2 };
        Ok(SpanReader {
            reader,
            anchor,
            reverse,
            channels,
            map,
            track_mono,
            src_channels,
            fold,
            lo: 0,
            buf: [Vec::new(), Vec::new()],
            raw: Vec::new(),
            parts: None,
        })
    }

    /// The parts' levels from here on, over 10 ms. What was read of a reversed clip is up to a second
    /// ahead of what is heard: it is read again.
    fn set_levels(&mut self, gains: &[f32], rate: u32) {
        let Some(p) = &mut self.parts else { return };
        if p.to == gains || p.to.len() != gains.len() {
            return;
        }
        p.to = gains.to_vec();
        p.ramp = fade_samples(rate);
        if self.reverse {
            self.buf.iter_mut().for_each(Vec::clear);
        }
    }

    fn hi(&self) -> i64 {
        self.lo + self.buf[0].len() as i64
    }

    /// Converts one source frame, `i` of those read, to the event's channels.
    #[inline]
    fn convert(&mut self, i: usize, frame: &[f32]) -> (f32, f32) {
        let own = self.fold.apply(frame);
        let (l, r) = self.parts.as_mut().map_or(own, |p| p.mix(i, own));
        if self.fold.mono {
            return (l, r);
        }
        let (l, r) = match self.map {
            ChannelMap::Left => (l, l),
            ChannelMap::Right => (r, r),
            ChannelMap::Mono => (0.5 * l + 0.5 * r, 0.5 * l + 0.5 * r),
            ChannelMap::Swap => (r, l),
            _ => (l, r),
        };
        if self.track_mono { (0.5 * l + 0.5 * r, 0.0) } else { (l, r) }
    }

    /// Reads input frames `from..to` (in playing order) and appends them.
    fn append(&mut self, from: i64, to: i64) -> Result<(), Error> {
        let n = (to - from) as usize;
        let ch = self.src_channels;
        self.raw.resize(n * ch, 0.0);
        let media_first = if self.reverse { self.anchor - to } else { self.anchor + from };
        if self.reader.position() != media_first {
            self.reader.seek(media_first)?;
        }
        let mut raw = std::mem::take(&mut self.raw);
        self.reader.read(&mut raw[..n * ch])?;
        if let Some(p) = &mut self.parts {
            p.read(media_first, n)?;
        }
        for i in 0..n {
            let src = if self.reverse { n - 1 - i } else { i };
            let (l, r) = self.convert(src, &raw[src * ch..src * ch + ch]);
            self.buf[0].push(l);
            if self.channels == 2 {
                self.buf[1].push(r);
            }
        }
        self.raw = raw;
        Ok(())
    }
}

impl StretchSource for SpanReader {
    fn channels(&self) -> usize {
        self.channels
    }

    fn ensure(&mut self, lo: i64, hi: i64) -> Result<(), Error> {
        if hi <= lo {
            return Ok(());
        }
        if lo < self.lo || lo > self.hi() {
            for b in self.buf.iter_mut() {
                b.clear();
            }
            self.lo = lo;
            if let Some(p) = &mut self.parts {
                p.there = None;
            }
        }
        let hi_now = self.hi();
        if hi > hi_now {
            // Reverse reads go backwards through the media: take at least a second at a time.
            let want = if self.reverse { hi.max(hi_now + 48000) } else { hi };
            self.append(hi_now, want)?;
        }
        Ok(())
    }

    fn release(&mut self, at: i64) {
        let drop = (at.min(self.hi()) - self.lo).max(0) as usize;
        if drop > 0 {
            for b in self.buf.iter_mut() {
                let d = drop.min(b.len());
                b.drain(..d);
            }
            self.lo += drop as i64;
        }
    }

    fn frame(&self, i: i64, c: usize) -> f32 {
        let at = i - self.lo;
        if at < 0 || at >= self.buf[0].len() as i64 {
            return 0.0;
        }
        self.buf[c.min(self.channels - 1)][at as usize]
    }
}

/// An event being played.
struct Active {
    ev: Arc<Event>,
    first: i64,
    /// One past the last sample of the clip's own sound, and of its effects' tail.
    stop: i64,
    end: i64,
    span: Option<SpanReader>,
    stretch: Option<Stretcher>,
    fx: Option<FxChain>,
    /// Event-local sample the processing state is at.
    next_k: i64,
    /// Echo, reverb and limiter, after the clip's level and pan; the sample its input is at.
    after: Option<FxChain>,
    after_k: i64,
    /// Planar event signal for the current block.
    sig: [Vec<f32>; 2],
    /// The event before the last [`Mixer::retune`], and the track's realtime trim it was heard
    /// with, while its sound fades into the new one's.
    old: Option<(Arc<Event>, (f32, f32))>,
}

/// Where a block lies in a cross-fade between two plans: samples into it, and its length.
#[derive(Clone, Copy)]
struct Fade {
    at: usize,
    of: usize,
}

struct TrackBus {
    route: Route,
    fx: FxChain,
    /// Lines the track up with the one whose effects delay it most.
    lag: Option<[std::collections::VecDeque<f32>; 2]>,
    buf: [Vec<f32>; 2],
    /// While a [`Mixer::retune`] fades: what is left of the sound before it, at the trim it was
    /// heard with (`buf` gets the new trim).
    was: [Vec<f32>; 2],
    /// The largest absolute sample of the track's sum (after its effects) since
    /// [`Mixer::take_track_peaks`] last read it.
    peak: f32,
    /// A realtime trim on the track's sum (left, right), before its effects: what a fader or
    /// pan being dragged changes until the change is planned ([`Mixer::set_trims`]).
    trim: (f32, f32),
    /// The trim the last rendered block ended at: a changed trim ramps from it across the next
    /// block (a step would click: the zipper noise of a fader drag).
    applied: (f32, f32),
}

/// Renders the mix of a [`Plan`].
pub struct Mixer {
    plan: Arc<Plan>,
    provider: Arc<dyn SourceProvider>,
    opts: MixerOptions,
    mix_layout: Layout,
    /// Events by first sample.
    order: Vec<(i64, i64, usize)>,
    /// Index into `order` of the next event not yet started.
    cursor: usize,
    active: Vec<Active>,
    tracks: BTreeMap<TrackKey, TrackBus>,
    master: FxChain,
    program: Vec<Vec<f32>>,
    next: i64,
    /// Events whose source failed to open (named once in `warnings`).
    pub warnings: Vec<String>,
    /// Nothing carries state from one sample to the next (no effects, no stretched or
    /// retimed sound): a new position needs no pre-roll.
    stateless: bool,
    /// Samples the mix runs ahead of its output: what the tracks' and master's effects delay it.
    delay: i64,
    /// Samples into the cross-fade of the last [`Mixer::retune`].
    fade: Option<usize>,
    /// A plan (and its tracks' trims) that came during that cross-fade: taken when it is over.
    pending: Option<(Arc<Plan>, Trims)>,
}

/// What the master bus runs of the plan's.
fn master_settings(plan: &Plan, master: Master) -> FxSettings {
    match master {
        Master::Full => plan.master_fx.clone(),
        Master::EqOnly => FxSettings { eq: plan.master_fx.eq.clone(), ..Default::default() },
        Master::Off => Default::default(),
    }
}

/// How far before its first and past its last sample a mix of `plan` hears its clips, seconds: `preroll`
/// for effects and stretches to settle, and how late the effects of its tracks and master are.
#[cfg(feature = "media")]
pub(crate) fn reach(plan: &Plan, preroll: f64, rate: u32) -> (f64, f64) {
    let late = track_lags(plan, rate).1 + plan.master_fx.latency(rate);
    (if is_stateless(plan, &plan.master_fx) { 0.0 } else { preroll }, late as f64 / f64::from(rate))
}

fn is_stateless(plan: &Plan, master: &FxSettings) -> bool {
    master.is_empty() && plan.events.iter().all(|e| !e.is_stateful()) && plan.tracks.values().all(|t| t.fx.is_empty())
}

/// The plan's events by first sample, with where each ends (its tail included).
fn ordered(plan: &Plan, rate: u32) -> Vec<(i64, i64, usize)> {
    let mut order: Vec<(i64, i64, usize)> = plan
        .events
        .iter()
        .enumerate()
        .map(|(i, e)| (e.first_sample(rate), e.end_sample(rate) + e.tail_samples(rate), i))
        .collect();
    order.sort();
    order
}

/// How late each track's effects are against the latest, and the latest.
fn track_lags(plan: &Plan, rate: u32) -> (BTreeMap<TrackKey, usize>, usize) {
    let late: BTreeMap<TrackKey, usize> = plan.tracks.iter().map(|(k, t)| (*k, t.fx.latency(rate))).collect();
    let most = late.values().copied().max().unwrap_or(0);
    (late.into_iter().map(|(k, l)| (k, most - l)).collect(), most)
}

fn lag_line(samples: usize) -> Option<[std::collections::VecDeque<f32>; 2]> {
    let line = || std::iter::repeat_n(0f32, samples).collect();
    (samples > 0).then(|| [line(), line()])
}

impl Mixer {
    /// A mixer of `plan` reading sources from `provider` (nested sequences are mixed from their
    /// own projects, see [`crate::source::WithNested`]).
    pub fn new(plan: Arc<Plan>, provider: Arc<dyn SourceProvider>, opts: MixerOptions) -> Mixer {
        let provider: Arc<dyn SourceProvider> = Arc::new(crate::source::WithNested::new(provider, opts.strict));
        let mix_layout = opts.mix_layout();
        let rate = opts.rate;
        let order = ordered(&plan, rate);
        let (lags, late) = track_lags(&plan, rate);
        let mut tracks = BTreeMap::new();
        for key in plan.track_keys() {
            let t = &plan.tracks[&key];
            tracks.insert(
                key,
                TrackBus {
                    route: t.route,
                    fx: FxChain::new(t.fx.clone(), rate, 2, BLOCK),
                    lag: lag_line(lags[&key]),
                    buf: [vec![0.0; BLOCK], vec![0.0; BLOCK]],
                    was: [vec![0.0; BLOCK], vec![0.0; BLOCK]],
                    peak: 0.0,
                    trim: (1.0, 1.0),
                    applied: (1.0, 1.0),
                },
            );
        }
        let settings = master_settings(&plan, opts.master);
        let stateless = is_stateless(&plan, &settings);
        let delay = (late + settings.latency(rate)) as i64;
        let master = FxChain::new(settings, rate, mix_layout.channels(), BLOCK);
        Mixer {
            plan,
            provider,
            mix_layout,
            order,
            cursor: 0,
            active: Vec::new(),
            tracks,
            master,
            program: vec![vec![0.0; BLOCK]; mix_layout.channels()],
            next: i64::MIN,
            warnings: Vec::new(),
            stateless,
            delay,
            fade: None,
            pending: None,
            opts,
        }
    }

    /// Goes on with `plan` where the sound is, when it differs from the one being mixed only in
    /// levels, pans, automation and effect settings; `false` (and nothing changed) when it does
    /// not: that takes a new mixer. Effects keep their state and the old sound fades into the new
    /// one over 10 ms, so a control can be moved while it is heard. A plan that comes during such
    /// a fade waits for its end, the newest one winning.
    ///
    /// `trim` is each track's realtime trim under the new plan ([`Mixer::set_trims_by`]); those
    /// set until now go with the old plan's levels.
    pub fn retune(&mut self, plan: Arc<Plan>, trim: impl Fn(TrackKey) -> (f32, f32)) -> bool {
        if !self.same_shape(&plan) {
            return false;
        }
        let trims = self.tracks.keys().map(|k| (*k, trim(*k))).collect();
        self.pending = Some((plan, trims));
        if self.fade.is_none() {
            self.take_pending();
        }
        true
    }

    fn same_shape(&self, plan: &Plan) -> bool {
        let rate = self.opts.rate;
        let old = &*self.plan;
        let late = |p: &Plan| track_lags(p, rate).0;
        old.events.len() == plan.events.len()
            && old.tracks.len() == plan.tracks.len()
            && old.frame_rate == plan.frame_rate
            && old.tracks.iter().zip(&plan.tracks).all(|((a, s), (b, t))| a == b && s.route == t.route)
            && late(old) == late(plan)
            && track_lags(plan, rate).1 as i64 + master_settings(plan, self.opts.master).latency(rate) as i64
                == self.delay
            && old.events.iter().zip(&plan.events).all(|(a, b)| Arc::ptr_eq(a, b) || a.same_source(b, rate))
    }

    /// Starts the cross-fade to the waiting plan.
    fn take_pending(&mut self) {
        let Some((plan, trims)) = self.pending.take() else { return };
        let rate = self.opts.rate;
        // By clip, track and start: events are in one order in both plans, but the ones playing
        // only know their own.
        for a in &mut self.active {
            let Some(at) = self.plan.events.iter().position(|e| Arc::ptr_eq(e, &a.ev)) else { continue };
            let new = plan.events[at].clone();
            let heard = self.tracks.get(&a.ev.track).map_or((1.0, 1.0), |t| t.applied);
            if let (Some(span), Some((_, gains))) = (&mut a.span, &new.separate) {
                span.set_levels(gains, rate);
            }
            let (before, after) = new.fx.split();
            match &mut a.fx {
                Some(fx) => fx.retune(before),
                // From no effects to some: the chain starts here, faded in from the plain sound.
                None if a.span.is_some() && !before.is_empty() => {
                    let channels = a.span.as_ref().map_or(2, |s| s.channels);
                    let mut fx = FxChain::new(FxSettings::default(), rate, channels, BLOCK);
                    fx.retune(before);
                    a.fx = Some(fx);
                }
                None => {}
            }
            if let (Some(fx), Some(after)) = (&mut a.after, after) {
                fx.retune(after);
            }
            a.end = a.stop + new.tail_samples(rate);
            a.old = Some((std::mem::replace(&mut a.ev, new), heard));
        }
        for (key, bus) in &mut self.tracks {
            bus.fx.retune(plan.tracks[key].fx.clone());
            bus.trim = trims.get(key).copied().unwrap_or((1.0, 1.0));
            bus.applied = bus.trim;
        }
        let settings = master_settings(&plan, self.opts.master);
        self.stateless = is_stateless(&plan, &settings);
        self.master.retune(settings);
        self.order = ordered(&plan, rate);
        self.plan = plan;
        self.fade = Some(0);
    }

    /// Ends the cross-fade: the old sound is no longer made.
    fn settle(&mut self) {
        self.fade = None;
        for a in &mut self.active {
            a.old = None;
            for fx in [&mut a.fx, &mut a.after].into_iter().flatten() {
                fx.settle();
            }
            // Effects switched off: the plain sound needs no chain.
            a.fx.take_if(|fx| fx.is_empty());
        }
        for bus in self.tracks.values_mut() {
            bus.fx.settle();
        }
        self.master.settle();
        self.take_pending();
    }

    pub fn plan(&self) -> &Arc<Plan> {
        &self.plan
    }

    /// The tracks [`Mixer::take_track_peaks`] reports, in its order (ascending key).
    pub fn track_order(&self) -> Vec<TrackKey> {
        self.tracks.keys().copied().collect()
    }

    /// Sets each track's realtime trim (left, right) by its key: the next rendered block ramps
    /// to it from where the last one ended. Does not allocate.
    pub fn set_trims_by(&mut self, mut trim: impl FnMut(TrackKey) -> (f32, f32)) {
        if let Some((_, trims)) = &mut self.pending {
            // They are the waiting plan's.
            for (key, t) in trims {
                *t = trim(*key);
            }
            return;
        }
        for (key, bus) in self.tracks.iter_mut() {
            bus.trim = trim(*key);
        }
    }

    /// As [`Mixer::set_trims_by`], at once (no ramp): a mixer that takes over from another plays
    /// on at the trims already heard. Does not allocate.
    pub fn prime_trims_by(&mut self, mut trim: impl FnMut(TrackKey) -> (f32, f32)) {
        for (key, bus) in self.tracks.iter_mut() {
            bus.trim = trim(*key);
            bus.applied = bus.trim;
        }
    }

    /// Sets each track's realtime trim (left, right) in [`Mixer::track_order`]; tracks past the
    /// end of `trims` get none. Does not allocate.
    pub fn set_trims(&mut self, trims: &[(f32, f32)]) {
        for (i, bus) in self.tracks.values_mut().enumerate() {
            bus.trim = trims.get(i).copied().unwrap_or((1.0, 1.0));
        }
    }

    /// Writes each track's peak since the last call (in [`Mixer::track_order`], as many as fit
    /// in `out`; the rest of `out` is zeroed) and starts new ones. Does not allocate.
    pub fn take_track_peaks(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        for (slot, bus) in out.iter_mut().zip(self.tracks.values_mut()) {
            *slot = bus.peak;
            bus.peak = 0.0;
        }
    }

    pub fn options(&self) -> &MixerOptions {
        &self.opts
    }

    pub fn rate(&self) -> u32 {
        self.opts.rate
    }

    pub fn output_layout(&self) -> Layout {
        self.opts.output_layout()
    }

    /// The program's length in samples: the timeline end, rounded up to a whole frame.
    pub fn length(&self) -> i64 {
        let fps = self.plan.frame_rate;
        let frames = fps.frame_ceil(self.plan.end);
        time_to_sample(fps.frames(frames), self.opts.rate)
    }

    /// Resets every state for a new position.
    fn reset(&mut self, at: i64) {
        self.active.clear();
        // A change on its way is made at once: nothing goes on for it to step in.
        while self.fade.is_some() || self.pending.is_some() {
            self.settle();
        }
        // `order` is sorted by first sample: skip the leading events that end before `at`
        // (later ones that do are skipped as they come up).
        self.cursor = 0;
        while self.cursor < self.order.len() && self.order[self.cursor].0 < at && self.order[self.cursor].1 <= at {
            self.cursor += 1;
        }
        let rate = self.opts.rate;
        for t in self.tracks.values_mut() {
            t.fx = FxChain::new(t.fx.settings().clone(), rate, 2, BLOCK);
            let lag = t.lag.as_ref().map_or(0, |l| l[0].len());
            t.lag = lag_line(lag);
        }
        self.master = FxChain::new(self.master.settings().clone(), rate, self.mix_layout.channels(), BLOCK);
        self.next = at;
    }

    /// Renders output samples `start..start + frames` into planar `out` (one `Vec` per output
    /// channel, each at least `frames` long).
    pub fn render(&mut self, start: i64, out: &mut [Vec<f32>], frames: usize) -> Result<(), Error> {
        // Positions are timeline samples; anything near i64's range (≈ 6 million years at
        // 48 kHz) is a caller's error, refused rather than overflowed.
        const LIMIT: i64 = 1 << 62;
        let end = i64::try_from(frames).ok().and_then(|f| start.checked_add(f));
        if !(-LIMIT..LIMIT).contains(&start) || end.is_none_or(|e| e > LIMIT) {
            return Err(Error::Invalid(format!("Position out of range: sample {start} + {frames}")));
        }
        if out.len() < self.output_layout().channels() || out.iter().any(|c| c.len() < frames) {
            return Err(Error::Invalid("Render buffer smaller than asked".into()));
        }
        // The mix runs `delay` ahead of its output.
        let ahead = start + self.delay;
        if start != self.next {
            // The pre-roll rebuilds effect and stretch state; without any there is none to build.
            let pre = if self.stateless { 0 } else { (self.opts.preroll as i64).min(start.max(0)) };
            self.reset(start - pre);
            let mut scratch = vec![vec![0.0f32; BLOCK]; self.output_layout().channels()];
            let mut at = start - pre;
            while at < ahead {
                let n = ((ahead - at) as usize).min(BLOCK);
                self.block(at, &mut scratch, 0, n)?;
                at += n as i64;
            }
            self.next = start;
        }
        let mut done = 0;
        while done < frames {
            // A change of settings starts and ends on a block: the last one of a fade is cut
            // short, so a waiting change follows it at once.
            let left = self.fade.map_or(BLOCK, |f| (fade_samples(self.opts.rate) - f).max(1));
            let n = (frames - done).min(BLOCK).min(left);
            self.block(ahead + done as i64, out, done, n)?;
            done += n;
            self.next = start + done as i64;
        }
        Ok(())
    }

    fn activate(&mut self, i: usize, first: i64, end: i64) {
        let ev = self.plan.events[i].clone();
        let after = ev.fx.split().1;
        let channels = if ev.track_mono { 1 } else { 2 };
        self.active.push(Active {
            stop: end - ev.tail_samples(self.opts.rate),
            ev,
            first,
            end,
            span: None,
            stretch: None,
            fx: None,
            next_k: i64::MIN,
            after: after.map(|f| FxChain::new(f, self.opts.rate, channels, BLOCK)),
            after_k: i64::MIN,
            sig: [vec![0.0; BLOCK], vec![0.0; BLOCK]],
            old: None,
        });
    }

    /// One block of at most [`BLOCK`] frames at output sample `s`, written to `out[c][at..]`.
    fn block(&mut self, s: i64, out: &mut [Vec<f32>], at: usize, n: usize) -> Result<(), Error> {
        let e = s + n as i64;
        let rate = self.opts.rate;
        while self.cursor < self.order.len() && self.order[self.cursor].0 < e {
            let (first, end, i) = self.order[self.cursor];
            self.cursor += 1;
            if end > s {
                self.activate(i, first, end);
            }
        }
        for t in self.tracks.values_mut() {
            for c in t.buf.iter_mut().chain(&mut t.was) {
                c[..n].fill(0.0);
            }
        }
        let provider = self.provider.clone();
        let fade = self.fade.map(|at| Fade { at, of: fade_samples(rate) });
        let mut warnings = Vec::new();
        for a in self.active.iter_mut() {
            if a.first >= e || a.end <= s {
                continue;
            }
            let k0 = (s.max(a.first) - a.first) as usize;
            let k1 = (e.min(a.end) - a.first) as usize;
            let off = (s.max(a.first) - s) as usize;
            let m = k1 - k0;
            let Some(bus) = self.tracks.get_mut(&a.ev.track) else { continue };
            let made = if a.after.is_some() {
                ring(a, &*provider, rate, k0 as i64, m, fade, (&mut bus.buf, &mut bus.was), off)
            } else {
                produce(a, &*provider, rate, k0 as i64, m, fade)
            };
            match made {
                Ok(true) => {}
                Ok(false) => continue,
                Err(err) if self.opts.strict => return Err(err),
                Err(err) => {
                    warnings.push(format!("{}: {err}", a.ev.clip));
                    a.end = a.first; // silence it from now on
                    continue;
                }
            }
            if let Some(span) = a.span.as_mut() {
                warnings.extend(span.reader.take_warnings());
            }
            if a.after.is_none() {
                mix_event(a, k0 as i64, m, rate as f64, (&mut bus.buf, &mut bus.was), off, fade);
            }
        }
        self.warnings.extend(warnings);
        self.active.retain(|a| a.end > e);
        // Tracks → program.
        let pch = self.mix_layout.channels();
        for c in self.program.iter_mut() {
            c[..n].fill(0.0);
        }
        let place = fade.map_or(usize::MAX - BLOCK, |f| f.at);
        for bus in self.tracks.values_mut() {
            if bus.applied != bus.trim && n > 0 {
                // Linear from the last block's end to the new trim, reached on this block's last
                // sample.
                let ((al, ar), (tl, tr)) = (bus.applied, bus.trim);
                let step = 1.0 / n as f32;
                for (i, x) in bus.buf[0][..n].iter_mut().enumerate() {
                    *x *= al + (tl - al) * (i + 1) as f32 * step;
                }
                for (i, x) in bus.buf[1][..n].iter_mut().enumerate() {
                    *x *= ar + (tr - ar) * (i + 1) as f32 * step;
                }
                bus.applied = bus.trim;
            } else if bus.trim != (1.0, 1.0) {
                let (tl, tr) = bus.trim;
                bus.buf[0][..n].iter_mut().for_each(|x| *x *= tl);
                bus.buf[1][..n].iter_mut().for_each(|x| *x *= tr);
            }
            if fade.is_some() {
                for (x, was) in bus.buf.iter_mut().zip(&bus.was) {
                    x[..n].iter_mut().zip(was).for_each(|(x, was)| *x += was);
                }
            }
            {
                let [l, r] = &mut bus.buf;
                let mut chans: [&mut [f32]; 2] = [&mut l[..n], &mut r[..n]];
                // A track's effects run on its sum (silence included: a compressor releases).
                bus.fx.process_fading(&mut chans, n, place);
            }
            if let Some(lag) = &mut bus.lag {
                for (x, line) in bus.buf.iter_mut().zip(lag) {
                    for x in x[..n].iter_mut() {
                        line.push_back(*x);
                        *x = line.pop_front().unwrap_or(0.0);
                    }
                }
            }
            let peak = bus.buf[0][..n].iter().chain(&bus.buf[1][..n]).fold(0f32, |m, x| m.max(x.abs()));
            bus.peak = bus.peak.max(peak);
            if self.mix_layout == Layout::Stereo {
                for i in 0..n {
                    self.program[0][i] += bus.buf[0][i];
                    self.program[1][i] += bus.buf[1][i];
                }
            } else {
                let mut f = [0f32; 6];
                for i in 0..n {
                    f.fill(0.0);
                    bus.route.add(bus.buf[0][i], bus.buf[1][i], &mut f);
                    for c in 0..6 {
                        self.program[c][i] += f[c];
                    }
                }
            }
        }
        {
            let mut chans: Vec<&mut [f32]> = self.program.iter_mut().map(|c| &mut c[..n]).collect();
            self.master.process_fading(&mut chans, n, place);
        }
        // Program → output layout.
        let out_layout = self.output_layout();
        match (self.mix_layout, out_layout) {
            (a, b) if a == b => {
                for c in 0..pch {
                    out[c][at..at + n].copy_from_slice(&self.program[c][..n]);
                }
            }
            (Layout::Surround51, Layout::Stereo) => {
                for i in 0..n {
                    let f: [f32; 6] = std::array::from_fn(|c| self.program[c][i]);
                    let (l, r) = layout::downmix_51(&f);
                    out[0][at + i] = l;
                    out[1][at + i] = r;
                }
            }
            (Layout::Stereo, Layout::Mono) => {
                for i in 0..n {
                    out[0][at + i] = layout::fold_mono(self.program[0][i], self.program[1][i]);
                }
            }
            _ => {
                for c in out.iter_mut() {
                    c[at..at + n].fill(0.0);
                }
            }
        }
        if let Some(at) = &mut self.fade {
            *at += n;
            if *at >= fade_samples(rate) {
                self.settle();
            }
        }
        Ok(())
    }
}

/// Produces `m` frames of the event's processed signal (before level, envelope and pan) from
/// event-local sample `k0` into `a.sig`. `Ok(false)`: silent (no source sound).
fn produce(
    a: &mut Active,
    provider: &dyn SourceProvider,
    rate: u32,
    k0: i64,
    m: usize,
    fade: Option<Fade>,
) -> Result<bool, Error> {
    let ev = a.ev.clone();
    if a.span.is_none() {
        let Some(reader) = provider.open(&ev.media, ev.stream, rate)? else {
            a.end = a.first;
            return Ok(false);
        };
        let (anchor, reverse) = if ev.reverse {
            let speed = ev.nominal_speed;
            let high = ev.source + ev.length.mul_f64(speed).unwrap_or(ev.length);
            (time_to_sample(high, rate), true)
        } else {
            (time_to_sample(ev.source, rate), false)
        };
        let mut span = SpanReader::new(reader, anchor, reverse, ev.mapping.clone(), ev.track_mono)?;
        if let Some((into, gains)) = &ev.separate {
            let channels = if span.fold.mono { 1 } else { 2 };
            let parts = provider.open_parts(&ev.media, ev.stream, *into, channels, rate)?;
            span.parts = parts.map(|r| Parts::new(r, gains, channels, rate)).transpose()?;
        }
        a.span = Some(span);
    }
    let ch = a.span.as_ref().expect("opened above").channels;
    // The effects give sound that went in `late` samples before: what goes in now is that much on.
    let late = a.fx.as_ref().map_or_else(|| ev.fx.split().0.latency(rate), |f| f.settings().latency(rate)) as i64;
    if a.next_k != k0 {
        // A new position in this event: restart the stateful parts here.
        let before = ev.fx.split().0;
        a.fx = (!before.is_empty()).then(|| FxChain::new(before, rate, ch, BLOCK));
        a.stretch = match &ev.speed {
            Speed::Normal => None,
            other => {
                Some(Stretcher::new(other, a.stop - a.first + late, rate, ch, k0, time_to_sample(ev.source, rate)))
            }
        };
        // Up to `late` on, unheard.
        let mut k = k0;
        while k < k0 + late {
            let n = (k0 + late - k).min(BLOCK as i64) as usize;
            feed(a, k, n, None)?;
            k += n as i64;
        }
    }
    feed(a, k0 + late, m, fade)?;
    a.next_k = k0 + m as i64;
    Ok(true)
}

/// Runs `m` frames of the event's source from event-local sample `k0` through its speed and its
/// effects into `a.sig`.
fn feed(a: &mut Active, k0: i64, m: usize, fade: Option<Fade>) -> Result<(), Error> {
    let Some(span) = a.span.as_mut() else { return Ok(()) };
    let ch = span.channels;
    match &mut a.stretch {
        None => {
            span.ensure(k0, k0 + m as i64)?;
            for c in 0..ch {
                for i in 0..m {
                    a.sig[c][i] = span.frame(k0 + i as i64, c);
                }
            }
            span.release(k0 + m as i64);
        }
        Some(st) => {
            let (l, r) = a.sig.split_at_mut(1);
            st.produce(span, k0, m, &mut l[0][..m], &mut r[0][..m])?;
        }
    }
    if let Some(fx) = &mut a.fx {
        // Pitch plays from up to its reach ahead: not what was trimmed off after the clip's end.
        if fx.settings().pitch.is_some() {
            let live = (a.stop - a.first - k0).clamp(0, m as i64) as usize;
            a.sig.iter_mut().for_each(|c| c[live..m].fill(0.0));
        }
        let place = fade.map_or(usize::MAX - BLOCK, |f| f.at);
        let (l, r) = a.sig.split_at_mut(1);
        if ch == 1 {
            fx.process_fading(&mut [&mut l[0][..m]], m, place);
        } else {
            fx.process_fading(&mut [&mut l[0][..m], &mut r[0][..m]], m, place);
        }
    }
    Ok(())
}

/// An event's level and pan as one block applies them.
struct Gains<'a> {
    ev: &'a Event,
    mono: bool,
    fixed: Option<plan::PanMatrix>,
    stages: Vec<plan::PanMatrix>,
    rate: f64,
}

impl Gains<'_> {
    fn new(ev: &Event, mono: bool, rate: f64) -> Gains<'_> {
        let fixed = match ev.pan {
            plan::Pan::Static(p) => Some(plan::PanMatrix::new(p, mono)),
            _ => None,
        };
        let stages = ev.stage_pans.iter().map(|p| plan::PanMatrix::new(*p, false)).collect();
        Gains { ev, mono, fixed, stages, rate }
    }

    /// The frame `(x, y)` at gain `g`, panned as at event-local sample `k`.
    #[inline]
    fn pan(&self, k: i64, g: f64, (x, y): (f32, f32)) -> (f64, f64) {
        let pan = self.fixed.unwrap_or_else(|| plan::PanMatrix::new(self.ev.pan.at(k, self.rate), self.mono));
        let x = (x as f64 * g) as f32 as f64;
        let y = if self.mono { 0.0 } else { (y as f64 * g) as f32 as f64 };
        pan.apply(x, y)
    }

    /// Through the nested output stages.
    #[inline]
    fn stages(&self, (mut l, mut r): (f64, f64)) -> (f64, f64) {
        for st in &self.stages {
            (l, r) = st.apply(l as f32 as f64, r as f32 as f64);
        }
        (l, r)
    }

    /// All of an event's level and pan.
    #[inline]
    fn whole(&self, k: i64, x: (f32, f32)) -> (f64, f64) {
        let g = if self.ev.envelope.is_empty() { self.ev.gain } else { self.ev.gain_at(k, self.rate) };
        self.stages(self.pan(k, g, x))
    }
}

/// A track's sum, and what a [`Mixer::retune`] still fades out of it.
type Sum<'a> = (&'a mut [Vec<f32>; 2], &'a mut [Vec<f32>; 2]);

/// `old` into `new`, `at` samples into the fade.
#[inline]
fn faded(old: (f64, f64), new: (f64, f64), part: f64) -> (f64, f64) {
    (old.0 + (new.0 - old.0) * part, old.1 + (new.1 - old.1) * part)
}

/// Level, envelope and pan; adds the event into the track bus at `off`.
fn mix_event(a: &Active, k0: i64, m: usize, rate: f64, (bus, was): Sum, off: usize, fade: Option<Fade>) {
    let mono = a.span.as_ref().is_some_and(|s| s.channels == 1);
    let new = Gains::new(&a.ev, mono, rate);
    let old = a.old.as_ref().zip(fade).map(|((ev, trim), f)| (Gains::new(ev, mono, rate), *trim, f));
    for i in 0..m {
        let k = k0 + i as i64;
        let x = (a.sig[0][i], if mono { 0.0 } else { a.sig[1][i] });
        let (mut l, mut r) = new.whole(k, x);
        if let Some((old, trim, f)) = &old {
            let part = fade_part(f.at + i, f.of);
            let (ol, or) = old.whole(k, x);
            was[0][off + i] += (ol * trim.0 as f64 * (1.0 - part)) as f32;
            was[1][off + i] += (or * trim.1 as f64 * (1.0 - part)) as f32;
            (l, r) = (l * part, r * part);
        }
        bus[0][off + i] += l as f32;
        bus[1][off + i] += r as f32;
    }
}

/// An event with an echo, a reverb or a limiter: its sound at its own level and pan through them
/// (silence from the clip's end on, while they ring), then the track's level; adds `m` frames from
/// event-local sample `k0` into the track bus at `off`.
#[allow(clippy::too_many_arguments)]
fn ring(
    a: &mut Active,
    provider: &dyn SourceProvider,
    rate: u32,
    k0: i64,
    m: usize,
    fade: Option<Fade>,
    (bus, was): Sum,
    off: usize,
) -> Result<bool, Error> {
    let Some(mut after) = a.after.take() else { return Ok(false) };
    let late = after.settings().latency(rate) as i64;
    let mut run = || -> Result<bool, Error> {
        if a.after_k != k0 {
            after = FxChain::new(after.settings().clone(), rate, if a.ev.track_mono { 1 } else { 2 }, BLOCK);
            let mut k = k0;
            while k < k0 + late {
                let n = (k0 + late - k).min(BLOCK as i64) as usize;
                if !levelled(a, provider, rate, k, n, None)? {
                    return Ok(false);
                }
                through(&mut after, a, n, None);
                k += n as i64;
            }
        }
        if !levelled(a, provider, rate, k0 + late, m, fade)? {
            return Ok(false);
        }
        through(&mut after, a, m, fade);
        a.after_k = k0 + m as i64;
        Ok(true)
    };
    let made = run();
    a.after = Some(after);
    if !made? {
        return Ok(false);
    }
    let r = rate as f64;
    // A mono track's sound is placed after its effects, as it is without them.
    let mono = a.ev.track_mono;
    let one = |g: &Gains, k: i64, x: (f32, f32)| {
        let level = g.ev.outer_at(k, r);
        g.stages(if mono { g.pan(k, level, x) } else { (x.0 as f64 * level, x.1 as f64 * level) })
    };
    let new = Gains::new(&a.ev, mono, r);
    let old = a.old.as_ref().zip(fade).map(|((ev, trim), f)| (Gains::new(ev, mono, r), *trim, f));
    for i in 0..m {
        let k = k0 + i as i64;
        let x = (a.sig[0][i], if mono { 0.0 } else { a.sig[1][i] });
        let (mut l, mut r) = one(&new, k, x);
        if let Some((old, trim, f)) = &old {
            let part = fade_part(f.at + i, f.of);
            let (ol, or) = one(old, k, x);
            was[0][off + i] += (ol * trim.0 as f64 * (1.0 - part)) as f32;
            was[1][off + i] += (or * trim.1 as f64 * (1.0 - part)) as f32;
            (l, r) = (l * part, r * part);
        }
        bus[0][off + i] += l as f32;
        bus[1][off + i] += r as f32;
    }
    Ok(true)
}

/// Runs a clip's levelled sound in `a.sig` through its echo, reverb and limiter.
fn through(after: &mut FxChain, a: &mut Active, m: usize, fade: Option<Fade>) {
    let place = fade.map_or(usize::MAX - BLOCK, |f| f.at);
    let [l, r] = &mut a.sig;
    if a.ev.track_mono {
        after.process_fading(&mut [&mut l[..m]], m, place);
    } else {
        after.process_fading(&mut [&mut l[..m], &mut r[..m]], m, place);
    }
}

/// The event's sound at its own level (and pan, unless its track is mono) from event-local sample
/// `k0` into `a.sig`: silence past the clip's end. `Ok(false)`: the source has no sound.
fn levelled(
    a: &mut Active,
    provider: &dyn SourceProvider,
    rate: u32,
    k0: i64,
    m: usize,
    fade: Option<Fade>,
) -> Result<bool, Error> {
    let live = (a.stop - a.first - k0).clamp(0, m as i64) as usize;
    if live > 0 && !produce(a, provider, rate, k0, live, fade)? {
        return Ok(false);
    }
    let r = rate as f64;
    let mono = a.span.as_ref().is_some_and(|s| s.channels == 1);
    let track_mono = a.ev.track_mono;
    let one = |g: &Gains, k: i64, x: (f32, f32)| {
        let level = g.ev.level_at(k, r);
        if track_mono { (x.0 as f64 * level, 0.0) } else { g.pan(k, level, x) }
    };
    let new = Gains::new(&a.ev, mono, r);
    let old = a.old.as_ref().zip(fade).map(|((ev, _), f)| (Gains::new(ev, mono, r), f));
    let (left, right) = a.sig.split_at_mut(1);
    for i in 0..live {
        let k = k0 + i as i64;
        let x = (left[0][i], if mono { 0.0 } else { right[0][i] });
        let mut y = one(&new, k, x);
        if let Some((old, f)) = &old {
            y = faded(one(old, k, x), y, fade_part(f.at + i, f.of));
        }
        (left[0][i], right[0][i]) = (y.0 as f32, y.1 as f32);
    }
    left[0][live..m].fill(0.0);
    right[0][live..m].fill(0.0);
    Ok(true)
}
