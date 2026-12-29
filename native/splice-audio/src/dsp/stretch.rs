//! Speed: the reference's own pitch-preserving stretch (`effects_engine._stretch_along`, WSOLA
//! with transient handling) and its varispeed (`_varispeed`, a windowed-sinc resampler whose
//! cutoff follows the speed), ported to run as a stream.
//!
//! Both play the source along a *place* function: output frame `n` plays the source around
//! input frame `place(n)` (non-decreasing). A constant speed `s` is `place(n) = n·s`; a ramp's
//! place is the integral of its speed curve, the same integral the picture uses
//! (`splice_model::edit::curves::ramp_source`).
//!
//! The reference renders a constant speed with FFmpeg's `atempo` and a ramp with the code ported
//! here. Splice uses the ported WSOLA for both (`atempo` is FFmpeg's, LGPL, and not the
//! reference's own algorithm); the difference is recorded in the architecture doc.
//!
//! Streaming: the reference scans the whole source span for transients before it starts. Here
//! the scan runs ahead of the output by more than any grain, head or alignment can reach, and a
//! transient's head grain is fixed once the scan has passed everything that could shorten it, so
//! the output is the same as the whole-span algorithm's (given the same input span).

use std::collections::VecDeque;

use crate::Error;
use crate::plan::{RampAudio, RampPiece, Speed, ramp_source, ramp_speed};

/// The ramp curve is read on this grid (varispeed), seconds.
pub const RAMP_AUDIO_GRID: f64 = 0.001;
/// Slower than this, a ramp's sound is silent (a freeze has no sound).
pub const RAMP_HELD_SPEED: f64 = 0.1;
pub const RAMP_GRAIN: f64 = 0.020;
pub const RAMP_SEEK: f64 = 0.0125;
pub const RAMP_MIN_GRAIN: f64 = 0.004;
pub const RAMP_LEAD: f64 = 0.001;
pub const RAMP_HEAD: f64 = 0.006;
pub const RAMP_HEAD_FADE: f64 = 0.004;
/// Seconds of its input a stretch hears before and after the place it is at: half its longest grain, the
/// search for where that fits, and what it fits it to. (Varispeed hears less.)
pub const AROUND: f64 = RAMP_GRAIN + 2.0 * RAMP_SEEK + 0.01;
pub const SINC_ZEROS: f64 = 8.0;
pub const SINC_PHASES: usize = 256;
pub const SINC_STEPS: f64 = 8.0;

/// The stretch's input: frames by index in playing order, silence outside what exists.
pub trait StretchSource {
    fn channels(&self) -> usize;
    /// Makes frames `lo..hi` readable (keeps what is already held from `lo` on).
    fn ensure(&mut self, lo: i64, hi: i64) -> Result<(), Error>;
    /// Frame `i`, channel `c` (0 outside what was ensured or what exists).
    fn frame(&self, i: i64, c: usize) -> f32;
    /// Frames before `at` are no longer needed.
    fn release(&mut self, _at: i64) {}
}

/// Python's `round` on a float: nearest, ties to even.
fn py_round(x: f64) -> f64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 { 2.0 * (x / 2.0).round() } else { r }
}

/// Where the source is read along the output.
#[derive(Debug, Clone)]
enum Place {
    Constant(f64),
    Ramp {
        pieces: Vec<RampPiece>,
        origin: f64,
        before: f64,
        base: f64,
        rate: f64,
    },
    /// `c0 + c1·n + c2·n²` (tools and tests).
    Poly([f64; 3]),
}

impl Place {
    fn at(&self, n: f64) -> f64 {
        match self {
            Place::Constant(s) => n * s,
            Place::Ramp { pieces, origin, before, base, rate } => {
                (origin + ramp_source(pieces, n / rate - before) - base) * rate
            }
            Place::Poly([a, b, c]) => a + b * n + c * n * n,
        }
    }

    fn speed(&self, n: f64) -> f64 {
        match self {
            Place::Constant(s) => *s,
            Place::Ramp { pieces, before, rate, .. } => ramp_speed(pieces, n / rate - before),
            Place::Poly([_, b, c]) => b + 2.0 * c * n,
        }
    }
}

/// Plays an event's input at its speed.
pub struct Stretcher {
    place: Place,
    kind: Kind,
}

enum Kind {
    Silent,
    Vari(Varispeed),
    Wsola(Box<Wsola>),
}

