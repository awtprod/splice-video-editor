//! `FormattedTextData` payloads (caption and title text): the FlatBuffer walk py-premiere uses
//! (`models/caption.py`), bounds-checked so a hostile payload is a refusal, not a crash.

use std::collections::BTreeSet;

use crate::{Error, Result};

const FB_START: usize = 12;
/// The `0x11223344` magic of a styled-text payload.
pub const TEXT_MAGIC: [u8; 4] = [0x44, 0x33, 0x22, 0x11];

fn bad(size: usize, at: i64, len: usize) -> Error {
    Error::invalid(format!("malformed caption payload: cannot read {size} bytes at {at} of {len}"))
}

fn u32_at(p: &[u8], at: i64) -> Result<u32> {
    if at < 0 || at as usize + 4 > p.len() {
        return Err(bad(4, at, p.len()));
    }
    let a = at as usize;
    Ok(u32::from_le_bytes([p[a], p[a + 1], p[a + 2], p[a + 3]]))
}

fn i32_at(p: &[u8], at: i64) -> Result<i32> {
    Ok(u32_at(p, at)? as i32)
}

fn u16_at(p: &[u8], at: i64) -> Result<u16> {
    if at < 0 || at as usize + 2 > p.len() {
        return Err(bad(2, at, p.len()));
    }
    let a = at as usize;
    Ok(u16::from_le_bytes([p[a], p[a + 1]]))
}

fn f32_at(p: &[u8], at: i64) -> Result<f32> {
    Ok(f32::from_bits(u32_at(p, at)?))
}

/// Printable text plus line breaks and tabs (`is_payload_text`).
pub fn is_payload_text(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| py_printable(c) || matches!(c, '\n' | '\r' | '\t'))
}

/// An approximation of Python's `str.isprintable` (control, format, separator and unassigned
/// characters are not printable; the ASCII space is).
fn py_printable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    if c.is_control() || c.is_whitespace() {
        return false;
    }
    let u = c as u32;
    // Format characters (Cf) and private-use/surrogate-adjacent ranges commonly met.
    !matches!(u, 0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0xE000..=0xF8FF | 0xF0000..=0x10FFFF)
}

/// The vtable of a table at `position`, or `None` when it cannot be one.
pub fn valid_vtable(p: &[u8], position: i64) -> Result<Option<i64>> {
    if position < 0 || position % 4 != 0 || position as usize + 4 > p.len() {
        return Ok(None);
    }
    let soffset = i32_at(p, position)? as i64;
    let vtable = position - soffset;
    if vtable < 0 || vtable % 2 != 0 || vtable as usize + 4 > p.len() {
        return Ok(None);
    }
    let len = u16_at(p, vtable)? as i64;
    if len < 4 || len % 2 != 0 || (vtable + len) as usize > p.len() {
        return Ok(None);
    }
    Ok(Some(vtable))
}

fn last_string_at(p: &[u8], position: i64) -> Result<Option<String>> {
    if position < 0 || position as usize + 4 > p.len() {
        return Ok(None);
    }
    let length = u32_at(p, position)? as usize;
    let end = position as usize + 4 + length;
    if length == 0 || end >= p.len() || p[end] != 0 {
        return Ok(None);
    }
    match std::str::from_utf8(&p[position as usize + 4..end]) {
        Ok(t) if is_payload_text(t) => Ok(Some(t.to_string())),
        _ => Ok(None),
    }
}

