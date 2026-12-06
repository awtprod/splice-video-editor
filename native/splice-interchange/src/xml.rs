//! Untrusted XML timelines: a parser that refuses every DTD feature, and a small element tree
//! that writes text the way Python's `xml.etree.ElementTree` does.
//!
//! The reference (`interchange/xmlsafe.py`) parses with expat and refuses entity declarations,
//! external identifiers, internal DTD subsets and any document over 20 MB, 200,000 elements or
//! 64 levels. This parser (`quick-xml`) never reads a DTD at all: it expands only the five
//! predefined entities and character references, so there is nothing to expand into a billion
//! laughs. A `<!DOCTYPE name>` with nothing else is accepted (FCPXML carries one); any other
//! doctype is refused with the reference's message.

use std::fmt::Write as _;

use quick_xml::XmlVersion;
use quick_xml::events::{BytesStart, Event};

/// Largest XML document read.
pub const MAX_XML_BYTES: usize = 20 * 1024 * 1024;
/// Most elements in one document.
pub const MAX_ELEMENTS: usize = 200_000;
/// Deepest element nesting.
pub const MAX_DEPTH: usize = 64;

/// One element: tag, attributes in document order, text before the first child and the tail
/// after the element (empty for none, as ElementTree's `None`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Element {
    /// Tag name, prefix included (no namespace processing, as the reference's expat).
    pub tag: String,
    /// Attributes in order.
    pub attrs: Vec<(String, String)>,
    /// Text before the first child.
    pub text: String,
    /// Text after the end tag.
    pub tail: String,
    /// Child elements.
    pub children: Vec<Element>,
}

impl Element {
    /// A new element.
    pub fn new(tag: &str) -> Element {
        Element { tag: tag.to_string(), ..Element::default() }
    }

    /// `element.get(name)`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// `element.get(name, default)`.
    pub fn get_or<'a>(&'a self, name: &str, default: &'a str) -> &'a str {
        self.get(name).unwrap_or(default)
    }