impl Stretcher {
    /// For an event of `speed`; `k0` is the event-local sample output starts at (a restart
    /// mid-event begins its stretch there, reading the source from `place(k0)` on);
    /// `source_sample` is the event's input 0 as a media sample (the ramp's base).
    pub fn new(speed: &Speed, count: i64, rate: u32, channels: usize, k0: i64, source_sample: i64) -> Stretcher {
        let r = rate as f64;
        let (place, kind) = match speed {
            Speed::Normal => (Place::Constant(1.0), Kind::Silent),
            Speed::Constant(s) => (Place::Constant(*s), Kind::Wsola(Box::new(Wsola::new(rate, channels, k0, count)))),
            Speed::Ramp { pieces, origin, before, mode } => {
                let base = source_sample as f64 / r;
                let place = Place::Ramp { pieces: pieces.clone(), origin: *origin, before: *before, base, rate: r };
                let kind = match mode {
                    RampAudio::Mute => Kind::Silent,
                    RampAudio::Varispeed => Kind::Vari(Varispeed::new(rate)),
                    RampAudio::Pitch => Kind::Wsola(Box::new(Wsola::new(rate, channels, k0, count))),
                };
                (place, kind)
            }
        };
        Stretcher { place, kind }
    }

    /// A stretcher along `place(n) = c[0] + c[1]·n + c[2]·n²` source frames for output frame `n`
    /// (non-decreasing over `0..count`), pitch kept (`varispeed` false) or not: the algorithms
    /// alone, for tools and tests.
    pub fn polynomial(c: [f64; 3], varispeed: bool, count: i64, rate: u32, channels: usize) -> Stretcher {
        let kind = if varispeed {
            Kind::Vari(Varispeed::new(rate))
        } else {
            Kind::Wsola(Box::new(Wsola::new(rate, channels, 0, count)))
        };
        Stretcher { place: Place::Poly(c), kind }
    }

    /// Output frames `k0..k0 + m` into `l` (and `r` for stereo). Calls must follow on.
    pub fn produce(
        &mut self,
        src: &mut dyn StretchSource,
        k0: i64,
        m: usize,
        l: &mut [f32],
        r: &mut [f32],
    ) -> Result<(), Error> {
        match &mut self.kind {
            Kind::Silent => {
                l.fill(0.0);
                r.fill(0.0);
                Ok(())
            }
            Kind::Vari(v) => v.produce(&self.place, src, k0, m, l, r),
            Kind::Wsola(w) => w.produce(&self.place, src, k0, m, l, r),
        }
    }
}

// ------------------------------------------------------------------------------- varispeed

#[derive(Clone)]
pub(super) struct SincTable {
    pub(super) half: i64,
    /// `SINC_PHASES` kernels of `2·half` taps, as `f32` (the reference stores them so).
    pub(super) kernels: Vec<Vec<f32>>,
}

pub(super) fn sinc_table(step: u32) -> SincTable {
    let cutoff = 0.95 / 2f64.powf(step as f64 / SINC_STEPS);
    let half = (SINC_ZEROS / cutoff).ceil() as i64;
    let mut kernels = Vec::with_capacity(SINC_PHASES);
    for phase in 0..SINC_PHASES {
        let fraction = phase as f64 / SINC_PHASES as f64;
        let mut taps = Vec::with_capacity(2 * half as usize);
        for j in (-half + 1)..=half {
            let x = j as f64 - fraction;
            let pi = std::f64::consts::PI;
            let window = if x.abs() < half as f64 {
                0.42 + 0.5 * (pi * x / half as f64).cos() + 0.08 * (2.0 * pi * x / half as f64).cos()
            } else {
                0.0
            };
            let s = if x != 0.0 { (pi * cutoff * x).sin() / (pi * cutoff * x) } else { 1.0 };
            taps.push(cutoff * s * window);
        }
        let total: f64 = taps.iter().sum();
        kernels.push(taps.iter().map(|t| (t / total) as f32).collect());
    }
    SincTable { half, kernels }
}

struct Varispeed {
    step: i64,
    tables: Vec<Option<SincTable>>,
}

impl Varispeed {
    fn new(rate: u32) -> Varispeed {
        Varispeed { step: ((RAMP_AUDIO_GRID * rate as f64).round() as i64).max(1), tables: Vec::new() }
    }

