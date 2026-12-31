//! A sequence as mix events (`render_movie._audio_events`): one event per audible clip, holding
//! everything the mixer needs to produce its samples.
//!
//! An event covers the clip, any crossfade lead-in before its start (the incoming clip of a
//! crossfade is pre-rolled by the transition's part before the cut) and any crossfade tail after
//! its end (the outgoing clip keeps playing under the incoming one), so one chain (one stretch,
//! one set of effect states) plays it and nothing restarts at the cut.
//!
//! Placement is exact: an event's first output sample is its timeline start (an exact
//! [`Time`]) times the output rate, rounded to the nearest sample (ties to even, as the
//! reference's `round`). Gain envelopes are evaluated at event-local `n / rate` from that first
//! sample (fades and incoming transitions on that sample clock, keyframes and outgoing
//! crossfades against the unrounded timeline start, as the reference does).

use std::collections::BTreeMap;
use std::sync::Arc;

use splice_model::edit::curves::{self, Point};
use splice_model::schema::{AudioTransition, ChannelMap, Clip, ClipKind, Clock, Media, Project, Transition};
use splice_model::separate::SeparateInto;
use splice_model::{ClipId, FrameRate, Time};

use crate::Error;
use crate::dsp::fx::FxSettings;
use crate::layout::Route;

/// Clip volume keyframes at most (`MAX_KEYFRAMES`).
pub const MAX_CLIP_KEYFRAMES: usize = 100;
/// Track automation points at most (`MAX_TRACK_KEYFRAMES`).
pub const MAX_TRACK_KEYFRAMES: usize = 2000;
/// Generators that make no sound (black video, bars and tone's picture).
const SILENT_GENERATORS: [i64; 2] = [1112293707, 1414680150];

/// A track's number as the reference keys it: audio tracks negative (A1 = -1), video tracks
/// (their clips' camera sound) positive.
pub type TrackKey = i32;

/// The label the reference gives a track (`A1`, `V1`).
pub fn track_label(key: TrackKey) -> String {
    if key < 0 { format!("A{}", -key) } else { format!("V{key}") }
}

/// A track's mixer settings, validated (`track_plan`).
#[derive(Debug, Clone)]
pub struct TrackPlan {
    pub key: TrackKey,
    pub fx: FxSettings,
    pub route: Route,
    /// Clips are summed to mono and placed with the mono pan law.
    pub mono: bool,
    pub stem: String,
    /// Fader gain, linear (0 to 2).
    pub gain: f64,
    /// Pan, -100 to 100.
    pub pan: f64,
    /// Volume automation (percent), ordered; replaces `gain` when present.
    pub volume_keys: Vec<Point>,
    /// Pan automation, ordered; replaces `pan` when present.
    pub pan_keys: Vec<Point>,
    pub mute: bool,
    pub solo: bool,
    /// Nested output stages: gains multiply, pans run after the clip's pan.
    pub stage_gain: f64,
    pub stage_pans: Vec<f64>,
}

impl TrackPlan {
    fn of(project: &Project, key: TrackKey) -> Result<TrackPlan, Error> {
        let mix = project.track_mix.as_ref().and_then(|m| m.get(&key.to_string()));
        let label = track_label(key);
        let mut plan = TrackPlan {
            key,
            fx: FxSettings::default(),
            route: Route::Front,
            mono: false,
            stem: String::new(),
            gain: 1.0,
            pan: 0.0,
            volume_keys: Vec::new(),
            pan_keys: Vec::new(),
            mute: false,
            solo: false,
            stage_gain: 1.0,
            stage_pans: Vec::new(),
        };
        let Some(mix) = mix else { return Ok(plan) };
        plan.fx = FxSettings::from_model(mix.fx.as_ref(), false)
            .map_err(|e| Error::Invalid(e.to_string().replace("audio effects", &format!("track {label} effects"))))?;
        if let Some(route) = &mix.route {
            plan.route = Route::parse(route)
                .ok_or_else(|| Error::Invalid("Invalid track routing: use front, center, lfe, surround".into()))?;
        }
        match mix.channels.as_deref() {
            None | Some("stereo") => {}
            Some("mono") => plan.mono = true,
            Some(_) => return Err(Error::Invalid("Invalid track channels: use stereo or mono".into())),
        }
        if let Some(stem) = &mix.stem {
            if stem.chars().count() > 32 || stem.chars().any(|c| (c as u32) < 32) {
                return Err(Error::Invalid("Invalid stem name: use up to 32 printable characters".into()));
            }
            plan.stem = stem.trim().to_string();
        }
        plan.gain = number(mix.gain.unwrap_or(100.0), "track gain", 0.0, 200.0)? / 100.0;
        plan.pan = number(mix.pan.unwrap_or(0.0), "track pan", -100.0, 100.0)?;
        if let Some(keys) = &mix.keyframes {
            if !keys.extra.is_empty() {
                return Err(Error::Invalid("Invalid track automation: use volume and pan keyframes".into()));
            }
            plan.volume_keys = automation(keys.volume.as_deref(), "track volume", 0.0, 200.0)?;
            plan.pan_keys = automation(keys.pan.as_deref(), "track pan", -100.0, 100.0)?;
        }
        plan.mute = mix.mute == Some(true);
        plan.solo = mix.solo == Some(true);
        if let Some(stages) = &mix.output_stages {
            if stages.len() > 64 {
                return Err(Error::Invalid("Invalid nested output mixer settings".into()));
            }
            for s in stages {
                plan.stage_gain *= number(s.gain, "nested output gain", 0.0, 200.0)? / 100.0;
                let pan = number(s.pan, "nested output pan", -100.0, 100.0)? / 100.0;
                if pan != 0.0 {
                    plan.stage_pans.push(pan);
                }
            }
        }
        Ok(plan)
    }

    /// Whether a volume automation or fader applies (for reports).
    pub fn has_dynamics(&self) -> bool {
        self.fx.comp.is_some() || self.fx.gate.is_some() || self.fx.denoise.is_some()
    }
}

fn number(v: f64, label: &str, low: f64, high: f64) -> Result<f64, Error> {
    if v.is_finite() && low <= v && v <= high {
        Ok(v)
    } else {
        Err(Error::Invalid(format!("Invalid {label}: use a number from {} to {}", fmt_g(low), fmt_g(high))))
    }
}