/// Every offset word: `(position, is_u32, target)`.
pub fn collect_offset_words(p: &[u8]) -> Result<Vec<(i64, bool, i64)>> {
    let root = FB_START as i64 + u32_at(p, FB_START as i64)? as i64;
    let mut words = vec![(FB_START as i64, true, root)];
    let mut seen = BTreeSet::new();
    let mut vtables = BTreeSet::new();
    let mut stack = vec![root];
    let mut budget = 100_000usize;
    while let Some(position) = stack.pop() {
        budget = budget.checked_sub(1).ok_or_else(|| Error::invalid("malformed caption payload: too many tables"))?;
        if !seen.insert(position) {
            continue;
        }
        let Some(vtable) = valid_vtable(p, position)? else { continue };
        words.push((position, false, vtable));
        vtables.insert(vtable);
        let vlen = u16_at(p, vtable)? as i64;
        let object_size = u16_at(p, vtable + 2)? as i64;
        let mut slots = Vec::new();
        for index in 0..(vlen - 4) / 2 {
            let rel = u16_at(p, vtable + 4 + index * 2)? as i64;
            if rel != 0 {
                slots.push(rel);
            }
        }
        let mut edges: Vec<i64> = slots.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
        edges.push(object_size);
        let width = |rel: i64| -> i64 {
            match edges.iter().position(|&e| e == rel) {
                Some(i) if i + 1 < edges.len() => edges[i + 1] - rel,
                _ => 0,
            }
        };
        let mut children = Vec::new();
        for &rel in &slots {
            if width(rel) < 4 {
                continue;
            }
            let field = position + rel;
            if field as usize + 4 > p.len() {
                continue;
            }
            let value = u32_at(p, field)? as i64;
            if !(0 < value && value <= p.len() as i64 - field - 4) {
                continue;
            }
            let target = field + value;
            if last_string_at(p, target)?.is_some() {
                words.push((field, true, target));
            } else if valid_vtable(p, target)?.is_some() {
                words.push((field, true, target));
                children.push(target);
            } else {
                let count = u32_at(p, target)? as i64;
                if !(0 < count && count <= 64) || (target + 4 + count * 4) as usize > p.len() {
                    continue;
                }
                words.push((field, true, target));
                for item in 0..count {
                    let slot = target + 4 + item * 4;
                    let offset = u32_at(p, slot)? as i64;
                    let item_target = slot + offset;
                    if !(0 < offset && offset < p.len() as i64 - slot) {
                        continue;
                    }
                    if last_string_at(p, item_target)?.is_some() {
                        words.push((slot, true, item_target));
                    } else if valid_vtable(p, item_target)?.is_some() {
                        words.push((slot, true, item_target));
                        children.push(item_target);
                    }
                }
            }
        }
        // Depth-first in slot order, as the recursive walk visits them.
        for c in children.into_iter().rev() {
            stack.push(c);
        }
    }
    let known: BTreeSet<i64> = words.iter().map(|w| w.0).collect();
    let mut position = FB_START as i64;
    while position < p.len() as i64 - 4 {
        if !known.contains(&position) {
            let value = i32_at(p, position)? as i64;
            if value < 0 && vtables.contains(&(position - value)) {
                words.push((position, false, position - value));
            }
        }
        position += 4;
    }
    Ok(words)
}

fn last_string_span(p: &[u8]) -> Result<Option<(i64, usize)>> {
    if p.len() < FB_START + 4 {
        return Ok(None);
    }
    let targets: BTreeSet<i64> = collect_offset_words(p)?.into_iter().filter(|w| w.1).map(|w| w.2).collect();
    let mut found = None;
    for offset in targets {
        if let Some(text) = last_string_at(p, offset)? {
            found = Some((offset, text.len()));
        }
    }
    Ok(found)
}

/// The caption text of a payload (its last string), or empty.
pub fn decode_caption_text(p: &[u8]) -> String {
    match last_string_span(p) {
        Ok(Some((offset, len))) => {
            String::from_utf8_lossy(&p[offset as usize + 4..offset as usize + 4 + len]).into_owned()
        }
        _ => String::new(),
    }
}

/// The document table.
pub fn document_table(p: &[u8]) -> Result<i64> {
    let root = FB_START as i64 + u32_at(p, FB_START as i64)? as i64;
    let Some(vtable) = valid_vtable(p, root)? else { return Err(Error::invalid("payload has no root table")) };
    let field = root + u16_at(p, vtable + 4)? as i64;
    Ok(field + u32_at(p, field)? as i64)
}

/// The position of a table's slot, if present.
pub fn field_offset(p: &[u8], table: i64, slot: i64) -> Result<Option<i64>> {
    let Some(vtable) = valid_vtable(p, table)? else { return Ok(None) };
    let vlen = u16_at(p, vtable)? as i64;
    if slot >= (vlen - 4) / 2 {
        return Ok(None);
    }
    let rel = u16_at(p, vtable + 4 + slot * 2)? as i64;
    Ok(if rel != 0 { Some(table + rel) } else { None })
}

