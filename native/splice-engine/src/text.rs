//! A title's lines as glyphs: which font each character is drawn in, the Unicode bidirectional
//! order, and OpenType shaping (ligatures, kerning, joining letters, marks) through `harfrust`,
//! HarfBuzz's Rust port, as FFmpeg's `drawtext` shapes the reference's.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use harfrust::{BufferFlags, Direction, Feature, ShapeOptions, UnicodeBuffer};
use skrifa::GlyphId;
use skrifa::raw::types::Tag;
use unicode_properties::UnicodeEmoji as _;
use unicode_properties::emoji::{EmojiStatus, is_emoji_presentation_selector, is_regional_indicator};
use unicode_script::{Script, UnicodeScript as _};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::fonts::{self, FaceStyle, Han, Library, LoadedFont, Pick};

/// The most glyphs a line has (a font can turn one character into many), and a crawl's one long
/// line.
const MAX_GLYPHS: usize = 4096;
pub(crate) const CRAWL_GLYPHS: usize = 1 << 17;
/// The most characters of what a reader sees as one letter: its marks, or an emoji's parts. No
/// writing has so many; shaping takes longer and longer with each.
const MAX_LETTER: usize = 32;
/// The font files a title holds in memory for what its own lacks.
const MAX_HELD: usize = 512 << 20;

/// A glyph and where it goes, in ems from the line's start on its baseline (y up).
pub(crate) struct Glyph {
    pub font: Arc<LoadedFont>,
    pub id: GlyphId,
    pub x: f64,
    pub y: f32,
    /// It is drawn leaning, its font having no italics.
    pub slanted: bool,
}

/// A line of glyphs, left to right.
#[derive(Default)]
pub(crate) struct Line {
    pub glyphs: Vec<Glyph>,
    /// Its length in ems.
    pub advance: f64,
    /// The letter spacing after its last glyph, which is no part of its length.
    trailing: f64,
}

/// What could not be drawn as asked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Faults {
    /// The title's family is not on this computer (DM Sans is drawn).
    pub family: bool,
    /// The family has no such style: the one drawn.
    pub style: Option<FaceStyle>,
    /// The same for some lines' own style: the one asked for, and the one drawn.
    pub line_style: Option<(FaceStyle, FaceStyle)>,
    /// Why the family's file could not be read (DM Sans is drawn).
    pub unreadable: Option<String>,
    /// No font here has some of the characters (boxes are drawn).
    pub characters: bool,
    /// Some characters ask for more work to draw than they may (they are plain, or left out).
    pub heavy: bool,
    /// The computer's fonts were still being read.
    pub waiting: bool,
    /// A caption is longer than is drawn.
    pub cut: bool,
}

/// Shapes a title's lines in one family and its fallbacks.
pub(crate) struct Shaper {
    library: Arc<Library>,
    family: String,
    want: FaceStyle,
    main: Arc<LoadedFont>,
    /// The family's faces used so far, `main` among them.
    faces: Vec<(FaceStyle, Arc<LoadedFont>)>,
    han: Han,
    /// Letter spacing in ems.
    spacing: f32,
    /// Fallback faces by the cluster they were found for (a title repeats its characters), for
    /// each of `faces`; `at` is the one in use.
    found: Vec<HashMap<String, Option<Arc<LoadedFont>>>>,
    at: usize,
    /// Those faces, each read once however many characters need it.
    held: Vec<(Pick, Option<Arc<LoadedFont>>)>,
    /// The most glyphs a line has.
    pub most: usize,
    /// The side lines are read from: the left, as the reference reads every title, or (`None`)
    /// where a line's first letter says (Arabic and Hebrew from the right).
    pub base: Option<unicode_bidi::Level>,
    /// Letters of a font that has no italics are slanted where they are to be italic.
    slants: bool,
    pub faults: Faults,
}

/// A piece of a line in one font, script and direction: a range of the text.
struct Piece {
    range: Range<usize>,
    font: Arc<LoadedFont>,
    slanted: bool,
    script: Script,
}

