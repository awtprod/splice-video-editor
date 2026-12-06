//! A small XML element tree for untrusted project files.
//!
//! The parser keeps exactly what Python's `xml.etree.ElementTree` keeps (element names,
//! attributes in order, `text` before the first child and each child's `tail`), so the
//! reference's lookups and Premiere's byte-exact serializer port one to one. It refuses every
//! document type declaration (so no entity is ever defined or expanded), resolves only the five
//! predefined entities and character references, and bounds depth, element count and attribute
//! count. Comments and processing instructions are dropped, as ElementTree drops them.

use std::fmt;

/// Why a document was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlError(pub String);

impl fmt::Display for XmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for XmlError {}

/// Bounds for one parse.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Deepest element nesting accepted.
    pub max_depth: usize,
    /// Elements accepted (shared budget across documents when the caller reuses the count).
    pub max_elements: usize,
    /// Attributes on one element.
    pub max_attributes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_depth: 256, max_elements: 3_000_000, max_attributes: 64 }
    }
}

/// One element, as ElementTree holds it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Element {
    /// Tag name.
    pub tag: String,
    /// Attributes in document order.
    pub attrs: Vec<(String, String)>,
    /// Text before the first child (or the whole content of a leaf).
    pub text: Option<String>,
    /// Text after this element's end tag, up to the next sibling or the parent's end tag.
    pub tail: Option<String>,
    /// Child elements.
    pub children: Vec<Element>,
    /// A binary value standing for `text` (a Resolve library column, where a `.drp` holds hex).
    pub raw: Option<Vec<u8>>,
}

impl Element {
    /// A new element with no content.
    pub fn new(tag: &str) -> Element {
        Element { tag: tag.to_string(), ..Default::default() }
    }

    /// A leaf `<tag>text</tag>`.
    pub fn leaf(tag: &str, text: &str) -> Element {
        Element { tag: tag.to_string(), text: Some(text.to_string()), ..Default::default() }
    }

    /// An attribute value.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// Set (or add, at the end) an attribute.
    pub fn set(&mut self, name: &str, value: &str) {
        if let Some(slot) = self.attrs.iter_mut().find(|(k, _)| k == name) {
            slot.1 = value.to_string();
        } else {
            self.attrs.push((name.to_string(), value.to_string()));
        }
    }

    /// Text or empty string, as ElementTree's `elem.text or ""`.
    pub fn text_str(&self) -> &str {
        self.text.as_deref().unwrap_or("")
    }