    fn produce(
        &mut self,
        place: &Place,
        src: &mut dyn StretchSource,
        k0: i64,
        m: usize,
        l: &mut [f32],
        r: &mut [f32],
    ) -> Result<(), Error> {
        let ch = src.channels();
        let step = self.step;
        let mut n = k0;
        let end = k0 + m as i64;
        while n < end {
            let g = n.div_euclid(step) * step;
            let (a, b) = (place.at(g as f64), place.at((g + step) as f64));
            let gate = f64::min(1.0, place.speed(g as f64).abs() / 0.05);
            let rise = (b - a).abs() / step as f64;
            let octave = if rise > 1.0 { SINC_STEPS * rise.log2() } else { 0.0 };
            let index = f64::max(0.0, (octave - 1e-9).ceil()) as usize;
            if self.tables.len() <= index {
                self.tables.resize_with(index + 1, || None);
            }
            let table = self.tables[index].get_or_insert_with(|| sinc_table(index as u32));
            let half = table.half;
            src.ensure(a.min(b) as i64 - half - 2, a.max(b) as i64 + half + 2)?;
            let stop = end.min(g + step);
            while n < stop {
                let p = a + (b - a) * (n - g) as f64 / step as f64;
                let mut base = p.floor() as i64;
                let mut phase = ((p - base as f64) * SINC_PHASES as f64) as usize;
                if phase >= SINC_PHASES {
                    base += 1;
                    phase = 0;
                }
                let taps = &table.kernels[phase];
                let i = (n - k0) as usize;
                for c in 0..ch {
                    let mut sum = 0.0f64;
                    for (t, tap) in taps.iter().enumerate() {
                        sum += *tap as f64 * src.frame(base - half + 1 + t as i64, c) as f64;
                    }
                    let v = if gate != 0.0 { (sum * gate) as f32 } else { 0.0 };
                    if c == 0 { l[i] = v } else { r[i] = v }
                }
                n += 1;
            }
            src.release(a.min(b) as i64 - half - 2);
        }
        Ok(())
    }
}

// ------------------------------------------------------------------------------- WSOLA

fn hann(length: usize) -> Vec<f64> {
    (0..length).map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * (i as f64 + 0.5) / length as f64).cos()).collect()
}

/// Overlap-add of grains (`_Accumulator`): stretched grains normalised by their summed windows,
/// transient (head) grains kept apart and ducking them.
struct Accumulator {
    channels: usize,
    base: i64,
    /// [grains, heads] × per channel, frames from `base`.
    out: [Vec<VecDeque<f64>>; 2],
    weight: [VecDeque<f64>; 2],
}

impl Accumulator {
    fn new(channels: usize, base: i64) -> Accumulator {
        Accumulator {
            channels,
            base,
            out: [vec![VecDeque::new(); channels], vec![VecDeque::new(); channels]],
            weight: [VecDeque::new(), VecDeque::new()],
        }
    }

    fn grow(&mut self, k: usize, len: usize) {
        if self.weight[k].len() < len {
            self.weight[k].resize(len, 0.0);
            for c in self.out[k].iter_mut() {
                c.resize(len, 0.0);
            }
        }
    }

    /// Adds `frames(i, c)` × `window` at output frame `origin` (frames `None`: silence).
    fn add(&mut self, origin: i64, src: Option<(&dyn StretchSource, i64)>, window: &[f64], head: bool, count: i64) {
        let length = window.len() as i64;
        let first = origin.max(self.base).max(0);
        let last = (origin + length).min(count);
        if last <= first {
            return;
        }
        let k = head as usize;
        let at = (first - self.base) as usize;
        let len = (last - first) as usize;
        self.grow(k, at + len);
        for i in 0..len {
            let w = window[(first - origin) as usize + i];
            self.weight[k][at + i] += w;
        }
        if let Some((src, start)) = src {
            for c in 0..self.channels {
                let out = &mut self.out[k][c];
                for i in 0..len {
                    let w = window[(first - origin) as usize + i];
                    let x = src.frame(start + (first - origin) + i as i64, c) as f64;
                    out[at + i] += x * w;
                }
            }
        }
    }

