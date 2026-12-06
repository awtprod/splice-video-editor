//! Encoders for the values Resolve stores, the inverses of [`super::blobs`]' decoders
//! (`resolve/codec.py`). Every function returns bytes or a [`CodecError`]; nothing is guessed.
//!
//! * keyed dict: `[u32 BE 1][u32 BE count]` then `[key][u32 type][u8 null][value]` entries.
//! * protobuf: canonical encoding of `(number, wire, value)` fields.
//! * message envelope `[u32 BE version][u32 BE length][codec][payload]`: Resolve frames a message
//!   of at most 64 bytes plain (codec 0x80) and a longer one as zstd (0x81, written in raw blocks:
//!   [`super::zstd::raw_frame`]); a 65-byte message was never seen, so that length is refused.

use std::collections::{HashSet, VecDeque};

use super::blobs::{self, Entry, Kd, Pb};
use super::zstd;

pub const KD_BOOL: u32 = 0x01;
pub const KD_INT32: u32 = 0x02;
pub const KD_UINT32: u32 = 0x03;
pub const KD_INT64: u32 = 0x04;
pub const KD_UINT64: u32 = 0x05;
pub const KD_DOUBLE: u32 = 0x06;
pub const KD_CHAR: u32 = 0x07;
pub const KD_STRING: u32 = 0x0A;
pub const KD_BYTES: u32 = 0x0C;
pub const KD_DATE: u32 = 0x10;
pub const KD_FLOAT: u32 = 0x87;
pub const CODEC_PROTOBUF: u8 = 0x80;
pub const CODEC_ZSTD: u8 = 0x81;
pub const PLAIN_MAX: usize = 64;
pub const UNSEEN_LENGTHS: [usize; 1] = [65];
pub const MAX_LAYER_OUTPUT: usize = 1024 * 1024;
pub const MAX_LAYERS: usize = 10;
pub const MAX_WALKED: usize = 4096;

/// A value that cannot be encoded the way Resolve stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecError(pub String);

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Result alias.
pub type CResult<T> = Result<T, CodecError>;

fn bad<T>(m: impl Into<String>) -> CResult<T> {
    Err(CodecError(m.into()))
}

fn int_range(vtype: u32) -> Option<(i128, i128)> {
    match vtype {
        KD_INT32 => Some((i32::MIN as i128, i32::MAX as i128)),
        KD_UINT32 => Some((0, u32::MAX as i128)),
        KD_INT64 => Some((i64::MIN as i128, i64::MAX as i128)),
        KD_UINT64 => Some((0, u64::MAX as i128)),
        _ => None,
    }
}

// --------------------------------------------------------------------------- protobuf

/// One protobuf field: number, wire type, value (an integer for wire 0, bytes otherwise).
pub type PbField = (u64, u8, Pb);

/// A varint.
pub fn varint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (n & 0x7f) as u8;
        n >>= 7;
        out.push(byte | if n != 0 { 0x80 } else { 0 });
        if n == 0 {
            return out;
        }
    }
}

fn key(number: u64, wire: u8) -> CResult<Vec<u8>> {
    if !(1..1 << 29).contains(&number) || ![0, 1, 2, 5].contains(&wire) {
        return bad(format!("bad protobuf key {number}/{wire}"));
    }
    Ok(varint(number << 3 | wire as u64))
}

/// A canonically encoded message from fields in their order.
pub fn pb_encode(fields: &[PbField]) -> CResult<Vec<u8>> {
    let mut out = Vec::new();
    for (number, wire, value) in fields {
        match (wire, value) {
            (0, Pb::Int(v)) => {
                out.extend(key(*number, 0)?);
                out.extend(varint(*v));
            }
            (0, Pb::Bytes(_)) => return bad(format!("protobuf field {number}: a varint needs a number")),
            (2, Pb::Bytes(b)) => {
                out.extend(key(*number, 2)?);
                out.extend(varint(b.len() as u64));
                out.extend_from_slice(b);
            }
            (2, _) => return bad(format!("protobuf field {number}: a length-delimited value needs bytes")),
            (1 | 5, v) => {
                let size = if *wire == 1 { 8 } else { 4 };
                match v {
                    Pb::Bytes(b) if b.len() == size => {
                        out.extend(key(*number, *wire)?);
                        out.extend_from_slice(b);
                    }
                    _ => return bad(format!("protobuf field {number}: wire {wire} needs {size} bytes")),
                }
            }
            _ => return bad(format!("protobuf field {number}: wire type {wire} is not written")),
        }
    }
    Ok(out)
}