    /// Every element matching an ElementTree path (`A/B`, `*`, `.//X`), in document order.
    pub fn find_all<'a>(&'a self, path: &str) -> Vec<&'a Element> {
        let (descend, rest) = match path.strip_prefix(".//") {
            Some(rest) => (true, rest),
            None => (false, path),
        };
        let mut steps = rest.split('/').filter(|s| !s.is_empty() && *s != ".");
        let first = match steps.next() {
            Some(s) => s,
            None => return vec![self],
        };
        let mut current: Vec<&Element> = Vec::new();
        if descend {
            let mut stack: Vec<&Element> = Vec::new();
            // Descendants in document order, excluding self.
            fn walk<'b>(e: &'b Element, out: &mut Vec<&'b Element>) {
                for c in &e.children {
                    out.push(c);
                    walk(c, out);
                }
            }
            walk(self, &mut stack);
            current.extend(stack.into_iter().filter(|e| first == "*" || e.tag == first));
        } else {
            current.extend(self.children.iter().filter(|e| first == "*" || e.tag == first));
        }
        for step in steps {
            let mut next = Vec::new();
            for e in current {
                next.extend(e.children.iter().filter(|c| step == "*" || c.tag == step));
            }
            current = next;
        }
        current
    }

    /// The first element matching a path.
    pub fn find(&self, path: &str) -> Option<&Element> {
        // Fast path for a single plain tag.
        if !path.contains('/') && path != "*" {
            return self.children.iter().find(|c| c.tag == path);
        }
        self.find_all(path).into_iter().next()
    }

    /// `findtext`: the first match's text (empty if it has none), or `None` without a match.
    pub fn find_text(&self, path: &str) -> Option<&str> {
        self.find(path).map(|e| e.text_str())
    }

    /// Children with a given tag.
    pub fn children_named<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |c| c.tag == tag)
    }

    /// Index path (child positions) of the first match for a path, for mutation.
    pub fn locate(&self, path: &str) -> Option<Vec<usize>> {
        fn rec(e: &Element, steps: &[&str], at: &mut Vec<usize>) -> bool {
            let Some((first, rest)) = steps.split_first() else { return true };
            for (i, c) in e.children.iter().enumerate() {
                if *first == "*" || c.tag == *first {
                    at.push(i);
                    if rec(c, rest, at) {
                        return true;
                    }
                    at.pop();
                }
            }
            false
        }
        let steps: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let mut at = Vec::new();
        if rec(self, &steps, &mut at) { Some(at) } else { None }
    }

    /// Element at an index path.
    pub fn at_mut(&mut self, path: &[usize]) -> &mut Element {
        let mut e = self;
        for &i in path {
            e = &mut e.children[i];
        }
        e
    }

    /// Mutable first match.
    pub fn find_mut(&mut self, path: &str) -> Option<&mut Element> {
        let at = self.locate(path)?;
        Some(self.at_mut(&at))
    }

    /// Every element in this subtree (self first), in document order.
    pub fn iter(&self) -> Vec<&Element> {
        let mut out = Vec::new();
        fn walk<'b>(e: &'b Element, out: &mut Vec<&'b Element>) {
            out.push(e);
            for c in &e.children {
                walk(c, out);
            }
        }
        walk(self, &mut out);
        out
    }

    /// Visit every element mutably.
    pub fn for_each_mut(&mut self, f: &mut dyn FnMut(&mut Element)) {
        f(self);
        for c in &mut self.children {
            c.for_each_mut(f);
        }
    }

    /// Remove the child at `index`, handing its tail to the previous sibling or the parent's
    /// text (py-premiere's `remove_child`).
    pub fn remove_child_at(&mut self, index: usize) -> Element {
        let removed = self.children.remove(index);
        if index > 0 {
            self.children[index - 1].tail = removed.tail.clone();
        } else {
            self.text = removed.tail.clone();
        }
        removed
    }

    /// Remove the first child with `tag`, if any.
    pub fn remove_named(&mut self, tag: &str) -> Option<Element> {
        let i = self.children.iter().position(|c| c.tag == tag)?;
        Some(self.remove_child_at(i))
    }

    /// Insert `element` before the first `anchor` child, taking over the whitespace before it
    /// (py-premiere's `insert_before`).
    pub fn insert_before(&mut self, anchor: &str, mut element: Element) -> Result<(), XmlError> {
        let Some(index) = self.children.iter().position(|c| c.tag == anchor) else {
            return Err(XmlError(format!("no <{anchor}> child in <{}>", self.tag)));
        };
        element.tail = if index > 0 { self.children[index - 1].tail.clone() } else { self.text.clone() };
        self.children.insert(index, element);
        Ok(())
    }

    /// Insert a leaf before an anchor (py-premiere's `insert_leaf_before`).
    pub fn insert_leaf_before(&mut self, anchor: &str, tag: &str, text: &str) -> Result<(), XmlError> {
        self.insert_before(anchor, Element::leaf(tag, text))
    }

    /// Append as the last child, matching the existing children's whitespace
    /// (py-premiere's `append_child`).
    pub fn append_child(&mut self, mut element: Element, empty_indent: Option<&str>) {
        let n = self.children.len();
        if n >= 2 {
            element.tail = self.children[n - 1].tail.clone();
            self.children[n - 1].tail = self.children[n - 2].tail.clone();
        } else if n == 1 {
            element.tail = self.children[0].tail.clone();
            self.children[0].tail = self.text.clone();
        } else {
            element.tail = self.text.clone().or(empty_indent.map(str::to_string));
            let base = self.text.clone().or(empty_indent.map(str::to_string)).unwrap_or_default();
            self.text = Some(base + "\t");
        }
        self.children.push(element);
    }

    /// Append to a container whose children share their spacing (`append_uniform_child`).
    pub fn append_uniform(&mut self, mut element: Element) -> Result<(), XmlError> {
        let n = self.children.len();
        if n < 2 {
            return Err(XmlError("container has too few children to infer spacing".into()));
        }
        element.tail = self.children[n - 1].tail.clone();
        self.children[n - 1].tail = self.children[n - 2].tail.clone();
        self.children.push(element);
        Ok(())
    }

    /// Write `<tag>text</tag>`, or remove it (`set_elided_flag`).
    pub fn set_elided_flag(&mut self, tag: &str, present: bool, text: &str) {
        match (present, self.children.iter().position(|c| c.tag == tag)) {
            (true, Some(i)) => self.children[i].text = Some(text.to_string()),
            (true, None) => self.append_child(Element::leaf(tag, text), None),
            (false, Some(i)) => {
                self.remove_child_at(i);
            }
            (false, None) => {}
        }
    }

    /// Lay a freshly built tree out the way Premiere writes one (`indent_tree`).
    pub fn indent_tree(&mut self, depth: usize) {
        let close = format!("\n{}", "\t".repeat(depth));
        if self.children.is_empty() {
            let reference = self.get("ObjectRef").is_some() || self.get("ObjectURef").is_some();
            if self.text.is_none() && !reference {
                self.text = Some(close);
            }
            return;
        }
        let pad = format!("{close}\t");
        self.text = Some(pad.clone());
        for c in &mut self.children {
            c.indent_tree(depth + 1);
            c.tail = Some(pad.clone());
        }
        if let Some(last) = self.children.last_mut() {
            last.tail = Some(close);
        }
    }
}

