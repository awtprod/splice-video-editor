//! What is found among words: hesitations, repeats, pauses, a phrase; and where to cut so that words
//! go without a scratch on their neighbours.
//!
//! All of it is over words in the order they are heard. Their times may be a file's or a
//! timeline's.

use std::ops::Range;

use crate::words::{Word, hesitation, plain};

/// Words that could go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub words: Range<usize>,
    pub what: What,
    /// It can go unseen; the others are for a person to look at first.
    pub sure: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    /// "um".
    Hesitation,
    /// "you know," said by the way.
    Phrase,
    /// Said again, word for word.
    Repeat,
    /// Said again a little differently.
    Again,
}

/// What people say by the way. Listed only where it stands by itself.
const BY_THE_WAY: [&[&str]; 9] = [
    &["you", "know"],
    &["i", "mean"],
    &["like"],
    &["sort", "of"],
    &["kind", "of"],
    &["basically"],
    &["actually"],
    &["you", "see"],
    &["right"],
];
/// Words that people double on purpose, or rightly.
const DOUBLED: [&str; 21] = [
    "very", "no", "yes", "yeah", "really", "so", "bye", "ha", "that", "had", "is", "much", "many", "far", "never",
    "again", "ok", "okay", "hey", "more", "please",
];
/// A pause that sets words apart, ms.
const APART: u32 = 150;
/// The longest passage said twice that is looked for, words.
const PASSAGE: usize = 60;

fn ends_with_sign(text: &str) -> bool {
    text.ends_with([',', '.', '!', '?', ';', ':', '…', '-', '—', '。', '、', '！', '？'])
}

/// Whether a sentence ends with this word.
pub fn ends_sentence(text: &str) -> bool {
    text.trim_end_matches(['"', '\'', '”', '’', ')']).ends_with(['.', '!', '?', '…', '。', '！', '？'])
}