    /// Finishes output frames before `upto` into `ready` (per channel).
    fn finish(&mut self, upto: i64, ready: &mut [VecDeque<f32>]) {
        if upto <= self.base {
            return;
        }
        let done = (upto - self.base) as usize;
        self.grow(0, done);
        self.grow(1, done);
        for i in 0..done {
            let g = self.weight[0][i];
            let h = self.weight[1][i];
            let own = if g > 1e-3 { (1.0 - h.min(1.0)) / g } else { 0.0 };
            let lent = if h > 1e-9 { h.min(1.0) / h } else { 0.0 };
            for (c, r) in ready.iter_mut().enumerate().take(self.channels) {
                r.push_back((self.out[0][c][i] * own + self.out[1][c][i] * lent) as f32);
            }
        }
        for k in 0..2 {
            self.weight[k].drain(..done);
            for c in self.out[k].iter_mut() {
                c.drain(..done);
            }
        }
        self.base = upto;
    }
}

#[derive(Clone, Copy)]
struct Head {
    when: i64,
    onset: i64,
    after: i64,
    tail: i64,
}

/// The streaming WSOLA.
struct Wsola {
    hop: i64,
    reach: i64,
    minimum: i64,
    lead: i64,
    head: i64,
    fade: i64,
    block: i64,
    channels: usize,
    /// Every transient found so far, and how far the scan has read.
    transients: Vec<i64>,
    floors: Vec<i64>,
    scanned: i64,
    history: Vec<f64>,
    /// Transients turned into marks so far, and the head grains made of them.
    marked: usize,
    pending_mark: Option<(f64, i64, usize)>,
    heads: Vec<Head>,
    next_head: usize,
    previous: Option<(i64, i64, i64)>,
    handover: Option<(i64, i64, i64, i64)>,
    n: i64,
    acc: Accumulator,
    ready: Vec<VecDeque<f32>>,
    /// Output frame of `ready`'s first frame.
    ready_at: i64,
    windows: std::collections::HashMap<usize, Vec<f64>>,
    /// The event's last output frame (`count - 1`): `place` is read within `0..=last`.
    last: f64,
    /// Constant speed: input 0 is the event's source; no transients before the restart point.
    first_place: f64,
}

impl Wsola {
    fn new(rate: u32, channels: usize, k0: i64, count: i64) -> Wsola {
        let r = rate as f64;
        let round = |s: f64| py_round(s * r) as i64;
        Wsola {
            hop: round(RAMP_GRAIN).max(32),
            reach: round(RAMP_SEEK),
            minimum: round(RAMP_MIN_GRAIN).max(16) & !1,
            lead: round(RAMP_LEAD),
            head: round(RAMP_HEAD),
            fade: round(RAMP_HEAD_FADE),
            block: (rate as i64 / 1000).max(1),
            channels,
            transients: Vec::new(),
            floors: Vec::new(),
            scanned: 0,
            history: Vec::new(),
            marked: 0,
            pending_mark: None,
            heads: Vec::new(),
            next_head: 0,
            previous: None,
            handover: None,
            n: k0,
            acc: Accumulator::new(channels, k0),
            ready: vec![VecDeque::new(); channels],
            ready_at: k0,
            windows: Default::default(),
            last: (count - 1).max(0) as f64,
            first_place: f64::NAN,
        }
    }

    fn mono(src: &dyn StretchSource, i: i64, ch: usize) -> f32 {
        if ch == 1 {
            src.frame(i, 0)
        } else {
            let sum: f64 = (0..ch).map(|c| src.frame(i, c) as f64).sum();
            (sum * (1.0 / ch as f64)) as f32
        }
    }

    /// Scans for transients up to input frame `to` (`_transients`, incrementally).
    fn scan(&mut self, src: &mut dyn StretchSource, to: i64) -> Result<(), Error> {
        let block = self.block;
        let start = self.scanned;
        if to <= start {
            return Ok(());
        }
        let to = start + (to - start + block - 1) / block * block;
        src.ensure(start, to)?;
        let ch = self.channels;
        let mut first = start;
        while first < to {
            let level = (first..first + block).map(|i| Self::mono(src, i, ch).abs() as f64).fold(0.0, f64::max);
            let back: &[f64] = if self.history.len() >= 3 {
                let h = &self.history;
                let lo = h.len().saturating_sub(20);
                &h[lo..h.len() - 2]
            } else {
                &[]
            };
            let mean = if back.is_empty() { 0.0 } else { back.iter().sum::<f64>() / back.len() as f64 };
            let recent = self.transients.last().is_some_and(|&t| t >= first - 10 * block);
            if level > 4.0 * mean + 0.01 && !recent {
                let onset = (first..first + block)
                    .find(|&i| (Self::mono(src, i, ch).abs() as f64) >= level / 2.0)
                    .unwrap_or(first);
                self.transients.push(onset);
                self.floors.push(onset + self.head + self.fade / 2);
            }
            self.history.push(level);
            if self.history.len() > 40 {
                self.history.drain(..20);
            }
            first += block;
        }
        self.scanned = to;
        Ok(())
    }