fn fmt_g(v: f64) -> String {
    if v.fract() == 0.0 { format!("{}", v as i64) } else { format!("{v}") }
}

/// A track's automation points as the mix plays them, in time order; refused outside `low` to
/// `high`.
pub fn automation(
    points: Option<&[splice_model::schema::AutomationPoint]>,
    label: &str,
    low: f64,
    high: f64,
) -> Result<Vec<Point>, Error> {
    let Some(points) = points else { return Ok(Vec::new()) };
    if points.len() > MAX_TRACK_KEYFRAMES {
        return Err(Error::Invalid(format!("More than {MAX_TRACK_KEYFRAMES} {label} keyframes, the export limit")));
    }
    let mut out = Vec::with_capacity(points.len());
    for p in points {
        number(p.value, &format!("{label} keyframe value"), low, high)?;
        // The importer keeps a value of the wrong type as `$reference.<field>`.
        if p.extra.get("ease").or(p.extra.get("$reference.ease")).is_some_and(|e| !e.is_boolean()) {
            return Err(Error::Invalid(format!("Invalid {label} keyframe: ease must be true or false")));
        }
        if p.time < Time::ZERO {
            return Err(Error::Invalid(format!("Invalid {label} keyframe time: use a number from 0 to 43200")));
        }
        let mut point = Point {
            time: p.time.as_secs_f64(),
            value: p.value,
            interp: p.extra.get("interp").and_then(|v| v.as_str()).map(str::to_string),
            in_handle: None,
            out_handle: None,
            ease: p.ease,
            extra: Default::default(),
        };
        for (key, handle) in [("inHandle", &mut point.in_handle), ("outHandle", &mut point.out_handle)] {
            if let Some(arr) = p.extra.get(key).and_then(|v| v.as_array())
                && let [x, y] = arr.as_slice()
            {
                *handle = Some([x.as_f64().unwrap_or(0.0), y.as_f64().unwrap_or(0.0)]);
            }
        }
        out.push(point);
    }
    let out = curves::ordered(&out);
    if out.windows(2).any(|w| w[1].time <= w[0].time) {
        return Err(Error::Invalid(format!("Duplicate {label} keyframes")));
    }
    Ok(out)
}

fn clip_keys(clip: &Clip, property: &str, low: f64, high: f64) -> Result<Vec<Point>, Error> {
    let Some(keys) = clip.keyframes.as_ref().and_then(|k| k.get(property)) else { return Ok(Vec::new()) };
    if keys.len() > MAX_CLIP_KEYFRAMES {
        return Err(Error::Invalid(format!("More than {MAX_CLIP_KEYFRAMES} {property} keyframes, the export limit")));
    }
    for k in keys {
        number(k.value, &format!("{property} keyframe value"), low, high)?;
    }
    let out = curves::ordered(&keys.iter().map(Point::of).collect::<Vec<_>>());
    if out.windows(2).any(|w| w[1].time <= w[0].time) {
        return Err(Error::Invalid(format!("Duplicate {property} keyframes")));
    }
    Ok(out)
}

/// The shape of a transition leg: linear (constant gain, the legs sum to 1) or constant power
/// (`sin(π·x/2)` rising, its mirror falling).
#[inline]
pub fn transition_curve(power: bool, x: f64) -> f64 {
    if power { (std::f64::consts::PI * x / 2.0).sin() } else { x }
}

/// C `round` (halves away from zero), as FFmpeg's expression `round()`.
#[inline]
fn c_round(x: f64) -> f64 {
    x.round()
}

/// The reference's sample clock (`_sample_clock`): seconds of an effect clock at event-local
/// sample `n`, `(first + rate·n) / R` with `first = round(origin·R)` (one less backwards).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SampleClock {
    pub origin: f64,
    pub rate: f64,
}

impl SampleClock {
    #[inline]
    pub fn at(&self, n: f64, sample_rate: f64) -> f64 {
        let first = c_round(self.origin * sample_rate) - if self.rate < 0.0 { 1.0 } else { 0.0 };
        (first + self.rate * n) / sample_rate
    }
}

/// One factor of an event's gain envelope. `t` is event-local seconds (`n / rate`), `n` the
/// event-local sample.
#[derive(Debug, Clone)]
pub enum Envelope {
    /// Clip volume keyframes (percent), at clip-local `t - before`.
    ClipKeys { keys: Vec<Point>, before: f64 },
    /// Track volume automation (percent), at timeline `t + offset`.
    TrackKeys { keys: Vec<Point>, offset: f64 },
    /// An incoming transition leg on the sample clock: `curve(min(1, n/R / incoming))`.
    Incoming { power: bool, incoming: f64 },
    /// A retimed transition or picture dip (`_transition_envelope`).
    Clocked { power: bool, clock: SampleClock, duration: f64 },
    /// The outgoing leg of a crossfade: `curve(clamp(1 - (t - start) / duration))`.
    OutCrossfade { power: bool, start: f64, duration: f64 },
    /// The outgoing leg of a dip: `curve(clamp((cut - t) / lead))`.
    OutDip { power: bool, cut: f64, lead: f64 },
    /// Linear fades on the sample clock.
    Fade { before: f64, fade_in: f64, fade_out: f64, render_length: f64 },
    /// Retimed fades (`fadeClock`).
    FadeClock { clock: SampleClock, before: f64, fade_in: f64, fade_out: f64, fade_length: f64 },
}