/// The first run's style table.
pub fn style_table(p: &[u8]) -> Result<Option<i64>> {
    let document = document_table(p)?;
    let Some(field) = field_offset(p, document, 0)? else { return Ok(None) };
    let vector = field + u32_at(p, field)? as i64;
    let count = u32_at(p, vector)?;
    if count == 0 {
        return Ok(None);
    }
    let run = vector + 4 + u32_at(p, vector + 4)? as i64;
    let Some(style_field) = field_offset(p, run, 1)? else { return Ok(None) };
    Ok(Some(style_field + u32_at(p, style_field)? as i64))
}

fn read_float(p: &[u8], table: Option<i64>, slot: i64) -> Result<Option<f64>> {
    let Some(table) = table else { return Ok(None) };
    let Some(field) = field_offset(p, table, slot)? else { return Ok(None) };
    if field as usize + 4 > p.len() {
        return Ok(None);
    }
    Ok(Some(f32_at(p, field)? as f64))
}

fn read_rgb(p: &[u8], table: Option<i64>, slot: i64) -> Result<Option<[u8; 3]>> {
    let Some(table) = table else { return Ok(None) };
    let Some(field) = field_offset(p, table, slot)? else { return Ok(None) };
    if field as usize + 4 > p.len() {
        return Ok(None);
    }
    let nested = field + u32_at(p, field)? as i64;
    let mut out = [0u8; 3];
    for (ch, slot_out) in out.iter_mut().enumerate() {
        let Some(pos) = field_offset(p, nested, ch as i64)? else { return Ok(None) };
        if pos < 0 || pos as usize >= p.len() {
            return Ok(None);
        }
        *slot_out = p[pos as usize];
    }
    Ok(Some(out))
}

/// A float slot of the first run's style.
pub fn read_style_float(p: &[u8], slot: i64) -> Result<Option<f64>> {
    read_float(p, style_table(p)?, slot)
}

/// A colour slot of the first run's style.
pub fn read_style_color(p: &[u8], slot: i64) -> Result<Option<[u8; 3]>> {
    read_rgb(p, style_table(p)?, slot)
}

/// The font family string.
pub fn read_font_family(p: &[u8]) -> Result<String> {
    let (offset, length) = font_string_span(p)?;
    let end = offset as usize + 4 + length;
    if end > p.len() {
        return Err(bad(length, offset, p.len()));
    }
    String::from_utf8(p[offset as usize + 4..end].to_vec())
        .map_err(|_| Error::invalid("caption font name is not UTF-8"))
}

fn font_string_span(p: &[u8]) -> Result<(i64, usize)> {
    let document = document_table(p)?;
    let Some(vtable) = valid_vtable(p, document)? else { return Err(Error::invalid("payload has no document table")) };
    let rel = u16_at(p, vtable + 4 + 2)? as i64;
    if rel == 0 {
        return Err(Error::invalid("payload carries no font name"));
    }
    let field = document + rel;
    let vector = field + u32_at(p, field)? as i64;
    let count = u32_at(p, vector)?;
    if count == 0 {
        return Err(Error::invalid("malformed caption payload: font name vector is empty"));
    }
    if count != 1 {
        return Err(Error::invalid(format!("payload carries {count} font names; only one is supported")));
    }
    let slot = vector + 4;
    let string = slot + u32_at(p, slot)? as i64;
    let length = u32_at(p, string)? as usize;
    Ok((string, length))
}

/// Effective caption font size (run override, else 100).
pub fn read_font_size(p: &[u8]) -> Result<f64> {
    Ok(read_style_float(p, 1)?.unwrap_or(100.0))
}

/// Title alignment (premiere_effects `_title_alignment`): document slot 4.
pub fn title_alignment(p: &[u8]) -> Result<Option<&'static str>> {
    const ALIGN: [&str; 3] = ["left", "right", "center"];
    let field = field_offset(p, document_table(p)?, 4)?;
    let value = match field {
        None => 0,
        Some(f) => u32_at(p, f)? as usize,
    };
    Ok(ALIGN.get(value).copied())
}

/// Number of text runs (`_text_run_count`).
pub fn text_run_count(p: &[u8]) -> Result<u32> {
    let document = document_table(p)?;
    let Some(field) = field_offset(p, document, 0)? else { return Ok(0) };
    let vector = field + u32_at(p, field)? as i64;
    u32_at(p, vector)
}