/// The hesitations, and what is said by the way.
pub fn fillers(words: &[Word]) -> Vec<Found> {
    let said: Vec<String> = words.iter().map(|w| plain(&w.text)).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        if hesitation(&words[i].text) {
            out.push(Found { words: i..i + 1, what: What::Hesitation, sure: true });
            i += 1;
            continue;
        }
        let way =
            BY_THE_WAY.iter().find(|p| said[i..].iter().zip(p.iter()).filter(|(a, b)| a == *b).count() == p.len());
        if let Some(p) = way {
            let end = i + p.len();
            let before =
                i == 0 || ends_with_sign(&words[i - 1].text) || words[i].from.saturating_sub(words[i - 1].to) >= APART;
            if before && ends_with_sign(&words[end - 1].text) {
                out.push(Found { words: i..end, what: What::Phrase, sure: false });
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// What is said twice in a row, of which the first goes: word for word, or a sentence begun again
/// a little differently. Hesitations between the two go too.
pub fn repeats(words: &[Word]) -> Vec<Found> {
    // (Hesitations do not count as words here.)
    let at: Vec<usize> = (0..words.len()).filter(|i| !hesitation(&words[*i].text)).collect();
    let said: Vec<String> = at.iter().map(|i| plain(&words[*i].text)).collect();
    let mut out: Vec<Found> = Vec::new();
    let mut i = 0;
    while i < said.len() {
        let longest = PASSAGE.min((said.len() - i) / 2);
        let twice = (1..=longest).rev().find(|n| said[i..i + n] == said[i + n..i + 2 * n] && !said[i].is_empty());
        if let Some(n) = twice {
            // ("… forget the water, water every morning": two sentences. "I, I think" is not.)
            let apart = said[i].chars().count() > 3 && ends_with_sign(&words[at[i]].text);
            let number = said[i].chars().all(|c| c.is_ascii_digit());
            let meant = n == 1 && (apart || number || DOUBLED.contains(&said[i].as_str()));
            out.push(Found { words: at[i]..at[i + n], what: What::Repeat, sure: !meant });
            i += n;
            continue;
        }
        if let Some(n) = begun_again(words, &at, &said, i) {
            out.push(Found { words: at[i]..at[i + n], what: What::Again, sure: false });
            i += n;
            continue;
        }
        i += 1;
    }
    out
}

/// Whether what begins at word `i` is begun again within a sentence: with the same three words, and
/// mostly the same after them. How many words come before that.
fn begun_again(words: &[Word], at: &[usize], said: &[String], i: usize) -> Option<usize> {
    const SAME: usize = 3;
    let first = i == 0
        || ends_sentence(&words[at[i - 1]].text)
        || words[at[i]].from.saturating_sub(words[at[i - 1]].to) >= 2 * APART;
    if !first || i + 2 * SAME > said.len() {
        return None;
    }
    let mut sentences = 0;
    for n in SAME..=PASSAGE.min(said.len() - i - SAME) {
        if ends_sentence(&words[at[i + n - 1]].text) {
            sentences += 1;
        }
        if said[i..i + SAME] == said[i + n..i + n + SAME] {
            let (a, b) = (&said[i..i + n], &said[i + n..(i + 2 * n).min(said.len())]);
            // (Two sentences may begin alike and go on differently.)
            let same = a[SAME..].iter().filter(|w| b[SAME..].contains(w)).count();
            return (same * 3 >= (a.len() - SAME) * 2).then_some(n);
        }
        if sentences > 1 {
            break;
        }
    }
    None
}

/// Where these words are said, as they are written: signs and capital letters do not matter.
pub fn phrase(words: &[Word], text: &str) -> Vec<Range<usize>> {
    let want: Vec<String> = apart(text).collect();
    // (A word may be written as two: "on-line".)
    let said: Vec<(usize, String)> =
        words.iter().enumerate().flat_map(|(i, w)| apart(&w.text).map(move |p| (i, p))).collect();
    if want.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut i = 0;
    while i + want.len() <= said.len() {
        if said[i..i + want.len()].iter().zip(&want).all(|(a, b)| a.1 == *b) {
            out.push(said[i].0..said[i + want.len() - 1].0 + 1);
            i += want.len();
        } else {
            i += 1;
        }
    }
    out
}

/// The words of a text, one by one, as they are compared.
fn apart(text: &str) -> impl Iterator<Item = String> + '_ {
    let ends = |c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—' | '…');
    text.split(ends)
        .flat_map(|w| {
            // (Scripts without spaces: letter by letter.)
            let p = plain(w);
            if p.chars().any(crate::words::without_spaces) { p.chars().map(String::from).collect() } else { vec![p] }
        })
        .filter(|w| !w.is_empty())
}

/// A stretch of time to take out, ms, and how far each of its ends may move without touching a word
/// that stays or leaving some of one that goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub from: u32,
    pub to: u32,
    pub from_within: (u32, u32),
    pub to_within: (u32, u32),
}

/// What is kept of the quiet beside a cut at least, where there is any, ms.
const BESIDE: u32 = 40;
/// The pause that is left where words went, if there was one, ms.
const LEFT: u32 = 150;

/// The stretches to take out so that these words go. The pause before them stays and the one
/// after them goes, so that what is left is as long apart as somebody speaking would leave it.
pub fn cuts(words: &[Word], ranges: &[Range<usize>]) -> Vec<Cut> {
    let mut all: Vec<Range<usize>> =
        ranges.iter().filter(|r| r.start < r.end && r.end <= words.len()).cloned().collect();
    all.sort_by_key(|r| (r.start, r.end));
    let mut one: Vec<Range<usize>> = Vec::with_capacity(all.len());
    for r in all {
        match one.last_mut() {
            Some(l) if r.start <= l.end => l.end = l.end.max(r.end),
            _ => one.push(r),
        }
    }
    one.into_iter()
        .map(|r| {
            let (from, to) = (words[r.start].from, words[r.end - 1].to.max(words[r.start].from));
            let last = r.start.checked_sub(1).map_or(0, |i| words[i].to).min(from);
            let next = words.get(r.end).map_or(to.saturating_add(2 * BESIDE), |w| w.from).max(to);
            let (before, after) = (from - last, next - to);
            let keep = before.max(after.min(LEFT));
            // Before the cut stays the pause that was there, but not its very end, where the word that goes begins.
            let head = before - (before / 2).min(BESIDE);
            let tail = (keep - head).max((after / 2).min(BESIDE)).min(after);
            Cut { from: last + head, to: next - tail, from_within: (last, from), to_within: (to, next) }
        })
        .collect()
}

/// A pause between two words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pause {
    /// The word it comes before.
    pub before: usize,
    pub from: u32,
    pub to: u32,
    /// Something else is heard in it: laughter, applause, a noise.
    pub sound: bool,
}