impl Envelope {
    /// The factor at event-local sample `n` (output rate `rate`).
    #[inline]
    pub fn at(&self, n: i64, rate: f64) -> f64 {
        let t = n as f64 / rate;
        let snapped = n as f64 / rate;
        match self {
            Envelope::ClipKeys { keys, before } => curves::curve_value_ordered(keys, t - before, 100.0) / 100.0,
            Envelope::TrackKeys { keys, offset } => curves::curve_value_ordered(keys, t + offset, 100.0) / 100.0,
            Envelope::Incoming { power, incoming } => {
                transition_curve(*power, f64::min(1.0, f64::max(0.0, snapped) / incoming))
            }
            Envelope::Clocked { power, clock, duration } => {
                transition_curve(*power, (clock.at(n as f64, rate) / duration).clamp(0.0, 1.0))
            }
            Envelope::OutCrossfade { power, start, duration } => {
                transition_curve(*power, (1.0 - (t - start) / duration).clamp(0.0, 1.0))
            }
            Envelope::OutDip { power, cut, lead } => transition_curve(*power, ((cut - t) / lead).clamp(0.0, 1.0)),
            Envelope::Fade { before, fade_in, fade_out, render_length } => {
                let head = if *fade_in > 0.0 { f64::max(0.0, (snapped - before) / fade_in) } else { 1.0 };
                let tail = if *fade_out > 0.0 { f64::max(0.0, (render_length - snapped) / fade_out) } else { 1.0 };
                f64::min(1.0, f64::min(head, tail))
            }
            Envelope::FadeClock { clock, before, fade_in, fade_out, fade_length } => {
                // `local((t - before))`: the clock reads round((t - before)·R) samples.
                let k = c_round((t - before) * rate);
                let local = clock.at(k, rate);
                let head = if *fade_in > 0.0 { f64::max(0.0, local / fade_in) } else { 1.0 };
                let tail = if *fade_out > 0.0 { f64::max(0.0, (fade_length - local) / fade_out) } else { 1.0 };
                f64::min(1.0, f64::min(head, tail))
            }
        }
    }
}

/// The pan of an event.
#[derive(Debug, Clone)]
pub enum Pan {
    /// -1 to 1.
    Static(f64),
    /// The clip's own pan plus the track's pan automation at timeline `t + offset`, clamped.
    Automated { own: f64, keys: Vec<Point>, offset: f64 },
}

impl Pan {
    #[inline]
    pub fn at(&self, n: i64, rate: f64) -> f64 {
        match self {
            Pan::Static(p) => *p,
            Pan::Automated { own, keys, offset } => {
                let t = n as f64 / rate + offset;
                ((own + curves::curve_value_ordered(keys, t, 0.0)) / 100.0).clamp(-1.0, 1.0)
            }
        }
    }
}

/// The stereo panner (Web Audio `StereoPannerNode`, equal power): a mono signal `x` placed at
/// `pan`, or a stereo pair balanced.
#[inline]
pub fn pan_mono(x: f32, pan: f64) -> (f32, f32) {
    let angle = (pan + 1.0) * std::f64::consts::FRAC_PI_4;
    ((angle.cos() * x as f64) as f32, (angle.sin() * x as f64) as f32)
}

#[inline]
pub fn pan_stereo(l: f32, r: f32, pan: f64) -> (f32, f32) {
    let (l, r) = (l as f64, r as f64);
    if pan <= 0.0 {
        let x = (pan + 1.0) * std::f64::consts::FRAC_PI_2;
        ((l + x.cos() * r) as f32, (x.sin() * r) as f32)
    } else {
        let x = pan * std::f64::consts::FRAC_PI_2;
        ((x.cos() * l) as f32, (r + x.sin() * l) as f32)
    }
}

/// A pan as a 2×2 matrix on `(l, r)` (a mono signal is `(x, 0)`): the panner's coefficients for
/// one position, computed once for a static pan.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanMatrix {
    pub ll: f64,
    pub rl: f64,
    pub lr: f64,
    pub rr: f64,
}

impl PanMatrix {
    /// The panner at `pan` for a mono (`mono`) or stereo signal.
    pub fn new(pan: f64, mono: bool) -> PanMatrix {
        if mono {
            let angle = (pan + 1.0) * std::f64::consts::FRAC_PI_4;
            PanMatrix { ll: angle.cos(), rl: 0.0, lr: angle.sin(), rr: 0.0 }
        } else if pan <= 0.0 {
            let x = (pan + 1.0) * std::f64::consts::FRAC_PI_2;
            PanMatrix { ll: 1.0, rl: x.cos(), lr: 0.0, rr: x.sin() }
        } else {
            let x = pan * std::f64::consts::FRAC_PI_2;
            PanMatrix { ll: x.cos(), rl: 0.0, lr: x.sin(), rr: 1.0 }
        }
    }

    /// `(l', r')` = `(ll·l + rl·r, lr·l + rr·r)`.
    #[inline]
    pub fn apply(&self, l: f64, r: f64) -> (f64, f64) {
        (self.ll * l + self.rl * r, self.lr * l + self.rr * r)
    }
}

/// How a speed ramp's sound plays (`effects.speedAudio`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RampAudio {
    /// Pitch kept (WSOLA along the curve). The default.
    Pitch,
    /// Pitch follows speed (resampled along the curve).
    Varispeed,
    Mute,
}

/// How the source is read for an event.
#[derive(Debug, Clone, PartialEq)]
pub enum Speed {
    /// Speed 1 (forward or reversed).
    Normal,
    /// A constant speed ≠ 1, pitch kept.
    Constant(f64),
    /// A speed ramp: its pieces (one, or the pieces of a clip split at cuts played as one
    /// clock), the clip's In and the lead-in before its start.
    Ramp { pieces: Vec<RampPiece>, origin: f64, before: f64, mode: RampAudio },
}

/// One piece of a ramp clock (`effects_engine.JoinedRamp`): from clip-local `start`, having
/// played `offset` source seconds, with its own speed keys (percent).
#[derive(Debug, Clone, PartialEq)]
pub struct RampPiece {
    pub start: f64,
    pub offset: f64,
    pub points: Vec<Point>,
}

fn ramp_piece(pieces: &[RampPiece], local: f64) -> &RampPiece {
    let mut chosen = &pieces[0];
    for p in &pieces[1..] {
        if local >= p.start {
            chosen = p;
        }
    }
    chosen
}

/// Source seconds a ramp plays from clip-local 0 to `local` (before the first piece and after
/// the last their own curves carry on).
pub fn ramp_source(pieces: &[RampPiece], local: f64) -> f64 {
    let p = ramp_piece(pieces, local);
    p.offset + curves::ramp_source(&p.points, local - p.start)
}

/// The ramp's speed (1 = normal) at clip-local `local`, never negative.
pub fn ramp_speed(pieces: &[RampPiece], local: f64) -> f64 {
    let p = ramp_piece(pieces, local);
    f64::max(0.0, curves::curve_value_ordered(&p.points, local - p.start, 100.0)) / 100.0
}