/// A parsed document: the root element and the prolog's declared encoding, if any.
#[derive(Debug, Clone)]
pub struct Parsed {
    /// The root element.
    pub root: Element,
    /// Elements parsed.
    pub elements: usize,
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    limits: Limits,
    elements: usize,
}

fn is_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b':' || b >= 0x80
}

fn is_name_char(b: u8) -> bool {
    is_name_start(b) || b.is_ascii_digit() || b == b'-' || b == b'.'
}

impl<'a> Parser<'a> {
    fn err<T>(&self, what: &str) -> Result<T, XmlError> {
        let line = self.s[..self.i.min(self.s.len())].iter().filter(|&&b| b == b'\n').count() + 1;
        Err(XmlError(format!("not well-formed XML: {what} (line {line})")))
    }

    fn starts(&self, pat: &[u8]) -> bool {
        self.s[self.i..].starts_with(pat)
    }

    fn skip_ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }

    fn name(&mut self) -> Result<String, XmlError> {
        let start = self.i;
        if self.i >= self.s.len() || !is_name_start(self.s[self.i]) {
            return self.err("expected a name");
        }
        while self.i < self.s.len() && is_name_char(self.s[self.i]) {
            self.i += 1;
        }
        match std::str::from_utf8(&self.s[start..self.i]) {
            Ok(n) => Ok(n.to_string()),
            Err(_) => self.err("name is not UTF-8"),
        }
    }

    /// Skip a comment, PI or CDATA-free markup declaration; refuse DOCTYPE/ENTITY.
    fn misc(&mut self) -> Result<bool, XmlError> {
        if self.starts(b"<!--") {
            match find(self.s, self.i + 4, b"-->") {
                Some(end) => {
                    self.i = end + 3;
                    Ok(true)
                }
                None => self.err("unclosed comment"),
            }
        } else if self.starts(b"<?") {
            match find(self.s, self.i + 2, b"?>") {
                Some(end) => {
                    self.i = end + 2;
                    Ok(true)
                }
                None => self.err("unclosed processing instruction"),
            }
        } else if self.starts(b"<!DOCTYPE")
            || self.starts(b"<!ENTITY")
            || (self.starts(b"<!") && !self.starts(b"<![CDATA["))
        {
            Err(XmlError("the document declares a document type or entity, which project files never do".into()))
        } else {
            Ok(false)
        }
    }

    /// Decode character data up to `stop` (exclusive), resolving references.
    fn chars(&self, raw: &[u8], attribute: bool) -> Result<String, XmlError> {
        let mut out: Vec<u8> = Vec::with_capacity(raw.len());
        let mut j = 0;
        while j < raw.len() {
            let b = raw[j];
            if b == b'&' {
                let Some(end) = raw[j..].iter().position(|&c| c == b';') else {
                    return Err(XmlError("not well-formed XML: unterminated reference".into()));
                };
                let body = &raw[j + 1..j + end];
                let ch: char = match body {
                    b"lt" => '<',
                    b"gt" => '>',
                    b"amp" => '&',
                    b"quot" => '"',
                    b"apos" => '\'',
                    _ if body.first() == Some(&b'#') => {
                        let (digits, radix) = match body.get(1) {
                            Some(b'x') => (&body[2..], 16),
                            _ => (&body[1..], 10),
                        };
                        let text = std::str::from_utf8(digits).unwrap_or("");
                        let code = u32::from_str_radix(text, radix)
                            .map_err(|_| XmlError("not well-formed XML: bad character reference".into()))?;
                        match char::from_u32(code) {
                            Some(c) if c == '\t' || c == '\n' || c == '\r' || (c as u32) >= 0x20 => c,
                            _ => return Err(XmlError("not well-formed XML: reference to an invalid character".into())),
                        }
                    }
                    _ => return Err(XmlError("not well-formed XML: undefined entity".into())),
                };
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                j += end + 1;
            } else if b == b'\r' {
                // End-of-line normalisation: CR LF and lone CR become LF (and a space in attributes).
                out.push(if attribute { b' ' } else { b'\n' });
                if raw.get(j + 1) == Some(&b'\n') {
                    j += 1;
                }
                j += 1;
            } else if attribute && (b == b'\n' || b == b'\t') {
                out.push(b' ');
                j += 1;
            } else if b == b'<' {
                return Err(XmlError("not well-formed XML: '<' in character data".into()));
            } else {
                out.push(b);
                j += 1;
            }
        }
        String::from_utf8(out).map_err(|_| XmlError("not well-formed XML: text is not UTF-8".into()))
    }

    fn element(&mut self, depth: usize) -> Result<Element, XmlError> {
        if depth > self.limits.max_depth {
            return Err(XmlError(format!("elements nest deeper than {} levels", self.limits.max_depth)));
        }
        self.elements += 1;
        if self.elements > self.limits.max_elements {
            return Err(XmlError(format!("the document has more than {} elements", self.limits.max_elements)));
        }
        // at '<'
        self.i += 1;
        let tag = self.name()?;
        let mut el = Element { tag, ..Default::default() };
        loop {
            let before = self.i;
            self.skip_ws();
            if self.starts(b"/>") {
                self.i += 2;
                return Ok(el);
            }
            if self.starts(b">") {
                self.i += 1;
                break;
            }
            if self.i == before {
                return self.err("expected whitespace between attributes");
            }
            let name = self.name()?;
            self.skip_ws();
            if !self.starts(b"=") {
                return self.err("expected '=' after an attribute name");
            }
            self.i += 1;
            self.skip_ws();
            let Some(&quote) = self.s.get(self.i) else { return self.err("unexpected end") };
            if quote != b'"' && quote != b'\'' {
                return self.err("attribute value must be quoted");
            }
            let start = self.i + 1;
            let Some(len) = self.s[start..].iter().position(|&c| c == quote) else {
                return self.err("unclosed attribute value");
            };
            let value = self.chars(&self.s[start..start + len], true)?;
            self.i = start + len + 1;
            if el.attrs.iter().any(|(k, _)| *k == name) {
                return self.err("duplicate attribute");
            }
            el.attrs.push((name, value));
            if el.attrs.len() > self.limits.max_attributes {
                return Err(XmlError("an element carries too many attributes".into()));
            }
        }
        // content
        let mut pending: Option<String> = None;
        loop {
            let start = self.i;
            while self.i < self.s.len() && self.s[self.i] != b'<' {
                self.i += 1;
            }
            if self.i > start {
                let text = self.chars(&self.s[start..self.i], false)?;
                append_text(&mut el, &mut pending, &text);
            }
            if self.i >= self.s.len() {
                return self.err("unexpected end of document");
            }
            if self.starts(b"</") {
                self.i += 2;
                let name = self.name()?;
                if name != el.tag {
                    return self.err("mismatched end tag");
                }
                self.skip_ws();
                if !self.starts(b">") {
                    return self.err("expected '>'");
                }
                self.i += 1;
                flush(&mut el, &mut pending);
                return Ok(el);
            }
            if self.starts(b"<![CDATA[") {
                let Some(end) = find(self.s, self.i + 9, b"]]>") else { return self.err("unclosed CDATA") };
                let raw = &self.s[self.i + 9..end];
                let text = String::from_utf8(raw.to_vec()).map_err(|_| XmlError("CDATA is not UTF-8".into()))?;
                append_text(&mut el, &mut pending, &text);
                self.i = end + 3;
                continue;
            }
            if self.misc()? {
                continue;
            }
            flush(&mut el, &mut pending);
            let child = self.element(depth + 1)?;
            el.children.push(child);
        }
    }
}

