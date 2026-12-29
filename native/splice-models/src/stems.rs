//! Music taken apart into voice, drums, bass and the rest: [Hybrid Transformer Demucs](https://github.com/facebookresearch/demucs)
//! (Meta, MIT), pack `stems`.
//!
//! The net hears 7.8 s of stereo at a time. As in Demucs itself a quarter of each window runs into the
//! next, the one falling as the other rises, and the sound goes in with a mean of 0 and a deviation of 1:
//! of the window here, not of the whole file, so that a window does not depend on the rest. That mean
//! (a recording's offset) belongs to no part: it stays in the rest.

use crate::sound::{Grid, Planar, Read, STEMS, Separate};
use crate::{Checked, Error, In, Net};

/// Samples it hears at a time.
const WINDOW: usize = STEMS.step + STEMS.overlap;
/// It gives drums, bass, the rest and the voice; the voice, the drums and the bass are given on.
const SOURCES: usize = 4;
const GIVEN: [usize; STEMS.parts] = [3, 0, 1];

pub struct Stems {
    net: Net,
}

impl Stems {
    /// The file its pack has.
    pub const FILE: &str = "htdemucs.onnx";

    pub fn open(file: &Checked, threads: usize) -> Result<Stems, Error> {
        Ok(Stems { net: Net::open(file, threads)? })
    }
}

impl Separate for Stems {
    fn grid(&self) -> Grid {
        STEMS
    }
    fn window(&mut self, n: i64, channels: usize, read: &mut Read) -> Result<Vec<Planar>, Error> {
        window(n, channels, read, &mut |mix| {
            let mut got = self.net.run(&[("mix", In::f32(mix, &[1, 2, WINDOW]))], &["sources"])?;
            if got.len() != 1 || got[0].shape != [1, SOURCES, 2, WINDOW] {
                return Err(Error::Model(format!("it gave {:?}", got.first().map(|g| &g.shape))));
            }
            Ok(got.remove(0).data)
        })
    }
}

/// Gives every source's two channels for the two of a sound.
type Run<'a> = dyn FnMut(&[f32]) -> Result<Vec<f32>, Error> + 'a;

/// The parts of window `n` by `run`.
fn window(
    n: i64,
    channels: usize,
    read: &mut Read,
    run: &mut Run,
) -> Result<Vec<Planar>, Error> {
    let mut sound = vec![vec![0f32; WINDOW]; channels];
    read(n * STEMS.step as i64, &mut sound)?;
    // (One channel is heard on both sides.)
    let (left, right) = (&sound[0], &sound[channels - 1]);
    let middle = || left.iter().zip(right).map(|(l, r)| f64::from(l + r) / 2.0);
    let mean = middle().sum::<f64>() / WINDOW as f64;
    let spread = (middle().map(|m| (m - mean).powi(2)).sum::<f64>() / WINDOW as f64).sqrt();
    if sound.iter().flatten().all(|s| *s == 0.0) {
        return Ok(vec![sound; GIVEN.len()]);
    }
    let (mean, spread) = (mean as f32, spread as f32 + 1e-8);
    let mix: Vec<f32> = left.iter().chain(right).map(|s| (s - mean) / spread).collect();
    let got = run(&mix)?;
    let part = |source: usize| -> Planar {
        let side = |c: usize| &got[(source * 2 + c) * WINDOW..][..WINDOW];
        match channels {
            1 => vec![side(0).iter().zip(side(1)).map(|(l, r)| (l + r) / 2.0 * spread).collect()],
            _ => (0..2).map(|c| side(c).iter().map(|s| s * spread).collect()).collect(),
        }
    };
    Ok(GIVEN.map(part).to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recording's offset goes into no part: it would be in the rest as often, the other way round.
    #[test]
    fn an_offset_stays_in_the_rest() {
        let tone = |i: usize| (i as f32 * 0.05).sin() * 0.2;
        let mut read = |_: i64, out: &mut Planar| {
            out.iter_mut().for_each(|c| c.iter_mut().enumerate().for_each(|(i, s)| *s = tone(i) + 0.5));
            Ok(())
        };
        // (A net for which everything is a bass.)
        let mut run = |mix: &[f32]| {
            let nothing = || vec![0f32; 2 * WINDOW];
            Ok([nothing(), mix.to_vec(), nothing(), nothing()].concat())
        };
        for channels in [1, 2] {
            let parts = window(0, channels, &mut read, &mut run).unwrap();
            assert!(parts[..2].iter().flatten().flatten().all(|s| *s == 0.0));
            let bass = &parts[2][channels - 1];
            assert!(bass.iter().enumerate().all(|(i, s)| (s - tone(i)).abs() < 2e-3), "{:?}", &bass[..4]);
        }
    }
}
