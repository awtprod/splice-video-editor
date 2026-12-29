//! Captions made of words: lines that can be read, broken where a reader would breathe.

use std::ops::Range;

use crate::find::ends_sentence;
use crate::words::{Word, hesitation};

/// How captions are made.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    /// The most letters in a line, and lines in a caption.
    pub letters: usize,
    pub lines: usize,
    /// How many letters can be read in a second.
    pub speed: f64,
    /// Hesitations are written too.
    pub hesitations: bool,
}

/// What a [`Shape`] may be.
pub const LETTERS: (usize, usize) = (8, 60);
pub const LINES: (usize, usize) = (1, 3);
pub const SPEED: (f64, f64) = (8.0, 40.0);

impl Default for Shape {
    fn default() -> Shape {
        // (What broadcasters and streaming services ask for.)
        Shape { letters: 42, lines: 2, speed: 20.0, hesitations: false }
    }
}

impl Shape {
    pub fn check(&self) -> Result<(), String> {
        if !(LETTERS.0..=LETTERS.1).contains(&self.letters) {
            return Err(format!("A line has {} to {} letters.", LETTERS.0, LETTERS.1));
        }
        if !(LINES.0..=LINES.1).contains(&self.lines) {
            return Err(format!("A caption has {} to {} lines.", LINES.0, LINES.1));
        }
        if !(SPEED.0..=SPEED.1).contains(&self.speed) {
            return Err(format!("The reading speed is {} to {} letters a second.", SPEED.0, SPEED.1));
        }
        Ok(())
    }
}

/// A caption, ms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub from: u32,
    pub to: u32,
    pub text: String,
}

/// A pause that ends a caption, ms.
const PAUSE: u32 = 700;
/// How long a caption stays at least and at most.
const SHORTEST: u32 = 1000;
const LONGEST: u32 = 7000;
/// Two captions nearer than this follow each other without a flicker.
const FLICKER: u32 = 250;

/// The captions of these words.
pub fn captions(words: &[Word], shape: &Shape) -> Vec<Line> {
    let kept: Vec<&Word> = words.iter().filter(|w| shape.hesitations || !hesitation(&w.text)).collect();
    let mut parts: Vec<Range<usize>> = Vec::new();
    let mut from = 0;
    for i in 1..=kept.len() {
        let over =
            i == kept.len() || ends_sentence(&kept[i - 1].text) || kept[i].from.saturating_sub(kept[i - 1].to) >= PAUSE;
        if over {
            split(&kept, from..i, shape, &mut parts);
            from = i;
        }
    }
    let mut out: Vec<Line> = Vec::with_capacity(parts.len());
    for (k, r) in parts.iter().enumerate() {
        let lines = wrapped(&kept[r.clone()], shape.letters, shape.lines);
        let (from, to) = (kept[r.start].from, kept[r.end - 1].to);
        let from = from.max(out.last().map_or(0, |l| l.to));
        let next = parts.get(k + 1).map_or(u32::MAX, |n| kept[n.start].from);
        // It stays as long as it takes to read, if nothing else is said meanwhile.
        let read = (lines.chars().count() as f64 / shape.speed * 1000.0) as u32;
        let to = to.max(from.saturating_add(read.max(SHORTEST))).min(next).max(from + 1);
        let to = if next.saturating_sub(to) < FLICKER { next } else { to };
        out.push(Line { from, to, text: lines });
    }
    out
}

fn letters(words: &[&Word]) -> usize {
    words.iter().enumerate().map(|(i, w)| w.text.chars().count() + usize::from(i > 0 && !w.glued)).sum()
}

fn fits(words: &[&Word], shape: &Shape) -> bool {
    let (Some(a), Some(b)) = (words.first(), words.last()) else { return true };
    b.to.saturating_sub(a.from) <= LONGEST && wrap(words, shape.letters).len() <= shape.lines
}

/// Splits words that are too many for a caption where it hurts the least.
fn split(words: &[&Word], range: Range<usize>, shape: &Shape, out: &mut Vec<Range<usize>>) {
    let mut todo = vec![range];
    while let Some(r) = todo.pop() {
        if r.len() < 2 || fits(&words[r.clone()], shape) {
            if !r.is_empty() {
                out.push(r);
            }
            continue;
        }
        let all = letters(&words[r.clone()]) as f64;
        // How many captions it will be at least: the first is one part of them.
        let most = (shape.letters * shape.lines) as f64;
        let n = (all / most).ceil().max(2.0);
        let mut before = 0.0;
        let mut best = (f64::MAX, r.start + 1);
        for i in r.start + 1..r.end {
            before += words[i - 1].text.chars().count() as f64 + 1.0;
            if before > most && i > r.start + 1 {
                break;
            }
            let last = &words[i - 1].text;
            let pause = f64::from(words[i].from.saturating_sub(words[i - 1].to).min(500)) / 500.0;
            let sign = if last.ends_with([',', ';', ':', '、', '-', '—']) { 0.45 } else { 0.0 };
            let bound = if holds_on(last) { 0.3 } else { 0.0 };
            let cost = (before / (all / n) - 1.0).abs() - sign - 0.3 * pause + bound;
            if cost < best.0 {
                best = (cost, i);
            }
        }
        todo.push(best.1..r.end);
        todo.push(r.start..best.1);
    }
}

