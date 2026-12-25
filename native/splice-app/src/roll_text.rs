//! The text of a credit roll as other programs write it: a file in any of the encodings text
//! editors and spreadsheets use, and a spreadsheet's cells without the quotes it puts round some.

use std::path::Path;

use splice_model::edit::titles::ROLL_TEXT_LIMIT;

/// What is wrong with a file that cannot be read as text.
const NOT_TEXT: &str = "The file is not text Splice can read. In a spreadsheet, save it as \"Unicode text\" or \
                        \"Text (tab delimited)\"; in a text editor, save it as UTF-8 text.";
/// What to tell the user of a file read by a guess.
pub const GUESSED: &str =
    "Read as Windows text (code page 1252), which does not say so itself: check the accented letters.";

/// The characters of Windows-1252 from 0x80 to 0x9f (`\0`: there is none).
const WINDOWS: [char; 32] = [
    '€', '\0', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\0', 'Ž', '\0', //
    '\0', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\0', 'ž', 'Ÿ',
];

/// The text of a file of credits, its cells unquoted, and whether its encoding had to be guessed:
/// UTF-8, the UTF-16 a spreadsheet writes "Unicode text" in, or Windows-1252.
pub fn read(path: &Path) -> Result<(String, bool), String> {
    use std::io::Read as _;
    let fail = |e: std::io::Error| format!("Could not read {}: {e}", path.display());
    // (A character is at most two bytes there and one here; quotes are not kept.)
    let most = ROLL_TEXT_LIMIT * 4 + 2;
    let mut bytes = Vec::new();
    std::fs::File::open(path).map_err(fail)?.take(most as u64 + 1).read_to_end(&mut bytes).map_err(fail)?;
    if bytes.len() > most {
        return Err("The file is too long for a title.".into());
    }
    let wide = |of: fn([u8; 2]) -> u16| {
        let (pairs, rest) = bytes[2..].as_chunks::<2>();
        let units: Vec<u16> = pairs.iter().map(|p| of(*p)).collect();
        String::from_utf16(&units).ok().filter(|_| rest.is_empty())
    };
    let known = match bytes.as_slice() {
        [0xff, 0xfe, ..] => wide(u16::from_le_bytes),
        [0xfe, 0xff, ..] => wide(u16::from_be_bytes),
        [0xef, 0xbb, 0xbf, rest @ ..] => std::str::from_utf8(rest).ok().map(str::to_owned),
        all => std::str::from_utf8(all).ok().map(str::to_owned),
    };
    let guessed = known.is_none();
    let text = known.or_else(|| windows(&bytes)).filter(|t| !t.contains('\0')).ok_or(NOT_TEXT)?;
    let text = unquoted(&text);
    // (A line at the end of the file is not one more line.)
    let text = text.strip_suffix('\n').unwrap_or(&text).to_owned();
    if text.len() > ROLL_TEXT_LIMIT {
        return Err("The file is too long for a title.".into());
    }
    Ok((text, guessed))
}

/// `bytes` as Windows-1252, where that is plainly what they are: no control characters, and
/// among its letters only here and there one that is not of the English alphabet. (Greek or
/// Russian, or Japanese, in a code page of their own would be nonsense.)
fn windows(bytes: &[u8]) -> Option<String> {
    let text: String = bytes
        .iter()
        .map(|b| match b {
            0x80..=0x9f => WINDOWS[usize::from(b - 0x80)],
            b => char::from(*b),
        })
        .collect();
    let strange = |c: char| c.is_control() && !matches!(c, '\t' | '\n' | '\r');
    let plain = text.chars().filter(char::is_ascii_alphabetic).count();
    let others = text.chars().filter(|c| !c.is_ascii() && c.is_alphabetic()).count();
    (!text.chars().any(strange) && others * 3 <= plain).then_some(text)
}

/// `text` with `\n` at the end of its lines, and a spreadsheet's quoted cells as they were
/// typed. A spreadsheet puts quotes round a cell with a quote, a comma, a tab or a line break in
/// it, and doubles the quotes inside; words somebody put in quotes stay as they are. The lines
/// of a cell go on under one another in their column. (Cells with many lines beside many columns
/// make far more text than there was: it ends where it is too long for a title anyway.)
pub fn unquoted(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    // A table has columns; without any, only a doubled quote tells a cell from a quotation.
    let table = text.contains('\t');
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while !rest.is_empty() {
        // One row: its cells, each with its lines.
        let mut row: Vec<Vec<String>> = Vec::new();
        let mut ended = false;
        loop {
            let (cell, after) = cell(rest, table);
            row.push(cell);
            rest = after;
            if let Some(next) = rest.strip_prefix('\t') {
                rest = next;
                continue;
            }
            if let Some(next) = rest.strip_prefix('\n') {
                (rest, ended) = (next, true);
            }
            break;
        }
        let lines = row.iter().map(Vec::len).max().unwrap_or(1);
        for n in 0..lines {
            if out.len() > ROLL_TEXT_LIMIT * 4 {
                return out;
            }
            if n > 0 {
                out.push('\n');
            }
            for (i, cell) in row.iter().enumerate() {
                if i > 0 {
                    out.push('\t');
                }
                out.push_str(cell.get(n).map_or("", String::as_str));
            }
        }
        if ended {
            out.push('\n');
        }
    }
    out
}