impl Shaper {
    /// For a title of `text` in `family` at `want`, with `spacing` ems between letters.
    pub fn new(library: Arc<Library>, family: &str, want: FaceStyle, spacing: f32, text: &str) -> Shaper {
        let pick = library.pick(family, want);
        let mut faults = Faults { family: !pick.family, ..Default::default() };
        if pick.family && pick.style != want {
            faults.style = Some(pick.style);
        }
        let main = library.load(pick.face, pick.style).unwrap_or_else(|e| {
            faults.unreadable = Some(e);
            let own = fonts::bundled();
            let p = own.pick(fonts::BUNDLED[0], want);
            own.load(p.face, p.style).expect("a bundled font loads")
        });
        // (After an unreadable file the bundled font leads; its place in every library is the
        // same, the first.)
        Shaper {
            library,
            family: family.to_owned(),
            want,
            faces: vec![(want, main.clone())],
            main,
            han: Han::of(text),
            spacing,
            found: vec![HashMap::new()],
            at: 0,
            held: Vec::new(),
            most: MAX_GLYPHS,
            base: Some(unicode_bidi::Level::ltr()),
            slants: false,
            faults,
        }
    }

    /// For captions: lines are read from the side of their first letter, and what is italic is
    /// slanted where its font has no italics.
    pub fn for_captions(&mut self) {
        (self.base, self.slants) = (None, true);
        self.faults.style = self.faults.style.filter(|got| got.weight != self.want.weight || !self.want.italic);
    }

    /// The lines that follow are in the family's face at `want`.
    pub fn face(&mut self, want: FaceStyle) {
        if want == self.want {
            return;
        }
        self.at = match self.faces.iter().position(|f| f.0 == want) {
            Some(i) => i,
            None => {
                let pick = self.library.pick(&self.family, want);
                let slanted = FaceStyle { italic: pick.style.italic || (want.italic && self.slants), ..pick.style };
                if pick.family && slanted != want {
                    self.faults.line_style.get_or_insert((want, pick.style));
                }
                // (A family that could not be read has said so, and is drawn in the first face.)
                let loaded =
                    if self.faults.unreadable.is_none() { self.library.load(pick.face, pick.style).ok() } else { None };
                let face = loaded.unwrap_or_else(|| self.faces[0].1.clone());
                self.faces.push((want, face));
                self.found.push(HashMap::new());
                self.faces.len() - 1
            }
        };
        (self.want, self.main) = (want, self.faces[self.at].1.clone());
    }

    /// Whether a glyph's font is the title's own.
    pub fn is_main(&self, font: &Arc<LoadedFont>) -> bool {
        self.faces.iter().any(|f| Arc::ptr_eq(font, &f.1))
    }

    /// A fallback face, read (`None`: it cannot be, or the title has too many large ones).
    fn read(&mut self, pick: Pick) -> Option<Arc<LoadedFont>> {
        if let Some(h) = self.held.iter().find(|h| h.0 == pick) {
            return h.1.clone();
        }
        let held: usize = self.held.iter().filter_map(|h| h.1.as_ref()).map(|f| f.bytes()).sum();
        let font = if held < MAX_HELD { self.library.load(pick.face, pick.style).ok() } else { None };
        self.held.push((pick, font.clone()));
        font
    }

    /// Where the main font's line starts above its baseline, in ems.
    pub fn ascent(&self) -> f32 {
        use skrifa::MetadataProvider as _;
        let m = self.main.font().metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
        m.ascent / f32::from(m.units_per_em.max(1))
    }

    /// How high the main font's capitals are, in ems.
    pub fn capitals(&self) -> f32 {
        use skrifa::MetadataProvider as _;
        let m = self.main.font().metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
        let high = m.cap_height.unwrap_or(0.0) / f32::from(m.units_per_em.max(1));
        if (0.2..=1.5).contains(&high) { high } else { 0.7 }
    }

    /// The font for one character as a reader sees it.
    fn font_for(&mut self, cluster: &str, before: Option<&Arc<LoadedFont>>) -> Arc<LoadedFont> {
        if cluster.chars().all(blank) {
            // A gap is as wide as the letters' own, not as an emoji font's.
            return before.filter(|f| !f.colour).unwrap_or(&self.main).clone();
        }
        let emoji = wants_colour(cluster);
        if !(emoji && !self.main.colour)
            && cluster.chars().all(|c| fonts::ignorable(c) || self.library.has(self.main.face, c))
        {
            return self.main.clone();
        }
        let font = match self.found[self.at].get(cluster) {
            Some(f) => f.clone(),
            None => {
                let mut p = self.library.fallback(cluster, self.want, emoji, self.han);
                if p.is_none() {
                    // No font has all of it: the one with its first character draws that much.
                    let first = cluster.chars().next().map(String::from).unwrap_or_default();
                    p = self.library.fallback(&first, self.want, emoji, self.han);
                }
                let font = p.and_then(|p| self.read(p));
                self.found[self.at].insert(cluster.to_string(), font.clone());
                font
            }
        };
        font.unwrap_or_else(|| {
            self.faults.characters = true;
            self.main.clone()
        })
    }