/// Ramp pieces of clips played back to back.
fn ramp_pieces(clips: &[&Clip]) -> Option<Vec<RampPiece>> {
    let mut out = Vec::new();
    let (mut start, mut offset) = (0.0, 0.0);
    for c in clips {
        let points = curves::ramp_points(c)?;
        let d = c.duration.as_secs_f64();
        let source = curves::ramp_source(&points, d);
        out.push(RampPiece { start, offset, points });
        start += d;
        offset += source;
    }
    Some(out)
}

/// One audible clip's sound.
#[derive(Debug, Clone)]
pub struct Event {
    pub clip: splice_model::ClipId,
    pub track: TrackKey,
    pub media: Arc<Media>,
    /// Timeline time of event-local 0 (the clip's start less any crossfade lead-in).
    pub start: Time,
    /// The whole event: lead-in, the clip, crossfade tail.
    pub length: Time,
    /// Source time read at event-local 0 (forward), or the source span's start (reverse).
    pub source: Time,
    pub speed: Speed,
    /// The clip's nominal speed (1 for none; for a ramp its average).
    pub nominal_speed: f64,
    pub reverse: bool,
    pub mapping: ChannelMap,
    /// The track sums its clips to mono.
    pub track_mono: bool,
    pub fx: FxSettings,
    /// Static level: clip volume (unless keyframed) × track fader (unless automated) × nested
    /// stages, to 6 decimals as the reference's `volume` filter is given it.
    pub gain: f64,
    /// The part of `gain` that is the clip's own (before its echo, reverb and limiter), and the
    /// track's (after them). Read only for a clip that has one of those.
    pub level: f64,
    pub outer: f64,
    pub pan: Pan,
    pub envelope: Vec<Envelope>,
    /// Nested output stage pans (stereo, after the clip's pan).
    pub stage_pans: Vec<f64>,
    /// What the source's sound is taken apart into, and each part's gain (the last: everything else).
    pub separate: Option<(SeparateInto, Vec<f32>)>,
    /// The audio stream the clip selects (`audioStream`), when it names one.
    pub stream: Option<usize>,
    /// The project's clips this is the sound of: a multicam clip's own id, and more than one where the
    /// sound runs on over a cut.
    pub of: Vec<ClipId>,
}

impl Event {
    /// The seconds of the source heard from second `from` to `to` of the event. (Its stretch hears a
    /// little around each moment: that is in it.) `None` where the speed has no sound.
    pub fn source_of(&self, from: f64, to: f64) -> Option<(f64, f64)> {
        let source = self.source.as_secs_f64();
        let (low, high) = match &self.speed {
            Speed::Ramp { mode: RampAudio::Mute, .. } => return None,
            Speed::Ramp { pieces, origin, before, .. } => {
                let at = |t: f64| origin + ramp_source(pieces, t - before);
                (at(from), at(to))
            }
            _ if self.reverse => {
                let high = source + self.length.as_secs_f64() * self.nominal_speed;
                (high - to * self.nominal_speed, high - from * self.nominal_speed)
            }
            _ => (source + from * self.nominal_speed, source + to * self.nominal_speed),
        };
        let around = if matches!(self.speed, Speed::Normal) { 0.0 } else { crate::dsp::stretch::AROUND };
        Some((low - around, high + around))
    }

    /// The first output sample at `rate`.
    pub fn first_sample(&self, rate: u32) -> i64 {
        crate::time_to_sample(self.start, rate)
    }

    /// One past the last output sample at `rate`.
    pub fn end_sample(&self, rate: u32) -> i64 {
        crate::time_to_sample(self.start + self.length, rate)
    }

    /// The gain at event-local sample `n`, envelope and static level included.
    #[inline]
    pub fn gain_at(&self, n: i64, rate: f64) -> f64 {
        self.envelope.iter().fold(self.gain, |g, e| g * e.at(n, rate))
    }

    /// How long the clip's effects ring on after the event, in samples at `rate`.
    pub fn tail_samples(&self, rate: u32) -> i64 {
        (self.fx.tail() * rate as f64).ceil() as i64
    }

    /// The clip's own part of [`Event::gain_at`]: its level, fades and transitions.
    pub fn level_at(&self, n: i64, rate: f64) -> f64 {
        let own = |e: &&Envelope| !matches!(e, Envelope::TrackKeys { .. });
        self.envelope.iter().filter(own).fold(self.level, |g, e| g * e.at(n, rate))
    }

    /// The track's part: its fader or automation, and the nested stages.
    pub fn outer_at(&self, n: i64, rate: f64) -> f64 {
        let track = |e: &&Envelope| matches!(e, Envelope::TrackKeys { .. });
        self.envelope.iter().filter(track).fold(self.outer, |g, e| g * e.at(n, rate))
    }

    /// Whether `other` is this event with other levels or effect settings: the same source, read
    /// the same way at the same times, so a mixer playing one can go on with the other.
    pub fn same_source(&self, other: &Event, rate: u32) -> bool {
        let (a, b) = (self, other);
        let delays = |e: &Event| {
            let (before, after) = e.fx.split();
            (before.latency(rate), after.map(|f| f.latency(rate)))
        };
        a.clip == b.clip
            && a.track == b.track
            && (Arc::ptr_eq(&a.media, &b.media) || a.media == b.media)
            && a.start == b.start
            && a.length == b.length
            && a.source == b.source
            && a.speed == b.speed
            && a.nominal_speed == b.nominal_speed
            && a.reverse == b.reverse
            && a.mapping == b.mapping
            && a.track_mono == b.track_mono
            && a.stream == b.stream
            && a.separate.as_ref().map(|s| s.0) == b.separate.as_ref().map(|s| s.0)
            && delays(a) == delays(b)
    }

    /// A stateful event (stretch or effects) must be processed from its start, or pre-rolled.
    pub fn is_stateful(&self) -> bool {
        !matches!(self.speed, Speed::Normal) || !self.fx.is_empty()
    }
}

/// What the mixer plays: every event and every track's settings.
#[derive(Debug, Clone)]
pub struct Plan {
    pub events: Vec<Arc<Event>>,
    /// Every track that has events or settings, by key.
    pub tracks: BTreeMap<TrackKey, TrackPlan>,
    pub master_fx: FxSettings,
    /// The timeline's end (the latest clip end).
    pub end: Time,
    pub frame_rate: FrameRate,
    /// Clips that make no sound in this plan and why (for reports).
    pub notes: Vec<String>,
}

