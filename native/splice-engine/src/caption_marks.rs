//! What SubRip and WebVTT files write into a caption's text besides words: `<i>` and `<b>` are
//! drawn so, `{\an8}` puts the caption at the top, and what has no meaning here (`<u>`,
//! `<font …>`, a voice's or a class's tag, other `{\…}` codes) is left out of the picture.
//! `&amp;` and its like are the characters they stand for. The
//! caption keeps its text as it came in, in the project and in a file of captions.

/// How a part of a caption is drawn, besides the captions' look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    pub bold: bool,
    pub italic: bool,
}

/// A caption's text without its tags and codes.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Marked {
    pub text: String,
    /// From which byte of `text` on it is drawn how (plain before the first).
    pub marks: Vec<(usize, Marks)>,
    /// The edge it asks for: the top, or the bottom.
    pub top: Option<bool>,
}

/// The longest tag or code (a voice has a name, a font a typeface): what is longer is text.
const TAG: usize = 200;

/// The characters WebVTT has names for, which some SubRip files use too.
const ENTITIES: [(&str, &str); 9] = [
    ("&amp;", "&"),
    ("&lt;", "<"),
    ("&gt;", ">"),
    ("&nbsp;", "\u{a0}"),
    ("&lrm;", "\u{200e}"),
    ("&rlm;", "\u{200f}"),
    ("&quot;", "\""),
    ("&apos;", "'"),
    ("&#39;", "'"),
];

pub(crate) fn read(text: &str) -> Marked {
    let mut out = Marked::default();
    let mut now = Marks::default();
    let mut rest = text;
    while let Some(at) = rest.find(['<', '{', '&']) {
        out.text.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with('&') {
            // (An ordinary `&` is a character as any other.)
            let (written, is) = ENTITIES.into_iter().find(|(e, _)| rest.starts_with(e)).unwrap_or(("&", "&"));
            out.text.push_str(is);
            rest = &rest[written.len()..];
            continue;
        }
        let was = now;
        let close = if rest.starts_with('<') { '>' } else { '}' };
        let end = rest.char_indices().skip(1).take(TAG).find(|(_, c)| matches!(c, '<' | '{' | '\n') || *c == close);
        let inside = end.filter(|e| e.1 == close).map(|e| &rest[1..e.0]);
        let known =
            inside.is_some_and(|i| if close == '>' { tag(i, &mut now) } else { code(i, &mut now, &mut out.top) });
        // (An ordinary `<` or `{` is a character as any other.)
        let past = inside.filter(|_| known).map_or(1, |i| i.len() + 2);
        if !known {
            out.text.push_str(&rest[..1]);
        }
        rest = &rest[past..];
        if now != was {
            out.marks.push((out.text.len(), now));
        }
    }
    out.text.push_str(rest);
    out
}

/// Whether `inside` is that of a tag these files have: `<i>`, `</i>`, `<i.loud>`.
fn tag(inside: &str, now: &mut Marks) -> bool {
    let on = !inside.starts_with('/');
    let whole = inside.strip_prefix('/').unwrap_or(inside);
    let name = whole.split(|c: char| c == '.' || c.is_whitespace()).next().unwrap_or("").to_ascii_lowercase();
    // (`a <b and c> d` is text, `<i class="x">` a tag.)
    let bare = !whole.trim_end().contains(char::is_whitespace) || whole.contains('=');
    match name.as_str() {
        "b" if bare => now.bold = on,
        "i" if bare => now.italic = on,
        "u" | "s" | "c" | "ruby" | "rt" => return bare,
        "font" | "v" | "lang" => {}
        // A time inside a caption, as karaoke has: `<00:01.500>`.
        _ => return whole.contains(':') && whole.chars().all(|c| c.is_ascii_digit() || matches!(c, ':' | '.')),
    }
    true
}

/// Whether `inside` is that of a `{\…}` code.
fn code(inside: &str, now: &mut Marks, top: &mut Option<bool>) -> bool {
    if !inside.starts_with('\\') {
        return false;
    }
    for c in inside.split('\\') {
        match c.trim() {
            "an7" | "an8" | "an9" => *top = Some(true),
            "an1" | "an2" | "an3" => *top = Some(false),
            "i1" => now.italic = true,
            "i0" => now.italic = false,
            "b1" => now.bold = true,
            "b0" => now.bold = false,
            _ => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text with `[`…`]` around what is italic and `(`…`)` around what is bold.
    fn seen(text: &str) -> String {
        let m = read(text);
        let (mut out, mut from, mut now) = (String::new(), 0, Marks::default());
        for (at, to) in m.marks.iter().copied().chain([(m.text.len(), Marks::default())]) {
            out += &m.text[from..at];
            let turn = |was: bool, is: bool, open: &'static str, close: &'static str| match (was, is) {
                (false, true) => open,
                (true, false) => close,
                _ => "",
            };
            out += turn(now.italic, to.italic, "[", "]");
            out += turn(now.bold, to.bold, "(", ")");
            (from, now) = (at, to);
        }
        out
    }

    #[test]
    fn tags_are_drawn_or_left_out() {
        for (text, as_seen) in [
            ("<i>Previously on the show</i>", "[Previously on the show]"),
            ("He <I>said</I> <b>no</b>.", "He [said] (no)."),
            ("<i>all of it", "[all of it]"),
            ("<i>two\nlines</i>\nthree", "[two\nlines]\nthree"),
            ("<u>under</u> <s>through</s>", "under through"),
            ("<font color=\"#ffff00\" face='Arial'>yellow</font>", "yellow"),
            ("<v Roger Bingham>We are in New York", "We are in New York"),
            ("<c.yellow.bg_blue>class</c> <i.loud>loud</i>", "class [loud]"),
            ("<lang en-GB>colour</lang> <00:00:01.500>later", "colour later"),
            ("{\\an8}At the top", "At the top"),
            ("<i class=\"x\">Tom &amp; Jerry</i> &lt;b&gt; &#39;60s", "[Tom & Jerry] <b> '60s"),
            ("{\\an8\\fs20\\i1}both{\\i0} {\\b1}heavy{\\b0}", "[both] (heavy)"),
        ] {
            assert_eq!(seen(text), as_seen, "{text}");
        }
    }

    #[test]
    fn an_ordinary_bracket_is_a_character() {
        for text in [
            "I <3 you",
            "1 < 2 > 0",
            "a <b and c> d",
            "<unknown> <i",
            "{not a code} {",
            "}{><",
            "<>",
            "</>",
            "<12>",
            "x <\ni>",
            "日本<",
            "R&D & more &c. &amp",
        ] {
            assert_eq!((seen(text), read(text).top), (text.to_string(), None), "{text}");
        }
        let long = format!("<font {}>", "x".repeat(TAG));
        assert_eq!(read(&long).text, long);
        assert_eq!(seen("<<i>a</i>>"), "<[a]>");
    }

    #[test]
    fn the_edge_is_the_last_one_asked_for() {
        assert_eq!(read("{\\an8}a").top, Some(true));
        assert_eq!(read("{\\an2}a").top, Some(false));
        assert_eq!(read("{\\an5}a").top, None);
        assert_eq!(read("{an8}a").top, None);
    }
}
