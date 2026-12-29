//! The captions as part of the picture: at each time the ones on screen, as one title over
//! everything else, in the project's caption style (`splice_model::edit::caption_style`). The
//! monitor draws them this way whether or not an export will burn them in
//! ([`crate::Engine::set_captions`]), so what it shows is what is burned.
//!
//! A caption's tags are read ([`crate::caption_marks`]). It keeps its own line breaks. A line
//! longer than there is room for, or than the style allows if it says so, is broken between words (Chinese and Japanese between characters, but no line
//! begins with a mark that ends something); only a word that is too long by itself is broken
//! inside.

use std::sync::Arc;

use splice_model::edit::caption_style::{caption_colour, caption_style, on_screen};
use splice_model::edit::titles::StyleOf;
use splice_model::schema::Caption;
use splice_model::{ClipId, Project, Time};
use unicode_script::{Script, UnicodeScript as _};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::caption_marks::{self, Marks};
use crate::fonts::FaceStyle;
use crate::plan::{CaptionPlace, Content, LayerPlan, TitlePlan, TransformValues};
use crate::text::{Line, Shaper, within_letters};
use crate::title::MAX_CHARS;

/// The clip the captions' layer names (no clip of a project's); of those at the other edge than
/// the style's it begins so.
pub const LAYER: &str = "\u{1}captions";
/// How a notice about them begins.
pub(crate) const SAID: &str = "captions: ";
/// The widest a line is, of the frame's width: the action safe area.
pub const WIDE: f64 = 0.9;
/// The most lines of a caption.
const LINES: usize = 40;

/// The captions of `seq` on screen at `time`, as layers: those at the style's edge of the frame,
/// and those that say they stand at the other.
pub(crate) fn layers(seq: &Project, time: Time) -> impl Iterator<Item = LayerPlan> {
    let mut stored = caption_style(seq);
    let top = StyleOf::map(&stored).choice("captionPlace") == "top";
    let mut blocks = [Block::default(), Block::default()];
    for c in on_screen(seq, time) {
        // (Its tags are read before its end is cut off: they are not counted.)
        let said = caption_marks::read(&within_letters(&c.text));
        if said.text.trim().is_empty() {
            continue;
        }
        let block = &mut blocks[usize::from(said.top.is_some_and(|t| t != top))];
        if block.first.is_none() {
            block.first = Some(c);
        } else if block.text.len() > MAX_CHARS * 4 {
            continue;
        } else {
            block.text.push('\n');
            block.marks.push((block.text.len(), Marks::default()));
        }
        let from = block.text.len();
        block.marks.extend(said.marks.iter().map(|(at, m)| (from + at, *m)));
        block.text.push_str(&said.text);
    }
    let mut out = Vec::new();
    for (i, block) in blocks.into_iter().enumerate() {
        let Some(first) = block.first else { continue };
        stored.insert("color".into(), caption_colour(seq, Some(first)).into());
        let style = StyleOf::map(&stored);
        let caption = CaptionPlace {
            top: top != (i == 1),
            margin: style.number("captionMargin"),
            chars: style.number_or_none("captionChars").map(|n| n as usize),
            marks: block.marks,
        };
        // (One more than is drawn: what is left out is said.)
        let text = block.text.chars().take(MAX_CHARS + 1).collect();
        let look = crate::plan::TitleLook { lines: Vec::new(), ..crate::plan::look_of(style) };
        out.push(LayerPlan {
            clip: ClipId::from(if i == 0 { LAYER.into() } else { format!("{LAYER} at the other edge") }),
            track: 0,
            content: Content::Title(Arc::new(TitlePlan {
                style: crate::plan::style_of(style, text),
                look,
                detail: 1,
                framed: false,
                caption: Some(caption),
            })),
            transform: TransformValues::IDENTITY,
            opacity: 1.0,
            gain: 1.0,
            dip: None,
            shift: [0.0; 2],
            crop: None,
            wipe: None,
            input: None,
            colour: None,
            secondaries: Vec::new(),
            tracks: Vec::new(),
            maps: Vec::new(),
            follows: Vec::new(),
            scene: None,
            pin: None,
            mode: splice_render::BlendMode::Normal,
            fx: None,
            finish: None,
            denoise: None,
        });
    }
    out.into_iter()
}

/// The captions that stand at one edge.
#[derive(Default)]
struct Block<'a> {
    text: String,
    marks: Vec<(usize, Marks)>,
    first: Option<&'a Caption>,
}

