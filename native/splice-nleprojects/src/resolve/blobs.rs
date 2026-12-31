//! Codecs for Resolve's binary values (`resolve/blobs.py`): keyed dicts (Qt 4 QVariantMaps),
//! wire-level protobuf, message envelopes (plain or zstd), and the fixed-size values.

use super::zstd;

/// Largest output of one blob.
pub const MAX_BLOB_OUTPUT: usize = 64 * 1024 * 1024;
/// Largest decompressed total for one project.
pub const MAX_TOTAL_OUTPUT: usize = 400 * 1024 * 1024;
/// Most protobuf fields decoded from one message.
pub const MAX_PROTOBUF_FIELDS: usize = 200_000;

/// A value that could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobError(pub String);

impl std::fmt::Display for BlobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Result alias.
pub type BResult<T> = Result<T, BlobError>;

fn bad<T>(m: impl Into<String>) -> BResult<T> {
    Err(BlobError(m.into()))
}

/// Decompression budget for one project.
#[derive(Debug, Clone)]
pub struct Budget {
    /// Total allowed.
    pub limit: usize,
    /// Used so far.
    pub used: usize,
    /// Blobs refused for the budget.
    pub refused: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Budget { limit: MAX_TOTAL_OUTPUT, used: 0, refused: 0 }
    }
}

impl Budget {
    /// Charge output against the budget.
    pub fn charge(&mut self, size: usize) -> BResult<()> {
        self.used += size;
        if self.used > self.limit {
            self.refused += 1;
            return bad(format!("the project needs more than {} bytes of decompressed data", self.limit));
        }
        Ok(())
    }
}

/// Hex text (a .drp column) to bytes.
pub fn parse_hex(text: &str) -> BResult<Vec<u8>> {
    let s = text.trim();
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return bad("a binary value is not valid hex");
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| BlobError("a binary value is not valid hex".into())))
        .collect()
}

/// `parse_int`: an i64 or `None`.
pub fn parse_int(text: Option<&str>) -> Option<i64> {
    let t = text?.trim();
    let clean: String = t.chars().filter(|&c| c != '_').collect();
    if clean.is_empty() || clean.starts_with('_') {
        return None;
    }
    clean.parse::<i64>().ok()
}

/// `parse_frames`: `123` or `123|<16 hex>`.
pub fn parse_frames(text: Option<&str>) -> BResult<(i64, Option<f64>)> {
    let t = text.unwrap_or("").trim();
    let (whole, frac) = match t.split_once('|') {
        Some((w, f)) => (w, Some(f)),
        None => (t, None),
    };
    let Some(frames) = parse_int(Some(whole)) else { return bad("a frame count is not an integer") };
    let Some(frac) = frac else { return Ok((frames, None)) };
    let raw = py_fromhex(frac).ok_or_else(|| BlobError("a sub-frame remainder is not hex".into()))?;
    if raw.len() != 8 {
        return bad("a sub-frame remainder is not 8 bytes");
    }
    let f = f64::from_le_bytes(raw[..8].try_into().expect("8 bytes"));
    if !(0.0..1.0).contains(&f) {
        return bad("a sub-frame remainder is outside [0, 1)");
    }
    Ok((frames, Some(f)))
}

/// `bytes.fromhex` (spaces between byte pairs allowed).
fn py_fromhex(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if i + 1 >= b.len() {
            return None;
        }
        out.push(u8::from_str_radix(std::str::from_utf8(&b[i..i + 2]).ok()?, 16).ok()?);
        i += 2;
    }
    Some(out)
}

/// A keyed-dict value.
#[derive(Debug, Clone, PartialEq)]
pub enum Kd {
    /// A QString (`None` for the null string).
    Str(Option<String>),
    /// A QByteArray (`None` for the null array).
    Bytes(Option<Vec<u8>>),
    /// bool.
    Bool(bool),
    /// Signed integer types.
    Int(i64),
    /// Unsigned 64-bit.
    UInt(u64),
    /// double.
    Double(f64),
    /// QChar.
    Char(char),
    /// QDateTime, raw.
    Date(Vec<u8>),
    /// QVariantMap.
    Map(Vec<(String, Kd)>),
    /// QVariantList.
    List(Vec<Kd>),
    /// QStringList.
    StrList(Vec<Option<String>>),
}

