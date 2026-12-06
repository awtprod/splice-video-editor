//! Python's `json.loads(bytes)` (CPython 3.14's C scanner): the same values (ints of any size,
//! floats, `NaN`/`Infinity`, duplicate keys keeping their first position), the same refusals
//! with the same messages and positions, and no recursion (nesting is limited only by the
//! input size, as Python 3.14's stack-based limit allows any nesting a fuzzer writes).
//!
//! Values live in an arena ([`Doc`]), so neither building, reading nor dropping them recurses.

use std::collections::HashMap;

use num_bigint::BigInt;
use num_traits::ToPrimitive;
use serde_json::{Map, Value};

use super::pystr;

/// A JSON value as Python holds it.
#[derive(Debug, Clone)]
pub enum Node {
    /// `None`.
    Null,
    /// `True`/`False`.
    Bool(bool),
    /// An `int`.
    Int(BigInt),
    /// A `float` (non-finite from `NaN`, `Infinity` or an overflowing literal).
    Float(f64),
    /// A `str` (lone surrogates, which Rust text cannot hold, as U+FFFD).
    Str(String),
    /// A `list` of node ids.
    List(Vec<usize>),
    /// A `dict`: keys in first-insertion order, each with its last value.
    Dict(Vec<(String, usize)>),
}

/// A parsed document.
#[derive(Debug, Clone)]
pub struct Doc {
    /// Every node; ids index here.
    pub nodes: Vec<Node>,
    /// The top-level value.
    pub root: usize,
}

/// Why `json.loads` refused the bytes: a decode or syntax error (the reader's "not valid
/// JSON"), or another `ValueError` (the integer digit limit) that Python lets through.
#[derive(Debug, Clone, PartialEq)]
pub enum LoadError {
    /// `JSONDecodeError` or `UnicodeDecodeError`, with its text.
    Decode(String),
    /// Any other `ValueError`, with its text.
    Value(String),
}

impl Doc {
    /// A node by id.
    pub fn node(&self, id: usize) -> &Node {
        self.nodes.get(id).unwrap_or(&Node::Null)
    }

    /// `d.get(key)` when `id` is a dict holding `key`.
    pub fn get(&self, id: usize, key: &str) -> Option<usize> {
        match self.node(id) {
            Node::Dict(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| *v),
            _ => None,
        }
    }

    /// Whether `id` is a dict.
    pub fn is_dict(&self, id: usize) -> bool {
        matches!(self.node(id), Node::Dict(_))
    }

    /// The items of a list, else none.
    pub fn list(&self, id: usize) -> &[usize] {
        match self.node(id) {
            Node::List(items) => items,
            _ => &[],
        }
    }

    /// Python truthiness.
    pub fn truthy(&self, id: usize) -> bool {
        match self.node(id) {
            Node::Null => false,
            Node::Bool(b) => *b,
            Node::Int(i) => i.sign() != num_bigint::Sign::NoSign,
            Node::Float(f) => *f != 0.0,
            Node::Str(s) => !s.is_empty(),
            Node::List(l) => !l.is_empty(),
            Node::Dict(d) => !d.is_empty(),
        }
    }

    /// The text when `id` is a str.
    pub fn as_str(&self, id: usize) -> Option<&str> {
        match self.node(id) {
            Node::Str(s) => Some(s),
            _ => None,
        }
    }

    /// `str(x)` (a str itself, else its `repr`), stopping once longer than `limit` characters.
    pub fn str_of(&self, id: usize, limit: usize) -> String {
        match self.node(id) {
            Node::Str(s) => s.clone(),
            _ => self.repr(id, limit),
        }
    }

