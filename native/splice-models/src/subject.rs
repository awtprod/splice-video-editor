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
pub mod shot;

use std::collections::VecDeque;
use std::sync::Arc;

use crate::Error;
use crate::net::{In, Net, Out};
use shot::Picture;

/// The nets see every picture as a square this wide.
pub const SIDE: usize = 1024;
/// An outline is a square this wide, over the whole picture.
pub const CELLS: usize = 256;
/// Cells and channels of the features a memory is held against.
const COARSE: usize = 64;
const DEEP: usize = 256;
/// A memory: this many tokens of this many numbers, and four more tokens for its pointer.
const TOKENS: usize = 512;
const WIDTH: usize = 64;
/// How many frames before the present one are remembered whole, and by their pointer alone.
pub const REMEMBERED: i64 = 6;
const POINTERS: i64 = 15;
/// Where the object is not.
const NOWHERE: f32 = -1024.0;
/// One mask is taken for good if this much of its area stays when the limit is moved by this much
/// each way.
const STEADY: f32 = 0.98;
const MOVED: f32 = 0.05;

/// Values inside the decoder: its four masks, how good it believes each to be, their tokens, and
/// the token its pointer is made of. The graph gives out only the best of the last three, which
/// is not what the original does with more than one click.
const MASKS: &str = "/mask_decoder/Reshape_14_output_0";
const GOOD: &str = "/mask_decoder/iou_prediction_head/Sigmoid_output_0";
const MASK_TOKENS: &str = "/mask_decoder/Slice_6_output_0";
const TOKEN: &str = "/Reshape_5_output_0";

/// The few learned numbers that are in none of the graphs, from the same checkpoint
/// (yonigozlan/EdgeTAM-hf @c266ce5, Apache-2.0): `no_memory_embedding` (256) and
/// `memory_temporal_positional_encoding` (7 x 64).
static LEARNED: &[u8; 4 * (DEEP + 7 * WIDTH)] = include_bytes!("subject/learned.bin");

/// The names of the four files, in the order [`Subject::new`] takes them.
pub const FILES: [&str; 4] =
    ["vision_encoder.onnx", "mask_decoder.onnx", "memory_attention.onnx", "memory_encoder.onnx"];

/// What outlines and remembers: the nets ([`Subject`]), or something simpler in a test.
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
}

/// The nets, opened.
pub struct Subject {
    encoder: Net,
    decoder: Net,
    attention: Net,
    memory: Net,
    /// Where each cell of the coarse features is, and each token of a memory.
    cells: Vec<f32>,
    tokens: Vec<f32>,
    learned: Vec<f32>,
}

/// The features of a picture. It takes most of the time to make them, and every outline in the
/// picture can be drawn from them.
pub struct Encoded {
    fine: Vec<f32>,
    middle: Vec<f32>,
    coarse: Vec<f32>,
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

/// What is remembered of an object in one frame.
pub struct Memory {
    tokens: Vec<f32>,
    pointer: Vec<f32>,
}

impl Subject {
    pub fn new([encoder, decoder, attention, memory]: [Net; 4]) -> Result<Subject, Error> {
        // Both are the same for every picture.
        let picture = vec![0.0; 3 * SIDE * SIDE];
        let square = [1, 3, SIDE, SIDE];
        let cells =
            one(encoder.run(&[("pixel_values", In::f32(&picture, &square))], &["pos2"])?, 1, DEEP * COARSE * COARSE)?;
        let features = vec![0.0; DEEP * COARSE * COARSE];
        let mask = vec![0.0; SIDE * SIDE];
        let tokens =
            one(memory.run(&remembering(&features, &mask, &[false]), &["memory_pos_enc"])?, 1, TOKENS * WIDTH)?;
        let learned = LEARNED.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        Ok(Subject {
            encoder,
            decoder,
            attention,
            memory,
            cells: turned(&cells[0]),
            tokens: tokens.into_iter().next().unwrap_or_default(),
            learned,
        })
    }