impl Kd {
    /// `isinstance(v, int)` (bools count) as i128.
    pub fn as_int(&self) -> Option<i128> {
        match self {
            Kd::Int(i) => Some(*i as i128),
            Kd::UInt(u) => Some(*u as i128),
            Kd::Bool(b) => Some(*b as i128),
            _ => None,
        }
    }

    /// `isinstance(v, float)`.
    pub fn as_float(&self) -> Option<f64> {
        match self {
            Kd::Double(d) => Some(*d),
            _ => None,
        }
    }

    /// `isinstance(v, bytes)`.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Kd::Bytes(Some(b)) => Some(b),
            Kd::Date(b) => Some(b),
            _ => None,
        }
    }

    /// `isinstance(v, str)`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Kd::Str(Some(s)) => Some(s),
            Kd::Char(_) => None,
            _ => None,
        }
    }
}

struct R<'a> {
    d: &'a [u8],
}

impl R<'_> {
    fn take(&self, off: usize, n: usize) -> BResult<&[u8]> {
        self.d.get(off..off + n).ok_or_else(|| BlobError("keyed dict is truncated or malformed".into()))
    }

    fn u32(&self, off: usize) -> BResult<u32> {
        Ok(u32::from_be_bytes(self.take(off, 4)?.try_into().expect("4 bytes")))
    }

    fn qstring(&self, mut off: usize) -> BResult<(Option<String>, usize)> {
        let n = self.u32(off)?;
        off += 4;
        if n == 0xFFFF_FFFF {
            return Ok((None, off));
        }
        let n = n as usize;
        if !n.is_multiple_of(2) || off + n > self.d.len() {
            return bad("keyed dict: bad string length");
        }
        let units: Vec<u16> = self.d[off..off + n].chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        let s = String::from_utf16(&units).map_err(|_| BlobError("keyed dict is truncated or malformed".into()))?;
        Ok((Some(s), off + n))
    }

    fn qvariant(&self, mut off: usize, depth: usize) -> BResult<(Kd, usize)> {
        if depth > 32 {
            return bad("keyed dict nested too deeply");
        }
        let vtype = self.u32(off)?;
        self.take(off + 4, 1)?;
        off += 5;
        match vtype {
            0x0A => {
                let (s, o) = self.qstring(off)?;
                Ok((Kd::Str(s), o))
            }
            0x0C => {
                let n = self.u32(off)?;
                off += 4;
                if n == 0xFFFF_FFFF {
                    return Ok((Kd::Bytes(None), off));
                }
                let n = n as usize;
                if off + n > self.d.len() {
                    return bad("keyed dict: byte array runs past the end");
                }
                Ok((Kd::Bytes(Some(self.d[off..off + n].to_vec())), off + n))
            }
            0x01 => {
                if off >= self.d.len() {
                    return bad("keyed dict: truncated bool");
                }
                Ok((Kd::Bool(self.d[off] != 0), off + 1))
            }
            0x02 => Ok((Kd::Int(i32::from_be_bytes(self.take(off, 4)?.try_into().expect("4")) as i64), off + 4)),
            0x03 => Ok((Kd::Int(self.u32(off)? as i64), off + 4)),
            0x04 => Ok((Kd::Int(i64::from_be_bytes(self.take(off, 8)?.try_into().expect("8"))), off + 8)),
            0x05 => Ok((Kd::UInt(u64::from_be_bytes(self.take(off, 8)?.try_into().expect("8"))), off + 8)),
            0x06 | 0x87 => Ok((Kd::Double(f64::from_be_bytes(self.take(off, 8)?.try_into().expect("8"))), off + 8)),
            0x07 => {
                let code = u16::from_be_bytes(self.take(off, 2)?.try_into().expect("2"));
                let c = char::from_u32(code as u32)
                    .ok_or_else(|| BlobError("keyed dict is truncated or malformed".into()))?;
                Ok((Kd::Char(c), off + 2))
            }
            0x10 => {
                if off + 9 > self.d.len() {
                    return bad("keyed dict: truncated date");
                }
                Ok((Kd::Date(self.d[off..off + 9].to_vec()), off + 9))
            }
            0x08 | 0x09 | 0x0B => {
                let count = self.u32(off)? as usize;
                off += 4;
                if count > self.d.len() {
                    return bad("keyed dict: implausible element count");
                }
                if vtype == 0x08 {
                    let mut m: Vec<(String, Kd)> = Vec::new();
                    for _ in 0..count {
                        let (k, o) = self.qstring(off)?;
                        let (v, o) = self.qvariant(o, depth + 1)?;
                        off = o;
                        let k = k.unwrap_or_default();
                        if let Some(slot) = m.iter_mut().find(|(key, _)| *key == k) {
                            slot.1 = v;
                        } else {
                            m.push((k, v));
                        }
                    }
                    return Ok((Kd::Map(m), off));
                }
                if vtype == 0x0B {
                    let mut items = Vec::new();
                    for _ in 0..count {
                        let (s, o) = self.qstring(off)?;
                        off = o;
                        items.push(s);
                    }
                    return Ok((Kd::StrList(items), off));
                }
                let mut items = Vec::new();
                for _ in 0..count {
                    let (v, o) = self.qvariant(off, depth + 1)?;
                    off = o;
                    items.push(v);
                }
                Ok((Kd::List(items), off))
            }
            other => bad(format!("keyed dict: unknown value type 0x{other:x}")),
        }
    }
}

