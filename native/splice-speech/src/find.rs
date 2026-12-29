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
/// Longer things that people say twice, and mean it. (Two words or fewer are never sure.)
const TWICE: [&[&str]; 14] = [
    &["are", "you", "ready"],
    &["are", "you", "sure"],
    &["can", "you", "hear", "me"],
    &["come", "on", "in"],
    &["day", "by", "day"],
    &["here", "we", "go"],
    &["i", "love", "you"],
    &["let", "me", "see"],
    &["little", "by", "little"],
    &["on", "and", "on"],
    &["over", "and", "over"],
    &["step", "by", "step"],
    &["thank", "you", "very", "much"],
    &["what", "a", "day"],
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
            out.push(Found {
                words: at[i]..at[i + n],
                what: What::Repeat,
                sure: !meant(&said[i..i + n], &words[at[i + n - 1]].text),
            });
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

/// Whether words that are said twice may be meant so: few of them, a way of speaking, or a short
/// question or call ("Are you ready? Are you ready?"). `last`: the last one as it is written.
fn meant(said: &[String], last: &str) -> bool {
    const FEW: usize = 2;
    const SHORT: usize = 5;
    let end = last.trim_end_matches(['"', '\'', '”', '’', ')']);
    said.len() <= FEW
        || TWICE.iter().any(|t| said.len() == t.len() && said.iter().zip(*t).all(|(a, b)| a == b))
        || said.iter().all(|w| DOUBLED.contains(&w.as_str()) || w.chars().all(|c| c.is_ascii_digit()))
        || said.len() <= SHORT && end.ends_with(['!', '?', '！', '？'])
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

/// What is known to be quiet, and may go, beside words that go, ms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quiet {
    /// Since when it is quiet before them, and until when after them.
    pub from: u32,
    pub to: u32,
    /// The clip begins or ends there.
    pub begins: bool,
    pub ends: bool,
}

/// What is kept of the quiet beside a cut at least, where there is any, ms.
const BESIDE: u32 = 40;
/// The pause that is left where words went, if there was one, ms. A shorter piece of a clip is not
/// left at the clip's end, where it would only flash by.
const LEFT: u32 = 150;
/// The most that goes with words of the quiet beside them, ms. In ten minutes each of a fluent and a
/// halting speaker (100 hesitations) half are followed by less than a tenth of a second, and the
/// longest silences last two seconds: those are pauses, and shortening them is asked for by itself.
pub const BEYOND: u32 = 500;

/// The stretch to take out so that words said from `from` to `to` go. The pause before them stays
/// and the one after them goes, so that what is left is as long apart as somebody speaking would
/// leave it.
pub fn cut(from: u32, to: u32, quiet: Quiet) -> Cut {
    let to = to.max(from);
    let (last, next) = (quiet.from.min(from), quiet.to.max(to));
    let (before, after) = (from - last, next - to);
    // Before the cut stays the pause that was there, but not its very end, where the word that goes begins.
    let mut head = before - (before / 2).min(BESIDE);
    if quiet.begins && head < LEFT {
        head = 0;
    }
    let keep = before.max(after.min(LEFT));
    let tail = keep.saturating_sub(head).max((after / 2).min(BESIDE)).min(after);
    let begin = last + head;
    let mut end = (next - tail).min(to + BEYOND.saturating_sub(from - begin));
    // (Of a clip that says nothing else, nothing is left.)
    let alone = quiet.begins && head == 0;
    if quiet.ends && next - end < LEFT + u32::from(alone) {
        end = next;
    }
    Cut { from: begin, to: end, from_within: (last, from), to_within: (to, next) }
}

/// A pause between two words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pause {
    /// The word it comes before.
    pub before: usize,
    pub from: u32,
    pub to: u32,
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
                ("to, uh,".into(), false),
                ("Very".into(), false)
            ]
        );
        let w = said("We went to the big market. We went to the old big market in town. It rained. Then it stopped.");
        assert_eq!(list(&w, &repeats(&w)), [("We went to the big market.".to_string(), false)]);
        // One word with a sign after it may end one sentence and begin the next.
        let w = said("People forget the water, water every morning. I, I think so.");
        assert_eq!(list(&w, &repeats(&w)), [("water,".to_string(), false), ("I,".into(), false)]);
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
    fn what_people_say_twice_on_purpose_is_not_sure() {
        for t in [
            "New York, New York",
            "on and on and on",
            "Tick tock, tick tock",
            "Little by little by little",
            "Are you ready? Are you ready?",
            "Where is he? Where is he? Gone.",
            "No no no no no no",
            "Thank you very much. Thank you very much.",
        ] {
            let w = said(t);
            let found = repeats(&w);
            assert!(!found.is_empty() && found.iter().all(|f| !f.sure), "{t}: {:?}", list(&w, &found));
        }
        let w = said("We need the soil we need the soil here.");
        assert_eq!(list(&w, &repeats(&w)), [("We need the soil".to_string(), true)]);
    }

    fn quiet(from: u32, to: u32) -> Quiet {
        Quiet { from, to, begins: false, ends: false }
    }

    #[test]
    fn a_cut_leaves_its_neighbours_whole_and_the_pause_before_it() {
        // Quiet since 1300, um 1900-2200, the next word at 2300.
        let c = cut(1900, 2200, quiet(1300, 2300));
        assert_eq!((c.from_within, c.to_within), ((1300, 1900), (2200, 2300)));
        assert!(c.from > 1300 && c.from <= 1900 && c.to >= 2200 && c.to < 2300, "{c:?}");
        let pause = (c.from - 1300) + (2300 - c.to);
        assert_eq!(pause, 600, "as long as the pause before it");
        // Words that run into each other are cut where they meet; without a pause before it a short one is left.
        let c = cut(500, 700, quiet(500, 700));
        assert_eq!((c.from, c.to), (500, 700));
        let c = cut(500, 700, quiet(500, 1100));
        assert_eq!((c.from, c.to), (500, 1100 - LEFT));
    }

    #[test]
    fn a_cut_takes_no_more_than_so_much_beyond_its_words() {
        for (before, after) in [(0, 5000), (400, 5000), (5000, 5000), (0, 600), (30, 700)] {
            let c = cut(10_000, 10_300, quiet(10_000 - before, 10_300 + after));
            assert!(c.to - c.from <= 300 + BEYOND, "{before} {after}: {c:?}");
            assert!(c.to >= 10_300 && c.from <= 10_000);
        }
        assert_eq!(cut(10_000, 10_300, quiet(10_000, 15_300)).to, 10_300 + BEYOND);
    }

    #[test]
    fn a_piece_that_would_only_flash_by_is_not_left_at_a_clip_s_end() {
        // The clip begins 100 ms before and ends 200 ms after the word.
        let q = Quiet { from: 900, to: 1500, begins: true, ends: true };
        let c = cut(1000, 1300, q);
        assert_eq!((c.from, c.to), (900, 1500));
        // Far from its ends it stays as it was.
        let q = Quiet { from: 0, to: 5000, begins: true, ends: true };
        let c = cut(1000, 1300, q);
        assert_eq!((c.from, c.to), (960, 1760));
    }

    #[test]
    fn a_pause_is_shortened_from_its_middle() {
        let p = Pause { before: 1, from: 1300, to: 2400 };
        let c = p.cut(300).unwrap();
        assert_eq!((c.to - c.from, c.from), (800, 1300 + 180));
        assert_eq!(p.cut(1100), None);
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
