//! A voice, without the noise, hum and room around it: [DeepFilterNet3](https://github.com/Rikorose/DeepFilterNet)
//! (Hendrik Schröter, MIT or Apache-2.0), pack `voice`.
//!
//! The net sees 10 ms at a time, as the energy in 32 bands and the lowest 96 bins of the spectrum, and
//! gives a level for each band and, for those bins, a filter over five moments (two before, two after).
//! What is done before and after it here is its authors' `libDF`: a 20 ms Vorbis window every 10 ms, and
//! means that forget with a time constant of a second.

use std::f32::consts::PI;
use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use crate::sound::{Grid, Planar, Read, Separate, VOICE};
use crate::{Checked, Error, In, Net};

const RATE: usize = VOICE.rate as usize;
const HOP: usize = 480;
const FFT: usize = 2 * HOP;
const BINS: usize = HOP + 1;
/// Bins that are filtered.
const LOW: usize = 96;
/// Moments in a filter, and how many of them are later than what it gives.
const ORDER: usize = 5;
const AHEAD: usize = 2;
/// How many bins each band has.
const BANDS: [usize; 32] =
    [2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 5, 5, 7, 7, 8, 10, 12, 13, 15, 18, 20, 24, 28, 31, 37, 42, 50, 56, 67];
/// How much of a running mean stays from one moment to the next.
const KEEP: f32 = 0.99;

/// What a window hears before what it gives, for the net and the means to have settled; and after it.
const BEFORE: usize = 5 * RATE;
const AFTER: usize = 8 * HOP;

pub struct Voice {
    net: Net,
    forward: Arc<dyn RealToComplex<f32>>,
    back: Arc<dyn ComplexToReal<f32>>,
    window: Vec<f32>,
}

impl Voice {
    /// The file its pack has.
    pub const FILE: &str = "deepfilter.onnx";

    pub fn open(file: &Checked, threads: usize) -> Result<Voice, Error> {
        let mut plan = RealFftPlanner::new();
        let half = |i: usize| (PI * (i as f32 + 0.5) / FFT as f32).sin();
        Ok(Voice {
            net: Net::open(file, threads)?,
            forward: plan.plan_fft_forward(FFT),
            back: plan.plan_fft_inverse(FFT),
            window: (0..FFT).map(|i| (PI / 2.0 * half(i) * half(i)).sin()).collect(),
        })
    }

    /// The voice in one channel, as long as it. (Its first and last moments have less to go by.)
    pub fn hear(&self, sound: &[f32]) -> Result<Vec<f32>, Error> {
        let heard = not_silent(sound);
        if heard.iter().all(|h| *h) {
            return self.hear_all(sound);
        }
        let hops = || heard.iter().enumerate().filter(|(_, h)| **h).map(|(t, _)| t * HOP);
        let there: Vec<f32> = hops().flat_map(|at| &sound[at..sound.len().min(at + HOP)]).copied().collect();
        let mut voice = vec![0f32; sound.len()];
        if !there.is_empty() {
            let got = self.hear_all(&there)?;
            for (at, got) in hops().zip(got.chunks(HOP)) {
                voice[at..at + got.len()].copy_from_slice(got);
            }
        }
        Ok(voice)
    }

    fn hear_all(&self, sound: &[f32]) -> Result<Vec<f32>, Error> {
        // (Every sample is under two windows: the first begins before the sound, the last ends after it.)
        let frames = sound.len().div_ceil(HOP) + 1;
        let failed = |e: realfft::FftError| Error::Model(e.to_string());
        let mut spectrum = vec![Complex32::ZERO; frames * BINS];
        let mut block = vec![0f32; FFT];
        for (t, out) in spectrum.as_chunks_mut::<BINS>().0.iter_mut().enumerate() {
            for (i, (b, w)) in block.iter_mut().zip(&self.window).enumerate() {
                let at = (t * HOP + i).checked_sub(HOP);
                *b = at.and_then(|at| sound.get(at)).map_or(0.0, |s| s * w);
            }
            self.forward.process(&mut block, out).map_err(failed)?;
            out.iter_mut().for_each(|c| *c /= FFT as f32);
        }
        let (bands, bins) = features(&spectrum);
        let (of_bands, of_bins) = ([1, 1, frames, BANDS.len()], [1, 2, frames, LOW]);
        let inputs = [("feat_erb", In::f32(&bands, &of_bands)), ("feat_spec", In::f32(&bins, &of_bins))];
        let got = self.net.run(&inputs, &["erb_mask", "df_coefs"])?;
        let [levels, filters] = &got[..] else { return Err(Error::Model("it gave too little".into())) };
        if levels.shape != [1, 1, frames, BANDS.len()] || filters.shape != [1, ORDER, frames, LOW, 2] {
            return Err(Error::Model(format!("it gave {:?} and {:?}", levels.shape, filters.shape)));
        }
        let mut voice = vec![0f32; frames * HOP + HOP];
        let mut clean = vec![Complex32::ZERO; BINS];
        for t in 0..frames {
            clean.copy_from_slice(&spectrum[t * BINS..][..BINS]);
            let mut bin = 0;
            for (n, level) in BANDS.iter().zip(&levels.data[t * BANDS.len()..]) {
                clean[bin..bin + n].iter_mut().for_each(|c| *c *= level);
                bin += n;
            }
            for (f, c) in clean[..LOW].iter_mut().enumerate() {
                *c = Complex32::ZERO;
                for o in 0..ORDER {
                    let Some(at) = (t + o).checked_sub(ORDER - 1 - AHEAD).filter(|at| *at < frames) else { continue };
                    let k = &filters.data[((o * frames + t) * LOW + f) * 2..][..2];
                    *c += spectrum[at * BINS + f] * Complex32::new(k[0], k[1]);
                }
            }
            // (A real sound has no phase there.)
            clean[0].im = 0.0;
            clean[BINS - 1].im = 0.0;
            self.back.process(&mut clean, &mut block).map_err(failed)?;
            for ((v, b), w) in voice[t * HOP..].iter_mut().zip(&block).zip(&self.window) {
                *v += b * w;
            }
        }
        voice.drain(..HOP);
        voice.truncate(sound.len());
        Ok(voice)
    }
}

