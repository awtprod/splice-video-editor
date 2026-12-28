//! Words, and where in the sound each begins and ends.
//!
//! A recogniser says only roughly when a word was said. What is cut out at such a time takes half a
//! word with it, so each end is moved to where it is quiet beside the word, or, where one word runs
//! into the next, to the quietest moment between them.

use crate::HeardWord;
use crate::pack::{Piece, STEPS};

/// The most words of one file (three hours of quick speech are 40,000).
pub const MOST: usize = 500_000;
/// The longest word, bytes.
pub const LONGEST: usize = 200;

/// A word, in milliseconds from the beginning of its file.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub from: u32,
    pub to: u32,
    /// As it is written, with the signs after it.
    pub text: String,
    /// How sure the recogniser was, from 0 to 1; 1 for one the user has corrected.
    pub confidence: f32,
    /// It is written to the one before without a space.
    pub glued: bool,
}

/// Whether a script is written without spaces between its words.
pub fn without_spaces(c: char) -> bool {
    matches!(c as u32, 0x0e00..=0x0eff | 0x1000..=0x109f | 0x1780..=0x17ff | 0x3040..=0x30ff | 0x3400..=0x4dbf
        | 0x4e00..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x3ffff)
}

/// A word without its signs and in small letters, as words are compared.
pub fn plain(text: &str) -> String {
    let small = text.to_lowercase().replace('’', "'");
    let inside = small.trim_matches(|c: char| !c.is_alphanumeric());
    inside.chars().filter(|c| c.is_alphanumeric() || matches!(c, '\'' | '-')).collect()
}

/// Steps a quiet stretch lasts at least to be one between words, and not a consonant's.
const GAP: usize = 6;
/// The shortest word, steps.
const SHORTEST: usize = 3;

/// About how many steps saying a word takes.
fn about(text: &str) -> f64 {
    (8.0 + 7.0 * text.chars().filter(|c| c.is_alphanumeric()).count() as f64).clamp(15.0, 90.0)
}

/// A piece's words in the file, each with its ends where they are heard.
pub fn placed(heard: &[HeardWord], piece: &Piece) -> Vec<Word> {
    let words: Vec<HeardWord> = spoken(heard);
    let len = piece.level.len();
    let steps = |t: f64| if t.is_finite() { (t * STEPS as f64).clamp(0.0, len as f64) } else { 0.0 };
    // A moment that is surely in the word: near its end, for there may be a pause before it.
    let middle = |w: &HeardWord| {
        let (from, to) = (steps(w.from), steps(w.to));
        to - (to - from).clamp(0.0, about(&w.text)) / 2.0
    };
    let mut out: Vec<Word> = Vec::with_capacity(words.len());
    let mut begin: Option<usize> = None;
    let part_of = |w: &HeardWord| piece.part_at(middle(w) / STEPS as f64);
    for (i, w) in words.iter().enumerate() {
        let part = part_of(w);
        let (low, high) = (part.at, part.at + part.len);
        let here = (middle(w) as usize).clamp(low, high.saturating_sub(1));
        let from = begin.take().unwrap_or_else(|| starts(piece, low, here, w));
        let next = words.get(i + 1).filter(|n| part_of(n) == part);
        let to = match next {
            None => ends(piece, here, high, w),
            Some(n) => {
                let there = (middle(n) as usize).clamp(here, high.saturating_sub(1));
                let (to, then) = between(piece, here, there, w, n);
                begin = Some(then);
                to
            }
        };
        let to = to.max(from + SHORTEST).min(high.max(from + SHORTEST));
        let loudest = piece.level.get(from..to.min(len)).unwrap_or_default().iter().copied().fold(f32::MIN, f32::max);
        // (Words that are heard where nothing is, are invented.)
        if loudest < piece.quiet || w.text.len() > LONGEST {
            continue;
        }
        let ms = |s: usize| ((s - part.at + part.file) * 1000 / STEPS) as u32;
        let from = ms(from).max(out.last().map_or(0, |l| l.to));
        let to = ms(to).max(from + 10);
        out.push(Word { from, to, text: w.text.clone(), confidence: w.confidence.clamp(0.0, 1.0), glued: w.glued && !out.is_empty() });
    }
    out
}

/// The quiet stretches in `from..to`.
fn quiets(piece: &Piece, from: usize, to: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for i in from..to.min(piece.level.len()) {
        if piece.level[i] >= piece.quiet {
            continue;
        }
        match out.last_mut() {
            // (A crackle in it does not end it.)
            Some(l) if i - l.1 <= 1 => l.1 = i + 1,
            _ => out.push((i, i + 1)),
        }
    }
    out.retain(|(a, b)| b - a >= GAP);
    out
}