    /// `element.set(name, value)`: replaces in place or appends.
    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        let value = value.into();
        if let Some(slot) = self.attrs.iter_mut().find(|(k, _)| k == name) {
            slot.1 = value;
        } else {
            self.attrs.push((name.to_string(), value));
        }
    }

    /// Builder form of [`Element::set`].
    pub fn with(mut self, name: &str, value: impl Into<String>) -> Element {
        self.set(name, value);
        self
    }

    /// `ET.SubElement(self, tag, attrs)`: appends a child and returns it.
    pub fn sub(&mut self, tag: &str, attrs: &[(&str, String)]) -> &mut Element {
        let mut child = Element::new(tag);
        for (k, v) in attrs {
            child.set(k, v.clone());
        }
        self.children.push(child);
        self.children.last_mut().expect("just pushed")
    }

    /// Appends a finished child.
    pub fn push(&mut self, child: Element) -> &mut Element {
        self.children.push(child);
        self.children.last_mut().expect("just pushed")
    }

    /// `element.find(path)`.
    pub fn find(&self, path: &str) -> Option<&Element> {
        self.findall(path).into_iter().next()
    }

    /// `element.iterfind(path)` / `findall`: a subset of ElementPath (`a/b`, `*`, `.`, `.//a`,
    /// `a[@k='v']`, `a[@k]`, `a[b]`, `a[b='text']`).
    pub fn findall(&self, path: &str) -> Vec<&Element> {
        let mut current: Vec<&Element> = vec![self];
        let mut descend = false;
        for step in split_path(path) {
            if step.is_empty() {
                // `//`: the next step matches at any depth
                descend = true;
                continue;
            }
            if step == "." {
                continue;
            }
            let (tag, predicate) = match step.find('[') {
                Some(at) => (&step[..at], Some(step[at + 1..].trim_end_matches(']'))),
                None => (step, None),
            };
            let mut next = Vec::new();
            for element in &current {
                let candidates: Vec<&Element> =
                    if descend { element.iter_descendants() } else { element.children.iter().collect() };
                for child in candidates {
                    if (tag == "*" || child.tag == tag) && predicate.is_none_or(|p| matches_predicate(child, p)) {
                        next.push(child);
                    }
                }
            }
            descend = false;
            current = next;
        }
        current
    }

    /// Every element below this one, depth first (not this one).
    fn iter_descendants(&self) -> Vec<&Element> {
        let mut out = Vec::new();
        for child in &self.children {
            child.collect(&mut out);
        }
        out
    }

    fn collect<'a>(&'a self, out: &mut Vec<&'a Element>) {
        out.push(self);
        for child in &self.children {
            child.collect(out);
        }
    }

    /// `element.iter(tag)`: this element and every descendant with `tag`, depth first.
    pub fn iter_tag(&self, tag: &str) -> Vec<&Element> {
        let mut all = Vec::new();
        self.collect(&mut all);
        all.into_iter().filter(|e| e.tag == tag).collect()
    }

    /// `element.iter()`: this element and every descendant.
    pub fn iter_all(&self) -> Vec<&Element> {
        let mut all = Vec::new();
        self.collect(&mut all);
        all
    }

    /// `''.join(element.itertext())`.
    pub fn itertext(&self) -> String {
        let mut out = String::new();
        self.text_into(&mut out, true);
        out
    }

    fn text_into(&self, out: &mut String, top: bool) {
        out.push_str(&self.text);
        for child in &self.children {
            child.text_into(out, false);
        }
        if !top {
            out.push_str(&self.tail);
        }
    }

    /// `element.findtext(path)`: the text of the first match (`""` when it has none).
    pub fn findtext(&self, path: &str) -> Option<String> {
        self.find(path).map(|e| e.text.clone())
    }

    /// `ET.tostring(element, encoding='unicode')`.
    pub fn tostring(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        out.push('<');
        out.push_str(&self.tag);
        for (k, v) in &self.attrs {
            let _ = write!(out, " {k}=\"{}\"", escape_attr(v));
        }
        if self.text.is_empty() && self.children.is_empty() {
            out.push_str(" />");
        } else {
            out.push('>');
            out.push_str(&escape_text(&self.text));
            for child in &self.children {
                child.write(out);
            }
            let _ = write!(out, "</{}>", self.tag);
        }
        out.push_str(&escape_text(&self.tail));
    }
}

fn split_path(path: &str) -> Vec<&str> {
    // split on '/' outside predicates
    let mut out = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (i, c) in path.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            '/' if depth == 0 => {
                out.push(&path[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&path[start..]);
    out
}

fn matches_predicate(element: &Element, predicate: &str) -> bool {
    let unquote = |v: &str| v.trim().trim_matches(|c| c == '\'' || c == '"').to_string();
    if let Some(rest) = predicate.strip_prefix('@') {
        match rest.split_once('=') {
            Some((name, value)) => element.get(name.trim()) == Some(unquote(value).as_str()),
            None => element.get(rest.trim()).is_some(),
        }
    } else {
        match predicate.split_once('=') {
            Some((name, value)) => {
                element.children.iter().any(|c| c.tag == name.trim() && c.itertext() == unquote(value))
            }
            None => element.children.iter().any(|c| c.tag == predicate.trim()),
        }
    }
}

/// ElementTree's `_escape_attrib`.
pub fn escape_attr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            '\n' => out.push_str("&#10;"),
            '\t' => out.push_str("&#09;"),
            c => out.push(c),
        }
    }
    out
}

/// ElementTree's `_escape_cdata`.
pub fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

/// Why a document was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum XmlError {
    /// Refused for safety (size, elements, depth, DTD features).
    Unsafe(String),
    /// Not XML the reader can use.
    Invalid(String),
}

impl XmlError {
    /// The message, as the reference's `ValueError`.
    pub fn message(&self) -> &str {
        match self {
            XmlError::Unsafe(m) | XmlError::Invalid(m) => m,
        }
    }
}