    /// The glyphs of one line of text.
    pub fn line(&mut self, text: &str) -> Line {
        let (text, face) = (&*within_letters(text), self.want);
        self.part(text, 0..text.len(), &|_| face)
    }

    /// The glyphs of a part of a line of text, which is read from the same side as the whole.
    /// `face` is the one of the character at a place in `text`.
    pub fn part(&mut self, text: &str, part: Range<usize>, face: &dyn Fn(usize) -> FaceStyle) -> Line {
        let mut line = Line::default();
        let info = unicode_bidi::BidiInfo::new(text, self.base);
        let mut buffer = UnicodeBuffer::new();
        for para in &info.paragraphs {
            let within = para.range.start.max(part.start)..para.range.end.min(part.end);
            if within.is_empty() {
                continue;
            }
            let (levels, runs) = info.visual_runs(para, within);
            for run in runs {
                let rtl = levels.get(run.start).is_some_and(|l| l.is_rtl());
                let mut pieces = self.pieces(text, run, face);
                if rtl {
                    pieces.reverse();
                }
                for p in pieces {
                    buffer = self.shape(&mut line, text, &p, rtl, buffer);
                }
            }
        }
        line.advance -= line.trailing;
        line
    }

    /// Splits a run of one direction where the font or the script changes.
    fn pieces(&mut self, text: &str, run: Range<usize>, face: &dyn Fn(usize) -> FaceStyle) -> Vec<Piece> {
        let mut out: Vec<Piece> = Vec::new();
        for (at, cluster) in text[run.clone()].grapheme_indices(true) {
            let start = run.start + at;
            self.face(face(start));
            let font = self.font_for(cluster, out.last().map(|p| &p.font));
            let slanted = self.slants && self.want.italic && !font.italic && !font.colour;
            let real = |s: &Script| !matches!(s, Script::Common | Script::Inherited | Script::Unknown);
            let script = cluster.chars().map(|c| c.script()).find(real);
            match out.last_mut() {
                Some(p)
                    if Arc::ptr_eq(&p.font, &font)
                        && p.slanted == slanted
                        && script.is_none_or(|s| !real(&p.script) || s == p.script) =>
                {
                    p.range.end = start + cluster.len();
                    if let Some(s) = script {
                        p.script = s;
                    }
                }
                _ => out.push(Piece {
                    range: start..start + cluster.len(),
                    font,
                    slanted,
                    script: script.unwrap_or(Script::Common),
                }),
            }
        }
        out
    }

    fn shape(&mut self, line: &mut Line, text: &str, p: &Piece, rtl: bool, mut buffer: UnicodeBuffer) -> UnicodeBuffer {
        let font = p.font.font();
        let shaper = p.font.shaper.shaper(&font).instance(Some(&p.font.instance)).build();
        for (i, c) in text[p.range.clone()].char_indices() {
            // A tab or another control character is a space, not the font's missing-glyph box.
            buffer.add(if c.is_control() { ' ' } else { c }, (p.range.start + i) as u32);
        }
        // Letters join across a change of font too.
        buffer.set_pre_context(&text[..p.range.start]);
        buffer.set_post_context(&text[p.range.end..]);
        buffer.set_direction(if rtl { Direction::RightToLeft } else { Direction::LeftToRight });
        if let Some(s) = harfrust::Script::from_iso15924_tag(Tag::from_u32(p.script.as_iso15924_tag())) {
            buffer.set_script(s);
        }
        buffer.set_flags(BufferFlags::REMOVE_DEFAULT_IGNORABLES);
        // Spaced letters are not ligatures; joined ones are not spaced.
        let spacing = if joins(p.script) { 0.0 } else { self.spacing };
        let apart = [Feature::new(Tag::new(b"liga"), 0, ..), Feature::new(Tag::new(b"clig"), 0, ..)];
        let features = if spacing != 0.0 { &apart[..] } else { &[] };
        let shaped = shaper.shape(buffer, ShapeOptions::new().features(features));
        let em = shaper.units_per_em().max(1) as f32;
        let (infos, places) = (shaped.glyph_infos(), shaped.glyph_positions());
        let units = units(&text[p.range.clone()]);
        // Which of them a glyph belongs to.
        let unit = |cluster: u32| units.partition_point(|u| p.range.start + u <= cluster as usize);
        for (i, (info, place)) in infos.iter().zip(places).enumerate() {
            if line.glyphs.len() >= self.most {
                break;
            }
            // The font's box for what it lacks: a mark on a letter it has, say. (Nothing is
            // missing where there was nothing to see.)
            let from = &text[info.cluster as usize..p.range.end];
            let lacking = info.glyph_id == 0;
            let seen = !from.graphemes(true).next().is_some_and(|g| g.chars().all(blank));
            self.faults.characters |= lacking && seen;
            if !lacking || seen {
                line.glyphs.push(Glyph {
                    font: p.font.clone(),
                    id: GlyphId::new(info.glyph_id),
                    x: line.advance + f64::from(place.x_offset) / f64::from(em),
                    y: place.y_offset as f32 / em,
                    slanted: p.slanted,
                });
            }
            line.advance += f64::from(place.x_advance) / f64::from(em);
            if infos.get(i + 1).is_none_or(|n| unit(n.cluster) != unit(info.cluster)) {
                line.advance += f64::from(spacing);
                line.trailing = f64::from(spacing);
            }
        }
        shaped.clear()
    }
}

