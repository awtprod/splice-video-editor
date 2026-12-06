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