impl std::fmt::Display for XmlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

const REFUSED_DTD: &str = "The timeline file declares entities or an external DTD, which are refused";

/// `xmlsafe.parse(data)`.
pub fn parse(data: &[u8]) -> Result<Element, XmlError> {
    parse_with(data, MAX_ELEMENTS)
}

/// `xmlsafe.parse(data, max_elements=...)`.
pub fn parse_with(data: &[u8], max_elements: usize) -> Result<Element, XmlError> {
    if data.len() > MAX_XML_BYTES {
        return Err(XmlError::Unsafe("The timeline file is larger than 20 MB".into()));
    }
    let text = decode(data, max_elements)?;
    parse_text(&text, max_elements)
}

/// The tree of decoded text, within the element and depth limits.
fn parse_text(text: &str, max_elements: usize) -> Result<Element, XmlError> {
    let mut reader = quick_xml::Reader::from_str(text);
    let config = reader.config_mut();
    config.trim_text(false);
    config.check_end_names = true;
    config.expand_empty_elements = false;
    let mut stack: Vec<Element> = Vec::new();
    let mut root: Option<Element> = None;
    let mut elements = 0usize;
    let mut version = XmlVersion::Implicit1_0;
    let invalid = |what: String| XmlError::Invalid(format!("The timeline file is not well-formed XML: {what}"));
    loop {
        let event = reader.read_event().map_err(|e| invalid(format!("{e} (at byte {})", reader.error_position())))?;
        match event {
            Event::Decl(decl) => {
                if let Ok(v) = decl.version()
                    && v.as_ref() == b"1.1"
                {
                    version = XmlVersion::Explicit1_1;
                }
            }
            Event::DocType(doctype) => {
                let body = doctype.decode().map_err(|e| invalid(e.to_string()))?;
                // only `<!DOCTYPE name>`: an external identifier or an internal subset is refused;
                // anything else after the name is not a doctype at all
                let body = body.trim_matches([' ', '\t', '\r', '\n']);
                let name_end = body.find([' ', '\t', '\r', '\n', '[']).unwrap_or(body.len());
                let (name, rest) = body.split_at(name_end);
                let rest = rest.trim_start_matches([' ', '\t', '\r', '\n']);
                if !valid_name(name) {
                    return Err(invalid("not well-formed (invalid token)".into()));
                }
                let identifier = |keyword: &str| {
                    rest.strip_prefix(keyword).is_some_and(|after| {
                        let after = after.trim_start_matches([' ', '\t', '\r', '\n']);
                        after.len() < rest.len() - keyword.len() && (after.starts_with('"') || after.starts_with('\''))
                    })
                };
                if rest.starts_with('[') || identifier("SYSTEM") || identifier("PUBLIC") {
                    return Err(XmlError::Unsafe(REFUSED_DTD.into()));
                }
                if !rest.is_empty() {
                    return Err(invalid("not well-formed (invalid token)".into()));
                }
            }
            Event::Start(start) | Event::Empty(start) if root.is_some() => {
                let _ = start;
                return Err(invalid("junk after document element".into()));
            }
            Event::Start(start) => {
                elements += 1;
                if elements > max_elements {
                    return Err(XmlError::Unsafe(format!("The timeline file has more than {max_elements} elements")));
                }
                if stack.len() + 1 > MAX_DEPTH {
                    return Err(XmlError::Unsafe("The timeline file nests elements too deeply".into()));
                }
                stack.push(element_of(&start, version).map_err(invalid)?);
            }
            Event::Empty(start) => {
                elements += 1;
                if elements > max_elements {
                    return Err(XmlError::Unsafe(format!("The timeline file has more than {max_elements} elements")));
                }
                if stack.len() + 1 > MAX_DEPTH {
                    return Err(XmlError::Unsafe("The timeline file nests elements too deeply".into()));
                }
                let element = element_of(&start, version).map_err(invalid)?;
                close(&mut stack, &mut root, element);
            }
            Event::End(_) => {
                let element = stack.pop().ok_or_else(|| invalid("mismatched tag".into()))?;
                close(&mut stack, &mut root, element);
            }
            Event::Text(t) => {
                let content = t.xml_content(version).map_err(|e| invalid(e.to_string()))?;
                push_text(&mut stack, &root, &content).map_err(invalid)?;
            }
            Event::CData(c) => {
                let content = c.decode().map_err(|e| invalid(e.to_string()))?;
                push_text(&mut stack, &root, &content.replace("\r\n", "\n").replace('\r', "\n")).map_err(invalid)?;
            }
            Event::GeneralRef(r) => {
                let ch = match r.resolve_char_ref() {
                    Ok(Some(c)) => c.to_string(),
                    Ok(None) => {
                        let name = r.decode().map_err(|e| invalid(e.to_string()))?;
                        match name.as_ref() {
                            "amp" => "&".into(),
                            "lt" => "<".into(),
                            "gt" => ">".into(),
                            "quot" => "\"".into(),
                            "apos" => "'".into(),
                            other => return Err(invalid(format!("undefined entity &{other};"))),
                        }
                    }
                    Err(e) => return Err(invalid(format!("reference to invalid character number ({e})"))),
                };
                if !valid_xml_char(&ch) {
                    return Err(invalid("reference to invalid character number".into()));
                }
                push_text(&mut stack, &root, &ch).map_err(invalid)?;
            }
            Event::Comment(_) | Event::PI(_) => {}
            Event::Eof => break,
        }
    }
    if !stack.is_empty() {
        return Err(invalid("no element found".into()));
    }
    root.ok_or_else(|| XmlError::Invalid("The timeline file has no XML root element".into()))
}

