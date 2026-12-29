//! A file's sound, cut into the pieces a recogniser hears.
//!
//! Whisper hears 30 seconds at a time, invents words where nobody speaks, and drifts when it is
//! left to go through a long file by itself. So the sound is streamed (never held whole), the
//! stretches where it is quiet are left out, what is left is put together into pieces of up to
//! [`LONGEST`] seconds, and a stretch that is longer than that is cut where it is quietest. A piece
//! knows where in the file each part of it was.

use crate::{Error, RATE, Sound};

/// Samples in a step of the level curve (10 ms).
pub const STEP: usize = RATE as usize / 100;
/// Steps in a second.
pub const STEPS: usize = 100;
/// The longest piece, seconds (Whisper's own limit is 30).
pub const LONGEST: usize = 28;
/// How far ahead is looked, seconds: the memory a file of any length takes.
const AHEAD: usize = 60;
/// What is kept of the quiet before and after a stretch of speech, steps.
const EDGE: usize = 25;
/// A quiet stretch up to this long is left as it is, steps.
const PAUSE: usize = 100;
/// Shorter noises are no speech, steps.
const CLICK: usize = 5;
/// Under this level there is no speech whatever the noise, dBFS; and over the other one there may be.
const QUIETEST: f32 = -60.0;
const LOUDEST: f32 = -38.0;
/// How far over the noise speech is, dB.
const OVER_NOISE: f32 = 8.0;

/// A piece of the sound.
pub struct Piece {
    pub sound: Vec<f32>,
    /// Its parts: where each begins in the file and in the piece, and how long it is, all in steps.
    pub parts: Vec<Part>,
    /// The level of each step, dBFS.
    pub level: Vec<f32>,
    /// Under this level it is quiet.
    pub quiet: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    pub file: usize,
    pub at: usize,
    pub len: usize,
}

impl Piece {
    /// The part a moment of the piece (seconds) is in.
    pub fn part_at(&self, t: f64) -> Part {
        let step = (t * STEPS as f64).max(0.0) as usize;
        *self.parts.iter().rev().find(|p| p.at <= step).unwrap_or(&self.parts[0])
    }

    /// Where a step of the piece is in the file, ms.
    pub fn file_ms(&self, step: usize) -> u32 {
        let p = self.parts.iter().rev().find(|p| p.at <= step).unwrap_or(&self.parts[0]);
        ((step - p.at + p.file) * 1000 / STEPS) as u32
    }

    /// The stretches (in steps) of this piece alone, with silence between them; `None` if there are
    /// none.
    pub fn only(&self, stretches: &[(usize, usize)]) -> Option<Piece> {
        const AROUND: usize = 8;
        const BETWEEN: usize = 40;
        let mut out = Piece { sound: Vec::new(), parts: Vec::new(), level: Vec::new(), quiet: self.quiet };
        for &(a, b) in stretches {
            let part = self.parts.iter().rev().find(|p| p.at <= a)?;
            let (from, to) = (a.saturating_sub(AROUND).max(part.at), (b + AROUND).min(part.at + part.len));
            if out.level.len() + BETWEEN + to - from > LONGEST * STEPS {
                break;
            }
            out.level.resize(out.level.len() + BETWEEN, -120.0);
            out.parts.push(Part { file: part.file + from - part.at, at: out.level.len(), len: to - from });
            out.level.extend_from_slice(&self.level[from..to]);
            out.sound.resize((out.level.len() + from - to) * STEP, 0.0);
            out.sound.extend_from_slice(&self.sound[from * STEP..to * STEP]);
        }
        (!out.parts.is_empty()).then_some(out)
    }
}

/// Cuts a sound into pieces, from its beginning to its end.
pub struct Packer<'a> {
    sound: &'a mut dyn Sound,
    /// What was read and not yet given out, and where it begins, in steps.
    held: Vec<f32>,
    level: Vec<f32>,
    from: usize,
    ended: bool,
}

/// The level of a step, dBFS (its power).
fn level(step: &[f32]) -> f32 {
    let power = step.iter().map(|s| if s.is_finite() { s * s } else { 0.0 }).sum::<f32>() / step.len().max(1) as f32;
    10.0 * power.max(1e-12).log10()
}