    fn draw(&self, picture: &Encoded, coarse: &[f32], clicks: &[Point]) -> Result<Outline, Error> {
        let mut points: Vec<f32> = clicks.iter().flat_map(|c| [c.x * SIDE as f32, c.y * SIDE as f32]).collect();
        let mut labels: Vec<i32> = clicks.iter().map(|c| c.keep as i32).collect();
        if clicks.is_empty() {
            // (No click is given as one that is none.)
            (points, labels) = (vec![0.0; 2], vec![-1]);
        }
        let n = labels.len();
        let (places, kinds) = ([1, 1, n, 2], [1, 1, n]);
        let given = [
            ("feats0", In::f32(&picture.fine, &[1, 32, 256, 256])),
            ("feats1", In::f32(&picture.middle, &[1, 64, 128, 128])),
            ("feats2", In::f32(coarse, &[1, DEEP, COARSE, COARSE])),
            ("input_points", In::f32(&points, &places)),
            ("input_labels", In::i32(&labels, &kinds)),
        ];
        let out = one(self.decoder.run_inside(&given, &[MASKS, GOOD, MASK_TOKENS, "object_score_logits"])?, 4, 0)?;
        let (masks, good, tokens, there) = (&out[0], &out[1], &out[2], &out[3]);
        let area = CELLS * CELLS;
        if masks.len() != 4 * area || good.len() != 4 || tokens.len() != 4 * DEEP || there.len() != 1 {
            return Err(odd());
        }
        let there = there[0];
        // One click can mean three things (a button, a shirt, a person), so the best of three
        // answers is taken; more clicks mean one, unless the answer to that is shaky.
        let best = (2..4).fold(1, |b, i| if good[i] > good[b] { i } else { b });
        let (mask, token) = match n {
            0 | 1 => (best, best),
            _ if steady(&masks[..area]) => (0, 0),
            _ => (best, 0),
        };
        let token = &tokens[token * DEEP..(token + 1) * DEEP];
        let seen = [there];
        let given = [(TOKEN, In::f32(token, &[1, 1, DEEP])), ("object_score_logits", In::f32(&seen, &[1, 1, 1]))];
        let pointer = one(self.decoder.run_inside(&given, &["object_pointer"])?, 1, DEEP)?.remove(0);
        let cells = if there > 0.0 { masks[mask * area..(mask + 1) * area].to_vec() } else { vec![NOWHERE; area] };
        Ok(Outline { cells, there, pointer })
    }

    /// The coarse features with what is remembered.
    fn reminded(&self, picture: &Encoded, whole: &[(usize, &Memory)], pointers: &[&Memory]) -> Result<Vec<f32>, Error> {
        if whole.is_empty() {
            let (none, cells) = (&self.learned[..DEEP], COARSE * COARSE);
            return Ok(picture.coarse.iter().enumerate().map(|(i, v)| v + none[i / cells]).collect());
        }
        let (mut memory, mut place) = (Vec::new(), Vec::new());
        for (ago, m) in whole {
            // (The last row is for the clicked ones.)
            let row = if *ago == 0 { REMEMBERED as usize } else { ago - 1 };
            let time = &self.learned[DEEP + row * WIDTH..DEEP + (row + 1) * WIDTH];
            memory.extend_from_slice(&m.tokens);
            place.extend(self.tokens.iter().enumerate().map(|(i, v)| v + time[i % WIDTH]));
        }
        let pointed: Vec<f32> = pointers.iter().flat_map(|m| m.pointer.iter().copied()).collect();
        let nowhere = vec![0.0; pointed.len()];
        let seen = turned(&picture.coarse);
        let (a, b, c) =
            ([COARSE * COARSE, 1, DEEP], [memory.len() / WIDTH, 1, WIDTH], [pointed.len() / WIDTH, 1, WIDTH]);
        let given = [
            ("current_vision_features", In::f32(&seen, &a)),
            ("current_vision_position_embeddings", In::f32(&self.cells, &a)),
            ("spatial_memory", In::f32(&memory, &b)),
            ("spatial_memory_position_embeddings", In::f32(&place, &b)),
            ("pointer_memory", In::f32(&pointed, &c)),
            ("pointer_memory_position_embeddings", In::f32(&nowhere, &c)),
        ];
        let out = one(self.attention.run(&given, &["conditioned_features"])?, 1, DEEP * COARSE * COARSE)?;
        let (from, cells) = (&out[0], COARSE * COARSE);
        Ok((0..DEEP * cells).map(|i| from[(i % cells) * DEEP + i / cells]).collect())
    }
}

impl Eyes for Subject {
    type Seen = Encoded;
    type Memory = Memory;

    fn see(&self, p: &Picture) -> Result<Encoded, Error> {
        let seen = squared(&p.rgb, p.width, p.height).ok_or_else(|| Error::Model("a picture of no size".into()))?;
        let given = [("pixel_values", In::f32(&seen, &[1, 3, SIDE, SIDE]))];
        let [fine, middle, coarse] = three(self.encoder.run(&given, &["feats0", "feats1", "feats2"])?)?;
        let same = |v: &Vec<f32>, n| v.len() == n;
        if !same(&fine, 32 * 256 * 256) || !same(&middle, 64 * 128 * 128) || !same(&coarse, DEEP * COARSE * COARSE) {
            return Err(odd());
        }
        Ok(Encoded { fine, middle, coarse })
    }

    fn outline(
        &self,
        picture: &Encoded,
        whole: &[(usize, &Memory)],
        pointers: &[&Memory],
        clicks: &[Point],
    ) -> Result<Outline, Error> {
        let coarse = self.reminded(picture, whole, pointers)?;
        self.draw(picture, &coarse, clicks)
    }