/// One message level; a message that does not decode, or does not encode back to its own
/// bytes, is refused (an edit must change only what it means).
pub fn pb_decode(data: &[u8], what: &str) -> CResult<Vec<PbField>> {
    let fields =
        blobs::protobuf(data).map_err(|e| CodecError(format!("{what} is not a protobuf message ({})", e.0)))?;
    if pb_encode(&fields)? != data {
        return bad(format!("{what} is not canonically encoded, so it cannot be edited exactly"));
    }
    Ok(fields)
}

/// The index of the one field `number`.
pub fn pb_get(fields: &[PbField], number: u64, what: &str) -> CResult<usize> {
    let hits: Vec<usize> = fields.iter().enumerate().filter(|(_, f)| f.0 == number).map(|(i, _)| i).collect();
    if hits.len() != 1 {
        return bad(format!("{what}: expected one field {number}, found {}", hits.len()));
    }
    Ok(hits[0])
}

/// The bytes of the one field `number`.
pub fn pb_bytes<'a>(fields: &'a [PbField], number: u64, what: &str) -> CResult<&'a [u8]> {
    let i = pb_get(fields, number, what)?;
    fields[i].2.bytes().ok_or_else(|| CodecError(format!("{what}: field {number} is not bytes")))
}

/// Remove every field `number`; how many were removed.
pub fn pb_remove(fields: &mut Vec<PbField>, number: u64) -> usize {
    let before = fields.len();
    fields.retain(|f| f.0 != number);
    before - fields.len()
}

/// Bytes field value.
pub fn pbb(number: u64, value: Vec<u8>) -> PbField {
    (number, 2, Pb::Bytes(value))
}

/// Varint field value.
pub fn pbi(number: u64, value: u64) -> PbField {
    (number, 0, Pb::Int(value))
}

// --------------------------------------------------------------------------- keyed dicts

/// Keyed-dict entries in stored order.
pub fn kd_decode(data: &[u8], what: &str) -> CResult<Vec<Entry>> {
    blobs::keyed_entries(data, Some(1)).map_err(|e| CodecError(format!("{what} is not a keyed dict ({})", e.0)))
}

fn kd_string(value: Option<&str>) -> CResult<Vec<u8>> {
    let Some(v) = value else { return Ok(vec![0xff; 4]) };
    let data: Vec<u8> = v.encode_utf16().flat_map(u16::to_be_bytes).collect();
    if data.len() >= u32::MAX as usize {
        return bad("keyed-dict string too long");
    }
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend(data);
    Ok(out)
}

fn kd_value(vtype: u32, value: &Kd) -> CResult<Vec<u8>> {
    match vtype {
        KD_STRING => match value {
            Kd::Str(s) => kd_string(s.as_deref()),
            _ => bad("a keyed-dict string must be text or null"),
        },
        KD_BYTES => match value {
            Kd::Bytes(None) => Ok(vec![0xff; 4]),
            Kd::Bytes(Some(b)) if b.len() < u32::MAX as usize => {
                let mut out = (b.len() as u32).to_be_bytes().to_vec();
                out.extend_from_slice(b);
                Ok(out)
            }
            _ => bad("a keyed-dict byte array must be bytes"),
        },
        KD_BOOL => match value {
            Kd::Bool(b) => Ok(vec![*b as u8]),
            _ => bad("a keyed-dict bool must be a bool"),
        },
        KD_DOUBLE | KD_FLOAT => match value {
            Kd::Double(d) => Ok(d.to_be_bytes().to_vec()),
            Kd::Int(i) => Ok((*i as f64).to_be_bytes().to_vec()),
            Kd::UInt(u) => Ok((*u as f64).to_be_bytes().to_vec()),
            _ => bad(format!("keyed-dict type 0x{vtype:x} needs a number")),
        },
        KD_INT32 | KD_UINT32 | KD_INT64 | KD_UINT64 => {
            let n: i128 = match value {
                Kd::Int(i) => *i as i128,
                Kd::UInt(u) => *u as i128,
                Kd::Double(_) => return bad(format!("keyed-dict type 0x{vtype:x} cannot hold a fraction")),
                _ => return bad(format!("keyed-dict type 0x{vtype:x} needs a number")),
            };
            let (low, high) = int_range(vtype).expect("int type");
            if n < low || n > high {
                return bad(format!("keyed-dict type 0x{vtype:x} cannot hold {n}"));
            }
            Ok(match vtype {
                KD_INT32 => (n as i32).to_be_bytes().to_vec(),
                KD_UINT32 => (n as u32).to_be_bytes().to_vec(),
                KD_INT64 => (n as i64).to_be_bytes().to_vec(),
                _ => (n as u64).to_be_bytes().to_vec(),
            })
        }
        KD_CHAR => match value {
            Kd::Char(c) if (*c as u32) <= 0xFFFF => Ok((*c as u32 as u16).to_be_bytes().to_vec()),
            _ => bad("a keyed-dict char must be one character"),
        },
        KD_DATE => match value {
            Kd::Date(b) if b.len() == 9 => Ok(b.clone()),
            _ => bad("a keyed-dict date must be its 9 stored bytes"),
        },
        _ => bad(format!("keyed-dict type 0x{vtype:x} is not written here")),
    }
}