    /// `repr(x)` without recursion, cut once longer than `limit` characters.
    pub fn repr(&self, id: usize, limit: usize) -> String {
        enum Task<'a> {
            Node(usize),
            Text(&'a str),
            Key(&'a str),
        }
        let mut out = String::new();
        let mut count = 0usize;
        let mut stack = vec![Task::Node(id)];
        while let Some(task) = stack.pop() {
            if count > limit {
                break;
            }
            let piece = match task {
                Task::Text(t) => t.to_string(),
                Task::Key(k) => crate::py::repr_str(k),
                Task::Node(n) => match self.node(n) {
                    Node::Null => "None".into(),
                    Node::Bool(true) => "True".into(),
                    Node::Bool(false) => "False".into(),
                    Node::Int(i) => i.to_string(),
                    Node::Float(f) => crate::py::repr(*f),
                    Node::Str(s) => crate::py::repr_str(s),
                    Node::List(items) => {
                        stack.push(Task::Text("]"));
                        for (i, item) in items.iter().enumerate().rev() {
                            stack.push(Task::Node(*item));
                            if i > 0 {
                                stack.push(Task::Text(", "));
                            }
                        }
                        "[".into()
                    }
                    Node::Dict(items) => {
                        stack.push(Task::Text("}"));
                        for (i, (key, value)) in items.iter().enumerate().rev() {
                            stack.push(Task::Node(*value));
                            stack.push(Task::Text(": "));
                            stack.push(Task::Key(key));
                            if i > 0 {
                                stack.push(Task::Text(", "));
                            }
                        }
                        "{".into()
                    }
                },
            };
            count += piece.chars().count();
            out.push_str(&piece);
        }
        out
    }

    /// The value as `serde_json` for the project builder, to `depth` levels: non-finite floats
    /// become the texts `"NaN"`/`"Infinity"`/`"-Infinity"` (which [`crate::py`] reads as the
    /// same numbers), integers beyond 64 bits become floats, and containers deeper than `depth`
    /// become a one-item container of the same kind (nothing the builder reads lies that deep;
    /// only the type and truthiness are kept).
    pub fn to_value(&self, id: usize, depth: usize) -> Value {
        match self.node(id) {
            Node::Null => Value::Null,
            Node::Bool(b) => Value::Bool(*b),
            Node::Int(i) => {
                if let Some(v) = i.to_i64() {
                    Value::from(v)
                } else if let Some(v) = i.to_u64() {
                    Value::from(v)
                } else {
                    float_value(i.to_f64().unwrap_or(f64::NAN))
                }
            }
            Node::Float(f) => float_value(*f),
            Node::Str(s) => Value::String(s.clone()),
            Node::List(items) => {
                if depth == 0 {
                    return Value::Array(vec![Value::Null]);
                }
                Value::Array(items.iter().map(|i| self.to_value(*i, depth - 1)).collect())
            }
            Node::Dict(items) => {
                let mut map = Map::new();
                if depth == 0 {
                    map.insert(String::new(), Value::Null);
                    return Value::Object(map);
                }
                for (k, v) in items {
                    map.insert(k.clone(), self.to_value(*v, depth - 1));
                }
                Value::Object(map)
            }
        }
    }
}

fn float_value(x: f64) -> Value {
    if x.is_nan() {
        Value::from("NaN")
    } else if x.is_infinite() {
        Value::from(if x > 0.0 { "Infinity" } else { "-Infinity" })
    } else {
        crate::py::jf(x)
    }
}

/// `json.detect_encoding(b)` then `b.decode(encoding, 'surrogatepass')`, as code points.
fn decode(data: &[u8]) -> Result<Vec<u32>, String> {
    let encoding = if data.starts_with(b"\xef\xbb\xbf") {
        "utf-8-sig"
    } else if data.len() >= 4 && data[0] == 0 {
        if data[1] != 0 { "utf-16-be" } else { "utf-32-be" }
    } else if data.len() >= 4 && data[1] == 0 {
        if data[2] != 0 || data[3] != 0 { "utf-16-le" } else { "utf-32-le" }
    } else if data.len() == 2 && data[0] == 0 {
        "utf-16-be"
    } else if data.len() == 2 && data[1] == 0 {
        "utf-16-le"
    } else {
        "utf-8"
    };
    match encoding {
        "utf-8" | "utf-8-sig" => {
            let body = if encoding == "utf-8-sig" { &data[3..] } else { data };
            match std::str::from_utf8(body) {
                Ok(text) => Ok(text.chars().map(|c| c as u32).collect()),
                Err(e) => {
                    let at = e.valid_up_to() + if encoding == "utf-8-sig" { 3 } else { 0 };
                    let byte = data.get(at).copied().unwrap_or(0);
                    Err(format!("'utf-8' codec can't decode byte 0x{byte:02x} in position {at}: invalid start byte"))
                }
            }
        }
        "utf-16-be" | "utf-16-le" => {
            let big = encoding == "utf-16-be";
            let whole = data.len() / 2 * 2;
            let mut units: Vec<u32> = Vec::with_capacity(data.len() / 2);
            let mut i = 0;
            while i < whole {
                let unit = if big {
                    u16::from_be_bytes([data[i], data[i + 1]])
                } else {
                    u16::from_le_bytes([data[i], data[i + 1]])
                } as u32;
                i += 2;
                if (0xd800..0xdc00).contains(&unit) && i + 1 < whole + 1 && i < whole {
                    let next = if big {
                        u16::from_be_bytes([data[i], data[i + 1]])
                    } else {
                        u16::from_le_bytes([data[i], data[i + 1]])
                    } as u32;
                    if (0xdc00..0xe000).contains(&next) {
                        units.push(0x10000 + ((unit - 0xd800) << 10) + (next - 0xdc00));
                        i += 2;
                        continue;
                    }
                }
                units.push(unit);
            }
            if whole < data.len() {
                return Err(format!(
                    "'{encoding}' codec can't decode byte 0x{:02x} in position {whole}: truncated data",
                    data[whole]
                ));
            }
            Ok(units)
        }
        _ => {
            let big = encoding == "utf-32-be";
            let whole = data.len() / 4 * 4;
            let mut points = Vec::with_capacity(data.len() / 4);
            for at in (0..whole).step_by(4) {
                let b = [data[at], data[at + 1], data[at + 2], data[at + 3]];
                let point = if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) };
                if point > 0x10ffff {
                    return Err(format!(
                        "'{encoding}' codec can't decode bytes in position {at}-{}: code point not in range(0x110000)",
                        at + 3
                    ));
                }
                points.push(point);
            }
            if whole < data.len() {
                let last = data.len() - 1;
                return Err(if last == whole {
                    format!(
                        "'{encoding}' codec can't decode byte 0x{:02x} in position {whole}: truncated data",
                        data[whole]
                    )
                } else {
                    format!("'{encoding}' codec can't decode bytes in position {whole}-{last}: truncated data")
                });
            }
            Ok(points)
        }
    }
}