fn valid_xml_char(text: &str) -> bool {
    text.chars().all(|c| matches!(c as u32, 0x9 | 0xa | 0xd | 0x20..=0xd7ff | 0xe000..=0xfffd | 0x10000..=0x10ffff))
}

fn close(stack: &mut [Element], root: &mut Option<Element>, element: Element) {
    match stack.last_mut() {
        Some(parent) => parent.children.push(element),
        None => *root = Some(element),
    }
}

fn push_text(stack: &mut [Element], root: &Option<Element>, text: &str) -> Result<(), String> {
    if !valid_xml_char(text) {
        return Err("not well-formed (invalid token)".into());
    }
    match stack.last_mut() {
        Some(parent) => {
            match parent.children.last_mut() {
                Some(last) => last.tail.push_str(text),
                None => parent.text.push_str(text),
            }
            Ok(())
        }
        None => {
            // outside the root: only whitespace is allowed
            if text.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r')) {
                Ok(())
            } else if root.is_some() {
                Err("junk after document element".into())
            } else {
                Err("syntax error".into())
            }
        }
    }
}

/// An XML name as expat accepts it (the XML 1.0 fourth edition's letters and digits, not
/// every code point the fifth edition allows): U+FFFD in a name, for one, is an invalid token.
fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else { return false };
    let start =
        |c: char| c == '_' || c == ':' || (c.is_alphabetic() && !matches!(c as u32, 0xd800..=0xdfff | 0xfff0..=0xffff));
    start(first)
        && chars.all(|c| {
            start(c)
                || c.is_alphanumeric()
                || matches!(c, '.' | '-' | '\u{b7}')
                || matches!(c as u32, 0x300..=0x36f | 0x203f..=0x2040)
        })
}