/// A keyed dict from entries, in their order.
pub fn kd_encode(entries: &[Entry]) -> CResult<Vec<u8>> {
    let mut out = Vec::new();
    out.extend(1u32.to_be_bytes());
    out.extend((entries.len() as u32).to_be_bytes());
    for e in entries {
        if e.key.is_empty() {
            return bad("a keyed-dict key must be non-empty text");
        }
        if e.null > 1 {
            return bad("a keyed-dict null flag must be 0 or 1");
        }
        out.extend(kd_string(Some(&e.key))?);
        out.extend(e.vtype.to_be_bytes());
        out.push(e.null);
        out.extend(kd_value(e.vtype, &e.value)?);
    }
    Ok(out)
}

/// A new entry.
pub fn kd_entry(key: &str, vtype: u32, value: Kd) -> Entry {
    Entry { key: key.into(), vtype, null: 0, value }
}

/// The index of the entry `key` (an error when it occurs twice).
pub fn kd_get(entries: &[Entry], key: &str) -> CResult<Option<usize>> {
    let hits: Vec<usize> = entries.iter().enumerate().filter(|(_, e)| e.key == key).map(|(i, _)| i).collect();
    if hits.len() > 1 {
        return bad(format!("key '{key}' appears twice in one keyed dict"));
    }
    Ok(hits.first().copied())
}

/// The value of `key`, if present once.
pub fn kd_value_of<'a>(entries: &'a [Entry], key: &str) -> CResult<Option<&'a Kd>> {
    Ok(kd_get(entries, key)?.map(|i| &entries[i].value))
}

/// Give an existing entry a new value of its own type (refused if the type cannot hold it).
pub fn kd_set(entries: &mut [Entry], key: &str, value: Kd, what: &str) -> CResult<()> {
    let Some(i) = kd_get(entries, key)? else { return bad(format!("{what} has no '{key}'")) };
    let vtype = entries[i].vtype;
    let fits = match &value {
        Kd::Bool(_) => vtype == KD_BOOL,
        Kd::Int(n) => int_range(vtype).is_some_and(|(l, h)| (*n as i128) >= l && (*n as i128) <= h),
        Kd::UInt(n) => int_range(vtype).is_some_and(|(l, h)| (*n as i128) >= l && (*n as i128) <= h),
        Kd::Double(_) => vtype == KD_DOUBLE || vtype == KD_FLOAT,
        Kd::Str(Some(_)) => vtype == KD_STRING,
        Kd::Bytes(Some(_)) => vtype == KD_BYTES,
        _ => false,
    };
    if !fits {
        return bad(format!("{what}.{key} is of type 0x{vtype:x}, which cannot hold {value:?}"));
    }
    entries[i].value = value;
    Ok(())
}

/// Decode a keyed dict, let `change` edit it, encode it again.
pub fn edit_kd(blob: &[u8], what: &str, change: impl FnOnce(&mut Vec<Entry>) -> CResult<()>) -> CResult<Vec<u8>> {
    let mut entries = kd_decode(blob, what)?;
    change(&mut entries)?;
    kd_encode(&entries)
}

// --------------------------------------------------------------------------- envelopes

/// How an envelope frames its payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    /// 0x80.
    Protobuf,
    /// 0x81 (payload still compressed when parsed).
    Zstd,
    /// A header without a codec byte.
    None,
}