/// One stored entry: key, type, null flag, value.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Key.
    pub key: String,
    /// QVariant type.
    pub vtype: u32,
    /// Null flag byte.
    pub null: u8,
    /// Value.
    pub value: Kd,
}

/// `keyed_entries`: strict decode in stored order; `header` is the required header word.
pub fn keyed_entries(data: &[u8], header: Option<u32>) -> BResult<Vec<Entry>> {
    if data.len() < 8 {
        return bad("keyed dict too short");
    }
    let r = R { d: data };
    let found = r.u32(0)?;
    let count = r.u32(4)? as usize;
    if let Some(h) = header
        && found != h
    {
        return bad(format!("keyed dict header {found}, not {h}"));
    }
    if count > data.len() {
        return bad("keyed dict: implausible entry count");
    }
    let mut off = 8;
    let mut out = Vec::new();
    for _ in 0..count {
        let (k, o) = r.qstring(off)?;
        let vtype = r.u32(o)?;
        let null = *r.take(o + 4, 1)?.first().unwrap_or(&0);
        let (v, o) = r.qvariant(o, 0)?;
        off = o;
        out.push(Entry { key: k.unwrap_or_default(), vtype, null, value: v });
    }
    if off != data.len() {
        return bad("keyed dict has trailing bytes");
    }
    Ok(out)
}

/// An ordered keyed dict (later duplicate keys win, keeping the first position).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeyedDict(pub Vec<(String, Kd)>);

impl KeyedDict {
    /// A value by key.
    pub fn get(&self, key: &str) -> Option<&Kd> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Values in order.
    pub fn values(&self) -> impl Iterator<Item = &Kd> {
        self.0.iter().map(|(_, v)| v)
    }
}

/// `keyed_dict`.
pub fn keyed_dict(data: &[u8]) -> BResult<KeyedDict> {
    let mut out: Vec<(String, Kd)> = Vec::new();
    for e in keyed_entries(data, None)? {
        if let Some(slot) = out.iter_mut().find(|(k, _)| *k == e.key) {
            slot.1 = e.value;
        } else {
            out.push((e.key, e.value));
        }
    }
    Ok(KeyedDict(out))
}

/// `is_keyed_dict`.
pub fn is_keyed_dict(data: &[u8]) -> bool {
    data.len() >= 8 && data[..4] == [0, 0, 0, 1]
}

/// A protobuf field value.
#[derive(Debug, Clone, PartialEq)]
pub enum Pb {
    /// Varint.
    Int(u64),
    /// Fixed or length-delimited bytes.
    Bytes(Vec<u8>),
}