impl Pause {
    pub fn length(&self) -> u32 {
        self.to - self.from
    }

    /// What to take out of it so that `keep` ms are left.
    pub fn cut(&self, keep: u32) -> Option<Cut> {
        let gone = self.length().checked_sub(keep).filter(|g| *g > 0)?;
        // (A word dies away; the next begins at once.)
        let from = self.from + (keep * 3 / 5).max(BESIDE.min(keep));
        Some(Cut { from, to: from + gone, from_within: (self.from, self.to), to_within: (self.from, self.to) })
    }
}

/// The pauses of `least` ms or more. `sounds`: where something is heard that is no word.
pub fn pauses(words: &[Word], sounds: &[(u32, u32)], least: u32) -> Vec<Pause> {
    let between = words.windows(2).enumerate().filter(|(_, w)| w[1].from >= w[0].to.saturating_add(least));
    between
        .map(|(i, w)| {
            let (from, to) = (w[0].to, w[1].from);
            let sound = sounds.iter().any(|s| s.0 < to && s.1 > from);
            Pause { before: i + 1, from, to, sound }
        })
        .collect()
}

/// The words as text, those from `from` on.
pub fn text(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words {
        if !out.is_empty() && !w.glued {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out
}

/// Where words are written one after another, each new paragraph begins: at a pause, or at a
/// sentence's end once one is long enough to read.
pub fn paragraphs(words: &[Word]) -> Vec<Range<usize>> {
    const LONG: usize = 40;
    const LONGEST: usize = 120;
    const PAUSE: u32 = 1500;
    let mut out = Vec::new();
    let mut from = 0;
    for i in 1..words.len() {
        let n = i - from;
        let pause = words[i].from.saturating_sub(words[i - 1].to);
        let ended = ends_sentence(&words[i - 1].text);
        if pause >= PAUSE || n >= LONG && ended || n >= LONGEST {
            out.push(from..i);
            from = i;
        }
    }
    if from < words.len() {
        out.push(from..words.len());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Words 300 ms long with 100 ms between them; `|` is a longer pause of half a second.
    pub(crate) fn said(text: &str) -> Vec<Word> {
        let mut at = 1000;
        let mut out = Vec::new();
        for t in text.split_whitespace() {
            if t == "|" {
                at += 500;
                continue;
            }
            out.push(Word { from: at, to: at + 300, text: t.into(), confidence: 0.9, glued: false });
            at += 400;
        }
        out
    }

    fn list(words: &[Word], found: &[Found]) -> Vec<(String, bool)> {
        found.iter().map(|f| (text(&words[f.words.clone()]), f.sure)).collect()
    }

    #[test]
    fn hesitations_are_found_and_words_like_them_are_not() {
        let w = said(
            "Um, my umbrella, uh, Er, fell. Ummm… You know, people know. I like it. I was, like, there. Hum along. Ah!",
        );
        let got = list(&w, &fillers(&w));
        let want = [
            ("Um,", true),
            ("uh,", true),
            ("Er,", true),
            ("Ummm…", true),
            ("You know,", false),
            ("like,", false),
            ("Ah!", true),
        ];
        assert_eq!(got, want.map(|(a, b)| (a.to_string(), b)));
    }

    #[test]
    fn the_first_of_two_goes_with_what_is_between_them() {
        let w = said(
            "The first thing you need is good soil. The first thing you need is good soil and plenty of sun. Go to, uh, to bed. Very very nice. Bye.",
        );
        assert_eq!(
            list(&w, &repeats(&w)),
            [
                ("The first thing you need is good soil.".to_string(), true),
                ("to, uh,".into(), true),
                ("Very".into(), false)
            ]
        );
        let w = said("We went to the big market. We went to the old big market in town. It rained. Then it stopped.");
        assert_eq!(list(&w, &repeats(&w)), [("We went to the big market.".to_string(), false)]);
        // One word with a sign after it may end one sentence and begin the next.
        let w = said("People forget the water, water every morning. I, I think so.");
        assert_eq!(list(&w, &repeats(&w)), [("water,".to_string(), false), ("I,".into(), true)]);
        // The same words, but not one after another; and two sentences that only begin alike.
        let w = said("I am here. You are there. I am here. The sun is hot. The sun is far away from all of us.");
        assert_eq!(list(&w, &repeats(&w)), []);
        assert_eq!(repeats(&[]), []);
    }

    #[test]
    fn a_phrase_is_found_whatever_its_signs() {
        let w = said("So, water every morning! Water EVERY morning, on-line. Don’t.");
        assert_eq!(phrase(&w, "water every Morning"), [1..4, 4..7]);
        assert_eq!(phrase(&w, "on line, don't"), vec![7..9; 1]);
        assert_eq!(phrase(&w, " ?! "), []);
        assert_eq!(phrase(&w, "every evening"), []);
    }

    #[test]
    fn a_cut_leaves_its_neighbours_whole_and_the_pause_before_it() {
        let w = said("show. | Um, my name");
        // show ends at 1300; um 1900-2200; my begins at 2300.
        let c = cuts(&w, std::slice::from_ref(&(1..2)))[0];
        assert_eq!((c.from_within, c.to_within), ((1300, 1900), (2200, 2300)));
        assert!(c.from > 1300 && c.from <= 1900 && c.to >= 2200 && c.to < 2300, "{c:?}");
        let pause = (c.from - 1300) + (2300 - c.to);
        assert_eq!(pause, 600, "as long as the pause before it");
        // Words that run into each other are cut where they meet.
        let tight: Vec<Word> = [(0, 500, "for"), (500, 700, "uh"), (700, 900, "you")]
            .map(|(from, to, t)| Word { from, to, text: t.into(), confidence: 1.0, glued: false })
            .to_vec();
        let c = cuts(&tight, std::slice::from_ref(&(1..2)))[0];
        assert_eq!((c.from, c.to), (500, 700));
        // Two that touch are one, the last leaves the rest of the clip, nonsense is left alone.
        assert_eq!(cuts(&w, &[1..2, 2..4]).len(), 1);
        assert_eq!(cuts(&w, &[2..2, 3..9]).len(), 0);
        let c = cuts(&w, std::slice::from_ref(&(3..4)))[0];
        assert!(c.to >= w[3].to && c.to <= w[3].to + 2 * BESIDE);
    }

    #[test]
    fn a_pause_is_shortened_from_its_middle_and_laughter_is_told_apart() {
        let w = said("one | | two | three");
        let p = pauses(&w, &[(1500, 1700)], 400);
        assert_eq!(
            p.iter().map(|p| (p.before, p.length(), p.sound)).collect::<Vec<_>>(),
            [(1, 1100, true), (2, 600, false)]
        );
        let c = p[0].cut(300).unwrap();
        assert_eq!((c.to - c.from, c.from), (800, 1300 + 180));
        assert_eq!(p[0].cut(1100), None);
    }

    #[test]
    fn paragraphs_hold_every_word_once() {
        let w = said(&"a b c. ".repeat(100));
        let p = paragraphs(&w);
        assert!(p.len() > 5);
        assert_eq!(p.iter().flat_map(|r| r.clone()).collect::<Vec<_>>(), (0..300).collect::<Vec<_>>());
        assert_eq!(paragraphs(&[]), []);
    }
}