    fn landing(place: &Place, target: f64, last: f64) -> f64 {
        let (mut low, mut high) = (0.0f64, last);
        for _ in 0..48 {
            let middle = (low + high) / 2.0;
            if place.at(middle.clamp(0.0, last)) < target {
                low = middle;
            } else {
                high = middle;
            }
        }
        high
    }

    /// Turns transients into head grains as far as the scan allows.
    fn make_heads(&mut self, place: &Place) {
        let reach = self.head + self.fade + self.lead;
        while self.marked < self.transients.len() {
            let k = self.marked;
            let onset = self.transients[k];
            if (onset as f64) < self.first_place {
                self.marked += 1;
                continue;
            }
            // Head k can be fixed once whatever follows it is known: the next transient, or a
            // scan far enough past it that nothing later can shorten it.
            let next = self.transients.get(k + 1).copied();
            let horizon = self.scanned;
            let can = match next {
                Some(_) => true,
                None => {
                    horizon - onset > reach
                        && Self::landing(place, horizon as f64, self.last)
                            - Self::landing(place, onset as f64, self.last)
                            > reach as f64
                }
            };
            if !can {
                return;
            }
            let when = Self::landing(place, onset as f64, self.last);
            self.marked += 1;
            // The reference walks marks in order with the next mark's landing; keep one back.
            if let Some((pw, pon, pk)) = self.pending_mark.take() {
                self.finalize_head(place, pw, pon, pk, Some(when));
            }
            self.pending_mark = Some((when, onset, k));
        }
        // The last mark needs the next one's landing, or a scan far enough to know there is none.
        if let Some((pw, pon, pk)) = self.pending_mark
            && pk + 1 >= self.transients.len()
            && self.scanned - pon > reach
            && Self::landing(place, self.scanned as f64, self.last) - pw > reach as f64
        {
            self.pending_mark = None;
            self.finalize_head(place, pw, pon, pk, None);
        }
    }

    fn finalize_head(&mut self, place: &Place, when: f64, onset: i64, k: usize, next_when: Option<f64>) {
        let playing = place.speed((when as i64) as f64) >= RAMP_HELD_SPEED;
        if !playing {
            return;
        }
        let mut after = self.head + self.fade;
        if let Some(nw) = next_when {
            after = after.min((nw - when) as i64 - self.lead);
        }
        if let Some(&t) = self.transients.get(k + 1) {
            after = after.min(t - self.lead - onset);
        }
        if after < 2 {
            return;
        }
        let tail = self.fade.min(after / 2);
        self.heads.push(Head { when: py_round(when) as i64, onset, after, tail });
        self.floors[k] = onset + after - tail / 2;
    }

    fn window(&mut self, length: usize) -> Vec<f64> {
        self.windows.entry(length).or_insert_with(|| hann(length)).clone()
    }

    fn score(src: &dyn StretchSource, ch: usize, start: i64, target: &[f64], step: i64) -> Option<f64> {
        let n = target.len() as i64;
        if start < 0 {
            return None;
        }
        let mut dot = 0.0;
        let mut energy = 0.0;
        for (i, t) in target.iter().enumerate() {
            let v = Self::mono(src, start + i as i64 * step, ch) as f64;
            dot += t * v;
            energy += v * v;
        }
        let _ = n;
        Some(dot / (energy + 1e-12).sqrt())
    }