#[derive(Clone)]
struct SoundTransition {
    kind: Kind,
    duration: f64,
    before: f64,
    power: bool,
    clock: Option<(f64, f64, f64)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Crossfade,
    Dip,
}

fn sound_kind(t: Option<&Transition>) -> Option<Kind> {
    match t {
        Some(Transition::Dissolve) | Some(Transition::Wipe) => Some(Kind::Crossfade),
        Some(Transition::Fade) => Some(Kind::Dip),
        _ => None,
    }
}

fn fade_clock(clock: &Clock, transition: bool) -> Result<(f64, f64, f64), Error> {
    let origin = clock.origin.as_secs_f64();
    let rate = clock.rate;
    let duration = clock.duration.as_secs_f64();
    if !rate.is_finite() || rate == 0.0 || rate.abs() > 16.0 || (transition && rate != 1.0) {
        return Err(Error::Invalid("Invalid fade rate".into()));
    }
    if !(0.001..=43200.0).contains(&duration) {
        return Err(Error::Invalid("Invalid fade duration: use a number from 0.001 to 43200".into()));
    }
    Ok((origin, rate, duration))
}

fn frame_of(t: Time, rate: FrameRate) -> i64 {
    // Python's round(start * fps) on the float seconds: ties are not reachable for frame-grid
    // starts; the exact rational rounds to nearest.
    crate::round_half_even(
        t.ticks() as i128 * rate.num() as i128,
        splice_model::time::TICKS_PER_SECOND as i128 * rate.den() as i128,
    ) as i64
}

fn sound_transition(
    clip: &Clip,
    pictures: &BTreeMap<(String, i64), Arc<Clip>>,
    fps: FrameRate,
) -> Result<Option<SoundTransition>, Error> {
    let over = clip.audio_transition.clone().unwrap_or(AudioTransition::Auto);
    if !matches!(over, AudioTransition::Auto | AudioTransition::Cut | AudioTransition::Crossfade | AudioTransition::Dip)
    {
        return Err(Error::Invalid("Invalid sound transition: use auto, cut, crossfade or dip".into()));
    }
    let mut source = clip;
    let picture;
    if clip.kind == ClipKind::Audio
        && sound_kind(clip.transition.as_ref()).is_none()
        && let Some(g) = &clip.link_group
        && let Some(p) = pictures.get(&(g.to_string(), frame_of(clip.start, fps)))
    {
        picture = p.clone();
        source = &picture;
    }
    let mut kind = sound_kind(source.transition.as_ref());
    match over {
        AudioTransition::Cut => return Ok(None),
        AudioTransition::Crossfade => kind = Some(Kind::Crossfade),
        AudioTransition::Dip => kind = Some(Kind::Dip),
        _ => {}
    }
    let Some(kind) = kind else { return Ok(None) };
    let duration = source.transition_duration.map_or(0.5, Time::as_secs_f64);
    let min = 1.0 / fps.as_f64();
    if !duration.is_finite() || duration < min {
        return Err(Error::Invalid(format!("Invalid transition duration: use a number from {min} to 43200")));
    }
    let before = source.transition_before.map_or(0.0, Time::as_secs_f64).min(duration);
    let clock = source.transition_clock.as_ref().map(|c| fade_clock(c, true)).transpose()?;
    let power = source.transition_match_name.as_deref() == Some("Constant Power");
    Ok(Some(SoundTransition { kind, duration, before, power, clock }))
}

/// How a clip's sound comes in at its start, as it is mixed.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundIn {
    /// A crossfade with the sound before it; otherwise a dip (out before the cut, in after it).
    pub crossfade: bool,
    /// Length and the part of it before the clip's start.
    pub duration: Time,
    pub before: Time,
    /// A constant-power crossfade.
    pub power: bool,
    /// The linked picture clip it follows, when the clip has no sound transition of its own.
    pub follows: Option<ClipId>,
}

/// The sound transition `clip` (of `project`) comes in with, or `None` for a cut: its own
/// transition, or its linked picture's, with the clip's override (`audioTransition`).
pub fn sound_in(project: &Project, clip: &Clip) -> Result<Option<SoundIn>, Error> {
    let fps = project.frame_rate;
    let mut pictures = BTreeMap::new();
    if clip.kind == ClipKind::Audio
        && sound_kind(clip.transition.as_ref()).is_none()
        && let Some(g) = &clip.link_group
    {
        for c in project.clips.in_group(g).filter(|c| c.kind == ClipKind::Video) {
            pictures.insert((g.to_string(), frame_of(c.start, fps)), c.clone());
        }
    }
    let Some(s) = sound_transition(clip, &pictures, fps)? else { return Ok(None) };
    let follows = clip
        .link_group
        .as_ref()
        .and_then(|g| pictures.get(&(g.to_string(), frame_of(clip.start, fps))))
        .filter(|p| sound_kind(p.transition.as_ref()).is_some())
        .map(|p| p.id.clone());
    let time = |s: f64| Time::from_secs_f64(s).unwrap_or(Time::ZERO);
    Ok(Some(SoundIn {
        crossfade: s.kind == Kind::Crossfade,
        duration: time(s.duration),
        before: time(s.before),
        power: s.power,
        follows,
    }))
}

/// Options for planning.
#[derive(Debug, Clone, Default)]
pub struct PlanOptions {
    /// Only these tracks (stems and isolations); `None`: every track.
    pub tracks: Option<std::collections::BTreeSet<TrackKey>>,
}

fn same_sound(a: &Clip, b: &Clip) -> bool {
    a.volume == b.volume
        && a.pan == b.pan
        && a.audio_fx == b.audio_fx
        && a.separate == b.separate
        && a.channel_map == b.channel_map
        && a.audio_stream == b.audio_stream
        && a.embedded_audio == b.embedded_audio
        && a.audio_transition == b.audio_transition
}

fn automated(c: &Clip) -> bool {
    c.keyframes
        .as_ref()
        .is_some_and(|k| k.get("volume").is_some_and(|v| !v.is_empty()) || k.get("pan").is_some_and(|v| !v.is_empty()))
}