/// Which 10 ms the net hears: all but those under -70 dB. The authors' program (v0.5.6) leaves them out
/// as well. The means would sink into the silence, and whatever noise comes next would stand out from
/// them like a voice.
fn not_silent(sound: &[f32]) -> Vec<bool> {
    sound.chunks(HOP).map(|hop| hop.iter().map(|s| s * s).sum::<f32>() / hop.len() as f32 >= 1e-7).collect()
}

/// What the net sees: each band's level in dB less its running mean, and the lowest bins over the root of
/// their running size (all real parts, then all imaginary ones).
fn features(spectrum: &[Complex32]) -> (Vec<f32>, Vec<f32>) {
    let frames = spectrum.len() / BINS;
    let from_to = |a: f32, b: f32, i: usize, n: usize| a + (b - a) * i as f32 / (n - 1) as f32;
    let mut mean: Vec<f32> = (0..BANDS.len()).map(|i| from_to(-60.0, -90.0, i, BANDS.len())).collect();
    let mut size: Vec<f32> = (0..LOW).map(|i| from_to(0.001, 0.0001, i, LOW)).collect();
    let mut bands = Vec::with_capacity(frames * BANDS.len());
    let mut bins = vec![0f32; 2 * frames * LOW];
    for (t, s) in spectrum.as_chunks::<BINS>().0.iter().enumerate() {
        let mut bin = 0;
        for (n, mean) in BANDS.iter().zip(&mut mean) {
            let power = s[bin..bin + n].iter().map(Complex32::norm_sqr).sum::<f32>() / *n as f32;
            bin += n;
            let level = (power + 1e-10).log10() * 10.0;
            *mean = level * (1.0 - KEEP) + *mean * KEEP;
            bands.push((level - *mean) / 40.0);
        }
        for (f, (c, size)) in s.iter().zip(&mut size).enumerate() {
            *size = c.norm() * (1.0 - KEEP) + *size * KEEP;
            let c = c / size.sqrt();
            bins[t * LOW + f] = c.re;
            bins[(frames + t) * LOW + f] = c.im;
        }
    }
    (bands, bins)
}

impl Separate for Voice {
    fn grid(&self) -> Grid {
        VOICE
    }
    fn window(&mut self, n: i64, channels: usize, read: &mut Read) -> Result<Vec<Planar>, Error> {
        let long = VOICE.step + VOICE.overlap;
        // (Not before the file begins: the means would settle on a silence that is not in it.)
        let at = n * VOICE.step as i64;
        let before = at.clamp(0, BEFORE as i64);
        let mut sound = vec![vec![0f32; before as usize + long + AFTER]; channels];
        read(at - before, &mut sound)?;
        let mut voice: Planar = Vec::with_capacity(channels);
        for (c, s) in sound.iter().enumerate() {
            // (Two channels are often one twice.)
            voice.push(match c > 0 && *s == sound[0] {
                true => voice[0].clone(),
                false if s.iter().all(|s| *s == 0.0) => vec![0.0; long],
                false => self.hear(s)?[before as usize..][..long].to_vec(),
            });
        }
        Ok(vec![voice])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silence_is_not_heard() {
        let mut sound = vec![0.1f32; 4 * HOP];
        sound[HOP..3 * HOP].fill(1e-4);
        sound[2 * HOP..3 * HOP].fill(1e-3);
        sound.extend([1e-4; 7]);
        assert_eq!(not_silent(&sound), [true, false, true, true, false]);
    }

    #[test]
    fn the_bands_are_all_bins() {
        assert_eq!(BANDS.iter().sum::<usize>(), BINS);
    }
}