/// `text` without what is past the [`MAX_LETTER`] characters of a letter.
pub(crate) fn within_letters(text: &str) -> Cow<'_, str> {
    let long = |g: &str| g.len() > MAX_LETTER && g.chars().nth(MAX_LETTER).is_some();
    if text.is_ascii() || !text.graphemes(true).any(long) {
        return text.into();
    }
    text.graphemes(true).flat_map(|g| g.chars().take(MAX_LETTER)).collect::<String>().into()
}

/// A character with nothing to see: a space, a control character, a joiner.
fn blank(c: char) -> bool {
    c.is_whitespace() || c.is_control() || fonts::ignorable(c)
}

/// Where the parts begin that letter spacing goes between: characters as a reader sees them, and
/// a syllable of an Indian script whole, also where a joiner keeps its letters from combining.
fn units(text: &str) -> Vec<usize> {
    let starts = text.grapheme_indices(true).map(|(i, _)| i);
    starts.filter(|i| !text[..*i].strip_suffix('\u{200c}').is_some_and(|t| t.ends_with(VIRAMAS))).collect()
}

/// The sign that joins a consonant to the next, in the scripts whose syllables are one character
/// to a reader (Devanagari, Bengali, Gujarati, Odia, Telugu, Malayalam).
const VIRAMAS: [char; 6] = ['\u{94d}', '\u{9cd}', '\u{acd}', '\u{b4d}', '\u{c4d}', '\u{d4d}'];

/// Whether a reader expects a colour picture here (Unicode's emoji presentation).
fn wants_colour(cluster: &str) -> bool {
    let mut chars = cluster.chars();
    let Some(first) = chars.next() else { return false };
    let picture = matches!(
        first.emoji_status(),
        EmojiStatus::EmojiPresentation
            | EmojiStatus::EmojiPresentationAndModifierBase
            | EmojiStatus::EmojiPresentationAndEmojiComponent
            | EmojiStatus::EmojiPresentationAndModifierAndEmojiComponent
    );
    if cluster.contains('\u{fe0e}') {
        return false;
    }
    picture || is_regional_indicator(first) || chars.any(is_emoji_presentation_selector)
}