    #[allow(clippy::too_many_arguments)]
    fn align(&self, src: &dyn StretchSource, start: i64, natural: i64, span: i64, low: i64, high: i64) -> i64 {
        let ch = self.channels;
        if natural < 0 {
            return start;
        }
        let coarse: Vec<f64> = (0..span).step_by(8).map(|i| Self::mono(src, natural + i, ch) as f64).collect();
        if coarse.iter().map(|v| v * v).sum::<f64>() <= 1e-9 {
            return start;
        }
        let reach = self.reach;
        let mut best = Self::score(src, ch, start, &coarse, 8);
        let mut shift = 0i64;
        let mut d = (-reach).max(low - start);
        let top = reach.min(high - start);
        while d <= top {
            let value = Self::score(src, ch, start + d, &coarse, 8);
            if let Some(v) = value
                && (best.is_none_or(|b| v > b + 1e-6) || (best.is_some_and(|b| v > b - 1e-6) && d.abs() < shift.abs()))
            {
                best = Some(v);
                shift = d;
            }
            d += 4;
        }
        if shift != 0 {
            let fine: Vec<f64> = (0..span).map(|i| Self::mono(src, natural + i, ch) as f64).collect();
            let mut best = Self::score(src, ch, start + shift, &fine, 1);
            let mut d = (shift - 2).max(low - start);
            let top = (shift + 2).min(high - start);
            while d <= top {
                let value = Self::score(src, ch, start + d, &fine, 1);
                if let (Some(v), Some(b)) = (value, best)
                    && v > b + 1e-6
                {
                    best = Some(v);
                    shift = d;
                }
                d += 1;
            }
        }
        start + shift
    }

    /// One grain at output `n` (the reference's loop body).
    fn grain(&mut self, place: &Place, src: &mut dyn StretchSource) -> Result<(), Error> {
        let n = self.n;
        let hop = self.hop;
        let lead = self.lead;
        // Head grains that start before this grain's reach.
        while self.next_head < self.heads.len() && self.heads[self.next_head].when - lead < n + hop {
            let h = self.heads[self.next_head];
            let length = (lead + h.after) as usize;
            let mut window = vec![1.0f64; length];
            for (i, w) in window.iter_mut().enumerate().take(lead as usize) {
                *w = 0.5 - 0.5 * (std::f64::consts::PI * (i as f64 + 0.5) / lead as f64).cos();
            }
            let tail = h.tail as usize;
            for i in 0..tail {
                window[length - tail + i] = 0.5 + 0.5 * (std::f64::consts::PI * (i as f64 + 0.5) / tail as f64).cos();
            }
            src.ensure(h.onset - lead, h.onset - lead + length as i64)?;
            self.acc.add(h.when - lead, Some((&*src, h.onset - lead)), &window, true, i64::MAX);
            self.handover = Some((h.when - lead, h.onset - lead, length as i64, h.when));
            self.next_head += 1;
        }
        let centre = place.at((n.max(0) as f64).min(self.last));
        let k = self.transients.partition_point(|&t| (t as f64) <= centre);
        let floor = if k > 0 { Some(self.floors[k - 1]) } else { None };
        let ceiling = self.transients.get(k).map(|t| t - lead);
        let mut length = 2 * hop;
        if let Some(f) = floor {
            length = length.min((2.0 * (centre - f as f64)) as i64);
        }
        if let Some(c) = ceiling {
            length = length.min((2.0 * (c as f64 - centre)) as i64);
        }
        let length = length.max(self.minimum) & !1;
        let origin = n - length / 2;
        let playing = place.speed((n.max(0) as f64).min(self.last)) >= RAMP_HELD_SPEED;
        let window = self.window(length as usize);
        if !playing {
            self.acc.add(origin, None, &window, false, i64::MAX);
            self.previous = None;
            self.handover = None;
        } else {
            let low = floor.unwrap_or(-1_000_000_000_000);
            let high = ceiling.map_or(1_000_000_000_000, |c| c - length).max(low);
            let mut start = (py_round(centre) as i64 - length / 2).max(low).min(high);
            if let Some(h) = self.handover
                && n >= h.3
            {
                self.previous = Some((h.0, h.1, h.2));
                self.handover = None;
            }
            if let Some(p) = self.previous {
                let overlap = p.0 + p.2 - origin;
                let span = (length / 2).min(overlap).min(480);
                if span >= 16 {
                    let natural = p.1 + (origin - p.0);
                    src.ensure(
                        (start - self.reach).min(natural).min(start + (-self.reach).max(low - start)),
                        (start + length + self.reach).max(natural + span) + 8 * span,
                    )?;
                    start = self.align(&*src, start, natural, span, low, high);
                }
            }
            src.ensure(start - self.reach, start + length + self.reach)?;
            self.acc.add(origin, Some((&*src, start)), &window, false, i64::MAX);
            self.previous = Some((origin, start, length));
        }
        self.n += (length / 2).max(1);
        Ok(())
    }