    fn remember(&self, picture: &Encoded, outline: &Outline, clicked: bool) -> Result<Memory, Error> {
        let large = enlarged(&outline.cells);
        let clicked = [clicked];
        let given = remembering(&picture.coarse, &large, &clicked);
        let tokens = one(self.memory.run(&given, &["memory_tokens"])?, 1, TOKENS * WIDTH)?;
        Ok(Memory { tokens: tokens.into_iter().next().unwrap_or_default(), pointer: outline.pointer.clone() })
    }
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

fn remembering<'a>(features: &'a [f32], mask: &'a [f32], clicked: &'a [bool]) -> [(&'static str, In<'a>); 3] {
    [
        ("vision_features", In::f32(features, &[1, DEEP, COARSE, COARSE])),
        ("pred_masks_high_res", In::f32(mask, &[1, 1, SIDE, SIDE])),
        ("is_mask_from_pts", In::bool(clicked, &[1])),
    ]
}

fn odd() -> Error {
    Error::Model("the net gave something else than it should".into())
}

/// The numbers of `n` outputs, the first of which has `len` (0: any).
fn one(out: Vec<Out>, n: usize, len: usize) -> Result<Vec<Vec<f32>>, Error> {
    if out.len() != n || len != 0 && out[0].data.len() != len {
        return Err(odd());
    }
    Ok(out.into_iter().map(|o| o.data).collect())
}

fn three(out: Vec<Out>) -> Result<[Vec<f32>; 3], Error> {
    one(out, 3, 0)?.try_into().map_err(|_| odd())
}

/// Channels then cells, turned into cells then channels.
fn turned(v: &[f32]) -> Vec<f32> {
    let cells = COARSE * COARSE;
    (0..DEEP * cells).map(|i| v[(i % DEEP) * cells + i / DEEP]).collect()
}

fn steady(mask: &[f32]) -> bool {
    let over = |limit: f32| mask.iter().filter(|v| **v > limit).count() as f32;
    let all = over(-MOVED);
    all == 0.0 || over(MOVED) / all >= STEADY
}

/// Four times as wide and as high, straight between the middles of the cells.
fn enlarged(cells: &[f32]) -> Vec<f32> {
    let at = |i: usize| {
        let x = ((i as f32 + 0.5) / 4.0 - 0.5).max(0.0);
        let a = x as usize;
        (a, (a + 1).min(CELLS - 1), x - a as f32)
    };
    let mut out = Vec::with_capacity(SIDE * SIDE);
    for y in 0..SIDE {
        let (a, b, t) = at(y);
        let line: Vec<f32> = (0..CELLS).map(|x| cells[a * CELLS + x] * (1.0 - t) + cells[b * CELLS + x] * t).collect();
        out.extend((0..SIDE).map(|x| {
            let (a, b, t) = at(x);
            line[a] * (1.0 - t) + line[b] * t
        }));
    }
    out
}

/// The picture as the nets see it: a square, whatever its shape, each colour by itself and by its
/// usual middle and spread.
fn squared(rgb: &[u8], width: usize, height: usize) -> Option<Vec<f32>> {
    if width == 0 || height == 0 || rgb.len() != width.checked_mul(height)?.checked_mul(3)? {
        return None;
    }
    let (across, down) = (reach(width), reach(height));
    let mut narrow = vec![0f32; SIDE * 3 * height];
    for (line, out) in rgb.chunks_exact(width * 3).zip(narrow.chunks_exact_mut(SIDE * 3)) {
        for ((first, weights), out) in across.iter().zip(out.as_chunks_mut::<3>().0) {
            for (p, w) in line[first * 3..].as_chunks::<3>().0.iter().zip(weights) {
                (0..3).for_each(|c| out[c] += p[c] as f32 * w);
            }
            // (Whole numbers after each step, as the pictures the nets were taught with.)
            *out = out.map(f32::round);
        }
    }
    const MIDDLE: [f32; 3] = [0.485, 0.456, 0.406];
    const SPREAD: [f32; 3] = [0.229, 0.224, 0.225];
    let mut out = vec![0f32; 3 * SIDE * SIDE];
    let mut line = vec![0f32; SIDE * 3];
    for (y, (first, weights)) in down.iter().enumerate() {
        line.fill(0.0);
        for (from, w) in narrow[first * SIDE * 3..].chunks_exact(SIDE * 3).zip(weights) {
            line.iter_mut().zip(from).for_each(|(o, v)| *o += v * w);
        }
        for (x, p) in line.as_chunks::<3>().0.iter().enumerate() {
            (0..3).for_each(|c| out[(c * SIDE + y) * SIDE + x] = (p[c].round() / 255.0 - MIDDLE[c]) / SPREAD[c]);
        }
    }
    Some(out)
}

/// For each of [`SIDE`] places, the first of `from` places it is made of and their shares: straight
/// between two when it grows, over all that fall into it when it shrinks.
fn reach(from: usize) -> Vec<(usize, Vec<f32>)> {
    let scale = from as f64 / SIDE as f64;
    let wide = scale.max(1.0);
    (0..SIDE)
        .map(|i| {
            let middle = (i as f64 + 0.5) * scale;
            let first = ((middle - wide).round().max(0.0) as usize).min(from - 1);
            let end = ((middle + wide).round() as usize).clamp(first + 1, from);
            let share: Vec<f64> =
                (first..end).map(|j| (1.0 - ((j as f64 + 0.5 - middle) / wide).abs()).max(0.0)).collect();
            let all: f64 = share.iter().sum();
            (first, share.iter().map(|s| (s / all) as f32).collect())
        })
        .collect()
}
