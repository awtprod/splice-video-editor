//! The mix: output samples for any range, block by block.
//!
//! Signal flow (the reference's, `render_movie._audio_events` and `_program_bus`):
//!
//! ```text
//! event:  source (at the output rate) → reverse → channels (mono, stereo, channel map, mono
//!         track) → speed (WSOLA or varispeed) → clip effects → level × envelope → pan →
//!         nested output-stage pans
//! track:  Σ events → track effects (on the track's sum) → 5.1 route
//! master: Σ tracks → master EQ and compressor → 5.1 fold-down → output layout
//! ```
//!
//! Reading is sequential: a block that follows the previous one continues every state (effects,
//! stretch, decoder). Any other position resets and pre-rolls: the mix is run silently from
//! `options.preroll` before the position, so effects and stretches have settled; an event that
//! started before the pre-roll starts its stateful processing at the pre-roll point (offline
//! export from the start is exact; see the crate README for what a seek changes).

use std::collections::BTreeMap;
use std::sync::Arc;

use splice_model::schema::ChannelMap;

use crate::dsp::fx::FxChain;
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
        })
    }

    fn hi(&self) -> i64 {
        self.lo + self.buf[0].len() as i64
    }

    /// Converts one source frame to the event's channels.
    #[inline]
    fn convert(&self, frame: &[f32]) -> (f32, f32) {
        if self.fold.mono {
            return (frame[0], frame[0]);
        }
        let (l, r) = self.fold.apply(frame);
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
        for i in 0..n {
            let src = if self.reverse { n - 1 - i } else { i };
            let (l, r) = self.convert(&raw[src * ch..src * ch + ch]);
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
    end: i64,
    span: Option<SpanReader>,
    stretch: Option<Stretcher>,
    fx: Option<FxChain>,
    /// Event-local sample the processing state is at.
    next_k: i64,
    /// Planar event signal for the current block.
    sig: [Vec<f32>; 2],
}

struct TrackBus {
    route: Route,
    fx: FxChain,
    buf: [Vec<f32>; 2],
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
}

impl Mixer {
    /// A mixer of `plan` reading sources from `provider` (nested sequences are mixed from their
    /// own projects, see [`crate::source::WithNested`]).
    pub fn new(plan: Arc<Plan>, provider: Arc<dyn SourceProvider>, opts: MixerOptions) -> Mixer {
        let provider: Arc<dyn SourceProvider> = Arc::new(crate::source::WithNested::new(provider, opts.strict));
        let mix_layout = opts.mix_layout();
        let rate = opts.rate;
        let mut order: Vec<(i64, i64, usize)> =
            plan.events.iter().enumerate().map(|(i, e)| (e.first_sample(rate), e.end_sample(rate), i)).collect();
        order.sort();
        let mut tracks = BTreeMap::new();
        for key in plan.track_keys() {
            let t = &plan.tracks[&key];
            tracks.insert(
                key,
                TrackBus {
                    route: t.route,
                    fx: FxChain::new(t.fx.clone(), rate, 2, BLOCK),
                    buf: [vec![0.0; BLOCK], vec![0.0; BLOCK]],
                    peak: 0.0,
                    trim: (1.0, 1.0),
                    applied: (1.0, 1.0),
                },
            );
        }
        let master_settings = match opts.master {
            Master::Full => plan.master_fx.clone(),
            Master::EqOnly => crate::dsp::fx::FxSettings { eq: plan.master_fx.eq.clone(), ..Default::default() },
            Master::Off => Default::default(),
        };
        let stateless = master_settings.is_empty()
            && plan.events.iter().all(|e| !e.is_stateful())
            && plan.tracks.values().all(|t| t.fx.is_empty());
        let master = FxChain::new(master_settings, rate, mix_layout.channels(), BLOCK);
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
            opts,
        }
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
        // `order` is sorted by first sample: skip the leading events that end before `at`
        // (later ones that do are skipped as they come up).
        self.cursor = 0;
        while self.cursor < self.order.len() && self.order[self.cursor].0 < at && self.order[self.cursor].1 <= at {
            self.cursor += 1;
        }
        let rate = self.opts.rate;
        for t in self.tracks.values_mut() {
            t.fx = FxChain::new(t.fx.settings().clone(), rate, 2, BLOCK);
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
        if start != self.next {
            // The pre-roll rebuilds effect and stretch state; without any there is none to build.
            let pre = if self.stateless { 0 } else { (self.opts.preroll as i64).min(start.max(0)) };
            self.reset(start - pre);
            let mut scratch = vec![vec![0.0f32; BLOCK]; self.output_layout().channels()];
            let mut at = start - pre;
            while at < start {
                let n = ((start - at) as usize).min(BLOCK);
                self.block(at, &mut scratch, 0, n)?;
                at += n as i64;
            }
        }
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(BLOCK);
            self.block(start + done as i64, out, done, n)?;
            done += n;
        }
        Ok(())
    }

    fn activate(&mut self, i: usize, first: i64, end: i64) {
        let ev = self.plan.events[i].clone();
        self.active.push(Active {
            ev,
            first,
            end,
            span: None,
            stretch: None,
            fx: None,
            next_k: i64::MIN,
            sig: [vec![0.0; BLOCK], vec![0.0; BLOCK]],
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
            t.buf[0][..n].fill(0.0);
            t.buf[1][..n].fill(0.0);
        }
        let provider = self.provider.clone();
        let mut warnings = Vec::new();
        for a in self.active.iter_mut() {
            if a.first >= e || a.end <= s {
                continue;
            }
            let k0 = (s.max(a.first) - a.first) as usize;
            let k1 = (e.min(a.end) - a.first) as usize;
            let off = (s.max(a.first) - s) as usize;
            let m = k1 - k0;
            match produce(a, &*provider, rate, k0 as i64, m) {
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
            let Some(bus) = self.tracks.get_mut(&a.ev.track) else { continue };
            mix_event(a, k0 as i64, m, rate as f64, &mut bus.buf, off);
        }
        self.warnings.extend(warnings);
        self.active.retain(|a| a.end > e);
        // Tracks → program.
        let pch = self.mix_layout.channels();
        for c in self.program.iter_mut() {
            c[..n].fill(0.0);
        }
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
            {
                let [l, r] = &mut bus.buf;
                let mut chans: [&mut [f32]; 2] = [&mut l[..n], &mut r[..n]];
                // A track's effects run on its sum (silence included: a compressor releases).
                bus.fx.process(&mut chans, n);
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
            self.master.process(&mut chans, n);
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
        self.next = e;
        Ok(())
    }
}

/// Produces `m` frames of the event's processed signal (before level, envelope and pan) from
/// event-local sample `k0` into `a.sig`. `Ok(false)`: silent (no source sound).
fn produce(a: &mut Active, provider: &dyn SourceProvider, rate: u32, k0: i64, m: usize) -> Result<bool, Error> {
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
        a.span = Some(SpanReader::new(reader, anchor, reverse, ev.mapping.clone(), ev.track_mono)?);
    }
    let span = a.span.as_mut().expect("opened above");
    let ch = span.channels;
    if a.next_k != k0 {
        // A new position in this event: restart the stateful parts here.
        a.fx = (!ev.fx.is_empty()).then(|| FxChain::new(ev.fx.clone(), rate, ch, BLOCK));
        a.stretch = match &ev.speed {
            Speed::Normal => None,
            other => Some(Stretcher::new(other, a.end - a.first, rate, ch, k0, time_to_sample(ev.source, rate))),
        };
    }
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
        let (l, r) = a.sig.split_at_mut(1);
        if ch == 1 {
            fx.process(&mut [&mut l[0][..m]], m);
        } else {
            fx.process(&mut [&mut l[0][..m], &mut r[0][..m]], m);
        }
    }
    a.next_k = k0 + m as i64;
    Ok(true)
}

/// Level, envelope and pan; adds the event into the track bus at `off`.
fn mix_event(a: &Active, k0: i64, m: usize, rate: f64, bus: &mut [Vec<f32>; 2], off: usize) {
    let ev = &a.ev;
    let mono = a.span.as_ref().is_some_and(|s| s.channels == 1);
    let fixed = match ev.pan {
        plan::Pan::Static(p) => Some(plan::PanMatrix::new(p, mono)),
        _ => None,
    };
    let stages: Vec<plan::PanMatrix> = ev.stage_pans.iter().map(|p| plan::PanMatrix::new(*p, false)).collect();
    let constant_gain = ev.envelope.is_empty();
    for i in 0..m {
        let k = k0 + i as i64;
        let g = if constant_gain { ev.gain } else { ev.gain_at(k, rate) };
        let pan = fixed.unwrap_or_else(|| plan::PanMatrix::new(ev.pan.at(k, rate), mono));
        let x = (a.sig[0][i] as f64 * g) as f32 as f64;
        let y = if mono { 0.0 } else { (a.sig[1][i] as f64 * g) as f32 as f64 };
        let (mut l, mut r) = pan.apply(x, y);
        for st in &stages {
            (l, r) = st.apply(l as f32 as f64, r as f32 as f64);
        }
        bus[0][off + i] += l as f32;
        bus[1][off + i] += r as f32;
    }
}