// ------------------------------------------------------------------------- writing

fn put_u32(b: &mut [u8], at: i64, v: u32) -> Result<()> {
    let a = usize::try_from(at).map_err(|_| bad(4, at, b.len()))?;
    b.get_mut(a..a + 4).ok_or_else(|| bad(4, at, 0))?.copy_from_slice(&v.to_le_bytes());
    Ok(())
}

/// `_splice_bytes`: replace `payload[start..end]`, re-deriving every stored offset.
pub fn splice_bytes(p: &[u8], start: i64, end: i64, replacement: &[u8]) -> Result<Vec<u8>> {
    let delta = replacement.len() as i64 - (end - start);
    let shifted = |x: i64| if x >= end { x + delta } else { x };
    let words = collect_offset_words(p)?;
    let (s, e) = (start as usize, end as usize);
    if s > e || e > p.len() {
        return Err(bad(e - s, start, p.len()));
    }
    let mut buf = Vec::with_capacity(p.len() + replacement.len());
    buf.extend_from_slice(&p[..s]);
    buf.extend_from_slice(replacement);
    buf.extend_from_slice(&p[e..]);
    if buf.len() < 8 {
        return Err(Error::invalid("malformed caption payload"));
    }
    let prefix = u64::from_le_bytes(buf[..8].try_into().expect("8")) as i64 + delta;
    buf[..8].copy_from_slice(&(prefix as u64).to_le_bytes());
    for (position, is_u32, target) in words {
        let (sp, st) = (shifted(position), shifted(target));
        let value = if is_u32 { (st - sp) as u32 } else { (sp - st) as i32 as u32 };
        put_u32(&mut buf, sp, value)?;
    }
    Ok(buf)
}

/// `_splice_string`.
pub fn splice_string(p: &[u8], offset: i64, length: usize, text: &str) -> Result<Vec<u8>> {
    let span_end = offset + 4 + (length as i64 + 4) / 4 * 4;
    let encoded = text.as_bytes();
    let padded = (encoded.len() + 4) / 4 * 4;
    let mut rep = (encoded.len() as u32).to_le_bytes().to_vec();
    rep.extend_from_slice(encoded);
    rep.resize(4 + padded, 0);
    splice_bytes(p, offset, span_end, &rep)
}

/// `replace_payload_text`.
pub fn replace_payload_text(p: &[u8], text: &str) -> Result<Vec<u8>> {
    if text.is_empty() {
        return Err(Error::invalid("caption text cannot be empty"));
    }
    let (offset, length) = last_string_span(p)?.ok_or_else(|| Error::invalid("payload holds no caption text"))?;
    splice_string(p, offset, length, text)
}

/// `write_font_family`.
pub fn write_font_family(p: &[u8], name: &str) -> Result<Vec<u8>> {
    if name.is_empty() {
        return Err(Error::invalid("font family cannot be empty"));
    }
    let (offset, length) = font_string_span(p)?;
    splice_string(p, offset, length, name)
}

/// `_add_table_field`: give `table` a field it lacks.
pub fn add_table_field(p: &[u8], table: i64, slot: i64, data: &[u8]) -> Result<Vec<u8>> {
    let vtable = valid_vtable(p, table)?.ok_or_else(|| Error::invalid("not a table"))?;
    let vlen = u16_at(p, vtable)? as i64;
    let object_size = u16_at(p, vtable + 2)? as i64;
    let count = (vlen - 4) / 2;
    let mut entries: Vec<i64> =
        (0..count).map(|i| u16_at(p, vtable + 4 + i * 2).map(|v| v as i64)).collect::<Result<_>>()?;
    while (entries.len() as i64) < slot + 1 {
        entries.push(0);
    }
    if entries[slot as usize] != 0 {
        return Err(Error::invalid("table already carries that field"));
    }
    let align = data.len() as i64;
    let field_relative = (object_size + align - 1) / align * align;
    entries[slot as usize] = field_relative;
    let padding = field_relative - object_size;
    let inserted = padding + data.len() as i64;
    let mut block = vec![0u8; padding as usize];
    block.extend_from_slice(data);
    block.resize(block.len() + (-inserted).rem_euclid(4) as usize, 0);
    let grown = splice_bytes(p, table + object_size, table + object_size, &block)?;
    let mut new_vtable = Vec::new();
    new_vtable.extend(((4 + 2 * entries.len()) as u16).to_le_bytes());
    new_vtable.extend(((field_relative + data.len() as i64) as u16).to_le_bytes());
    for e in &entries {
        new_vtable.extend((*e as u16).to_le_bytes());
    }
    let lead = (-(new_vtable.len() as i64)).rem_euclid(4) as usize;
    let mut vblock = vec![0u8; lead];
    vblock.extend_from_slice(&new_vtable);
    let mut result = splice_bytes(&grown, table, table, &vblock)?;
    let moved = table + vblock.len() as i64;
    put_u32(&mut result, moved, new_vtable.len() as u32)?;
    Ok(result)
}