/// The lines of the cell `text` begins with, and what follows it.
fn cell(text: &str, table: bool) -> (Vec<String>, &str) {
    if let Some((cell, rest)) = quoted(text) {
        let doubled = cell.contains("\"\"");
        if doubled || table && cell.contains([',', '\n', '\t']) {
            // (A tab inside a cell is no column.)
            let cell = cell.replace("\"\"", "\"").replace('\t', " ");
            return (cell.split('\n').map(str::to_owned).collect(), rest);
        }
    }
    let (cell, rest) = text.split_at(text.find(['\t', '\n']).unwrap_or(text.len()));
    (vec![cell.to_owned()], rest)
}

/// What is between the quotes of the cell `text` begins with, and what follows it (`None`: it is
/// not a cell in quotes).
fn quoted(text: &str) -> Option<(&str, &str)> {
    let inside = text.strip_prefix('"')?;
    let mut from = 0;
    loop {
        let end = from + inside[from..].find('"')?;
        let rest = &inside[end + 1..];
        if rest.starts_with('"') {
            from = end + 2;
            continue;
        }
        return (rest.is_empty() || rest.starts_with(['\t', '\n'])).then_some((&inside[..end], rest));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_of_credits_is_read_as_text_editors_and_spreadsheets_write_it() {
        let dir = std::env::temp_dir().join(format!("splice-roll-text-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |bytes: &[u8]| {
            let path = dir.join("credits.txt");
            std::fs::write(&path, bytes).unwrap();
            super::read(&path)
        };
        let want = "Regie\tŽofia\n\nTon\tJürgen";
        let sure = |t: &str| Ok((t.to_string(), false));
        assert_eq!(read(format!("{}\r\n", want.replace('\n', "\r\n")).as_bytes()), sure(want));
        assert_eq!(read(format!("\u{feff}{want}").as_bytes()), sure(want));
        let wide = |of: fn(u16) -> [u8; 2]| format!("\u{feff}{want}").encode_utf16().flat_map(of).collect::<Vec<u8>>();
        assert_eq!(read(&wide(u16::to_le_bytes)), sure(want));
        assert_eq!(read(&wide(u16::to_be_bytes)), sure(want));
        // A code page only where it is plainly that one, and then it is said.
        assert_eq!(read(b"Regie\t\x8eofia\r\n\r\nTon\tJ\xfcrgen\r\n"), Ok((want.to_string(), true)));
        assert_eq!(read(b"\x93Hello\x94 \x96 Zo\xeb").unwrap().0, "“Hello” – Zoë");
        let refused = |bytes: &[u8]| {
            let why = read(bytes).unwrap_err();
            assert!(why.contains("not text") && why.contains("save it as"), "{why}");
        };
        // Cyrillic in its own code page, an undefined byte, a picture, half a character.
        refused(b"\xd0\xe5\xe6\xe8\xf1\xf1\xe5\xf0\t\xc8\xe2\xe0\xed");
        refused(b"plain text with one \x81 in it");
        refused(b"\x89PNG\r\n\x1a\n\0\0\0");
        refused(&wide(u16::to_le_bytes)[..7]);
        assert!(read(&vec![b'a'; 70_000]).unwrap_err().contains("too long"));
        assert!(read(&vec![b'a'; 300_000]).unwrap_err().contains("too long"));
        assert!(super::read(&dir.join("none.txt")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_spreadsheet_s_cells_are_as_they_were_typed() {
        // Line breaks by the thousand beside columns by the thousand: gigabytes, if all were made.
        let many = format!("\"{}\"{}", "\n".repeat(32_000), "\t".repeat(32_000));
        assert!((ROLL_TEXT_LIMIT..1 << 20).contains(&unquoted(&many).len()));
        for (written, cells) in [
            ("Music\t\"Connick, Harry Jr.\"", "Music\tConnick, Harry Jr."),
            ("Hair\t\"Ann \"\"Red\"\" Lee\"\r\nEnd\tX", "Hair\tAnn \"Red\" Lee\nEnd\tX"),
            // The lines of a cell stay in their column.
            ("Cast\t\"Ann\nBob\"\nEnd\tX", "Cast\tAnn\n\tBob\nEnd\tX"),
            ("\"Music\nby\"\tAnn", "Music\tAnn\nby\t"),
            // One column, and a cell that is all quotes.
            ("\"Ann \"\"Red\"\" Lee\"", "Ann \"Red\" Lee"),
            ("\"\"\"Blue Moon\"\"\"\tRodgers", "\"Blue Moon\"\tRodgers"),
            ("\"a\tb\"\tc", "a b\tc"),
        ] {
            assert_eq!(unquoted(written), cells, "{written:?}");
        }
        // What somebody typed in quotes.
        for text in [
            "\"Blue Moon\"",
            "\"Hello, Dolly\"",
            "\"Blue Moon\"\tRodgers and Hart",
            "\"Blue Moon\" by Rodgers, Hart\t1934",
            "Song\t\"Blue Moon\" (live)",
            "\"To be,\nor not to be\"",
            "5\" floppy\t\"",
            "\t\n\n\ta\t",
            "",
        ] {
            assert_eq!(unquoted(text), text, "{text:?}");
        }
    }
}