impl Plan {
    /// Plans `project` (validated by `splice-model`) for mixing.
    pub fn new(project: &Project, options: &PlanOptions) -> Result<Plan, Error> {
        let fps = project.frame_rate;
        // Multicam clips play as the clips of the angles they hear, subclips as clips of their
        // root media (the reference's `_expand_editorial_clips`, shared with the picture).
        let expanded = splice_model::editorial::expand_multicam(project).map_err(Error::Invalid)?;
        let (clips, made): (Vec<Arc<Clip>>, BTreeMap<ClipId, ClipId>) = match expanded {
            Some(e) => (e.clips, e.origin.into_iter().collect()),
            None => (project.clips.iter().cloned().collect(), BTreeMap::new()),
        };
        let clips: Vec<Arc<Clip>> = clips
            .iter()
            .map(|c| splice_model::editorial::resolve_subclip_clip(project, c))
            .collect::<Result<_, _>>()
            .map_err(Error::Invalid)?;
        let media: BTreeMap<&str, &Arc<Media>> = project.media.iter().map(|m| (&*m.id, m)).collect();
        let master_fx = FxSettings::from_model(project.master_fx.as_ref(), true)
            .map_err(|e| Error::Invalid(e.to_string().replace("audio effects", "master effects")))?;
        let muted_all = project
            .extra
            .get("renderOptions")
            .and_then(|o| o.get("mutedTracks"))
            .and_then(|m| m.get("audio"))
            .and_then(|v| v.as_bool())
            == Some(true);
        let solo = project.track_mix.as_ref().is_some_and(|m| m.values().any(|t| t.solo == Some(true)));
        let mut pictures = BTreeMap::new();
        for c in &clips {
            if c.kind == ClipKind::Video
                && let Some(g) = &c.link_group
            {
                pictures.insert((g.to_string(), frame_of(c.start, fps)), c.clone());
            }
        }
        // The clip that starts at each (kind, track, frame) with a sound transition into it.
        let mut upcoming: BTreeMap<(bool, i32, i64), (Arc<Clip>, SoundTransition)> = BTreeMap::new();
        for c in &clips {
            if c.kind == ClipKind::Title {
                continue;
            }
            if let Some(s) = sound_transition(c, &pictures, fps)? {
                upcoming
                    .entry((c.kind == ClipKind::Video, c.track.signed(), frame_of(c.start, fps)))
                    .or_insert((c.clone(), s));
            }
        }
        let joins = sound_joins(&clips, &pictures, fps)?;
        let followers: std::collections::HashSet<&str> =
            joins.values().flat_map(|pieces| pieces[1..].iter().map(|c| &*c.id)).collect();
        let mut tracks: BTreeMap<TrackKey, TrackPlan> = BTreeMap::new();
        if let Some(mix) = &project.track_mix {
            for key in mix.keys() {
                if let Ok(k) = key.parse::<i32>() {
                    tracks.insert(k, TrackPlan::of(project, k)?);
                }
            }
        }
        let mut events = Vec::new();
        let mut notes = Vec::new();
        for original in &clips {
            if followers.contains(&*original.id) {
                continue;
            }
            let pieces = joins.get(&*original.id);
            let mut clip = (**original).clone();
            if let Some(pieces) = pieces {
                clip.duration = pieces.iter().fold(Time::ZERO, |t, p| t + p.duration);
                clip.fade_out = pieces.last().and_then(|p| p.fade_out);
            }
            if clip.kind == ClipKind::Title || !clip.is_enabled() {
                continue;
            }
            let Some(item) = clip.media_id.as_ref().and_then(|id| media.get(&**id)) else {
                return Err(Error::Invalid("A clip references missing media".into()));
            };
            if item.native_generator.is_some_and(|g| SILENT_GENERATORS.contains(&g)) {
                continue;
            }
            let key = clip.track.signed();
            if options.tracks.as_ref().is_some_and(|t| !t.contains(&key)) {
                continue;
            }
            if let std::collections::btree_map::Entry::Vacant(e) = tracks.entry(key) {
                e.insert(TrackPlan::of(project, key)?);
            }
            let plan = &tracks[&key];
            if muted_all || plan.mute || (solo && !plan.solo) {
                continue;
            }
            if clip.kind == ClipKind::Video && clip.embedded_audio == Some(false) {
                continue;
            }
            if item.audio_channels == Some(0) || item.still == Some(true) {
                continue;
            }
            if item.multicam.is_some() {
                // Only a subclip of a multicam item gets here (expansion replaced the rest).
                notes.push(format!("Clip {}: the sound of a subclip of a multicam clip is not mixed", clip.id));
                continue;
            }
            // A clip's pan is one setting; only a track's pan can be automated.
            if clip.keyframes.as_ref().and_then(|k| k.get("pan")).is_some_and(|k| !k.is_empty()) {
                notes
                    .push(format!("Clip {}: its pan keyframes are not played; only its pan setting is heard", clip.id));
            }
            let parts: Vec<&Clip> = match pieces {
                Some(p) => p.iter().map(|c| &**c).collect(),
                None => vec![&clip],
            };
            let mut e = event(&clip, original, &parts, item, plan, &pictures, &upcoming, fps)?;
            e.of = parts.iter().map(|c| made.get(&c.id).unwrap_or(&c.id).clone()).collect();
            events.push(Arc::new(e));
        }
        events.sort_by_key(|e| e.start);
        Ok(Plan { events, tracks, master_fx, end: project.clips.end(), frame_rate: fps, notes })
    }

    /// How long, in seconds, sound can ring on in this plan after what made it: the longest clip's
    /// tail, the longest track's after it.
    pub fn tail(&self) -> f64 {
        let clips = self.events.iter().map(|e| e.fx.tail()).fold(0.0, f64::max);
        clips + self.tracks.values().map(|t| t.fx.tail()).fold(0.0, f64::max)
    }

    /// How many seconds before a position a mix that starts there begins, at least `least`: an echo or a
    /// reverb that rings there is heard. 12 s covers all but the longest.
    pub fn preroll(&self, least: f64) -> f64 {
        least.max(self.tail().min(12.0))
    }

    /// Tracks in the order the reference sums dynamic buses: by track number.
    pub fn track_keys(&self) -> Vec<TrackKey> {
        let mut keys: Vec<TrackKey> = self.tracks.keys().copied().collect();
        keys.sort_by_key(|k| (k.unsigned_abs(), *k));
        keys
    }
}

