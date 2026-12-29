//! Outlining what the user clicks on, and following it from frame to frame.
//!
//! The nets are EdgeTAM's (Meta, Apache-2.0): one makes features of a picture, one draws an outline
//! from features and clicks, one looks at the features with what is remembered of the frames before,
//! and one makes a memory of a frame and its outline. What is remembered, and how it is laid before
//! the net, is no net: [`Trail`] is that part, written after `sam2_base.py` of EdgeTAM and
//! `modeling_edgetam_video.py` of Hugging Face's transformers (both Apache-2.0).
//!
//! No project types in here: a picture is its RGB bytes, an outline is a square of numbers.

pub mod edge;
#[cfg(feature = "net")]
mod nets;
pub mod shelf;
pub mod shot;

use std::collections::VecDeque;
use std::sync::Arc;

use crate::Error;
#[cfg(feature = "net")]
pub use nets::{Encoded, FILES, Memory, SIDE, Subject};
use shot::Picture;

/// An outline is a square this wide, over the whole picture.
pub const CELLS: usize = 256;
/// How many frames before the present one are remembered whole, and by their pointer alone.
pub const REMEMBERED: i64 = 6;
const POINTERS: i64 = 15;

/// What outlines and remembers: the nets (`Subject`), or something simpler in a test.
pub trait Eyes: Sync {
    /// What is worked out of a picture once.
    type Seen: Send + Sync;
    type Memory: Send + Sync;

    fn see(&self, picture: &Picture) -> Result<Self::Seen, Error>;

    /// The object: under the clicks, or like it is remembered, or both. `whole` are the frames remembered
    /// whole, each with how long ago it was (1 to [`REMEMBERED`]; 0: the user clicked in it); `pointers`
    /// those remembered by their pointer.
    fn outline(
        &self,
        seen: &Self::Seen,
        whole: &[(usize, &Self::Memory)],
        pointers: &[&Self::Memory],
        clicks: &[Point],
    ) -> Result<Outline, Error>;

    /// `clicked`: the user pointed at it, so it is taken as it is, not as a guess.
    fn remember(&self, seen: &Self::Seen, outline: &Outline, clicked: bool) -> Result<Self::Memory, Error>;

    /// A memory to be kept, wholly or as much of it as `pointers` need.
    fn bytes(&self, memory: &Self::Memory, whole: bool) -> Vec<u8>;

    /// The same one again.
    fn memory(&self, bytes: &[u8]) -> Option<Self::Memory>;
}

/// A click: where in the picture (0 to 1), and whether what is there belongs to the object.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
    pub keep: bool,
}

/// An object in one frame.
pub struct Outline {
    /// [`CELLS`] x [`CELLS`], line by line over the whole picture: over 0 is the object.
    pub cells: Vec<f32>,
    /// Over 0: the object is in the frame.
    pub there: f32,
    pub pointer: Vec<f32>,
}

/// An object on its way through the frames, forwards or backwards.
pub struct Trail<M> {
    backwards: bool,
    /// Frames the user pointed at, wherever they are; these are never forgotten.
    asked: Vec<(i64, Arc<M>)>,
    /// The frames before the present one, the nearest first.
    recent: VecDeque<(i64, M)>,
    remembered: i64,
}

impl<M: Send + Sync> Trail<M> {
    /// `asked`: the clicked frames that are remembered, none for the first of all.
    pub fn new(asked: Vec<(i64, Arc<M>)>, backwards: bool) -> Trail<M> {
        Trail { backwards, asked, recent: VecDeque::new(), remembered: REMEMBERED }
    }

    /// With fewer frames before the present one remembered whole (6 is the most).
    pub fn remembering(self, frames: i64) -> Trail<M> {
        Trail { remembered: frames.clamp(0, REMEMBERED), ..self }
    }

    /// The object in frame `at`; `clicks` are the user's in this frame, if there are any.
    pub fn look<E: Eyes<Memory = M>>(
        &self,
        eyes: &E,
        seen: &E::Seen,
        at: i64,
        clicks: &[Point],
    ) -> Result<Outline, Error> {
        // How far back on its way a frame is.
        let back = |f: i64| if self.backwards { f - at } else { at - f };
        let mut whole: Vec<(usize, &M)> = self.asked.iter().map(|(_, m)| (0, &**m)).collect();
        let near = |f: &i64, most: i64| (1..=most).contains(&back(*f));
        let recent = self.recent.iter().rev().filter(|(f, _)| near(f, self.remembered));
        whole.extend(recent.map(|(f, m)| (back(*f) as usize, m)));
        let mut pointers: Vec<&M> = self.asked.iter().filter(|(f, _)| back(*f) >= 0).map(|(_, m)| &**m).collect();
        pointers.extend(self.recent.iter().filter(|(f, _)| near(f, POINTERS)).map(|(_, m)| m));
        eyes.outline(seen, &whole, &pointers, clicks)
    }

    /// The object in the next frame on the way, which is remembered.
    pub fn step<E: Eyes<Memory = M>>(&mut self, eyes: &E, seen: &E::Seen, at: i64) -> Result<Outline, Error> {
        let outline = self.look(eyes, seen, at, &[])?;
        self.recent.push_front((at, eyes.remember(seen, &outline, false)?));
        self.recent.truncate(POINTERS as usize);
        Ok(outline)
    }
}