fn append_text(el: &mut Element, pending: &mut Option<String>, text: &str) {
    if el.children.is_empty() {
        el.text.get_or_insert_with(String::new).push_str(text);
    } else {
        pending.get_or_insert_with(String::new).push_str(text);
    }
}

fn flush(el: &mut Element, pending: &mut Option<String>) {
    if let Some(t) = pending.take()
        && let Some(last) = el.children.last_mut()
    {
        last.tail.get_or_insert_with(String::new).push_str(&t);
    }
}

fn find(s: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
    if from > s.len() {
        return None;
    }
    s[from..].windows(pat.len()).position(|w| w == pat).map(|p| p + from)
}

/// Parse a UTF-8 document.
pub fn parse(data: &[u8], limits: Limits) -> Result<Parsed, XmlError> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let mut p = Parser { s: data, i: 0, limits, elements: 0 };
    loop {
        p.skip_ws();
        if p.i >= p.s.len() {
            return p.err("no root element");
        }
        if p.misc()? {
            continue;
        }
        break;
    }
    if !p.starts(b"<") {
        return p.err("text before the root element");
    }
    let root = p.element(0)?;
    loop {
        p.skip_ws();
        if p.i >= p.s.len() {
            break;
        }
        if !p.misc()? {
            return p.err("junk after the root element");
        }
    }
    Ok(Parsed { root, elements: p.elements })
}