    /// The earliest source frame anything still to come can read: the next grains (around the
    /// curve, minus the alignment search), the last grain played (the next one aligns to its
    /// continuation), head grains not yet added and the transient not yet turned into one.
    fn earliest_needed(&self, place: &Place) -> i64 {
        let reach = self.reach + 2 * self.hop + 16;
        // `as` saturates a huge place; the subtraction below saturates too.
        let mut low = place.at(self.n.max(0) as f64) as i64;
        low = low.saturating_sub(reach);
        if let Some((_, start, _)) = self.previous {
            low = low.min(start.saturating_sub(self.reach + 16));
        }
        if let Some((_, start, _, _)) = self.handover {
            low = low.min(start.saturating_sub(self.reach + 16));
        }
        if let Some(h) = self.heads.get(self.next_head) {
            low = low.min(h.onset - self.lead);
        }
        if let Some((_, onset, _)) = self.pending_mark {
            low = low.min(onset - self.lead);
        }
        if let Some(&t) = self.transients.get(self.marked) {
            low = low.min(t - self.lead);
        }
        low
    }

    /// Forgets transients and head grains that nothing to come can use: everything before the
    /// one that sets the current grain's floor, and before the transient being marked.
    fn retire(&mut self, place: &Place) {
        self.heads.drain(..self.next_head);
        self.next_head = 0;
        let centre = place.at((self.n.max(0) as f64).min(self.last));
        let k = self.transients.partition_point(|&t| (t as f64) <= centre);
        let pending = self.pending_mark.map_or(self.marked, |(_, _, pk)| pk);
        let d = k.saturating_sub(1).min(pending).min(self.marked);
        if d > 0 {
            self.transients.drain(..d);
            self.floors.drain(..d);
            self.marked -= d;
            if let Some((_, _, pk)) = &mut self.pending_mark {
                *pk -= d;
            }
        }
    }

    /// Source frames and transients held now (for tests of memory use).
    #[cfg(test)]
    fn held(&self) -> (usize, usize) {
        (self.transients.len(), self.heads.len())
    }

    fn produce(
        &mut self,
        place: &Place,
        src: &mut dyn StretchSource,
        k0: i64,
        m: usize,
        l: &mut [f32],
        r: &mut [f32],
    ) -> Result<(), Error> {
        if self.first_place.is_nan() {
            // The scan starts 50 ms before the first place, as the reference reads its source
            // span with a 50 ms margin: onsets found in the margin (the scan has no history
            // there) are before the first place and play no head grain.
            self.first_place = place.at(k0 as f64);
            let margin = py_round(0.05 * self.block as f64 * 1000.0) as i64;
            self.scanned = self.first_place.floor() as i64 - margin;
        }
        let want = k0 + m as i64;
        let margin = 2 * self.hop + self.lead + self.head + self.fade;
        while self.ready_at + (self.ready[0].len() as i64) < want {
            let ahead = place.at((self.n + 4 * self.hop + margin) as f64) as i64 + 2 * margin + 4 * self.reach;
            self.scan(src, ahead)?;
            self.make_heads(place);
            self.grain(place, src)?;
            self.acc.finish(self.n - margin, &mut self.ready);
            src.release(self.earliest_needed(place));
            self.retire(place);
        }
        // Drop anything before k0 (a restart's first block), then hand out m frames.
        while self.ready_at < k0 {
            for c in self.ready.iter_mut() {
                c.pop_front();
            }
            self.ready_at += 1;
        }
        for i in 0..m {
            l[i] = self.ready[0].pop_front().unwrap_or(0.0);
            if self.channels > 1 {
                r[i] = self.ready[1].pop_front().unwrap_or(0.0);
            }
        }
        self.ready_at += m as i64;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tone {
        freq: f64,
        rate: f64,
    }
    impl StretchSource for Tone {
        fn channels(&self) -> usize {
            1
        }
        fn ensure(&mut self, _lo: i64, _hi: i64) -> Result<(), Error> {
            Ok(())
        }
        fn frame(&self, i: i64, _c: usize) -> f32 {
            if i < 0 {
                0.0
            } else {
                (0.25 * (2.0 * std::f64::consts::PI * self.freq * i as f64 / self.rate).sin()) as f32
            }
        }
    }

    fn level(x: &[f32], freq: f64, rate: f64) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (k, v) in x.iter().enumerate() {
            let a = 2.0 * std::f64::consts::PI * freq * k as f64 / rate;
            re += *v as f64 * a.cos();
            im -= *v as f64 * a.sin();
        }
        2.0 * (re * re + im * im).sqrt() / x.len() as f64
    }

