//! A bounded TIFF IFD reader (the reference's `_read_ifd`).
//!
//! Only the tags the caller asks for are decoded; every other entry is skipped unread however
//! large its declared count. Each decoded tag has a count cap, a file may decode at most
//! [`MAX_DECODED_VALUES`] values in all, an IFD has at most [`MAX_IFD_ENTRIES`] entries, and a
//! chain visits at most [`MAX_IFDS`] IFDs, each once: reading a visited IFD is an error, and
//! callers stop a next-IFD chain where it loops (see `dng`). Nothing here can
//! allocate more than the caps allow or index past the data.

use std::collections::HashMap;

use crate::{Result, malformed};

pub const MAX_IFD_ENTRIES: usize = 1024;
pub const MAX_IFDS: usize = 64;
pub const MAX_DECODED_VALUES: i64 = 1_000_000;

/// Byte order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endian {
    Little,
    Big,
}

impl Endian {
    pub fn u16(self, b: &[u8], at: usize) -> Option<u16> {
        let s: [u8; 2] = b.get(at..at + 2)?.try_into().ok()?;
        Some(match self {
            Endian::Little => u16::from_le_bytes(s),
            Endian::Big => u16::from_be_bytes(s),
        })
    }
    pub fn u32(self, b: &[u8], at: usize) -> Option<u32> {
        let s: [u8; 4] = b.get(at..at + 4)?.try_into().ok()?;
        Some(match self {
            Endian::Little => u32::from_le_bytes(s),
            Endian::Big => u32::from_be_bytes(s),
        })
    }
    fn u64(self, b: &[u8], at: usize) -> Option<u64> {
        let s: [u8; 8] = b.get(at..at + 8)?.try_into().ok()?;
        Some(match self {
            Endian::Little => u64::from_le_bytes(s),
            Endian::Big => u64::from_be_bytes(s),
        })
    }
}

/// A decoded tag value. RATIONAL and SRATIONAL keep numerator and denominator.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(Vec<i64>),
    Rational(Vec<(i64, i64)>),
    Float(Vec<f64>),
    Ascii(String),
}

impl Value {
    pub fn len(&self) -> usize {
        match self {
            Value::Int(v) => v.len(),
            Value::Rational(v) => v.len(),
            Value::Float(v) => v.len(),
            Value::Ascii(_) => 1,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Value `i` as a finite float (a zero-denominator rational or non-finite float is `None`).
    pub fn float(&self, i: usize) -> Option<f64> {
        let v = match self {
            Value::Int(v) => *v.get(i)? as f64,
            Value::Rational(v) => {
                let (n, d) = *v.get(i)?;
                if d == 0 {
                    return None;
                }
                n as f64 / d as f64
            }
            Value::Float(v) => *v.get(i)?,
            Value::Ascii(_) => return None,
        };
        v.is_finite().then_some(v)
    }

    /// Value `i` as an integer, if it is one (an integral rational or float counts).
    pub fn int(&self, i: usize) -> Option<i64> {
        match self {
            Value::Int(v) => v.get(i).copied(),
            Value::Rational(v) => {
                let (n, d) = *v.get(i)?;
                (d != 0 && n % d == 0).then(|| n / d)
            }
            Value::Float(v) => {
                let f = *v.get(i)?;
                (f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15).then_some(f as i64)
            }
            Value::Ascii(_) => None,
        }
    }

    pub fn ints(&self) -> Option<Vec<i64>> {
        (0..self.len()).map(|i| self.int(i)).collect()
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Value::Ascii(s) => Some(s),
            _ => None,
        }
    }

    /// The raw bytes of a BYTE/UNDEFINED value.
    pub fn bytes(&self) -> Option<Vec<u8>> {
        match self {
            Value::Int(v) => v.iter().map(|&b| u8::try_from(b).ok()).collect(),
            _ => None,
        }
    }

    fn type_name(&self) -> &'static str {
        match self {
            Value::Int(_) => "int",
            Value::Rational(_) => "Fraction",
            Value::Float(_) => "float",
            Value::Ascii(_) => "str",
        }
    }
}

/// One IFD's decoded tags.
pub type Ifd = HashMap<u16, Value>;

/// How many values a tag may declare.
pub trait TagPolicy {
    /// `None`: the tag is not read at all.
    fn limit(&self, tag: u16) -> Option<usize>;
}

/// Reads IFDs of one file, sharing the visited set and value budget.
pub struct Reader<'a, P: TagPolicy> {
    pub data: &'a [u8],
    pub endian: Endian,
    pub first_ifd: u32,
    policy: P,
    seen: Vec<u32>,
    budget: i64,
    /// Every tag id met, read or not (presence checks: opcode lists).
    pub present: Vec<u16>,
}

impl<'a, P: TagPolicy> Reader<'a, P> {
    /// Checks the header (`II`/`MM`, 42) and returns a reader positioned at IFD0.
    pub fn new(data: &'a [u8], name: &str, policy: P) -> Result<Self> {
        if data.len() < 16 {
            return Err(malformed(format!("{name} is truncated (not a valid TIFF/DNG header)")));
        }
        let endian = match &data[..2] {
            b"II" => Endian::Little,
            b"MM" => Endian::Big,
            _ => return Err(malformed(format!("{name} is not a valid TIFF/DNG file (bad byte-order mark)"))),
        };
        let version = endian.u16(data, 2).unwrap_or(0);
        if version != 42 {
            return Err(malformed(format!("{name} is not a standard TIFF/DNG file (version {version})")));
        }
        let first_ifd = endian.u32(data, 4).unwrap_or(0);
        Ok(Reader {
            data,
            endian,
            first_ifd,
            policy,
            seen: Vec::new(),
            budget: MAX_DECODED_VALUES,
            present: Vec::new(),
        })
    }