fn is_ws(c: u32) -> bool {
    matches!(c, 0x20 | 0x09 | 0x0a | 0x0d)
}

fn is_ascii_digit(c: Option<u32>) -> bool {
    c.is_some_and(|c| (0x30..=0x39).contains(&c))
}

struct Parser<'a> {
    s: &'a [u32],
    nodes: Vec<Node>,
}

enum Frame {
    /// A list being filled.
    List(Vec<usize>),
    /// A dict being filled, its key positions, and the key whose value comes next.
    Dict(Vec<(String, usize)>, HashMap<String, usize>, String),
}

impl Parser<'_> {
    fn at(&self, i: usize) -> Option<u32> {
        self.s.get(i).copied()
    }

    fn skip_ws(&self, mut i: usize) -> usize {
        while self.at(i).is_some_and(is_ws) {
            i += 1;
        }
        i
    }

    fn error(&self, message: &str, pos: usize) -> LoadError {
        let before = &self.s[..pos.min(self.s.len())];
        let line = before.iter().filter(|c| **c == 0x0a).count() + 1;
        let column = match before.iter().rposition(|c| *c == 0x0a) {
            Some(nl) => pos - nl,
            None => pos + 1,
        };
        LoadError::Decode(format!("{message}: line {line} column {column} (char {pos})"))
    }

    fn push(&mut self, node: Node) -> usize {
        self.nodes.push(node);
        self.nodes.len() - 1
    }

    fn matches(&self, i: usize, word: &str) -> bool {
        word.chars().enumerate().all(|(k, c)| self.at(i + k) == Some(c as u32))
    }

    /// `scanstring`: the string opened by the quote at `begin - 1`; returns it and the index
    /// after the closing quote.
    fn string(&self, start: usize) -> Result<(String, usize), LoadError> {
        let begin = start - 1;
        let len = self.s.len();
        let mut units: Vec<u32> = Vec::new();
        let mut end = start;
        loop {
            let mut next = end;
            let mut c = 0;
            while next < len {
                c = self.s[next];
                if c == 0x22 || c == 0x5c {
                    break;
                }
                if c <= 0x1f {
                    return Err(self.error("Invalid control character at", next));
                }
                next += 1;
            }
            units.extend_from_slice(&self.s[end..next]);
            if next >= len {
                return Err(self.error("Unterminated string starting at", begin));
            }
            if c == 0x22 {
                end = next + 1;
                break;
            }
            next += 1;
            if next == len {
                return Err(self.error("Unterminated string starting at", begin));
            }
            let e = self.s[next];
            if e != 0x75 {
                end = next + 1;
                let decoded = match e {
                    0x22 => 0x22,
                    0x5c => 0x5c,
                    0x2f => 0x2f,
                    0x62 => 0x08,
                    0x66 => 0x0c,
                    0x6e => 0x0a,
                    0x72 => 0x0d,
                    0x74 => 0x09,
                    _ => return Err(self.error("Invalid \\escape", end - 2)),
                };
                units.push(decoded);
                continue;
            }
            next += 1;
            end = next + 4;
            if end >= len {
                return Err(self.error("Invalid \\uXXXX escape", next - 1));
            }
            let hex = |from: usize| -> Option<u32> {
                let mut v = 0u32;
                for unit in self.s.get(from..from + 4)? {
                    v = (v << 4) | char::from_u32(*unit)?.to_digit(16)?;
                }
                Some(v)
            };
            let mut code = hex(next).ok_or_else(|| self.error("Invalid \\uXXXX escape", end - 5))?;
            if (0xd800..0xdc00).contains(&code) && end + 6 < len && self.s[end] == 0x5c && self.s[end + 1] == 0x75 {
                let low = hex(end + 2).ok_or_else(|| self.error("Invalid \\uXXXX escape", end + 1))?;
                if (0xdc00..0xe000).contains(&low) {
                    code = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                    end += 6;
                }
            }
            units.push(code);
        }
        let text: String = units.into_iter().map(|u| char::from_u32(u).unwrap_or('\u{fffd}')).collect();
        Ok((text, end))
    }

    /// `_match_number_unicode`: a number at `start`, or `None` (Python's `StopIteration`).
    fn number(&mut self, start: usize) -> Result<Option<(usize, usize)>, LoadError> {
        let len = self.s.len();
        let mut idx = start;
        if self.at(idx) == Some(0x2d) {
            idx += 1;
            if idx >= len {
                return Ok(None);
            }
        }
        match self.at(idx) {
            Some(c) if (0x31..=0x39).contains(&c) => {
                idx += 1;
                while is_ascii_digit(self.at(idx)) {
                    idx += 1;
                }
            }
            Some(0x30) => idx += 1,
            _ => return Ok(None),
        }
        let mut is_float = false;
        if idx + 1 < len && self.s[idx] == 0x2e && is_ascii_digit(self.at(idx + 1)) {
            is_float = true;
            idx += 2;
            while is_ascii_digit(self.at(idx)) {
                idx += 1;
            }
        }
        if idx + 1 < len && (self.s[idx] == 0x65 || self.s[idx] == 0x45) {
            let e_start = idx;
            idx += 1;
            if idx + 1 < len && (self.s[idx] == 0x2d || self.s[idx] == 0x2b) {
                idx += 1;
            }
            while is_ascii_digit(self.at(idx)) {
                idx += 1;
            }
            if is_ascii_digit(self.at(idx - 1)) {
                is_float = true;
            } else {
                idx = e_start;
            }
        }
        let text: String = self.s[start..idx].iter().map(|c| char::from_u32(*c).unwrap_or('0')).collect();
        let node = if is_float {
            Node::Float(text.parse::<f64>().unwrap_or(f64::NAN))
        } else {
            let digits = text.trim_start_matches('-').len();
            if digits > 4300 {
                return Err(LoadError::Value(pystr::digit_limit(digits)));
            }
            Node::Int(text.parse::<BigInt>().unwrap_or_default())
        };
        let id = self.push(node);
        Ok(Some((id, idx)))
    }

    fn parse(mut self) -> Result<Doc, LoadError> {
        let len = self.s.len();
        let mut idx = self.skip_ws(0);
        let mut stack: Vec<Frame> = Vec::new();
        // the value just completed and the index after it
        let root;
        'value: loop {
            // scan_once at idx
            let (id, next) = match self.at(idx) {
                None => return Err(self.error("Expecting value", idx)),
                Some(0x22) => {
                    let (text, next) = self.string(idx + 1)?;
                    (self.push(Node::Str(text)), next)
                }
                Some(0x7b) => {
                    let mut i = self.skip_ws(idx + 1);
                    if self.at(i) == Some(0x7d) {
                        (self.push(Node::Dict(Vec::new())), i + 1)
                    } else {
                        if self.at(i) != Some(0x22) {
                            return Err(self.error("Expecting property name enclosed in double quotes", i));
                        }
                        let (key, after) = self.string(i + 1)?;
                        i = self.skip_ws(after);
                        if self.at(i) != Some(0x3a) {
                            return Err(self.error("Expecting ':' delimiter", i));
                        }
                        idx = self.skip_ws(i + 1);
                        stack.push(Frame::Dict(Vec::new(), HashMap::new(), key));
                        continue 'value;
                    }
                }
                Some(0x5b) => {
                    let i = self.skip_ws(idx + 1);
                    if self.at(i) == Some(0x5d) {
                        (self.push(Node::List(Vec::new())), i + 1)
                    } else {
                        idx = i;
                        stack.push(Frame::List(Vec::new()));
                        continue 'value;
                    }
                }
                Some(c) => {
                    let constant = match c {
                        0x6e if self.matches(idx, "null") => Some((Node::Null, 4)),
                        0x74 if self.matches(idx, "true") => Some((Node::Bool(true), 4)),
                        0x66 if self.matches(idx, "false") => Some((Node::Bool(false), 5)),
                        0x4e if self.matches(idx, "NaN") => Some((Node::Float(f64::NAN), 3)),
                        0x49 if self.matches(idx, "Infinity") => Some((Node::Float(f64::INFINITY), 8)),
                        0x2d if self.matches(idx, "-Infinity") => Some((Node::Float(f64::NEG_INFINITY), 9)),
                        _ => None,
                    };
                    match constant {
                        Some((node, width)) => (self.push(node), idx + width),
                        None => match self.number(idx)? {
                            Some(found) => found,
                            None => return Err(self.error("Expecting value", idx)),
                        },
                    }
                }
            };
            // hand the value to its container, closing every container it completes
            let (mut id, mut i) = (id, next);
            loop {
                match stack.last_mut() {
                    None => {
                        root = id;
                        idx = i;
                        break 'value;
                    }
                    Some(Frame::List(items)) => {
                        items.push(id);
                        i = self.skip_ws(i);
                        if self.at(i) == Some(0x5d) {
                            let Some(Frame::List(items)) = stack.pop() else { unreachable!() };
                            id = self.push(Node::List(items));
                            i += 1;
                            continue;
                        }
                        if self.at(i) != Some(0x2c) {
                            return Err(self.error("Expecting ',' delimiter", i));
                        }
                        let comma = i;
                        i = self.skip_ws(i + 1);
                        if self.at(i) == Some(0x5d) {
                            return Err(self.error("Illegal trailing comma before end of array", comma));
                        }
                        idx = i;
                        continue 'value;
                    }
                    Some(Frame::Dict(items, positions, key)) => {
                        let key = std::mem::take(key);
                        match positions.get(&key) {
                            Some(at) => items[*at].1 = id,
                            None => {
                                positions.insert(key.clone(), items.len());
                                items.push((key, id));
                            }
                        }
                        i = self.skip_ws(i);
                        if self.at(i) == Some(0x7d) {
                            let Some(Frame::Dict(items, _, _)) = stack.pop() else { unreachable!() };
                            id = self.push(Node::Dict(items));
                            i += 1;
                            continue;
                        }
                        if self.at(i) != Some(0x2c) {
                            return Err(self.error("Expecting ',' delimiter", i));
                        }
                        let comma = i;
                        i = self.skip_ws(i + 1);
                        if self.at(i) == Some(0x7d) {
                            return Err(self.error("Illegal trailing comma before end of object", comma));
                        }
                        if self.at(i) != Some(0x22) {
                            return Err(self.error("Expecting property name enclosed in double quotes", i));
                        }
                        let (next_key, after) = self.string(i + 1)?;
                        i = self.skip_ws(after);
                        if self.at(i) != Some(0x3a) {
                            return Err(self.error("Expecting ':' delimiter", i));
                        }
                        if let Some(Frame::Dict(_, _, slot)) = stack.last_mut() {
                            *slot = next_key;
                        }
                        idx = self.skip_ws(i + 1);
                        continue 'value;
                    }
                }
            }
        }
        let end = self.skip_ws(idx);
        if end != len {
            return Err(self.error("Extra data", end));
        }
        Ok(Doc { nodes: self.nodes, root })
    }
}