/// `_write_title_alignment` (premiere_effects): document slot 4, left/right/center = 0/1/2.
pub fn write_title_alignment(p: &[u8], align: &str) -> Result<Vec<u8>> {
    const ALIGN: [&str; 3] = ["left", "right", "center"];
    let Some(index) = ALIGN.iter().position(|a| *a == align) else {
        return Err(Error::invalid("Choose Left, Center, or Right title alignment."));
    };
    if title_alignment(p)? == Some(align) {
        return Ok(p.to_vec());
    }
    let document = document_table(p)?;
    match field_offset(p, document, 4)? {
        None => add_table_field(p, document, 4, &(index as u32).to_le_bytes()),
        Some(f) => {
            let mut out = p.to_vec();
            put_u32(&mut out, f, index as u32)?;
            Ok(out)
        }
    }
}

/// SHA-1 (for name-based UUIDs).
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend(bits.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().expect("4"));
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn uuid_text(b: &[u8]) -> String {
    let x: String = b[..16].iter().map(|v| format!("{v:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &x[..8], &x[8..12], &x[12..16], &x[16..20], &x[20..32])
}

/// Python's `uuid.uuid5(namespace, name)`.
pub fn uuid5(namespace: &str, name: &str) -> String {
    let ns: Vec<u8> =
        (0..16).map(|i| u8::from_str_radix(&namespace.replace('-', "")[i * 2..i * 2 + 2], 16).unwrap_or(0)).collect();
    let mut input = ns;
    input.extend_from_slice(name.as_bytes());
    let mut d = sha1(&input);
    d[6] = (d[6] & 0x0f) | 0x50;
    d[8] = (d[8] & 0x3f) | 0x80;
    uuid_text(&d)
}

/// The content-derived `BinaryHash` a rewritten payload is stored under (`write_payload_element`).
pub fn payload_hash(payload: &[u8]) -> String {
    let hex: String = payload.iter().map(|b| format!("{b:02x}")).collect();
    uuid5("6f0f2f24-2d8e-5a3a-9a0f-0f4a2f0d9c11", &hex)
}

#[cfg(test)]
mod write_tests {
    use super::*;

    #[test]
    fn sha1_and_uuid5_match_python() {
        // uuid.uuid5(uuid.NAMESPACE_DNS, 'python.org') == 886313e1-3b8a-5372-9b90-0c9aee199e5d
        assert_eq!(uuid5("6ba7b810-9dad-11d1-80b4-00c04fd430c8", "python.org"), "886313e1-3b8a-5372-9b90-0c9aee199e5d");
    }
}

/// `write_style_float`: set a float slot of the first run's style table.
pub fn write_style_float(p: &[u8], slot: i64, value: f64) -> Result<Vec<u8>> {
    let table = style_table(p)?.ok_or_else(|| Error::invalid("payload has no run style table"))?;
    if value.abs() > f32::MAX as f64 {
        return Err(Error::invalid(format!("value out of float32 range: {value}")));
    }
    let bytes = (value as f32).to_le_bytes();
    match field_offset(p, table, slot)? {
        None => add_table_field(p, table, slot, &bytes),
        Some(f) => {
            let mut out = p.to_vec();
            let a = usize::try_from(f).map_err(|_| bad(4, f, p.len()))?;
            out.get_mut(a..a + 4).ok_or_else(|| bad(4, f, p.len()))?.copy_from_slice(&bytes);
            Ok(out)
        }
    }
}

/// `_write_table_flag` on the first run's style table: a group's enable flag.
pub fn write_style_flag(p: &[u8], slot: i64) -> Result<Vec<u8>> {
    let table = style_table(p)?.ok_or_else(|| Error::invalid("payload has no such table"))?;
    match field_offset(p, table, slot)? {
        None => add_table_field(p, table, slot, &[1]),
        Some(f) => {
            let mut out = p.to_vec();
            *out.get_mut(f as usize).ok_or_else(|| bad(1, f, p.len()))? = 1;
            Ok(out)
        }
    }
}

#[cfg(test)]
mod payload_edit_tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn edits_match_py_premiere_byte_for_byte() {
        use base64::Engine;
        let template = base64::engine::general_purpose::STANDARD
            .decode(include_str!("text_template.b64").split_whitespace().collect::<String>())
            .unwrap();
        let a = replace_payload_text(&template, "Test title").unwrap();
        assert_eq!(
            a,
            hex(
                "4801000000000000443322110c000000000006000a000400060000006400000000005e00180010000c0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000016000000000000000000000000000000000000000000000000000000080000000000170007005e00000000000001100000001c00000034000000000001004cffffff50ffffff54ffffff58ffffff01000000040000000d0000004c7563696461436f6e736f6c65000000010000000c00000008000c000400080008000000080000004c0000000a00000054657374207469746c6500000000360018000000140000000000000000001000000000000000000000000000000000000000000000000000000000000c0000000800040036000000020000001000000010000000000080406566e63ff4fffffff8fffffffcffffff0400040004000000"
            )
        );
        let b = write_font_family(&a, "DM Sans").unwrap();
        assert_eq!(
            b,
            hex(
                "4001000000000000443322110c000000000006000a000400060000006400000000005e00180010000c0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000016000000000000000000000000000000000000000000000000000000080000000000170007005e00000000000001100000001c0000002c0000000000010054ffffff58ffffff5cffffff60ffffff010000000400000007000000444d2053616e7300010000000c00000008000c000400080008000000080000004c0000000a00000054657374207469746c6500000000360018000000140000000000000000001000000000000000000000000000000000000000000000000000000000000c0000000800040036000000020000001000000010000000000080406566e63ff4fffffff8fffffffcffffff0400040004000000"
            )
        );
        let c = write_title_alignment(&b, "center").unwrap();
        assert_eq!(
            c,
            hex(
                "a401000000000000443322110c000000000006000a00040006000000c400000000005e00180010000c00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000160000000000000000000000000000000000000000000000000000000800000000001700070000005e001c0010000c0000000000180000000000000000000000000000000000000000000000000000000000000000000000000000000000000016000000000000000000000000000000000000000000000000000000080000000000170007005e00000000000001140000002000000030000000000001000200000054ffffff58ffffff5cffffff60ffffff010000000400000007000000444d2053616e7300010000000c00000008000c000400080008000000080000004c0000000a00000054657374207469746c6500000000360018000000140000000000000000001000000000000000000000000000000000000000000000000000000000000c0000000800040036000000020000001000000010000000000080406566e63ff4fffffff8fffffffcffffff0400040004000000"
            )
        );
        assert_eq!(
            write_style_float(&c, 6, 0.0).unwrap(),
            hex(
                "a401000000000000443322110c000000000006000a00040006000000c400000000005e00180010000c00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000160000000000000000000000000000000000000000000000000000000800000000001700070000005e001c0010000c0000000000180000000000000000000000000000000000000000000000000000000000000000000000000000000000000016000000000000000000000000000000000000000000000000000000080000000000170007005e00000000000001140000002000000030000000000001000200000054ffffff58ffffff5cffffff60ffffff010000000400000007000000444d2053616e7300010000000c00000008000c000400080008000000080000004c0000000a00000054657374207469746c6500000000360018000000140000000000000000001000000000000000000000000000000000000000000000000000000000000c0000000800040036000000020000001000000010000000000000006566e63ff4fffffff8fffffffcffffff0400040004000000"
            )
        );
        assert_eq!(decode_caption_text(&c), "Test title");
        assert_eq!(read_font_family(&c).unwrap(), "DM Sans");
    }
}