/// Whether XML 1.0 can carry a character at all (`Char` production): not C0 controls other than
/// tab, line feed and carriage return, not U+FFFE or U+FFFF.
pub fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

fn escape_into(out: &mut String, text: &str, attribute: bool) -> Result<(), XmlError> {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#13;"),
            '\n' => out.push_str("&#10;"),
            '"' if attribute => out.push_str("&quot;"),
            '\t' if attribute => out.push_str("&#9;"),
            c if !is_xml_char(c) => {
                return Err(XmlError(format!(
                    "XML cannot hold the character U+{:04X} (in {:?}); remove it before saving",
                    c as u32,
                    text.chars().take(60).collect::<String>()
                )));
            }
            _ => out.push(c),
        }
    }
    Ok(())
}

fn is_space(text: &str) -> bool {
    !text.is_empty() && text.chars().all(char::is_whitespace)
}

/// Premiere's serializer (py-premiere `serializer.py`): LF, tabs, decimal references for data
/// newlines, self-closing empty elements.
pub fn serialize_premiere(root: &Element) -> Result<Vec<u8>, XmlError> {
    let mut out = String::with_capacity(1 << 16);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n");
    write_premiere(&mut out, root)?;
    out.push_str("\n\n");
    Ok(out.into_bytes())
}

