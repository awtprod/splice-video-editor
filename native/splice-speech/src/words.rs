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

/// A piece's words in the file, each with its ends where they are heard; and the stretches of the
/// piece (in steps) where something is heard that no word was written for.
pub fn placed(heard: &[HeardWord], piece: &Piece) -> (Vec<Word>, Vec<(usize, usize)>) {
    let words: Vec<HeardWord> = spoken(heard);
    let mut taken: Vec<(usize, usize)> = Vec::with_capacity(words.len());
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
            None => ends(piece, here, high, ended(w, from)),
            Some(n) => {
                let there = (middle(n) as usize).clamp(here, high.saturating_sub(1));
                let (to, then) = between(piece, here, there, ended(w, from), n);
                begin = Some(then);
                to
            }
        };
        let to = to.max(from + SHORTEST).min(high.max(from + SHORTEST));
        taken.push((from, to));
        let loudest = piece.level.get(from..to.min(len)).unwrap_or_default().iter().copied().fold(f32::MIN, f32::max);
        // (Words that are heard where nothing is, are invented.)
        if loudest < piece.quiet || w.text.len() > LONGEST {
            continue;
        }
        let ms = |s: usize| ((s - part.at + part.file) * 1000 / STEPS) as u32;
        let from = ms(from).max(out.last().map_or(0, |l| l.to));
        let to = ms(to).max(from + 10);
        out.push(Word {
            from,
            to,
            text: w.text.clone(),
            confidence: w.confidence.clamp(0.0, 1.0),
            glued: w.glued && !out.is_empty(),
        });
    }
    (out, untaken(piece, &taken))
}

/// Where a word ends, steps: as it was said, unless it would have to be spoken very slowly (a
/// hesitation after it is easily taken for its end).
fn ended(w: &HeardWord, from: usize) -> f64 {
    (w.to * STEPS as f64).min(from as f64 + 1.6 * about(&w.text))
}

/// The shortest sound that may be a word nobody wrote, steps.
const SOUND: usize = 12;

/// The stretches of a piece that are not quiet and not in `taken` (which is in order).
fn untaken(piece: &Piece, taken: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for part in &piece.parts {
        let (mut at, high) = (part.at, part.at + part.len);
        let inside = taken.iter().copied().filter(|t| t.0 < high && t.1 > part.at);
        for (from, to) in inside.chain([(high, high)]) {
            if from > at {
                let mut a = at;
                for q in quiets(piece, at, from).into_iter().chain([(from, from)]) {
                    let loud = piece.level[a..q.0].iter().filter(|l| **l >= piece.quiet).count();
                    if loud >= SOUND {
                        out.push((a, q.0));
                    }
                    a = q.1;
                }
            }
            at = at.max(to);
        }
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

fn ends(piece: &Piece, here: usize, high: usize, to: f64) -> usize {
    let near = quiets(piece, here, high).into_iter().min_by(|a, b| off(a.0, to).total_cmp(&off(b.0, to)));
    let end = near.map_or(high, |q| q.0);
    if end as f64 > to + LATE { dip(piece, here, high, to) } else { end }
}

/// How much later than expected the quiet after a word may begin, steps: past that, something else
/// was said without a pause.
const LATE: f64 = 25.0;

/// The quietest moment near `at`, within `from..to`.
fn dip(piece: &Piece, from: usize, to: usize, at: f64) -> usize {
    const NEAR: f64 = 15.0;
    let at = at.clamp(from as f64, to as f64);
    let low = (at - NEAR).max(from as f64) as usize;
    let high = (at + NEAR).min(to as f64) as usize;
    let sum = |i: usize| piece.level[i.saturating_sub(1)..(i + 2).min(piece.level.len())].iter().sum::<f32>();
    (low + 1..high).min_by(|a, b| sum(*a).total_cmp(&sum(*b))).unwrap_or(low)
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
fn between(piece: &Piece, here: usize, there: usize, to: f64, next: &HeardWord) -> (usize, usize) {
    let then = guessed(next);
    let quiet = quiets(piece, here, there);
    let end = quiet.iter().position(|q| off(q.0, to) <= quiet.iter().map(|o| off(o.0, to)).fold(f64::MAX, f64::min));
    if let Some(end) = end {
        let rest = &quiet[end..];
        let begin = rest.iter().min_by(|a, b| off(a.1, then).total_cmp(&off(b.1, then))).unwrap_or(&rest[0]);
        let ended = quiet[end].0;
        return (if ended as f64 > to + LATE { dip(piece, here, ended, to) } else { ended }, begin.1);
    }
    // They run into each other: the quietest moment, not far from where the one is said to end.
    let at = dip(piece, here, there, to);
    (at, at)
}

/// Whether a word is a hesitation, in the languages whose are known: what is said while thinking,
/// and means nothing.
pub fn hesitation(text: &str) -> bool {
    let p = plain(text);
    // (However long it is drawn out.)
    let mut short: Vec<char> = p.chars().collect();
    short.dedup();
    let short: String = short.into_iter().collect();
    matches!(
        short.as_str(),
        "um" | "uh"
            | "uhm"
            | "umh"
            | "er"
            | "erm"
            | "ehm"
            | "em"
            | "hm"
            | "hem"
            | "äh"
            | "ähm"
            | "öh"
            | "öhm"
            | "euh"
            | "euhm"
            | "ãh"
            | "eh"
            | "ah"
            | "mh"
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(text: &str) -> Vec<HeardWord> {
        let one = |(i, t): (usize, &str)| HeardWord {
            from: i as f64,
            to: i as f64 + 0.5,
            text: t.into(),
            confidence: 0.9,
            glued: false,
        };
        text.split_whitespace().enumerate().map(one).collect()
    }

    fn after(text: &str) -> String {
        spoken(&heard(text)).iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn a_phrase_that_a_recogniser_fell_into_comes_once() {
        let looped = format!("We begin. {}The end.", "Thank you for watching. ".repeat(6));
        assert_eq!(after(&looped), "We begin. Thank you for watching. The end.");
        assert_eq!(after(&format!("Yes. {}Right.", "la ".repeat(12))), "Yes. la Right.");
        // People say things two or three times, and "no" more often.
        let said = "Come here. Come here. Come here. no no no no no";
        assert_eq!(after(said), said);
        assert_eq!(after("[Music] One (laughs loudly) two ♪"), "One two");
    }
}