/// `json.loads(data)` for bytes.
pub fn loads(data: &[u8]) -> Result<Doc, LoadError> {
    let points = decode(data).map_err(LoadError::Decode)?;
    Parser { s: &points, nodes: Vec::new() }.parse()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(text: &str) -> String {
        match loads(text.as_bytes()) {
            Ok(_) => "ok".into(),
            Err(LoadError::Decode(m) | LoadError::Value(m)) => m,
        }
    }

    #[test]
    fn errors_match_python() {
        assert_eq!(message("[1,]"), "Illegal trailing comma before end of array: line 1 column 3 (char 2)");
        assert_eq!(message("{\"a\":1,}"), "Illegal trailing comma before end of object: line 1 column 7 (char 6)");
        assert_eq!(message("["), "Expecting value: line 1 column 2 (char 1)");
        assert_eq!(message("{"), "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)");
        assert_eq!(message("{\"a\""), "Expecting ':' delimiter: line 1 column 5 (char 4)");
        assert_eq!(message("\"abc"), "Unterminated string starting at: line 1 column 1 (char 0)");
        assert_eq!(message("\"a\\x\""), "Invalid \\escape: line 1 column 3 (char 2)");
        assert_eq!(message("\"\\u12\""), "Invalid \\uXXXX escape: line 1 column 3 (char 2)");
        assert_eq!(message("[1 2]"), "Expecting ',' delimiter: line 1 column 4 (char 3)");
        assert_eq!(message("1 2"), "Extra data: line 1 column 3 (char 2)");
        assert_eq!(message("-"), "Expecting value: line 1 column 1 (char 0)");
        assert_eq!(message("01"), "Extra data: line 1 column 2 (char 1)");
        assert_eq!(message("1.e5"), "Extra data: line 1 column 2 (char 1)");
        assert_eq!(message(" "), "Expecting value: line 1 column 2 (char 1)");
        assert_eq!(message("[1,,2]"), "Expecting value: line 1 column 4 (char 3)");
        assert_eq!(message("[1}"), "Expecting ',' delimiter: line 1 column 3 (char 2)");
        let deep = "[".repeat(50_000) + &"]".repeat(50_000);
        assert_eq!(message(&deep), "ok");
    }

    #[test]
    fn values_match_python() {
        let doc = loads(br#"{"a": 1, "b": [NaN, -0, 1e400], "a": "x"}"#).unwrap();
        assert_eq!(doc.repr(doc.root, 1000), "{'a': 'x', 'b': [nan, 0, inf]}");
    }
}