fn write_premiere(out: &mut String, e: &Element) -> Result<(), XmlError> {
    out.push('<');
    out.push_str(&e.tag);
    for (k, v) in &e.attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        escape_into(out, v, true)?;
        out.push('"');
    }
    let text = e.text.as_deref().unwrap_or("");
    if e.children.is_empty() && text.is_empty() {
        out.push_str("/>");
        return Ok(());
    }
    out.push('>');
    if !text.is_empty() {
        if !e.children.is_empty() {
            if !is_space(text) {
                return Err(XmlError(format!("mixed content in <{}>: text alongside child elements", e.tag)));
            }
            out.push_str(text);
        } else if text.contains('\n') && is_space(text) {
            out.push_str(text);
        } else {
            // A trailing "\n\t+" run is formatting (block-form leaves).
            let bytes = text.as_bytes();
            let mut cut = bytes.len();
            while cut > 0 && bytes[cut - 1] == b'\t' {
                cut -= 1;
            }
            if cut < bytes.len() && cut > 0 && bytes[cut - 1] == b'\n' {
                escape_into(out, &text[..cut - 1], false)?;
                out.push_str(&text[cut - 1..]);
            } else {
                escape_into(out, text, false)?;
            }
        }
    }
    for c in &e.children {
        write_premiere(out, c)?;
        if let Some(tail) = &c.tail
            && !tail.is_empty()
        {
            if !is_space(tail) {
                return Err(XmlError(format!("mixed content in <{}>: text after <{}>", e.tag, c.tag)));
            }
            out.push_str(tail);
        }
    }
    out.push_str("</");
    out.push_str(&e.tag);
    out.push('>');
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entities_and_doctype() {
        let p = parse(b"<a x='1 &amp; 2'>t&#10;&lt;<b/>tail</a>", Limits::default()).unwrap();
        assert_eq!(p.root.get("x"), Some("1 & 2"));
        assert_eq!(p.root.text.as_deref(), Some("t\n<"));
        assert_eq!(p.root.children[0].tail.as_deref(), Some("tail"));
        assert!(parse(b"<!DOCTYPE a [<!ENTITY e 'x'>]><a>&e;</a>", Limits::default()).is_err());
        assert!(parse(b"<a>&e;</a>", Limits::default()).is_err());
    }

    #[test]
    fn depth_and_count_bounds() {
        let deep = "<a>".repeat(300) + &"</a>".repeat(300);
        assert!(parse(deep.as_bytes(), Limits::default()).is_err());
        let many = format!("<r>{}</r>", "<b/>".repeat(20));
        assert!(parse(many.as_bytes(), Limits { max_elements: 10, ..Limits::default() }).is_err());
    }

    #[test]
    fn characters_xml_cannot_hold_are_refused_not_written() {
        for bad in ["Edited\u{1}cut", "a\u{1b}b", "x\u{fffe}"] {
            let mut e = Element::new("Root");
            e.children.push(Element::leaf("Name", bad));
            assert!(serialize_premiere(&e).is_err(), "{bad:?}");
            let mut a = Element::new("Root");
            a.set("v", bad);
            assert!(serialize_premiere(&a).is_err(), "{bad:?}");
        }
        let mut ok = Element::new("Root");
        ok.children.push(Element::leaf("Name", "tab\tline\nreturn\r \u{e9} \u{1f3ac}"));
        let bytes = serialize_premiere(&ok).unwrap();
        assert_eq!(
            parse(&bytes, Limits::default()).unwrap().root.children[0].text_str(),
            "tab\tline\nreturn\r \u{e9} \u{1f3ac}"
        );
    }

    #[test]
    fn paths() {
        let p = parse(b"<r><A><B>1</B></A><A><C/><B>2</B></A></r>", Limits::default()).unwrap();
        assert_eq!(p.root.find_text("A/B"), Some("1"));
        assert_eq!(p.root.find_all("A/B").len(), 2);
        assert_eq!(p.root.find_all(".//B").len(), 2);
        assert_eq!(p.root.find_text("A/D"), None);
    }
}
