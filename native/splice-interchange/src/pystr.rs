//! Python `str` rules the EDL and OTIO ports need beyond [`crate::py`]: `str.isspace`,
//! `strip`, `split()`, `splitlines()` and the `re` classes `\s`/`\d` (Unicode-aware, as the
//! reference's patterns are not `re.ASCII`).

use num_bigint::BigInt;

/// Python's `str.isspace()` for one character (also `re`'s `\s` on text): bidirectional
/// classes WS, B and S plus category Zs. Unlike Rust's `char::is_whitespace`, it includes the
/// information separators U+001C-U+001F.
pub fn is_space(c: char) -> bool {
    matches!(
        c as u32,
        0x09..=0x0d | 0x1c..=0x20 | 0x85 | 0xa0 | 0x1680 | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000
    )
}

/// Python's `str.strip()`.
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// Python's `str.split()` (no arguments): runs of whitespace separate, none at the ends.
pub fn split(text: &str) -> Vec<&str> {
    text.split(is_space).filter(|p| !p.is_empty()).collect()
}

/// Python's `str.splitlines()`: `\n`, `\r`, `\r\n`, `\v`, `\f`, U+001C-U+001E, U+0085, U+2028
/// and U+2029 end a line; a final line break adds no empty line.
pub fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let breaks = matches!(c as u32, 0x0a..=0x0d | 0x1c..=0x1e | 0x85 | 0x2028 | 0x2029);
        if !breaks {
            continue;
        }
        lines.push(&text[start..at]);
        let mut end = at + c.len_utf8();
        if c == '\r'
            && let Some((next, '\n')) = chars.peek().copied()
        {
            chars.next();
            end = next + 1;
        }
        start = end;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Python's `str.upper()`.
pub fn upper(text: &str) -> String {
    text.to_uppercase()
}

/// `re`'s `\d` on text: a Unicode decimal digit.
pub fn is_digit(c: char) -> bool {
    crate::py::decimal_digit(c).is_some()
}

/// The first `limit` characters (`text[:limit]`).
pub fn take(text: &str, limit: usize) -> &str {
    match text.char_indices().nth(limit) {
        Some((at, _)) => &text[..at],
        None => text,
    }
}

/// Characters from `start` on (`text[start:]`).
pub fn skip(text: &str, start: usize) -> &str {
    match text.char_indices().nth(start) {
        Some((at, _)) => &text[at..],
        None => "",
    }
}

/// Python's `int(text)` for text a `\d+` pattern matched (Unicode digits), with the
/// interpreter's 4300-digit limit and its message.
pub fn int_digits(text: &str) -> Result<BigInt, String> {
    let digits = text.chars().filter(|c| is_digit(*c)).count();
    if digits > 4300 {
        return Err(digit_limit(digits));
    }
    crate::py::int_text(text)
}

/// The `ValueError` Python raises for an integer literal of more than 4300 digits.
pub fn digit_limit(digits: usize) -> String {
    format!(
        "Exceeds the limit (4300 digits) for integer string conversion: value has {digits} digits; use \
         sys.set_int_max_str_digits() to increase the limit"
    )
}

/// `format(text, '<width')`.
pub fn ljust(text: &str, width: usize) -> String {
    let n = text.chars().count();
    if n >= width { text.to_string() } else { format!("{text}{}", " ".repeat(width - n)) }
}

/// `format(text, '>width')`.
pub fn rjust(text: &str, width: usize) -> String {
    let n = text.chars().count();
    if n >= width { text.to_string() } else { format!("{}{text}", " ".repeat(width - n)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_as_python() {
        assert_eq!(splitlines("a\r\nb\rc\nd\x0be\x1cf\u{2028}g\n"), vec!["a", "b", "c", "d", "e", "f", "g"]);
        assert_eq!(splitlines(""), Vec::<&str>::new());
        assert_eq!(splitlines("\n\n"), vec!["", ""]);
        assert_eq!(strip("\x1f a \u{3000}"), "a");
        assert_eq!(split(" a\x1fb  c "), vec!["a", "b", "c"]);
        assert_eq!(take("abc", 2), "ab");
        assert_eq!(skip("abc", 5), "");
    }
}
