//! What is kept of a run beside its outlines: so that another one goes on as if it had never stopped,
//! and a frame that not every object has been to yet waits on the disk, not in memory.

use std::sync::Arc;

use super::shot::{Picture, Steady};
use super::{CELLS, Eyes, POINTERS, REMEMBERED, Trail};
use crate::Error;

/// One thing that is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kept {
    /// An object's outline in a frame that other objects have not been to yet.
    Part { object: u8, frame: i64 },
    /// All that is remembered of an object on its way, after a frame: what it takes to go on from there.
    Way { object: u8, back: bool, frame: i64 },
}

/// Where it is kept. What is damaged is not there.
pub trait Shelf {
    fn has(&mut self, what: Kept) -> bool;
    fn get(&mut self, what: Kept) -> Option<Vec<u8>>;
    fn put(&mut self, what: Kept, bytes: &[u8]) -> Result<(), Error>;
    /// It is needed no more.
    fn drop(&mut self, what: Kept);
}

/// An object's outline in a frame, as fine as it is kept.
pub(super) struct Part {
    pub lost: bool,
    cells: Vec<i8>,
}

/// The steps of a kept outline.
const FINE: f32 = 16.0;

impl Part {
    pub fn new(cells: &[f32], lost: bool) -> Part {
        Part { lost, cells: cells.iter().map(|c| (c * FINE).round().clamp(-127.0, 127.0) as i8).collect() }
    }

    /// Puts it into the outline of all of them.
    pub fn onto(&self, all: &mut [f32]) {
        all.iter_mut().zip(&self.cells).for_each(|(a, c)| *a = a.max(f32::from(*c) / FINE));
    }

    pub fn bytes(&self) -> Vec<u8> {
        self.cells.iter().map(|c| *c as u8).chain([u8::from(self.lost)]).collect()
    }

    pub fn read(bytes: &[u8]) -> Option<Part> {
        let (lost, cells) = bytes.split_last().filter(|(_, c)| c.len() == CELLS * CELLS)?;
        Some(Part { lost: *lost != 0, cells: cells.iter().map(|c| *c as i8).collect() })
    }
}

/// An object on its way, after frame `at`.
pub(super) struct Walk<M> {
    pub at: i64,
    pub trail: Trail<M>,
    pub steady: Steady,
}

impl<M: Send + Sync> Walk<M> {
    pub fn step<E: Eyes<Memory = M>>(
        &mut self,
        eyes: &E,
        seen: &E::Seen,
        picture: &Picture,
        at: i64,
    ) -> Result<(), Error> {
        self.steady.next(picture, self.trail.step(eyes, seen, at)?);
        self.at = at;
        Ok(())
    }

    pub fn bytes<E: Eyes<Memory = M>>(&self, eyes: &E) -> Vec<u8> {
        let mut out = self.steady.bytes();
        for (f, m) in &self.trail.recent {
            // (Farther back only the pointer counts.)
            let one = eyes.bytes(m, (f - self.at).abs() < REMEMBERED);
            out.extend((one.len() as u32).to_le_bytes());
            out.extend(one);
        }
        out
    }

    /// `asked`: the clicked frames that are remembered on this way.
    pub fn read<E: Eyes<Memory = M>>(
        eyes: &E,
        bytes: &[u8],
        asked: Vec<(i64, Arc<M>)>,
        back: bool,
        at: i64,
    ) -> Option<Walk<M>> {
        let (steady, mut rest) = Steady::read(bytes)?;
        let mut trail = Trail::new(asked, back);
        while let Some((long, more)) = rest.split_first_chunk() {
            let (one, more) = more.split_at_checked(u32::from_le_bytes(*long) as usize)?;
            let ago = trail.recent.len() as i64;
            trail.recent.push_back((if back { at + ago } else { at - ago }, eyes.memory(one)?));
            rest = more;
        }
        (rest.is_empty() && trail.recent.len() <= POINTERS as usize).then_some(Walk { at, trail, steady })
    }
}