impl Pb {
    /// Bytes, if length-delimited or fixed.
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Pb::Bytes(b) => Some(b),
            Pb::Int(_) => None,
        }
    }

    /// Integer, if a varint.
    pub fn int(&self) -> Option<u64> {
        match self {
            Pb::Int(i) => Some(*i),
            Pb::Bytes(_) => None,
        }
    }
}

/// A decoded field.
pub type Field = (u64, u8, Pb);

fn varint(d: &[u8], mut off: usize) -> BResult<(u64, usize)> {
    let mut result: u64 = 0;
    let mut shift = 0u32;
    loop {
        let Some(&byte) = d.get(off) else { return bad("protobuf: truncated varint") };
        off += 1;
        if shift < 64 {
            result |= ((byte & 0x7f) as u64) << shift;
        }
        if byte & 0x80 == 0 {
            return Ok((result, off));
        }
        shift += 7;
        if shift > 63 {
            return bad("protobuf: varint too long");
        }
    }
}

/// Wire-level protobuf.
pub fn protobuf(d: &[u8]) -> BResult<Vec<Field>> {
    let mut fields = Vec::new();
    let mut off = 0;
    while off < d.len() {
        let (key, o) = varint(d, off)?;
        off = o;
        let (number, wire) = (key >> 3, (key & 7) as u8);
        if number == 0 {
            return bad("protobuf: field number 0");
        }
        let value = match wire {
            0 => {
                let (v, o) = varint(d, off)?;
                off = o;
                Pb::Int(v)
            }
            1 | 5 => {
                let w = if wire == 1 { 8 } else { 4 };
                if off + w > d.len() {
                    return bad("protobuf: truncated fixed field");
                }
                let v = d[off..off + w].to_vec();
                off += w;
                Pb::Bytes(v)
            }
            2 => {
                let (len, o) = varint(d, off)?;
                off = o;
                if len > (d.len() - off) as u64 {
                    return bad("protobuf: field runs past the end");
                }
                let v = d[off..off + len as usize].to_vec();
                off += len as usize;
                Pb::Bytes(v)
            }
            _ => return bad(format!("protobuf: unsupported wire type {wire}")),
        };
        fields.push((number, wire, value));
        if fields.len() > MAX_PROTOBUF_FIELDS {
            return bad("protobuf: too many fields");
        }
    }
    Ok(fields)
}

/// `pb_all`.
pub fn pb_all(fields: &[Field], number: u64, wire: Option<u8>) -> Vec<&Pb> {
    fields.iter().filter(|(n, w, _)| *n == number && wire.is_none_or(|x| x == *w)).map(|(_, _, v)| v).collect()
}

/// `pb_first`.
pub fn pb_first(fields: &[Field], number: u64, wire: Option<u8>) -> Option<&Pb> {
    fields.iter().find(|(n, w, _)| *n == number && wire.is_none_or(|x| x == *w)).map(|(_, _, v)| v)
}

/// `pb_double`.
pub fn pb_double(v: Option<&Pb>) -> Option<f64> {
    match v {
        Some(Pb::Bytes(b)) if b.len() == 8 => Some(f64::from_le_bytes(b[..].try_into().expect("8"))),
        _ => None,
    }
}

/// A 32-bit float field.
pub fn pb_float(v: Option<&Pb>) -> Option<f64> {
    match v {
        Some(Pb::Bytes(b)) if b.len() == 4 => {
            Some(f64::from(f32::from_le_bytes(b[..].try_into().expect("4")))).filter(|v| v.is_finite())
        }
        _ => None,
    }
}

/// `pb_text`: printable UTF-8 or `None`.
pub fn pb_text(v: Option<&Pb>) -> Option<String> {
    let Some(Pb::Bytes(b)) = v else { return None };
    let s = std::str::from_utf8(b).ok()?;
    if s.chars().all(py_printable) { Some(s.to_string()) } else { None }
}

/// Python's `str.isprintable` for one character (approximated for the categories met).
pub fn py_printable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    if c.is_control() || c.is_whitespace() {
        return false;
    }
    let u = c as u32;
    !matches!(u, 0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0xE000..=0xF8FF | 0xF0000..=0x10FFFF)
}