fn element_of(start: &BytesStart<'_>, version: XmlVersion) -> Result<Element, String> {
    let tag = std::str::from_utf8(start.name().as_ref()).map_err(|e| e.to_string())?.to_string();
    if !valid_name(&tag) {
        return Err("not well-formed (invalid token)".into());
    }
    let mut element = Element::new(&tag);
    for attr in start.attributes().with_checks(true) {
        let attr = attr.map_err(|e| e.to_string())?;
        let key = std::str::from_utf8(attr.key.as_ref()).map_err(|e| e.to_string())?.to_string();
        if !valid_name(&key) {
            return Err("not well-formed (invalid token)".into());
        }
        let raw = std::str::from_utf8(&attr.value).map_err(|e| e.to_string())?;
        if raw.contains('<') {
            return Err("not well-formed (invalid token)".into());
        }
        let value = attr.normalized_value(version).map_err(|e| e.to_string())?;
        if !valid_xml_char(&value) {
            return Err("reference to invalid character number".into());
        }
        if element.get(&key).is_some() {
            return Err("duplicate attribute".into());
        }
        element.attrs.push((key, value.into_owned()));
    }
    Ok(element)
}

/// The document as text, read the way the reference's expat reads a declared encoding: UTF-8,
/// US-ASCII and ISO-8859-1 natively (names in any case); other names through Python's codecs,
/// which only work for single-byte encodings. Here the single-byte ones are Latin-1 (and the
/// escape codecs, which read single bytes as Latin-1) and Windows-1252; `utf8`/`utf_8` read
/// single bytes too, so only ASCII text survives them. Multi-byte names are refused with expat's
/// message, unknown names with the reference's.
fn decode(data: &[u8], max_elements: usize) -> Result<String, XmlError> {
    let cannot = || {
        XmlError::Invalid("The timeline file declares a character encoding Splice cannot read; save it as UTF-8".into())
    };
    let not_well_formed = |what: &str| XmlError::Invalid(format!("The timeline file is not well-formed XML: {what}"));
    let invalid_token = || not_well_formed("not well-formed (invalid token)");
    // expat reads in order: a byte the encoding cannot hold is the error only if nothing before
    // it was refused already (too deep, too many elements)
    let bad_at = |pos: usize| -> XmlError {
        match std::str::from_utf8(&data[..pos]).map(|prefix| parse_text(prefix, max_elements)) {
            Ok(Err(unsafe_error @ XmlError::Unsafe(_))) => unsafe_error,
            _ => invalid_token(),
        }
    };
    let first_non_ascii = |data: &[u8]| data.iter().position(|b| !b.is_ascii()).unwrap_or(data.len());
    // UTF-16, by its byte-order mark or by the `<?` of the declaration (expat's detection)
    let little = data.starts_with(b"\xff\xfe") || data.starts_with(b"<\0?\0");
    let big = data.starts_with(b"\xfe\xff") || data.starts_with(b"\0<\0?");
    if little || big {
        let body = if data.starts_with(b"\xff\xfe") || data.starts_with(b"\xfe\xff") { &data[2..] } else { data };
        if body.len() % 2 != 0 {
            return Err(not_well_formed("no element found"));
        }
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| if little { u16::from_le_bytes(*c) } else { u16::from_be_bytes(*c) })
            .collect();
        let text = String::from_utf16(&units).map_err(|_| invalid_token())?;
        if text.starts_with("<?xml") && !declaration_well_formed(text.as_bytes()) {
            return Err(not_well_formed("XML declaration not well-formed"));
        }
        return match declared_encoding(text.as_bytes()).map(|e| e.to_ascii_lowercase()) {
            None => Ok(text),
            Some(e) if e == "utf-16" || (little && e == "utf-16le") || (big && e == "utf-16be") => Ok(text),
            Some(_) => Err(not_well_formed("encoding specified in XML declaration is incorrect")),
        };
    }
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    if data.starts_with(b"<?xml")
        && data.get(5).is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'?'))
        && !declaration_well_formed(data)
    {
        return Err(not_well_formed("XML declaration not well-formed"));
    }
    let Some(declared) = declared_encoding(data) else {
        return String::from_utf8(data.to_vec()).map_err(|e| bad_at(e.utf8_error().valid_up_to()));
    };
    let name = declared.to_ascii_lowercase();
    let codec = name.replace(['-', ' '], "_");
    let latin1 = |data: &[u8]| -> String { data.iter().map(|&b| b as char).collect() };
    match name.as_str() {
        "" => return Err(not_well_formed("XML declaration not well-formed")),
        "utf-8" => return String::from_utf8(data.to_vec()).map_err(|e| bad_at(e.utf8_error().valid_up_to())),
        "us-ascii" => return if data.is_ascii() { Ok(latin1(data)) } else { Err(bad_at(first_non_ascii(data))) },
        "iso-8859-1" => return Ok(latin1(data)),
        "utf-16" | "utf-16le" | "utf-16be" => {
            return Err(not_well_formed("encoding specified in XML declaration is incorrect"));
        }
        _ => {}
    }
    match codec.as_str() {
        "latin_1" | "latin1" | "latin" | "l1" | "iso8859_1" | "iso_8859_1" | "8859" | "cp819" | "iso_ir_100"
        | "unicode_escape" | "raw_unicode_escape" => Ok(latin1(data)),
        "ascii" | "646" | "us_ascii" => {
            if data.is_ascii() {
                Ok(latin1(data))
            } else {
                Err(bad_at(first_non_ascii(data)))
            }
        }
        "utf8" | "utf_8" | "u8" | "utf" | "cp65001" => {
            if data.is_ascii() {
                Ok(latin1(data))
            } else {
                Err(bad_at(first_non_ascii(data)))
            }
        }
        "cp1252" | "windows_1252" => match data.iter().position(|&b| cp1252(b).is_none()) {
            // the bytes before a hole in Windows-1252 are single bytes; parse them for an earlier refusal
            Some(pos) => Err(match parse_text(&latin1(&data[..pos]), max_elements) {
                Err(unsafe_error @ XmlError::Unsafe(_)) => unsafe_error,
                _ => invalid_token(),
            }),
            None => Ok(data.iter().filter_map(|&b| cp1252(b)).collect()),
        },
        "utf_32" | "utf_32_le" | "utf_32_be" | "utf32" | "utf_7" | "utf7" | "shift_jis" | "sjis" | "shiftjis"
        | "punycode" | "big5" | "big5hkscs" | "cp932" | "cp949" | "cp950" | "euc_jp" | "euc_kr" | "euc_jis_2004"
        | "gb2312" | "gbk" | "gb18030" | "hz" | "iso2022_jp" | "iso2022_kr" | "johab" | "utf_16_le" | "utf_16_be"
        | "utf16" => Err(XmlError::Invalid("multi-byte encodings are not supported".into())),
        _ => Err(cannot()),
    }
}

