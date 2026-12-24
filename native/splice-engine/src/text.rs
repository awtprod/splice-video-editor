//! A title's lines as glyphs: which font each character is drawn in, the Unicode bidirectional
//! order, and OpenType shaping (ligatures, kerning, joining letters, marks) through `harfrust`,
//! HarfBuzz's Rust port, as FFmpeg's `drawtext` shapes the reference's.

use std::sync::Arc;

use harfrust::{BufferFlags, Direction, Feature, ShapeOptions, UnicodeBuffer};
use skrifa::GlyphId;
use skrifa::raw::types::Tag;
use unicode_properties::UnicodeEmoji as _;
use unicode_properties::emoji::{EmojiStatus, is_emoji_presentation_selector, is_regional_indicator};
use unicode_script::{Script, UnicodeScript as _};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::fonts::{self, FaceStyle, Han, Library, LoadedFont, Pick};

/// The most glyphs a line has (a font can turn one character into many).
const MAX_GLYPHS: usize = 4096;

/// A glyph and where it goes, in ems from the line's start on its baseline (y up).
pub(crate) struct Glyph {
    pub font: Arc<LoadedFont>,
    pub id: GlyphId,
    pub x: f32,
    pub y: f32,
}

/// A line of glyphs, left to right.
#[derive(Default)]
pub(crate) struct Line {
    pub glyphs: Vec<Glyph>,
    /// Its length in ems.
    pub advance: f32,
    /// The letter spacing after its last glyph, which is no part of its length.
    trailing: f32,
}

/// What could not be drawn as asked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Faults {
    /// The title's family is not on this computer (DM Sans is drawn).
    pub family: bool,
    /// The family has no such style: the one drawn.
    pub style: Option<FaceStyle>,
    /// Why the family's file could not be read (DM Sans is drawn).
    pub unreadable: Option<String>,
    /// No font here has some of the characters (boxes are drawn).
    pub characters: bool,
    /// The computer's fonts were still being read.
    pub waiting: bool,
}

/// Shapes a title's lines in one font and its fallbacks.
pub(crate) struct Shaper {
    library: Arc<Library>,
    want: FaceStyle,
    main: Arc<LoadedFont>,
    han: Han,
    /// Letter spacing in ems.
    spacing: f32,
    /// Fallback faces by the cluster they were found for (a title repeats its characters).
    found: Vec<(String, Option<Pick>)>,
    pub faults: Faults,
}

/// A piece of a line in one font, script and direction: a range of the text.
struct Piece {
    range: std::ops::Range<usize>,
    font: Arc<LoadedFont>,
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
        Shaper { library, want, main, han: Han::of(text), spacing, found: Vec::new(), faults }
    }

    /// Where the main font's line starts above its baseline, in ems.
    pub fn ascent(&self) -> f32 {
        use skrifa::MetadataProvider as _;
        let m = self.main.font().metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
        m.ascent / f32::from(m.units_per_em.max(1))
    }

    /// The font for one character as a reader sees it.
    fn font_for(&mut self, cluster: &str, before: Option<&Arc<LoadedFont>>) -> Arc<LoadedFont> {
        if cluster.chars().all(|c| c.is_whitespace() || fonts::ignorable(c)) {
            return before.cloned().unwrap_or_else(|| self.main.clone());
        }
        let emoji = wants_colour(cluster);
        if !(emoji && !self.main.colour)
            && cluster.chars().all(|c| fonts::ignorable(c) || self.library.has(self.main.face, c))
        {
            return self.main.clone();
        }
        let pick = match self.found.iter().find(|f| f.0 == cluster) {
            Some(f) => f.1,
            None => {
                let mut p = self.library.fallback(cluster, self.want, emoji, self.han);
                if p.is_none() {
                    // No font has all of it: the one with its first character draws that much.
                    let first = cluster.chars().next().map(String::from).unwrap_or_default();
                    p = self.library.fallback(&first, self.want, emoji, self.han);
                }
                self.found.push((cluster.to_string(), p));
                p
            }
        };
        let font = pick.and_then(|p| self.library.load(p.face, p.style).ok());
        font.unwrap_or_else(|| {
            self.faults.characters = true;
            self.main.clone()
        })
    }

    /// The glyphs of one line of text.
    pub fn line(&mut self, text: &str) -> Line {
        let mut line = Line::default();
        let info = unicode_bidi::BidiInfo::new(text, Some(unicode_bidi::Level::ltr()));
        let mut buffer = UnicodeBuffer::new();
        for para in &info.paragraphs {
            let (levels, runs) = info.visual_runs(para, para.range.clone());
            for run in runs {
                let rtl = levels.get(run.start).is_some_and(|l| l.is_rtl());
                let mut pieces = self.pieces(text, run);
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
    fn pieces(&mut self, text: &str, run: std::ops::Range<usize>) -> Vec<Piece> {
        let mut out: Vec<Piece> = Vec::new();
        for (at, cluster) in text[run.clone()].grapheme_indices(true) {
            let start = run.start + at;
            let font = self.font_for(cluster, out.last().map(|p| &p.font));
            let real = |s: &Script| !matches!(s, Script::Common | Script::Inherited | Script::Unknown);
            let script = cluster.chars().map(|c| c.script()).find(real);
            match out.last_mut() {
                Some(p) if Arc::ptr_eq(&p.font, &font) && script.is_none_or(|s| !real(&p.script) || s == p.script) => {
                    p.range.end = start + cluster.len();
                    if let Some(s) = script {
                        p.script = s;
                    }
                }
                _ => out.push(Piece {
                    range: start..start + cluster.len(),
                    font,
                    script: script.unwrap_or(Script::Common),
                }),
            }
        }
        out
    }

    fn shape(&self, line: &mut Line, text: &str, p: &Piece, rtl: bool, mut buffer: UnicodeBuffer) -> UnicodeBuffer {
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
        for (i, (info, place)) in infos.iter().zip(places).enumerate() {
            if line.glyphs.len() >= MAX_GLYPHS {
                break;
            }
            line.glyphs.push(Glyph {
                font: p.font.clone(),
                id: GlyphId::new(info.glyph_id),
                x: line.advance + place.x_offset as f32 / em,
                y: place.y_offset as f32 / em,
            });
            line.advance += place.x_advance as f32 / em;
            if infos.get(i + 1).is_none_or(|n| n.cluster != info.cluster) {
                line.advance += spacing;
                line.trailing = spacing;
            }
        }
        shaped.clear()
    }
}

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
    fn a_line_has_a_bounded_number_of_glyphs() {
        let text = "日".repeat(MAX_GLYPHS * 2);
        assert_eq!(shaper("DM Sans", 0.0, &text).line(&text).glyphs.len(), MAX_GLYPHS);
    }
}