/// `(version or None, codec, payload)`, or None when `data` is neither framing.
pub fn parse_envelope(data: &[u8]) -> Option<(Option<u32>, Codec, &[u8])> {
    if data.len() >= 9 {
        let version = u32::from_be_bytes(data[0..4].try_into().expect("4"));
        let length = u32::from_be_bytes(data[4..8].try_into().expect("4"));
        if length as usize == data.len() - 8 {
            if data[8] == CODEC_ZSTD && data.get(9..13) == Some(&zstd::MAGIC[..]) {
                return Some((Some(version), Codec::Zstd, &data[9..]));
            }
            if data[8] == CODEC_PROTOBUF {
                return Some((Some(version), Codec::Protobuf, &data[9..]));
            }
            return Some((Some(version), Codec::None, &data[8..]));
        }
    }
    if data.first() == Some(&CODEC_ZSTD) && data.get(1..5) == Some(&zstd::MAGIC[..]) {
        return Some((None, Codec::Zstd, &data[1..]));
    }
    if data.first() == Some(&CODEC_PROTOBUF) {
        return Some((None, Codec::Protobuf, &data[1..]));
    }
    None
}

/// The payload of an envelope, a zstd payload checked to be exactly one frame first.
pub fn unwrap_max(data: &[u8], what: &str, max_output: usize) -> CResult<Vec<u8>> {
    let Some((_v, codec, payload)) = parse_envelope(data) else {
        return bad(format!("{what} is not an enveloped message"));
    };
    if codec != Codec::Zstd {
        return Ok(payload.to_vec());
    }
    zstd::frame_length(payload)
        .and_then(|_| zstd::decompress(payload, max_output))
        .map_err(|e| CodecError(format!("{what} does not decompress ({})", e.0)))
}

/// [`unwrap_max`] with the default layer bound.
pub fn unwrap(data: &[u8], what: &str) -> CResult<Vec<u8>> {
    unwrap_max(data, what, MAX_LAYER_OUTPUT)
}

/// The codec Resolve gives a message of `payload`'s length.
pub fn codec_for(payload: &[u8], what: &str) -> CResult<Codec> {
    if UNSEEN_LENGTHS.contains(&payload.len()) {
        return bad(format!(
            "{what}: a message of {} bytes, a length Resolve was never seen to frame, so its framing is not known",
            payload.len()
        ));
    }
    Ok(if payload.len() <= PLAIN_MAX { Codec::Protobuf } else { Codec::Zstd })
}

/// `payload` framed with `version`; `codec` None picks Resolve's codec by length.
pub fn envelope(payload: &[u8], version: Option<u32>, codec: Option<Codec>, what: &str) -> CResult<Vec<u8>> {
    let codec = match codec {
        Some(c) => c,
        None => codec_for(payload, what)?,
    };
    let body = match codec {
        Codec::Zstd => {
            let mut b = vec![CODEC_ZSTD];
            b.extend(zstd::raw_frame(payload).map_err(|e| CodecError(e.0))?);
            b
        }
        Codec::Protobuf => {
            let mut b = vec![CODEC_PROTOBUF];
            b.extend_from_slice(payload);
            b
        }
        Codec::None => payload.to_vec(),
    };
    let Some(version) = version else { return Ok(body) };
    if body.len() > u32::MAX as usize {
        return bad("envelope out of range");
    }
    let mut out = version.to_be_bytes().to_vec();
    out.extend((body.len() as u32).to_be_bytes());
    out.extend(body);
    Ok(out)
}

/// Version 2, codec by length.
pub fn envelope2(payload: &[u8], what: &str) -> CResult<Vec<u8>> {
    envelope(payload, Some(2), None, what)
}

/// `payload` framed the way `original` was (version and form), with the codec Resolve uses for
/// its length; a codec-less framing stays codec-less.
pub fn rewrap(original: &[u8], payload: &[u8], what: &str) -> CResult<Vec<u8>> {
    let Some((version, codec, _)) = parse_envelope(original) else {
        return bad(format!("{what} is not an envelope"));
    };
    envelope(payload, version, if codec == Codec::None { Some(Codec::None) } else { None }, what)
}

/// Decode an enveloped message, let `change` edit its fields, frame it again.
pub fn edit_message(
    blob: &[u8],
    what: &str,
    change: impl FnOnce(&mut Vec<PbField>) -> CResult<()>,
) -> CResult<Vec<u8>> {
    let payload = unwrap(blob, what)?;
    let mut fields = pb_decode(&payload, what)?;
    change(&mut fields)?;
    rewrap(blob, &pb_encode(&fields)?, what)
}

// --------------------------------------------------------------------------- searching layers