/// `unwrap`: the protobuf inside a message envelope, decompressing within the budget.
pub fn unwrap(data: &[u8], budget: &mut Budget, max_output: usize) -> BResult<Vec<u8>> {
    let mut payload: Option<&[u8]> = None;
    let mut compressed = false;
    if data.len() >= 9 {
        let length = u32::from_be_bytes(data[4..8].try_into().expect("4"));
        if length as usize == data.len() - 8 {
            if data[8] == 0x81 && data.get(9..13) == Some(&zstd::MAGIC[..]) {
                payload = Some(&data[9..]);
                compressed = true;
            } else if data[8] == 0x80 {
                payload = Some(&data[9..]);
            } else {
                payload = Some(&data[8..]);
            }
        }
    }
    if payload.is_none() && data.first() == Some(&0x81) && data.get(1..5) == Some(&zstd::MAGIC[..]) {
        payload = Some(&data[1..]);
        compressed = true;
    } else if payload.is_none() && data.first() == Some(&0x80) {
        payload = Some(&data[1..]);
    }
    let Some(payload) = payload else { return bad("not a Resolve message envelope") };
    if !compressed {
        return Ok(payload.to_vec());
    }
    let limit = max_output.min(budget.limit.saturating_sub(budget.used));
    match zstd::decompress(payload, limit) {
        Ok(out) => {
            budget.charge(out.len())?;
            Ok(out)
        }
        Err(e) => {
            if budget.used + limit >= budget.limit {
                budget.refused += 1;
            }
            bad(e.0)
        }
    }
}

/// Qt's `qCompress`: the size as a big-endian u32, then a zlib stream; within the budget.
pub fn qcompressed(data: &[u8], budget: &mut Budget, max_output: usize) -> BResult<Vec<u8>> {
    use std::io::Read;
    let Some(stream) = data.get(4..) else { return bad("compressed data is truncated") };
    let limit = max_output.min(budget.limit.saturating_sub(budget.used));
    let mut out = Vec::new();
    let read = flate2::read::ZlibDecoder::new(stream).take(limit as u64 + 1).read_to_end(&mut out);
    // (Of data that is too much, too: it took the time.)
    budget.charge(out.len().min(limit))?;
    if out.len() > limit {
        return bad("compressed data holds more than Splice reads");
    }
    match read {
        Ok(_) => Ok(out),
        Err(_) => bad("compressed data is damaged"),
    }
}

/// `envelope_header`.
pub fn envelope_header(data: &[u8]) -> Option<&[u8]> {
    if data.len() >= 8 {
        let length = u32::from_be_bytes(data[4..8].try_into().expect("4"));
        if length as usize == data.len() - 8 {
            return Some(&data[8..]);
        }
    }
    None
}

/// `frame_rate`.
pub fn frame_rate(data: &[u8]) -> BResult<f64> {
    if data.len() != 16 {
        return bad("frame rate value is not 16 bytes");
    }
    let fps = f64::from_le_bytes(data[..8].try_into().expect("8"));
    if !fps.is_finite() || fps <= 0.0 || fps > 1000.0 {
        return bad("frame rate value is implausible");
    }
    Ok(fps)
}

/// `resolution`.
pub fn resolution(data: &[u8]) -> BResult<(u32, u32)> {
    if data.len() != 16 {
        return bad("resolution value is not 16 bytes");
    }
    let w = |i: usize| u32::from_be_bytes(data[i..i + 4].try_into().expect("4"));
    let (pw, width, ph, height) = (w(0), w(4), w(8), w(12));
    if pw != 0 || ph != 0 || !(1..=32768).contains(&width) || !(1..=32768).contains(&height) {
        return bad("resolution value is implausible");
    }
    Ok((width, height))
}

/// `extents`.
pub fn extents(data: &[u8]) -> BResult<(f64, f64)> {
    if data.len() != 16 {
        return bad("extents value is not 16 bytes");
    }
    let s = f64::from_le_bytes(data[..8].try_into().expect("8"));
    let d = f64::from_le_bytes(data[8..].try_into().expect("8"));
    if !s.is_finite() || !d.is_finite() {
        return bad("extents value is not finite");
    }
    Ok((s, d))
}

