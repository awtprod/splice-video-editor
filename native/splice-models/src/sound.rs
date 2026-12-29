//! Taking a sound apart in blocks that do not depend on where one begins.
//!
//! A net hears a window at a time. The windows lie on a grid that is fixed in the file, each with what
//! the net wants to hear before and after it, and one runs into the next over a stretch where both are
//! mixed. So a block comes out the same whatever was asked for before it: a part of a file can be worked
//! out today and the rest tomorrow, and nothing is heard where they meet.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::Error;

/// Channels, each with its samples.
pub type Planar = Vec<Vec<f32>>;

/// Fills as many samples as there are in each channel, from a sample of the file on (it may lie before
/// the beginning or after the end, where there is silence).
pub type Read<'a> = dyn FnMut(i64, &mut Planar) -> Result<(), Error> + 'a;

/// How a net's windows lie in a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    /// What its parts are kept as: another name, once they come out differently.
    pub name: &'static str,
    /// Samples in a second of what it hears and gives.
    pub rate: u32,
    /// Samples from one window's beginning to the next one's.
    pub step: usize,
    /// Samples of a window that the next one has as well. (Not more than `step`.)
    pub overlap: usize,
    /// How many parts it gives.
    pub parts: usize,
}

/// `voice`: the voice. `stems`: voice, drums, bass.
pub const VOICE: Grid = Grid { name: "voice-1", rate: 48_000, step: 480_000, overlap: 2_400, parts: 1 };
pub const STEMS: Grid = Grid { name: "stems-1", rate: 44_100, step: 257_985, overlap: 85_995, parts: 3 };

/// A net that takes a sound of one or two channels apart. The parts it gives and the rest (which it does
/// not give) make up the sound.
pub trait Separate: Send {
    fn grid(&self) -> Grid;
    /// The parts of window `n`: `step + overlap` samples from sample `n * step` on.
    fn window(&mut self, n: i64, channels: usize, read: &mut Read) -> Result<Vec<Planar>, Error>;
}

/// The blocks of one file, one after another.
pub struct Blocks<'a> {
    net: &'a mut dyn Separate,
    channels: usize,
    /// What a window has beyond its block, and which window that was.
    tail: Option<(i64, Vec<Planar>)>,
}

impl<'a> Blocks<'a> {
    pub fn new(net: &'a mut dyn Separate, channels: usize) -> Blocks<'a> {
        Blocks { net, channels: channels.clamp(1, 2), tail: None }
    }

    /// The parts of block `n`: `step` samples from sample `n * step` on.
    pub fn block(&mut self, n: i64, read: &mut Read, stop: &AtomicBool) -> Result<Vec<Planar>, Error> {
        let mut window = |n: i64| {
            if stop.load(Ordering::Relaxed) {
                return Err(Error::Stopped);
            }
            self.net.window(n, self.channels, read)
        };
        let before = match self.tail.take() {
            Some((of, tail)) if of == n - 1 => Some(tail),
            // (Before the first sample there is nothing to run on from.)
            _ if n <= 0 => None,
            _ => Some(window(n - 1)?),
        };
        let mut parts = window(n)?;
        let Grid { step, overlap, parts: count, .. } = self.net.grid();
        let long = |p: &[Planar]| p.iter().flatten().all(|c| c.len() == step + overlap);
        if parts.len() != count || !long(&parts) {
            return Err(Error::Model("it gave parts of another length".into()));
        }
        if let Some(before) = before {
            for (new, old) in parts.iter_mut().flatten().zip(before.iter().flatten()) {
                // (A tail is a whole window here if it was only just made.)
                let old = &old[old.len() - overlap..];
                for (i, (n, o)) in new.iter_mut().zip(old).enumerate() {
                    let part = (i + 1) as f32 / (overlap + 1) as f32;
                    *n = o + (*n - o) * part;
                }
            }
        }
        let tail = parts.iter_mut().map(|p| p.iter_mut().map(|c| c.split_off(step)).collect()).collect();
        self.tail = Some((n, tail));
        Ok(parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Its part is the sound itself and its window's number, so that it is heard which it came from.
    struct Counts(usize);

    impl Separate for Counts {
        fn grid(&self) -> Grid {
            Grid { name: "counts", rate: 100, step: 10, overlap: 4, parts: 1 }
        }
        fn window(&mut self, n: i64, channels: usize, read: &mut Read) -> Result<Vec<Planar>, Error> {
            self.0 += 1;
            let mut sound = vec![vec![0.0; 14]; channels];
            read(n * 10, &mut sound)?;
            sound.iter_mut().flatten().for_each(|s| *s += n as f32 * 1000.0);
            Ok(vec![sound])
        }
    }

    #[test]
    fn a_block_is_the_same_whatever_came_before_it_and_runs_on_from_the_last() {
        let mut read = |from: i64, out: &mut Planar| {
            for c in out {
                c.iter_mut().enumerate().for_each(|(i, s)| *s = (from + i as i64) as f32);
            }
            Ok(())
        };
        let stop = AtomicBool::new(false);
        let mut net = Counts(0);
        let mut blocks = Blocks::new(&mut net, 2);
        let all: Vec<_> = (0..4).map(|n| blocks.block(n, &mut read, &stop).unwrap()).collect();
        let alone = blocks.block(2, &mut read, &stop).unwrap();
        assert_eq!(alone, all[2], "by itself as after the one before");
        assert_eq!(net.0, 6, "each once, and one more for what it runs on from");
        assert!(all.iter().all(|b| b.len() == 1 && b[0].len() == 2 && b[0][0].len() == 10));
        // From window 1 to window 2 in four even steps.
        let at = |i: usize| all[2][0][1][i] - (20 + i) as f32;
        assert_eq!([at(0), at(1), at(3), at(4)], [1200.0, 1400.0, 1800.0, 2000.0]);
        assert_eq!(all[0][0][0][0], 0.0);
        stop.store(true, Ordering::Relaxed);
        assert!(matches!(Blocks::new(&mut net, 1).block(0, &mut read, &stop), Err(Error::Stopped)));
    }
}