fn sound_joins(
    clips: &[Arc<Clip>],
    pictures: &BTreeMap<(String, i64), Arc<Clip>>,
    fps: FrameRate,
) -> Result<BTreeMap<String, Vec<Arc<Clip>>>, Error> {
    let mut groups: BTreeMap<(bool, i32), Vec<Arc<Clip>>> = BTreeMap::new();
    for c in clips {
        if c.kind != ClipKind::Title
            && c.is_enabled()
            && !c.is_reverse()
            && (c.ramp().is_some() || (c.speed() - 1.0).abs() > 1e-9)
        {
            groups.entry((c.kind == ClipKind::Video, c.track.signed())).or_default().push(c.clone());
        }
    }
    let mut joins: BTreeMap<String, Vec<Arc<Clip>>> = BTreeMap::new();
    for group in groups.values_mut() {
        group.sort_by_key(|c| c.start);
        let mut chain: Option<String> = None;
        for w in group.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            let joined = a.media_id == b.media_id
                && (a.end().as_secs_f64() - b.start.as_secs_f64()).abs() < 1e-6
                && same_sound(a, b)
                && a.fade_out.is_none_or(|f| f == Time::ZERO)
                && b.fade_in.is_none_or(|f| f == Time::ZERO)
                && a.fade_clock.is_none()
                && b.fade_clock.is_none()
                && b.picture_dip.is_none()
                && !automated(a)
                && !automated(b)
                && sound_transition(b, pictures, fps)?.is_none()
                && match (ramp_pieces(&[a]), ramp_pieces(&[b])) {
                    (Some(pa), Some(pb)) => {
                        let mode = |c: &Clip| c.effects.as_ref().and_then(|e| e.speed_audio.clone());
                        let length = a.duration.as_secs_f64();
                        let next = ramp_speed(&pb, 0.0);
                        mode(a) == mode(b)
                            && (a.source_in.as_secs_f64() + ramp_source(&pa, length) - b.source_in.as_secs_f64()).abs()
                                < 1e-4
                            && (ramp_speed(&pa, length) - next).abs() <= 1e-3 * next.max(1.0)
                    }
                    (None, None) => {
                        a.speed() == b.speed()
                            && (a.source_in.as_secs_f64() + a.duration.as_secs_f64() * a.speed()
                                - b.source_in.as_secs_f64())
                            .abs()
                                < 1e-4
                    }
                    _ => false,
                };
            if joined {
                let head = chain.get_or_insert_with(|| a.id.to_string()).clone();
                let list = joins.entry(head).or_insert_with(|| vec![a.clone()]);
                list.push(b.clone());
            } else {
                chain = None;
            }
        }
    }
    Ok(joins)
}