/// A word that belongs to the next one.
fn holds_on(word: &str) -> bool {
    let w = crate::words::plain(word);
    matches!(
        w.as_str(),
        "a" | "an"
            | "the"
            | "of"
            | "to"
            | "in"
            | "on"
            | "at"
            | "for"
            | "and"
            | "or"
            | "but"
            | "my"
            | "your"
            | "is"
            | "are"
            | "with"
            | "i"
            | "we"
            | "you"
            | "very"
    )
}

/// The words in lines of up to `most` letters, as many as it takes.
fn wrap(words: &[&Word], most: usize) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut from = 0;
    for i in 0..words.len() {
        if i > from && letters(&words[from..=i]) > most {
            out.push(from..i);
            from = i;
        }
    }
    if from < words.len() {
        out.push(from..words.len());
    }
    out
}

/// The caption's text, its lines about as long as each other.
fn wrapped(words: &[&Word], most: usize, lines: usize) -> String {
    let n = wrap(words, most).len();
    let rows = if n < 2 || n > lines {
        wrap(words, most)
    } else {
        // The narrowest that takes no more lines.
        let least = letters(words) / n;
        (least..=most)
            .map(|m| wrap(words, m))
            .find(|r| r.len() <= n && r.iter().all(|r| letters(&words[r.clone()]) <= most))
            .unwrap_or_else(|| wrap(words, most))
    };
    let text = |r: &Range<usize>| {
        let mut t = String::new();
        for w in &words[r.clone()] {
            if !t.is_empty() && !w.glued {
                t.push(' ');
            }
            t.push_str(&w.text);
        }
        t
    };
    rows.iter().map(text).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str, length: u32, gap: u32) -> Vec<Word> {
        let at = |i: usize| i as u32 * (length + gap);
        text.split_whitespace()
            .enumerate()
            .map(|(i, t)| Word { from: at(i), to: at(i) + length, text: t.into(), confidence: 1.0, glued: false })
            .collect()
    }

    const TEXT: &str = "Welcome to the garden show. Um, my name is Sarah and I have been growing tomatoes, peppers and very many kinds of beans in this garden for twenty years with my family. Water!";

    #[test]
    fn every_word_is_there_in_lines_that_can_be_read() {
        for (letters, lines) in [(42, 2), (20, 1), (12, 2), (60, 3)] {
            let shape = Shape { letters, lines, ..Shape::default() };
            let words = said(TEXT, 250, 50);
            let got = captions(&words, &shape);
            let all = got.iter().map(|l| l.text.replace('\n', " ")).collect::<Vec<_>>().join(" ");
            assert_eq!(all, TEXT.replace("Um, ", ""));
            for l in &got {
                assert!(l.text.lines().count() <= lines, "{l:?}");
                assert!(l.text.lines().all(|t| t.chars().count() <= letters), "{l:?}");
                assert!(l.to > l.from && l.to - l.from <= LONGEST + SHORTEST);
            }
            assert!(got.windows(2).all(|w| w[0].to <= w[1].from), "{got:?}");
        }
    }

    #[test]
    fn a_caption_breaks_at_sentences_and_commas_and_stays_to_be_read() {
        let got = captions(&said(TEXT, 250, 50), &Shape::default());
        assert_eq!(got[0].text, "Welcome to the garden show.");
        assert!(got.iter().any(|l| l.text.ends_with("tomatoes,") || l.text.ends_with("family.")), "{got:?}");
        assert!(!got.iter().any(|l| l.text.ends_with(" the") || l.text.ends_with(" of")), "{got:?}");
        // One quick word stays a second.
        let last = got.last().unwrap();
        assert_eq!((last.text.as_str(), last.to - last.from), ("Water!", 1000));
    }

    #[test]
    fn odd_words_do_no_harm() {
        assert_eq!(captions(&[], &Shape::default()), []);
        assert_eq!(captions(&said("um uh", 100, 0), &Shape::default()), []);
        let long = "x".repeat(150);
        let got =
            captions(&said(&format!("{long} {long}"), 100, 0), &Shape { letters: 8, lines: 1, ..Shape::default() });
        assert_eq!(got.len(), 2, "a word that is longer than a line is not cut");
        assert!(Shape { letters: 0, ..Shape::default() }.check().is_err());
        assert!(Shape { speed: f64::NAN, ..Shape::default() }.check().is_err());
        assert!(Shape::default().check().is_ok());
    }
}