    pub fn seen(&self, offset: u32) -> bool {
        self.seen.contains(&offset)
    }

    /// Reads the IFD at `offset`: its tags and the next IFD's offset.
    pub fn read_ifd(&mut self, offset: u32) -> Result<(Ifd, u32)> {
        let data = self.data;
        let e = self.endian;
        let off = offset as usize;
        if offset == 0 || off + 2 > data.len() {
            return Err(malformed("Truncated DNG IFD header"));
        }
        if self.seen.contains(&offset) {
            return Err(malformed("Cyclic IFD chain in DNG file"));
        }
        if self.seen.len() >= MAX_IFDS {
            return Err(malformed(format!("DNG file chains more than {MAX_IFDS} IFDs")));
        }
        self.seen.push(offset);
        let count = e.u16(data, off).unwrap_or(0) as usize;
        if count > MAX_IFD_ENTRIES {
            return Err(malformed("DNG IFD exceeds maximum entry count"));
        }
        let end = off + 2 + count * 12 + 4;
        if end > data.len() {
            return Err(malformed("Truncated DNG IFD entries"));
        }
        let mut tags = Ifd::new();
        let mut pos = off + 2;
        for _ in 0..count {
            let entry = pos;
            pos += 12;
            let tag = e.u16(data, entry).unwrap_or(0);
            let typ = e.u16(data, entry + 2).unwrap_or(0);
            let cnt = e.u32(data, entry + 4).unwrap_or(0) as usize;
            self.present.push(tag);
            let Some(limit) = self.policy.limit(tag) else { continue };
            let unit = match typ {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 => 8,
                _ => continue,
            };
            if cnt == 0 {
                continue;
            }
            if cnt > limit {
                return Err(malformed(format!("DNG tag {tag} declares {cnt} values (the limit is {limit})")));
            }
            self.budget -= cnt as i64;
            if self.budget < 0 {
                return Err(malformed(format!("DNG header declares more than {MAX_DECODED_VALUES} tag values")));
            }
            let total = unit * cnt;
            let raw: &[u8] = if total <= 4 {
                &data[entry + 8..entry + 8 + total]
            } else {
                let at = e.u32(data, entry + 8).unwrap_or(0) as usize;
                match data.get(at..at.saturating_add(total)) {
                    Some(s) if at.checked_add(total).is_some() => s,
                    _ => continue,
                }
            };
            let value = match typ {
                2 => {
                    let s = raw.split(|&b| b == 0).next().unwrap_or(&[]);
                    Value::Ascii(String::from_utf8_lossy(s).trim().to_owned())
                }
                1 | 7 => Value::Int(raw.iter().map(|&b| b as i64).collect()),
                6 => Value::Int(raw.iter().map(|&b| b as i8 as i64).collect()),
                3 => Value::Int((0..cnt).map(|i| e.u16(raw, i * 2).unwrap_or(0) as i64).collect()),
                8 => Value::Int((0..cnt).map(|i| e.u16(raw, i * 2).unwrap_or(0) as i16 as i64).collect()),
                4 | 13 => Value::Int((0..cnt).map(|i| e.u32(raw, i * 4).unwrap_or(0) as i64).collect()),
                9 => Value::Int((0..cnt).map(|i| e.u32(raw, i * 4).unwrap_or(0) as i32 as i64).collect()),
                5 => Value::Rational(
                    (0..cnt)
                        .map(|i| (e.u32(raw, i * 8).unwrap_or(0) as i64, e.u32(raw, i * 8 + 4).unwrap_or(0) as i64))
                        .collect(),
                ),
                10 => Value::Rational(
                    (0..cnt)
                        .map(|i| {
                            (
                                e.u32(raw, i * 8).unwrap_or(0) as i32 as i64,
                                e.u32(raw, i * 8 + 4).unwrap_or(0) as i32 as i64,
                            )
                        })
                        .collect(),
                ),
                11 => Value::Float((0..cnt).map(|i| f32::from_bits(e.u32(raw, i * 4).unwrap_or(0)) as f64).collect()),
                12 => Value::Float((0..cnt).map(|i| f64::from_bits(e.u64(raw, i * 8).unwrap_or(0))).collect()),
                _ => continue,
            };
            tags.insert(tag, value);
        }
        let next = e.u32(data, pos).unwrap_or(0);
        Ok((tags, next))
    }
}

/// A tag that must hold one integer (`first_of_many`: BitsPerSample, which repeats per sample).
pub fn scalar_int(ifd: &Ifd, tag: u16, name: &str, first_of_many: bool) -> Result<Option<i64>> {
    let Some(v) = ifd.get(&tag) else { return Ok(None) };
    if v.is_empty() {
        return Ok(None);
    }
    if v.len() != 1 && !first_of_many {
        return Err(malformed(format!("{name}: TIFF tag {tag} holds {} values where one is expected", v.len())));
    }
    v.int(0).map(Some).ok_or_else(|| malformed(format!("{name}: TIFF tag {tag} is not an integer ({})", v.type_name())))
}

/// Every value of a tag as integers.
pub fn int_list(ifd: &Ifd, tag: u16, name: &str) -> Result<Vec<i64>> {
    match ifd.get(&tag) {
        None => Ok(Vec::new()),
        Some(v) => {
            v.ints().ok_or_else(|| malformed(format!("{name}: TIFF tag {tag} is not an integer ({})", v.type_name())))
        }
    }
}