impl<'a> Packer<'a> {
    pub fn new(sound: &'a mut dyn Sound) -> Packer<'a> {
        Packer { sound, held: Vec::new(), level: Vec::new(), from: 0, ended: false }
    }

    /// How far the file has been given out, seconds.
    pub fn done(&self) -> f64 {
        self.from as f64 / STEPS as f64
    }

    fn fill(&mut self) -> Result<(), Error> {
        let mut block = vec![0f32; STEP * STEPS];
        while !self.ended && self.level.len() < AHEAD * STEPS {
            let mut n = 0;
            while n < block.len() {
                match self.sound.read(&mut block[n..])? {
                    0 => {
                        self.ended = true;
                        break;
                    }
                    k => n += k.min(block.len() - n),
                }
            }
            // (The last step is filled up with silence.)
            let n = {
                let whole = n.div_ceil(STEP) * STEP;
                block[n..whole].fill(0.0);
                whole
            };
            self.held.extend_from_slice(&block[..n]);
            self.level.extend(block[..n].as_chunks::<STEP>().0.iter().map(|s| level(s)));
        }
        Ok(())
    }

    fn drop_front(&mut self, steps: usize) {
        self.held.drain(..steps * STEP);
        self.level.drain(..steps);
        self.from += steps;
    }

    /// The level under which it is quiet: over the noise, as far as there is a noise.
    fn quiet(&self) -> f32 {
        let mut sorted = self.level.clone();
        let at = sorted.len() / 10;
        let noise = *sorted.select_nth_unstable_by(at, f32::total_cmp).1;
        (noise + OVER_NOISE).clamp(QUIETEST, LOUDEST)
    }

    /// The next piece, or `None` at the end.
    pub fn piece(&mut self) -> Result<Option<Piece>, Error> {
        loop {
            self.fill()?;
            if self.level.is_empty() {
                return Ok(None);
            }
            let quiet = self.quiet();
            let all = stretches(&self.level, quiet);
            let Some(first) = all.first() else {
                // (The last bit may be the beginning of a word.)
                let keep = if self.ended { 0 } else { EDGE.min(self.level.len()) };
                self.drop_front(self.level.len() - keep);
                if self.ended {
                    return Ok(None);
                }
                continue;
            };
            let (mut parts, mut len, mut end) = (Vec::new(), 0, first.0);
            for &(a, b) in &all {
                let room = LONGEST * STEPS - len;
                let fits = b - a <= room;
                if !fits && len >= LONGEST * STEPS / 2 && b - a <= LONGEST * STEPS {
                    // It is whole in the next piece.
                    break;
                }
                let b = if fits { b } else { a + quietest(&self.level[a..a + room]) };
                parts.push(Part { file: self.from + a, at: len, len: b - a });
                (len, end) = (len + b - a, b);
                if !fits {
                    break;
                }
            }
            let mut sound = Vec::with_capacity(len * STEP);
            let mut level = Vec::with_capacity(len);
            for p in &parts {
                let a = p.file - self.from;
                sound.extend_from_slice(&self.held[a * STEP..(a + p.len) * STEP]);
                level.extend_from_slice(&self.level[a..a + p.len]);
            }
            self.drop_front(end);
            return Ok(Some(Piece { sound, parts, level, quiet }));
        }
    }
}

/// The stretches that are not quiet, with some of the quiet around each; those with only a pause
/// between them are one.
fn stretches(level: &[f32], quiet: f32) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < level.len() {
        if level[i] < quiet {
            i += 1;
            continue;
        }
        let from = i;
        while i < level.len() && level[i] >= quiet {
            i += 1;
        }
        // (Two sounds with a pause between them are one, so that a word's quiet ones count.)
        match out.last_mut() {
            Some(last) if from - last.1 <= PAUSE => last.1 = i,
            _ => out.push((from, i)),
        }
    }
    out.retain(|(a, b)| b - a >= CLICK);
    out.iter().map(|(a, b)| (a.saturating_sub(EDGE), (b + EDGE).min(level.len()))).collect()
}