/// A clip's retime map.
#[derive(Debug, Clone)]
pub enum Timemap {
    /// 1x.
    Identity,
    /// Retimed, with its speed when known.
    Retimed(Option<f64>, KeyedDict),
}

/// `timemap`.
pub fn timemap(data: &[u8]) -> BResult<Timemap> {
    if is_keyed_dict(data) {
        let kd = keyed_dict(data)?;
        if kd.get("DbType").and_then(Kd::as_str) != Some("Sm2TimeMap") {
            return bad("retime map has an unexpected type");
        }
        let mut speed = None;
        if let (Some(record), Some(source)) =
            (kd.get("XMax").and_then(Kd::as_float), kd.get("LastValidYOffset").and_then(Kd::as_float))
        {
            if !record.is_finite() || !source.is_finite() {
                return bad("retime map is not finite");
            }
            if record > 0.0 {
                speed = Some(source / record);
            }
        }
        return Ok(Timemap::Retimed(speed, kd));
    }
    if data.len() < 9 || !(data.len() - 1).is_multiple_of(8) {
        return bad("retime map has an unexpected length");
    }
    Ok(Timemap::Identity)
}

/// One marker read from a lockable blob.
#[derive(Debug, Clone, PartialEq)]
pub struct Marker {
    /// Frame.
    pub frame: u64,
    /// Note.
    pub note: String,
    /// Name.
    pub name: String,
    /// Duration in frames.
    pub duration: Option<i64>,
    /// Colour name.
    pub color: Option<&'static str>,
}

/// Resolve marker colours by flag.
pub const MARKER_COLORS: [(u64, &str); 16] = [
    (2, "Blue"),
    (4, "Cyan"),
    (8, "Green"),
    (16, "Yellow"),
    (32, "Red"),
    (64, "Pink"),
    (128, "Purple"),
    (512, "Fuchsia"),
    (1024, "Rose"),
    (2048, "Lavender"),
    (4096, "Sky"),
    (8192, "Mint"),
    (16384, "Lemon"),
    (32768, "Sand"),
    (65536, "Cocoa"),
    (131072, "Cream"),
];

/// `markers`.
pub fn markers(payload: &[u8], limit: usize) -> BResult<Vec<Marker>> {
    let mut out = Vec::new();
    for (number, _, holder) in protobuf(payload)? {
        let (2, Some(holder)) = (number, holder.bytes()) else { return bad("marker list has an unexpected field") };
        for (entry_number, _, entry) in protobuf(holder)? {
            let (1 | 2, Some(entry)) = (entry_number, entry.bytes()) else {
                return bad("marker list has an unexpected entry");
            };
            let parts = protobuf(entry)?;
            let mut frame = pb_first(&parts, 1, Some(0)).and_then(Pb::int);
            if frame.is_none()
                && let Some(nested) = pb_first(&parts, 1, Some(2)).and_then(Pb::bytes)
            {
                frame = pb_first(&protobuf(nested)?, 1, Some(0)).and_then(Pb::int);
            }
            let body = pb_first(&parts, 2, Some(2)).and_then(Pb::bytes);
            let (Some(frame), Some(body)) = (frame, body) else { return bad("marker without a frame or body") };
            let Some(inner) = envelope_header(body) else { return bad("marker body without its header") };
            let inner_fields = protobuf(inner)?;
            let detail = pb_first(&inner_fields, 1, Some(2)).and_then(Pb::bytes).unwrap_or(&[]).to_vec();
            let fields = protobuf(&detail)?;
            let color = pb_first(&fields, 1, Some(0)).and_then(Pb::int);
            let mut texts: Vec<String> = pb_all(&fields, 3, Some(2))
                .into_iter()
                .filter_map(Pb::bytes)
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .collect();
            texts.extend(["".to_string(), "".to_string(), "".to_string()]);
            let duration = parse_int(Some(&texts[1]));
            out.push(Marker {
                frame,
                note: texts[0].clone(),
                name: texts[2].clone(),
                duration: duration.filter(|&d| d >= 0),
                color: color.and_then(|c| MARKER_COLORS.iter().find(|(k, _)| *k == c).map(|(_, v)| *v)),
            });
            if out.len() > limit {
                return bad("too many markers");
            }
        }
    }
    Ok(out)
}