/// Scripts whose letters join.
fn joins(s: Script) -> bool {
    matches!(s, Script::Arabic | Script::Syriac | Script::Mongolian | Script::Nko | Script::Mandaic | Script::Phags_Pa)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shaper(family: &str, spacing: f32, text: &str) -> Shaper {
        Shaper::new(fonts::testing(), family, FaceStyle::REGULAR, spacing, text)
    }

    /// The glyphs of `text` in `family`, by number.
    fn ids(family: &str, text: &str) -> Vec<u32> {
        shaper(family, 0.0, text).line(text).glyphs.iter().map(|g| g.id.to_u32()).collect()
    }

    #[test]
    fn letters_combine_as_their_font_says() {
        let sans = "Splice Test Sans";
        assert_eq!(ids(sans, "affair").len(), 5, "ff is one glyph");
        assert_eq!(shaper(sans, 0.1, "affair").line("affair").glyphs.len(), 6, "spaced letters are not");
        assert!(ids("DM Sans", "fi").len() == 1 && ids("IBM Plex Mono", "fi").len() == 2);
    }

    #[test]
    fn arabic_letters_join_and_run_right_to_left() {
        let family = "Splice Test Arabic";
        // Each letter alone, last first, as they would stand unjoined.
        let alone: Vec<u32> = "بهسل".chars().rev().flat_map(|c| ids(family, &c.to_string())).collect();
        let word = ids(family, "بهسل");
        let (mut a, mut b) = (word.clone(), alone.clone());
        a.sort_unstable();
        b.sort_unstable();
        assert!(a != b, "the joined forms are other glyphs: {word:?} {alone:?}");
        // Joined letters are not pulled apart.
        let width = |s: f32| shaper(family, s, "سلام").line("سلام").advance;
        assert_eq!(width(0.0), width(0.5));
        // Other letters are, between them and not after the last.
        let width = |s: f32| shaper("DM Sans", s, "abc").line("abc").advance;
        assert!((width(0.5) - width(0.0) - 1.0).abs() < 1e-4, "{} {}", width(0.0), width(0.5));
    }

    #[test]
    fn marks_and_indic_syllables_are_built() {
        // A letter and a combining accent are the accented letter.
        assert_eq!(ids("DM Sans", "e\u{301}"), ids("DM Sans", "é"));
        // KA, virama, SSA: one conjunct. The sign I stands before the letter it follows.
        let family = "Splice Test Devanagari";
        assert!(ids(family, "क्ष").len() < 3);
        let ka = ids(family, "क");
        assert_eq!(ids(family, "कि").last(), ka.last(), "the vowel is drawn first");
    }

    #[test]
    fn a_character_the_font_lacks_is_drawn_in_another() {
        let text = "Splice 日本語";
        let mut s = shaper("DM Sans", 0.0, text);
        let line = s.line(text);
        assert_eq!(s.faults, Faults::default());
        let fonts: std::collections::BTreeSet<usize> = line.glyphs.iter().map(|g| g.font.face).collect();
        assert_eq!(fonts.len(), 2);
        assert!(line.glyphs.iter().all(|g| g.id.to_u32() != 0), "no boxes");
        // A letter with a mark no font has is still that letter, from the font that has it.
        let mut s = shaper("DM Sans", 0.0, "本\u{334}");
        assert_ne!(s.line("本\u{334}").glyphs[0].id.to_u32(), 0);
        // An emoji is a colour glyph; one no font has is a box, said so.
        let mut s = shaper("DM Sans", 0.0, "😀");
        assert!(s.line("😀").glyphs[0].font.colour);
        let mut s = shaper("DM Sans", 0.0, "ᚠ");
        s.line("ᚠ");
        assert!(s.faults.characters);
    }

    #[test]
    fn a_letter_has_a_bounded_number_of_marks() {
        let text = format!("a{}b", "\u{301}".repeat(30_000));
        let line = shaper("Splice Test Sans", 0.0, &text).line(&text);
        assert!((3..=MAX_LETTER + 1).contains(&line.glyphs.len()), "{}", line.glyphs.len());
        // What people write is as it is.
        for text in ["👩🏽\u{200d}❤\u{fe0f}\u{200d}💋\u{200d}👨🏿", "Z\u{351}\u{36b}\u{343}", "plain"] {
            assert_eq!(within_letters(text), text);
        }
    }

    #[test]
    fn a_line_is_read_from_the_side_of_its_first_letter_where_it_is_asked_for() {
        let family = "Splice Test Arabic";
        let glyphs = |text: &str, base| {
            let mut s = shaper(family, 0.0, text);
            s.base = base;
            s.line(text).glyphs.iter().map(|g| g.id.to_u32()).collect::<Vec<_>>()
        };
        let stop = ids(family, ".")[0];
        let at = |text: &str, base| glyphs(text, base).iter().position(|g| *g == stop).unwrap();
        assert_eq!(at("سلام.", None), 0, "the full stop is at the left end");
        assert!(at("سلام.", Some(unicode_bidi::Level::ltr())) > 0, "as the reference has it");
        assert!(at("abc سلام.", None) > 0, "a line that begins with Latin letters");
        assert_eq!(at("(1) سلام.", None), 0, "figures and brackets do not decide it");
    }

    #[test]
    fn a_part_of_a_line_is_read_from_the_side_of_the_whole() {
        let family = "Splice Test Arabic";
        let text = "سلام abc.";
        let mut s = shaper(family, 0.0, text);
        s.for_captions();
        let stop = ids(family, ".")[0];
        let from = text.find("abc").unwrap();
        let mut at = |text: &str, from: usize| {
            let line = s.part(text, from..text.len(), &|_| FaceStyle::REGULAR);
            line.glyphs.iter().position(|g| g.id.to_u32() == stop).unwrap()
        };
        assert_eq!((at(text, from), at("abc.", 0)), (0, 3), "a line that begins in Arabic goes on from the right");
    }

    #[test]
    fn letters_lean_only_where_their_font_has_no_italics() {
        let of = |family: &str, captions: bool| {
            let mut s = shaper(family, 0.0, "ab");
            if captions {
                s.for_captions();
            }
            let line = s.part("ab", 0..2, &|at| FaceStyle { weight: 400, italic: at == 1 });
            let lean: Vec<bool> = line.glyphs.iter().map(|g| g.slanted).collect();
            (lean, s.faults.line_style.is_some())
        };
        assert_eq!(of("DM Sans", true), (vec![false, true], false));
        assert_eq!(of("Splice Test Sans", true), (vec![false, false], false), "it has italics of its own");
        assert_eq!(of("DM Sans", false), (vec![false, false], true), "a title says so instead");
    }

    #[test]
    fn a_line_has_a_bounded_number_of_glyphs() {
        let text = "日".repeat(MAX_GLYPHS * 2);
        assert_eq!(shaper("DM Sans", 0.0, &text).line(&text).glyphs.len(), MAX_GLYPHS);
    }

    #[test]
    fn a_mark_no_font_has_is_a_box_and_said() {
        let said = |text: &str| {
            let mut s = shaper("DM Sans", 0.0, text);
            s.line(text);
            s.faults.characters
        };
        assert!(said("Z\u{351}\u{36b}\u{343}"));
        // What has nothing to see is nothing missing.
        for text in ["Z\u{301}", "a\u{7}b", "a\tb", "a\u{200b}b", "a\u{a0}b", "\u{1b}", "a\u{2028}b"] {
            assert!(!said(text), "{text:?}");
        }
    }

    #[test]
    fn a_control_character_is_a_space() {
        let line = |text: &str| shaper("DM Sans", 0.0, text).line(text);
        for text in ["a\tb", "a\u{7}b"] {
            assert!((line(text).advance - line("a b").advance).abs() < 1e-6, "{text:?}");
            assert!(line(text).glyphs.iter().all(|g| g.id.to_u32() != 0), "{text:?}: no box");
        }
    }

    #[test]
    fn the_space_after_an_emoji_is_the_title_s() {
        let line = |text: &str| shaper("DM Sans", 0.0, text).line(text);
        let alone = line("😀").advance + line(" H").advance;
        assert!((line("😀 H").advance - alone).abs() < 1e-5, "{} {alone}", line("😀 H").advance);
        // Between letters of another script it is theirs, as before.
        let japanese = line("本 本");
        assert!(japanese.glyphs.iter().all(|g| g.font.face == japanese.glyphs[0].font.face));
    }

    #[test]
    fn letter_spacing_goes_between_letters_as_a_reader_sees_them() {
        let family = "Splice Test Devanagari";
        let gaps = |text: &str| {
            let width = |s: f32| shaper(family, s, text).line(text).advance;
            width(1.0) - width(0.0)
        };
        for (text, n) in [("क्ष", 0), ("कि", 0), ("न्\u{200c}दी", 0), ("कद", 1), ("नदीक", 2)]
        {
            assert!((gaps(text) - n as f64).abs() < 1e-3, "{text}: {}", gaps(text));
        }
        assert_eq!(units("e\u{301}a").len(), 2);
        // (Tamil's sign takes the vowel away and joins nothing.)
        assert_eq!(units("அம்மா").len(), 3);
    }

    #[test]
    fn a_right_to_left_run_in_two_fonts_is_in_order() {
        let text = "س😀ل";
        let mut s = shaper("DM Sans", 0.0, text);
        let line = s.line(text);
        let last = ids("Splice Test Arabic", "ل");
        assert_eq!(line.glyphs.first().map(|g| g.id.to_u32()), last.first().copied(), "the last letter is leftmost");
        assert!(line.glyphs[1].font.colour && line.glyphs.windows(2).all(|w| w[0].x < w[1].x));
    }

    #[test]
    fn an_emoji_is_a_picture_where_the_text_says_so() {
        for (text, colour) in
            [("❤", false), ("❤\u{fe0f}", true), ("😀", true), ("😀\u{fe0e}", false), ("🇫🇷", true), ("1", false)]
        {
            assert_eq!(wants_colour(text), colour, "{text:?}");
        }
    }
}