/// A caption's lines, each with room in a `w`×`h` frame.
pub(crate) fn broken(
    plan: &TitlePlan,
    place: &CaptionPlace,
    text: &str,
    shaper: &mut Shaper,
    w: u32,
    h: u32,
) -> Vec<Line> {
    let (style, look, h) = (&plan.style, &plan.look, f64::from(h));
    let border = style.stroke_width * h / 180.0;
    let around = look.boxed.as_ref().map_or(0.0, |b| h * b.padding / 100.0) + border;
    // In ems, so that it is the same however finely the title is drawn.
    let room = (f64::from(w) * WIDE - 2.0 * around) / (h * style.size / 100.0).round().max(1.0);
    let base = FaceStyle { weight: look.weight, italic: look.italic };
    let mut out = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        // (`line` is a part of `text`, and so are the marks' places.)
        let from = line.as_ptr() as usize - text.as_ptr() as usize;
        let face = |at: usize| {
            let before = place.marks.partition_point(|m| m.0 <= from + at);
            let m = before.checked_sub(1).map_or(Marks::default(), |i| place.marks[i].1);
            FaceStyle {
                weight: if m.bold { base.weight.max(700) } else { base.weight },
                italic: base.italic || m.italic,
            }
        };
        let mut start = 0;
        while start < line.len() {
            let mut shaped = |end: usize| shaper.part(line, start..start + end, &face);
            let rest = &line[start..];
            let end =
                first_line(rest, place.chars.map_or(usize::MAX, |c| c.max(1)), |l| shaped(l.len()).advance <= room);
            out.push(shaped(rest[..end].trim_end().len()));
            let after = &rest[end..];
            start = line.len() - after.trim_start().len();
        }
    }
    shaper.face(base);
    shaper.faults.cut = plan.style.text.chars().nth(MAX_CHARS).is_some() || out.len() > LINES;
    out.truncate(LINES);
    out
}

/// Where the first line of `text` ends: the last place to break it within `chars` characters
/// where it `fits`.
fn first_line(text: &str, chars: usize, mut fits: impl FnMut(&str) -> bool) -> usize {
    let parts: Vec<(usize, &str)> = text.grapheme_indices(true).collect();
    let mut within = |end: usize| fits(text[..end].trim_end());
    if parts.len() <= chars && within(text.len()) {
        return text.len();
    }
    // (A space at the end of a line takes no room in it.)
    let most = parts.len().min(chars.saturating_add(1));
    let end = |i: usize| parts.get(i).map_or(text.len(), |p| p.0);
    // From the front, so that a long text is not laid out whole for each of its lines.
    let mut last = |of: &mut dyn Iterator<Item = usize>| of.map(end).take_while(|e| within(*e)).last();
    let good = last(&mut (1..most).filter(|&i| breaks(&parts, i)));
    good.or_else(|| last(&mut (1..=chars.min(parts.len())))).unwrap_or_else(|| end(1))
}

/// Whether a line may end before character `i`.
fn breaks(parts: &[(usize, &str)], i: usize) -> bool {
    let (before, after) = (parts[i - 1].1, parts[i].1);
    let space = |s: &str| s.chars().all(|c| c.is_whitespace() && c != '\u{a0}' && c != '\u{202f}');
    let letter = |s: &str| s.chars().next().is_some_and(char::is_alphabetic);
    if space(after) || space(before) {
        return true;
    }
    if before == "-" || before == "\u{2014}" {
        return i >= 2 && letter(parts[i - 2].1) && letter(after);
    }
    let whole = |s: &str| {
        s.chars().any(|c| matches!(c.script(), Script::Han | Script::Hiragana | Script::Katakana | Script::Bopomofo))
    };
    const ENDS: &str =
        "、。，．・：；？！゛゜ー々ぁぃぅぇぉっゃゅょゎァィゥェォッャュョヮヵヶ’”）〕］｝〉》」』】…,.:;?!)]}";
    const BEGINS: &str = "‘“（〔［｛〈《「『【([{";
    (whole(before) || whole(after) || ENDS[..].contains(before) && !before.is_ascii())
        && !ENDS.contains(after)
        && !BEGINS.contains(before)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` in lines of `chars` characters at most, of which `room` fit.
    fn lines(text: &str, chars: usize, room: usize) -> Vec<&str> {
        let mut out = Vec::new();
        let mut rest = text;
        while !rest.is_empty() {
            let end = first_line(rest, chars, |l| l.graphemes(true).count() <= room);
            out.push(rest[..end].trim_end());
            rest = rest[end..].trim_start();
        }
        out
    }

    #[test]
    fn a_line_is_broken_between_words() {
        let text = "The quick brown fox jumps over";
        assert_eq!(lines(text, 42, 99), [text]);
        assert_eq!(lines(text, 15, 99), ["The quick brown", "fox jumps over"], "15 with no space at its end");
        assert_eq!(lines(text, 14, 99), ["The quick", "brown fox", "jumps over"]);
        assert_eq!(lines(text, 42, 10), ["The quick", "brown fox", "jumps over"], "by the room there is");
        assert_eq!(lines("a well-known fact", 7, 99), ["a well-", "known", "fact"]);
        assert_eq!(lines("minus -5 here", 7, 99), ["minus", "-5 here"]);
        assert_eq!(lines("10\u{a0}km away", 6, 99), ["10\u{a0}km", "away"], "not at a space that holds");
    }

    #[test]
    fn a_word_too_long_is_broken_inside_and_a_character_always_goes_on() {
        assert_eq!(lines("abcdefgh ij", 3, 99), ["abc", "def", "gh", "ij"]);
        assert_eq!(lines("abc", 3, 0), ["a", "b", "c"]);
        assert_eq!(lines("e\u{301}e\u{301}e\u{301}", 2, 99), ["e\u{301}e\u{301}", "e\u{301}"]);
    }

    #[test]
    fn japanese_is_broken_between_characters_but_not_before_a_full_stop() {
        assert_eq!(lines("今日は良い天気です。", 4, 99), ["今日は良", "い天気で", "す。"]);
        assert_eq!(lines("今日は。良い", 3, 99), ["今日", "は。良", "い"]);
        assert_eq!(lines("今「日は", 2, 99), ["今", "「日", "は"]);
    }
}