#[allow(clippy::too_many_arguments)]
fn event(
    clip: &Clip,
    original: &Arc<Clip>,
    parts: &[&Clip],
    item: &Arc<Media>,
    plan: &TrackPlan,
    pictures: &BTreeMap<(String, i64), Arc<Clip>>,
    upcoming: &BTreeMap<(bool, i32, i64), (Arc<Clip>, SoundTransition)>,
    fps: FrameRate,
) -> Result<Event, Error> {
    let source_in = clip.source_in;
    let length = clip.duration;
    let length_s = length.as_secs_f64();
    let start = clip.start;
    let speed = number(clip.speed(), "speed", 0.1, 16.0)?;
    let reverse = clip.is_reverse();
    let ramp = if clip.ramp().is_some() { ramp_pieces(parts) } else { None };
    let sound = sound_transition(clip, pictures, fps)?;
    let before = match &sound {
        Some(s) if s.kind == Kind::Crossfade => s.before,
        _ => 0.0,
    };
    let render_length = length_s + before;
    let key = (clip.kind == ClipKind::Video, clip.track.signed(), frame_of(start + length, fps));
    let following = upcoming.get(&key).filter(|(c, _)| !Arc::ptr_eq(c, original) && c.id != clip.id);
    let (fc_origin, fc_rate, fade_length) = match &clip.fade_clock {
        Some(c) => fade_clock(c, false)?,
        None => (0.0, 1.0, length_s),
    };
    let fade_out = fade_length.min(clip.fade_out.map_or(0.0, Time::as_secs_f64));
    let mut after = 0.0;
    if let Some((next_clip, next)) = following {
        let next_duration = next.duration.min(next.before + next_clip.duration.as_secs_f64());
        if next.kind == Kind::Crossfade && fade_out == 0.0 {
            after = f64::max(0.0, next_duration - next.before);
        }
    }
    if after < 1.0 / fps.as_f64() {
        after = 0.0;
    }
    let volume_keys = clip_keys(clip, "volume", 0.0, 200.0)?;
    let volume = number(clip.volume.unwrap_or(100.0), "volume", 0.0, 200.0)?;
    let level = if volume_keys.is_empty() { volume / 100.0 } else { 1.0 };
    let outer = (if plan.volume_keys.is_empty() { plan.gain } else { 1.0 }) * plan.stage_gain;
    let mut gain = level * (if plan.volume_keys.is_empty() { plan.gain } else { 1.0 });
    gain *= plan.stage_gain;
    let gain = (gain * 1e6).round() / 1e6;
    let clip_pan = number(clip.pan.unwrap_or(0.0), "pan", -100.0, 100.0)?;
    let fx = FxSettings::from_model(clip.audio_fx.as_ref(), false)
        .map_err(|e| Error::Invalid(e.to_string().replace("audio effects", "clip audio effects")))?;
    let before_t = Time::from_secs_f64(before).unwrap_or(Time::ZERO);
    let after_t = Time::from_secs_f64(after).unwrap_or(Time::ZERO);
    let timeline0 = start - before_t;
    let offset = timeline0.as_secs_f64();
    let pan = if plan.pan_keys.is_empty() {
        Pan::Static(((clip_pan + plan.pan) / 100.0).clamp(-1.0, 1.0))
    } else {
        Pan::Automated { own: clip_pan, keys: plan.pan_keys.clone(), offset }
    };
    let mut envelope = Vec::new();
    if let Some(dip) = &clip.picture_dip {
        let (origin, rate, duration) = fade_clock(dip, false)?;
        envelope.push(Envelope::Clocked {
            power: clip.transition_match_name.as_deref() == Some("Constant Power"),
            clock: SampleClock { origin, rate },
            duration,
        });
    }
    if !volume_keys.is_empty() {
        envelope.push(Envelope::ClipKeys { keys: volume_keys, before });
    }
    if !plan.volume_keys.is_empty() {
        envelope.push(Envelope::TrackKeys { keys: plan.volume_keys.clone(), offset });
    }
    if let Some(s) = &sound {
        if let Some((origin, rate, duration)) = s.clock {
            envelope.push(Envelope::Clocked { power: s.power, clock: SampleClock { origin, rate }, duration });
        } else {
            let incoming = if s.kind == Kind::Crossfade {
                s.duration.min(render_length)
            } else {
                (s.duration - s.before).min(length_s)
            };
            if incoming > 1e-9 {
                envelope.push(Envelope::Incoming { power: s.power, incoming });
            }
        }
    }
    if let Some((next_clip, next)) = following {
        if next.kind == Kind::Crossfade {
            let (shift, next_duration) = match next.clock {
                Some((origin, _, duration)) => (origin, duration),
                None => (0.0, next.duration.min(next.before + next_clip.duration.as_secs_f64())),
            };
            envelope.push(Envelope::OutCrossfade {
                power: next.power,
                start: before + length_s - next.before - shift,
                duration: next_duration,
            });
        } else if next.before > 1e-9 {
            envelope.push(Envelope::OutDip { power: next.power, cut: before + length_s, lead: next.before });
        }
    }
    let fade_in = fade_length.min(clip.fade_in.map_or(0.0, Time::as_secs_f64));
    if fade_in > 0.0 || fade_out > 0.0 {
        if clip.fade_clock.is_some() {
            envelope.push(Envelope::FadeClock {
                clock: SampleClock { origin: fc_origin, rate: fc_rate },
                before,
                fade_in,
                fade_out,
                fade_length,
            });
        } else {
            envelope.push(Envelope::Fade { before, fade_in, fade_out, render_length });
        }
    }
    let speed_mode = match &ramp {
        Some(pieces) => {
            let mode = match clip.effects.as_ref().and_then(|e| e.speed_audio.as_deref()) {
                None | Some("pitch") => RampAudio::Pitch,
                Some("varispeed") => RampAudio::Varispeed,
                Some("mute") => RampAudio::Mute,
                Some(_) => return Err(Error::Invalid("Invalid speed ramp sound: use pitch, varispeed or mute".into())),
            };
            if reverse {
                return Err(Error::Invalid("A reversed speed ramp cannot be rendered".into()));
            }
            Speed::Ramp { pieces: pieces.clone(), origin: source_in.as_secs_f64(), before, mode }
        }
        None if (speed - 1.0).abs() > 1e-9 => Speed::Constant(speed),
        None => Speed::Normal,
    };
    let scale = |t: Time, s: f64| t.mul_f64(s).unwrap_or(Time::ZERO);
    let source = if reverse {
        source_in - scale(after_t, speed)
    } else if let Speed::Ramp { pieces, .. } = &speed_mode {
        source_in + Time::from_secs_f64(ramp_source(pieces, -before)).unwrap_or(Time::ZERO)
    } else {
        source_in - scale(before_t, speed)
    };
    if before > 0.0 && !reverse && source.as_secs_f64() < -0.01 {
        return Err(Error::Invalid("Incoming sound lacks pre-cut footage for its crossfade".into()));
    }
    let mapping = clip.channel_map.clone().unwrap_or(ChannelMap::Stereo);
    if !matches!(
        mapping,
        ChannelMap::Stereo | ChannelMap::Left | ChannelMap::Right | ChannelMap::Mono | ChannelMap::Swap
    ) {
        return Err(Error::Invalid("Invalid channel mapping: use stereo, left, right, mono, swap".into()));
    }
    let stream = match clip.audio_stream.as_ref().or(item.audio_stream.as_ref()) {
        None | Some(serde_json::Value::Null) => None,
        Some(v) => {
            Some(v.as_u64().ok_or_else(|| Error::Invalid("The selected source audio stream is unavailable".into()))?
                as usize)
        }
    };
    Ok(Event {
        clip: clip.id.clone(),
        track: plan.key,
        media: item.clone(),
        start: timeline0,
        length: before_t + length + after_t,
        source,
        nominal_speed: speed,
        speed: speed_mode,
        reverse,
        mapping,
        track_mono: plan.mono,
        fx,
        gain,
        level,
        outer,
        pan,
        envelope,
        stage_pans: plan.stage_pans.clone(),
        separate: clip.separate.as_ref().map(|s| (s.into, s.gains().collect())),
        stream,
        of: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_curve_matches_curve_value() {
        let pts: Vec<Point> = [(0.5, 100.0, false), (1.5, 20.0, true), (3.0, 160.0, false), (3.5, 160.0, false)]
            .iter()
            .map(|&(t, v, e)| Point {
                time: t,
                value: v,
                interp: None,
                in_handle: None,
                out_handle: None,
                ease: Some(e),
                extra: Default::default(),
            })
            .collect();
        for i in 0..500 {
            let t = i as f64 * 0.01;
            assert_eq!(curves::curve_value_ordered(&pts, t, 100.0), curves::curve_value(&pts, t, 100.0));
        }
    }

    #[test]
    fn stereo_panner_centre_is_unity_and_mono_is_minus_3db() {
        assert_eq!(pan_stereo(0.3, 0.2, 0.0), (0.3, 0.2));
        let (l, r) = pan_mono(1.0, 0.0);
        let g = std::f32::consts::FRAC_1_SQRT_2;
        assert!((l - g).abs() < 1e-6 && (r - g).abs() < 1e-6);
    }
}

#[cfg(test)]
mod import_tests {
    use super::*;

    pub(crate) fn import(v: serde_json::Value) -> Project {
        let options = splice_model::migrate::ImportOptions { validate: false, rate: None };
        splice_model::migrate::import_reference(&v, options).expect("imports").project
    }

    #[test]
    fn refuses_a_non_boolean_ease() {
        let p = import(serde_json::json!({"name":"x","width":32,"height":18,"fps":25,
            "media":[{"id":"t","name":"t","type":"audio","duration":10,"src":"/t.wav"}],
            "clips":[{"id":"c","type":"audio","mediaId":"t","track":-1,"start":0,"duration":1,"in":0}],
            "trackMix":{"-1":{"keyframes":{"pan":[{"time":1,"value":0,"ease":"yes"}]}}}}));
        assert!(Plan::new(&p, &PlanOptions::default()).is_err());
    }
}