/// `<?xml version="..." [encoding="..."] [standalone="yes|no"] ?>`, as expat checks it.
fn declaration_well_formed(data: &[u8]) -> bool {
    let Some(end) = data.windows(2).position(|w| w == b"?>") else { return false };
    let Ok(body) = std::str::from_utf8(&data[5..end]) else { return false };
    let mut rest = body;
    let mut names = Vec::new();
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t', '\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if trimmed.len() == rest.len() {
            return false; // pseudo-attributes are separated by white space
        }
        let Some(eq) = trimmed.find('=') else { return false };
        let name = trimmed[..eq].trim_end_matches([' ', '\t', '\r', '\n']);
        let after = trimmed[eq + 1..].trim_start_matches([' ', '\t', '\r', '\n']);
        let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { return false };
        let Some(close) = after[1..].find(quote) else { return false };
        let value = &after[1..1 + close];
        let ok = match name {
            // VersionNum ::= '1.' [0-9]+ (the XML specification; expat builds differ in how
            // strictly they check it, and this follows the strict ones)
            "version" => {
                names.is_empty()
                    && value.strip_prefix("1.").is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
            }
            "encoding" => {
                names == ["version"]
                    && value.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
                    && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            }
            "standalone" => !names.is_empty() && !names.contains(&"standalone") && (value == "yes" || value == "no"),
            _ => false,
        };
        if !ok {
            return false;
        }
        names.push(match name {
            "version" => "version",
            "encoding" => "encoding",
            _ => "standalone",
        });
        rest = &after[1 + close + 1..];
    }
    names.first() == Some(&"version")
}

