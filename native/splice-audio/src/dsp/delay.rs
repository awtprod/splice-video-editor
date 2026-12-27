//! A delay line, and the echo made of one.

/// A delay line of up to `most` samples: `read(d)` is the sample pushed `d` pushes ago (1 is the
/// last one).
#[derive(Debug, Clone)]
pub struct Line {
    buf: Vec<f64>,
    at: usize,
}

impl Line {
    pub fn new(most: usize) -> Line {
        Line { buf: vec![0.0; most.max(1) + 1], at: 0 }
    }

    #[inline]
    pub fn read(&self, back: usize) -> f64 {
        let n = self.buf.len();
        let back = back.clamp(1, n - 1);
        self.buf[if self.at >= back { self.at - back } else { self.at + n - back }]
    }

    /// Pushes a sample; one too small to be heard is pushed as silence (a long tail does not end
    /// in denormal numbers, which processors take far longer over).
    #[inline]
    pub fn push(&mut self, x: f64) {
        self.buf[self.at] = if x.abs() < 1e-15 { 0.0 } else { x };
        self.at += 1;
        if self.at == self.buf.len() {
            self.at = 0;
        }
    }
}

/// Echo settings in user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EchoSettings {
    /// Between repeats, ms, 20 to 2000.
    pub time: f64,
    /// Each repeat's level against the one before it, %, 0 to 90.
    pub feedback: f64,
    /// The first repeat's level against the sound, %, 0 to 100.
    pub amount: f64,
}

/// The longest echo time, ms.
const MOST_MS: f64 = 2000.0;

impl EchoSettings {
    /// How long repeats are heard after the sound ends, seconds: until one is 60 dB down.
    pub fn tail(&self) -> f64 {
        let first = self.amount / 100.0;
        let repeat = self.feedback / 100.0;
        if first <= 1e-3 {
            return 0.0;
        }
        let more = if repeat <= 0.0 { 0.0 } else { ((1e-3 / first).ln() / repeat.ln()).max(0.0).ceil() };
        self.time / 1000.0 * (1.0 + more)
    }
}

/// A running echo: `out = x + amount · d`, `d` the line's output, whose input is `x + feedback · d`.
#[derive(Debug, Clone)]
pub struct Echo {
    lines: Vec<Line>,
    samples: usize,
    feedback: f64,
    amount: f64,
}

impl Echo {
    pub fn new(s: &EchoSettings, rate: f64, channels: usize) -> Echo {
        let most = (MOST_MS / 1000.0 * rate).ceil() as usize + 1;
        Echo::with(s, rate, vec![Line::new(most); channels])
    }

    fn with(s: &EchoSettings, rate: f64, lines: Vec<Line>) -> Echo {
        Echo {
            lines,
            samples: ((s.time / 1000.0 * rate).round() as usize).max(1),
            feedback: s.feedback / 100.0,
            amount: s.amount / 100.0,
        }
    }

    /// The same with other settings, on the sound already in its lines.
    pub fn retuned(&self, s: &EchoSettings, rate: f64) -> Echo {
        Echo::with(s, rate, self.lines.clone())
    }

    /// Processes planar `channels` in place.
    pub fn process(&mut self, channels: &mut [Vec<f64>], frames: usize) {
        for (x, line) in channels.iter_mut().zip(&mut self.lines) {
            for x in x[..frames].iter_mut() {
                let d = line.read(self.samples);
                line.push(*x + self.feedback * d);
                *x += self.amount * d;
            }
        }
    }
}