/// Where the first word of a part begins.
fn starts(piece: &Piece, low: usize, here: usize, w: &HeardWord) -> usize {
    let guess = guessed(w);
    let near = quiets(piece, low, here).into_iter().min_by(|a, b| off(a.1, guess).total_cmp(&off(b.1, guess)));
    near.map_or(low, |q| q.1)
}

fn ends(piece: &Piece, here: usize, high: usize, w: &HeardWord) -> usize {
    let to = w.to * STEPS as f64;
    let near = quiets(piece, here, high).into_iter().min_by(|a, b| off(a.0, to).total_cmp(&off(b.0, to)));
    near.map_or(high, |q| q.0)
}

fn off(step: usize, from: f64) -> f64 {
    (step as f64 - from).abs()
}

/// About where a word begins, steps.
fn guessed(w: &HeardWord) -> f64 {
    let (from, to) = (w.from * STEPS as f64, w.to * STEPS as f64);
    from.max(to - 1.3 * about(&w.text))
}

/// Where one word ends and the next begins.
fn between(piece: &Piece, here: usize, there: usize, w: &HeardWord, next: &HeardWord) -> (usize, usize) {
    let (to, then) = (w.to * STEPS as f64, guessed(next));
    let quiet = quiets(piece, here, there);
    let end = quiet.iter().position(|q| {
        off(q.0, to) <= quiet.iter().map(|o| off(o.0, to)).fold(f64::MAX, f64::min)
    });
    if let Some(end) = end {
        let rest = &quiet[end..];
        let begin = rest.iter().min_by(|a, b| off(a.1, then).total_cmp(&off(b.1, then))).unwrap_or(&rest[0]);
        return (quiet[end].0, begin.1);
    }
    // They run into each other: the quietest moment, not far from where the one is said to end.
    const NEAR: f64 = 15.0;
    let middle = to.clamp(here as f64, there as f64);
    let low = ((middle - NEAR).max(here as f64)) as usize;
    let high = ((middle + NEAR).min(there as f64)) as usize;
    let sum = |i: usize| piece.level[i.saturating_sub(1)..(i + 2).min(piece.level.len())].iter().sum::<f32>();
    let at = (low + 1..high).min_by(|a, b| sum(*a).total_cmp(&sum(*b))).unwrap_or(low);
    (at, at)
}

/// The words without what is no speech: `[Music]`, `(laughs)`, `♪`, and a phrase that a
/// recogniser fell into saying over and over.
fn spoken(heard: &[HeardWord]) -> Vec<HeardWord> {
    let mut out: Vec<HeardWord> = Vec::with_capacity(heard.len());
    let mut i = 0;
    while i < heard.len() {
        let w = &heard[i];
        let close = match w.text.chars().next() {
            Some('[') => Some(']'),
            Some('(') => Some(')'),
            Some('*') if w.text.chars().count() > 1 => Some('*'),
            _ => None,
        };
        if let Some(close) = close {
            let has = |(k, w): (usize, &HeardWord)| w.text.chars().skip(usize::from(k == 0)).any(|c| c == close);
            if let Some(n) = heard[i..].iter().take(8).enumerate().position(has) {
                i += n + 1;
                continue;
            }
        }
        if w.text.chars().any(char::is_alphanumeric) {
            out.push(w.clone());
        }
        i += 1;
    }
    for n in 1..=12 {
        unlooped(&mut out, n);
    }
    out
}

/// Takes a phrase of `n` words that comes many times on end down to once.
fn unlooped(words: &mut Vec<HeardWord>, n: usize) {
    // (People do say "no" five times.)
    let most = if n < 3 { 8 } else { 4 };
    let said: Vec<String> = words.iter().map(|w| plain(&w.text)).collect();
    let mut keep = vec![true; words.len()];
    let mut i = 0;
    while i + n <= said.len() {
        let mut times = 1;
        while i + (times + 1) * n <= said.len() && said[i..i + n] == said[i + times * n..i + (times + 1) * n] {
            times += 1;
        }
        if times >= most {
            keep[i + n..i + times * n].fill(false);
        }
        i += if times > 1 { (times - 1) * n + 1 } else { 1 };
    }
    let mut k = keep.into_iter();
    words.retain(|_| k.next().unwrap_or(true));
}