/// Where a stretch that is too long is cut: the quietest 0.2 s in its later half.
fn quietest(level: &[f32]) -> usize {
    const WIDE: usize = 20;
    let from = level.len() / 2;
    if level.len() < from + WIDE {
        return level.len();
    }
    let sum = |i: usize| level[i..i + WIDE].iter().sum::<f32>();
    let at = (from..=level.len() - WIDE).min_by(|a, b| sum(*a).total_cmp(&sum(*b))).unwrap_or(from);
    at + WIDE / 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Samples;

    /// Tones where there is speech, noise at -70 dBFS elsewhere.
    fn sound(speech: &[(f64, f64)], secs: f64) -> Vec<f32> {
        (0..(secs * f64::from(RATE)) as usize)
            .map(|i| {
                let t = i as f64 / f64::from(RATE);
                let loud = speech.iter().any(|(a, b)| t >= *a && t < *b);
                let v = (t * 440.0 * std::f64::consts::TAU).sin() as f32;
                if loud { v * 0.2 } else { v * 0.0003 }
            })
            .collect()
    }

    fn pieces(samples: Vec<f32>) -> Vec<Piece> {
        let mut s = Samples::new(samples);
        let mut p = Packer::new(&mut s);
        std::iter::from_fn(|| p.piece().expect("reads")).collect()
    }

    #[test]
    fn long_quiet_stretches_are_left_out_and_short_pauses_stay() {
        let got = pieces(sound(&[(5.0, 6.0), (6.5, 8.0), (20.0, 21.0)], 40.0));
        assert_eq!(got.len(), 1);
        let steps: Vec<_> = got[0].parts.iter().map(|p| (p.file, p.at, p.len)).collect();
        assert_eq!(steps, [(475, 0, 350), (1975, 350, 150)]);
        assert_eq!(got[0].sound.len(), 500 * STEP);
        // The moment 3.6 s into the piece was at 19.85 s of the file.
        let p = got[0].part_at(3.6);
        assert_eq!(p.file + 360 - p.at, 1985);
    }

    #[test]
    fn nothing_comes_of_silence_and_noise() {
        assert!(pieces(vec![0.0; RATE as usize * 100]).is_empty());
        assert!(pieces(sound(&[], 100.0)).is_empty());
        assert!(pieces(Vec::new()).is_empty());
        assert!(pieces(vec![f32::NAN; RATE as usize]).is_empty());
    }

    #[test]
    fn a_long_stretch_is_cut_where_it_is_quietest_and_nothing_is_lost_or_heard_twice() {
        // 200 s without a pause but for dips of 0.3 s every 11 s, which are still over the noise.
        let mut s = sound(&[(0.0, 200.0)], 200.0);
        for d in 1..18 {
            let at = d * 11 * RATE as usize;
            s[at..at + RATE as usize * 3 / 10].iter_mut().for_each(|v| *v *= 0.2);
        }
        let got = pieces(s);
        let mut at = 0;
        for (i, p) in got.iter().enumerate() {
            assert_eq!(p.parts.len(), 1);
            assert_eq!(p.parts[0].file, at, "it goes on where the last ended");
            assert!(p.sound.len() <= LONGEST * RATE as usize);
            at += p.parts[0].len;
            let into = (at % 1100) as i64;
            assert!(i + 1 == got.len() || (0..30).contains(&into), "cut in a dip: {at}");
        }
        assert_eq!(at, 200 * STEPS);
    }

    #[test]
    fn memory_does_not_grow_with_the_file() {
        struct Endless(usize);
        impl Sound for Endless {
            fn read(&mut self, out: &mut [f32]) -> Result<usize, Error> {
                let n = out.len().min(self.0);
                self.0 -= n;
                out[..n].fill(0.1);
                Ok(n)
            }
        }
        let mut s = Endless(RATE as usize * 1200);
        let mut p = Packer::new(&mut s);
        while let Some(piece) = p.piece().unwrap() {
            assert!(p.held.len() <= (AHEAD + 1) * RATE as usize && piece.sound.len() <= LONGEST * RATE as usize);
        }
        assert_eq!(p.done(), 1200.0);
    }
}