fn declared_encoding(data: &[u8]) -> Option<String> {
    let head = data.strip_prefix(b"<?xml")?;
    let end = head.windows(2).position(|w| w == b"?>")?;
    let decl = std::str::from_utf8(&head[..end]).ok()?;
    let at = decl.find("encoding")?;
    let rest = decl[at + "encoding".len()..].trim_start().strip_prefix('=')?.trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let body = &rest[1..];
    Some(body[..body.find(quote)?].to_string())
}

fn cp1252(b: u8) -> Option<char> {
    const HIGH: [u32; 32] = [
        0x20ac, 0, 0x201a, 0x0192, 0x201e, 0x2026, 0x2020, 0x2021, 0x02c6, 0x2030, 0x0160, 0x2039, 0x0152, 0, 0x017d,
        0, 0, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014, 0x02dc, 0x2122, 0x0161, 0x203a, 0x0153, 0,
        0x017e, 0x0178,
    ];
    if (0x80..0xa0).contains(&b) {
        let code = HIGH[(b - 0x80) as usize];
        if code == 0 { None } else { char::from_u32(code) }
    } else {
        Some(b as char)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_entities_and_external_dtds() {
        let bomb = b"<?xml version=\"1.0\"?><!DOCTYPE lolz [<!ENTITY lol \"lol\"><!ENTITY lol2 \"&lol;&lol;\">]><lolz>&lol2;</lolz>";
        assert_eq!(parse(bomb), Err(XmlError::Unsafe(REFUSED_DTD.into())));
        let external = b"<!DOCTYPE x SYSTEM \"file:///etc/passwd\"><x/>";
        assert_eq!(parse(external), Err(XmlError::Unsafe(REFUSED_DTD.into())));
        assert!(parse(b"<x>&undefined;</x>").is_err());
        assert!(parse(b"<!DOCTYPE fcpxml>\n<fcpxml version=\"1.10\"/>").is_ok());
    }

    #[test]
    fn limits_depth_and_size() {
        let deep = "<a>".repeat(65) + &"</a>".repeat(65);
        assert!(matches!(parse(deep.as_bytes()), Err(XmlError::Unsafe(m)) if m.contains("too deeply")));
        let ok = "<a>".repeat(64) + &"</a>".repeat(64);
        assert!(parse(ok.as_bytes()).is_ok());
        let many = format!("<r>{}</r>", "<a/>".repeat(30));
        assert!(matches!(parse_with(many.as_bytes(), 10), Err(XmlError::Unsafe(_))));
    }

    #[test]
    fn writes_like_elementtree() {
        let mut root = Element::new("a");
        root.set("x", "1 & \"2\"\n");
        root.sub("b", &[]).text = "t<".into();
        root.sub("c", &[("k", "v".into())]);
        assert_eq!(root.tostring(), "<a x=\"1 &amp; &quot;2&quot;&#10;\"><b>t&lt;</b><c k=\"v\" /></a>");
    }

    #[test]
    fn reads_text_tails_and_paths() {
        let doc = parse(b"<r><m k='a' v='1'/><m k='b' v='2'>x<i/>y</m>tail</r>").unwrap();
        assert_eq!(doc.find("m[@k='b']").unwrap().get("v"), Some("2"));
        assert_eq!(doc.find("m[@k='b']").unwrap().itertext(), "xy");
        assert_eq!(doc.findall(".//i").len(), 1);
        assert_eq!(doc.findall("*").len(), 2);
        let attr = parse(b"<r a=\"x\ny\tz&#10;\"/>").unwrap();
        assert_eq!(attr.get("a"), Some("x y z\n"));
    }
}