    #[test]
    fn constant_speed_keeps_pitch_and_level() {
        for speed in [0.5, 0.75, 1.5, 2.0] {
            let mut src = Tone { freq: 440.0, rate: 48000.0 };
            let mut st = Stretcher::new(&Speed::Constant(speed), 48000, 48000, 1, 0, 0);
            let mut out = vec![0f32; 48000];
            let mut dummy = vec![0f32; 48000];
            for b in 0..48 {
                let (l, r) = (&mut out[b * 1000..(b + 1) * 1000], &mut dummy[b * 1000..(b + 1) * 1000]);
                st.produce(&mut src, b as i64 * 1000, 1000, l, r).unwrap();
            }
            let lv = level(&out[4800..43200], 440.0, 48000.0);
            assert!((lv - 0.25).abs() < 0.012, "speed {speed}: level {lv}");
        }
    }

    /// A sustained tone after silence (one onset at its start), tracking how much source the
    /// stretch holds: the frames between the release point and the furthest ensured frame.
    struct Held {
        lo: i64,
        hi: i64,
        most: i64,
    }
    impl StretchSource for Held {
        fn channels(&self) -> usize {
            2
        }
        fn ensure(&mut self, lo: i64, hi: i64) -> Result<(), Error> {
            if self.lo == i64::MIN {
                self.lo = lo;
            }
            self.hi = self.hi.max(hi);
            self.most = self.most.max(self.hi - self.lo);
            Ok(())
        }
        fn frame(&self, i: i64, _c: usize) -> f32 {
            if i < 4800 { 0.0 } else { (0.3 * (2.0 * std::f64::consts::PI * 220.0 * i as f64 / 48000.0).sin()) as f32 }
        }
        fn release(&mut self, at: i64) {
            self.lo = self.lo.max(at);
        }
    }

    #[test]
    fn sustained_pitch_kept_playback_holds_a_bounded_window_of_source() {
        // 60 s of output at 2× (two minutes of source), as the review's memory probe ran.
        let count = 60 * 48000;
        let mut st = Stretcher::new(&Speed::Constant(2.0), count, 48000, 2, 0, 0);
        let mut src = Held { lo: i64::MIN, hi: 0, most: 0 };
        let (mut l, mut r) = (vec![0f32; 4800], vec![0f32; 4800]);
        let mut early = 0;
        for b in 0..(count / 4800) {
            st.produce(&mut src, b * 4800, 4800, &mut l, &mut r).unwrap();
            if b == 50 {
                early = src.most;
            }
        }
        // Under a second of source at any time, and no growth after the first five seconds.
        assert!(src.most < 48000, "held {} frames", src.most);
        assert!(src.most <= early + 4800, "grew from {early} to {}", src.most);
        if let Kind::Wsola(w) = &st.kind {
            let (transients, heads) = w.held();
            assert!(transients <= 2 && heads <= 1, "{transients} transients, {heads} heads kept");
        }
    }

    #[test]
    fn varispeed_shifts_pitch() {
        let points = vec![splice_model::edit::curves::Point {
            time: 0.0,
            value: 200.0,
            interp: None,
            in_handle: None,
            out_handle: None,
            ease: None,
            extra: Default::default(),
        }];
        let mut src = Tone { freq: 440.0, rate: 48000.0 };
        let pieces = vec![RampPiece { start: 0.0, offset: 0.0, points }];
        let speed = Speed::Ramp { pieces, origin: 0.0, before: 0.0, mode: RampAudio::Varispeed };
        let mut st = Stretcher::new(&speed, 24000, 48000, 1, 0, 0);
        let mut out = vec![0f32; 24000];
        let mut dummy = vec![0f32; 24000];
        st.produce(&mut src, 0, 24000, &mut out, &mut dummy).unwrap();
        assert!(level(&out[2400..], 880.0, 48000.0) > 0.24);
    }
}