fn children(data: &[u8]) -> CResult<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    if parse_envelope(data).is_some() {
        out.push(unwrap(data, "a nested value")?);
    }
    if data.len() >= 8 && data[..4] == [0, 0, 0, 1] {
        for e in blobs::keyed_entries(data, Some(1)).unwrap_or_default() {
            match e.value {
                Kd::Bytes(Some(b)) | Kd::Date(b) => out.push(b),
                Kd::Str(Some(s)) => out.push(s.into_bytes()),
                _ => {}
            }
        }
    }
    for (_n, w, v) in blobs::protobuf(data).unwrap_or_default() {
        if let (2, Pb::Bytes(b)) = (w, v)
            && !b.is_empty()
        {
            out.push(b);
        }
    }
    Ok(out)
}

/// Every layer of `value`: itself and, as far as they decode, envelope payloads, keyed-dict
/// values and length-delimited protobuf fields; bounded in depth and count (a layer that cannot
/// be searched could hide an id, so too many layers is refused).
pub fn layers(value: &[u8]) -> CResult<Vec<Vec<u8>>> {
    let mut queue = VecDeque::from([(value.to_vec(), 0usize)]);
    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    let mut out = Vec::new();
    while let Some((data, depth)) = queue.pop_front() {
        if seen.contains(&data) {
            continue;
        }
        seen.insert(data.clone());
        if seen.len() > MAX_WALKED {
            return bad(format!("a value has more than {MAX_WALKED} layers"));
        }
        if data.len() >= 2 {
            let kids: Vec<Vec<u8>> = children(&data)?.into_iter().filter(|c| !seen.contains(c)).collect();
            if !kids.is_empty() && depth >= MAX_LAYERS {
                return bad(format!("a value has layers more than {MAX_LAYERS} deep"));
            }
            queue.extend(kids.into_iter().map(|c| (c, depth + 1)));
        }
        out.push(data);
    }
    Ok(out)
}

fn find(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// The label of the first of `needles` (text, label) found in any layer of `value`, in UTF-8,
/// UTF-16BE or UTF-16LE; None when none is.
pub fn contains_text(value: &[u8], needles: &[(String, String)]) -> CResult<Option<String>> {
    let mut forms: Vec<(Vec<u8>, &str)> = Vec::new();
    for (text, label) in needles {
        if text.is_empty() {
            continue;
        }
        forms.push((text.as_bytes().to_vec(), label));
        forms.push((text.encode_utf16().flat_map(u16::to_be_bytes).collect(), label));
        forms.push((text.encode_utf16().flat_map(u16::to_le_bytes).collect(), label));
    }
    for layer in layers(value)? {
        for (form, label) in &forms {
            if find(&layer, form) {
                return Ok(Some(label.to_string()));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_up_to_64_bytes_are_plain_and_longer_ones_zstd() {
        let small = envelope2(&[1u8; 64], "m").unwrap();
        assert_eq!(small[8], CODEC_PROTOBUF);
        assert!(envelope2(&[1u8; 65], "m").is_err());
        let big = envelope2(&[7u8; 300], "m").unwrap();
        assert_eq!(big[8], CODEC_ZSTD);
        assert_eq!(unwrap(&big, "m").unwrap(), vec![7u8; 300]);
        assert_eq!(rewrap(&big, &[1, 2], "m").unwrap(), envelope2(&[1, 2], "m").unwrap());
    }

    #[test]
    fn keyed_dicts_encode_back_to_their_bytes() {
        let entries = vec![
            kd_entry("a", KD_STRING, Kd::Str(Some("hé".into()))),
            kd_entry("b", KD_INT32, Kd::Int(-3)),
            kd_entry("c", KD_BYTES, Kd::Bytes(None)),
            kd_entry("d", KD_DOUBLE, Kd::Double(1.5)),
            kd_entry("e", KD_BOOL, Kd::Bool(true)),
        ];
        let blob = kd_encode(&entries).unwrap();
        assert_eq!(kd_decode(&blob, "x").unwrap(), entries);
        let mut e = entries.clone();
        assert!(kd_set(&mut e, "b", Kd::Double(1.0), "x").is_err());
        assert!(kd_set(&mut e, "b", Kd::Int(1 << 40), "x").is_err());
        kd_set(&mut e, "b", Kd::Int(9), "x").unwrap();
    }

    #[test]
    fn non_canonical_protobuf_is_refused() {
        assert!(pb_decode(&[0x08, 0x81, 0x00], "m").is_err());
        assert_eq!(pb_decode(&[0x08, 0x01], "m").unwrap(), vec![pbi(1, 1)]);
    }
}
