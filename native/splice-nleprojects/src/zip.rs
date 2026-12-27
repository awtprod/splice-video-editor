//! A small, bounded zip reader (stored and deflate members), enough for `.drp` archives.
//!
//! Every member is read through a byte limit, so a zip bomb produces at most the limit plus one
//! byte before it is refused; the CRC is checked whenever a member was read to its end.

use std::io::Read;

/// A member as the central directory lists it.
#[derive(Debug, Clone)]
pub struct Member {
    /// Name (UTF-8 when flagged, else code page 437).
    pub name: String,
    /// General-purpose flags.
    pub flags: u16,
    /// Compression method.
    pub method: u16,
    /// Stored CRC-32.
    pub crc: u32,
    /// Compressed size.
    pub compressed: u64,
    /// Uncompressed size (as declared).
    pub size: u64,
    /// Offset of the local header.
    pub offset: u64,
}

impl Member {
    /// A directory entry.
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

/// Why an archive or member could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipError(pub String);

/// The error text for an archive with more members than allowed.
pub const TOO_MANY: &str = "too many members";

fn err<T>(m: &str) -> Result<T, ZipError> {
    Err(ZipError(m.to_string()))
}

fn u16_at(d: &[u8], at: usize) -> Option<u16> {
    d.get(at..at.checked_add(2)?).map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    d.get(at..at.checked_add(4)?).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64_at(d: &[u8], at: usize) -> Option<u64> {
    d.get(at..at.checked_add(8)?).map(|b| u64::from_le_bytes(b.try_into().expect("8")))
}

fn truncated() -> ZipError {
    ZipError("truncated".into())
}

/// `a + b` for offsets read from the archive, which may be anything.
fn plus(a: usize, b: usize) -> Result<usize, ZipError> {
    a.checked_add(b).ok_or_else(truncated)
}

const CP437_HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

fn cp437(bytes: &[u8]) -> String {
    let high: Vec<char> = CP437_HIGH.chars().collect();
    bytes.iter().map(|&b| if b < 0x80 { b as char } else { high[(b - 0x80) as usize] }).collect()
}

/// The Zip64 end record the locator before the end record at `e` points to (its position in `data`).
/// The locator's own offset counts from the start of the archive, which data in front of it shifts,
/// so the record is also looked for where it normally sits, just before the locator.
fn zip64_end(data: &[u8], e: usize) -> Result<usize, ZipError> {
    let locator = e - 20;
    // (The record is 56 bytes at least, and what it says of its size reaches the locator exactly.)
    let fits = |at: usize| {
        locator
            .checked_sub(at)
            .filter(|&span| span >= 56)
            .is_some_and(|span| u32_at(data, at) == Some(0x0606_4b50) && u64_at(data, at + 4) == Some(span as u64 - 12))
    };
    let declared = u64_at(data, e - 12).and_then(|z| usize::try_from(z).ok());
    declared
        .filter(|&z| fits(z))
        .or_else(|| locator.checked_sub(56).filter(|&z| fits(z)))
        .ok_or_else(|| ZipError("damaged zip64 directory".into()))
}

/// The archive's members, from its central directory.
pub fn members(data: &[u8], max_members: usize) -> Result<Vec<Member>, ZipError> {
    if data.len() < 22 {
        return err("not a zip archive");
    }
    // The end record is the last one whose comment runs exactly to the end of the file (a comment
    // may itself hold the signature).
    let lowest = data.len().saturating_sub(22 + 65535);
    let e = (lowest..=data.len() - 22).rev().find(|&i| {
        u32_at(data, i) == Some(0x0605_4b50) && u16_at(data, i + 20).map(|c| i + 22 + c as usize) == Some(data.len())
    });
    let Some(e) = e else { return err("not a zip archive") };
    let mut count = u16_at(data, e + 10).unwrap_or(0) as u64;
    let mut cd_size = u32_at(data, e + 12).unwrap_or(0) as u64;
    let mut cd_offset = u32_at(data, e + 16).unwrap_or(0) as u64;
    // Where the central directory ends: at the end record, or at the Zip64 record before it.
    let mut after = e;
    if e >= 20 && u32_at(data, e - 20) == Some(0x0706_4b50) {
        let at = zip64_end(data, e)?;
        count = u64_at(data, at + 32).ok_or_else(truncated)?;
        cd_size = u64_at(data, at + 40).ok_or_else(truncated)?;
        cd_offset = u64_at(data, at + 48).ok_or_else(truncated)?;
        after = at;
    }
    if count > max_members as u64 {
        return err(TOO_MANY);
    }
    // Data before the archive (a self-extractor stub) shifts every offset.
    let damaged = || ZipError("damaged zip directory".into());
    let directory_end = cd_offset.checked_add(cd_size).ok_or_else(damaged)?;
    let concat = (after as u64).checked_sub(directory_end).ok_or_else(damaged)?;
    let mut at = usize::try_from(cd_offset.checked_add(concat).ok_or_else(damaged)?).map_err(|_| damaged())?;
    let mut out = Vec::new();
    for _ in 0..count {
        if u32_at(data, at) != Some(0x0201_4b50) {
            return err("damaged zip directory");
        }
        let flags = u16_at(data, plus(at, 8)?).ok_or_else(truncated)?;
        let method = u16_at(data, plus(at, 10)?).ok_or_else(truncated)?;
        let crc = u32_at(data, plus(at, 16)?).ok_or_else(truncated)?;
        let mut compressed = u32_at(data, plus(at, 20)?).ok_or_else(truncated)? as u64;
        let mut size = u32_at(data, plus(at, 24)?).ok_or_else(truncated)? as u64;
        let n = u16_at(data, plus(at, 28)?).ok_or_else(truncated)? as usize;
        let x = u16_at(data, plus(at, 30)?).ok_or_else(truncated)? as usize;
        let c = u16_at(data, plus(at, 32)?).ok_or_else(truncated)? as usize;
        let mut offset = u32_at(data, plus(at, 42)?).ok_or_else(truncated)? as u64;
        let name_at = plus(at, 46)?;
        let name_bytes = data.get(name_at..plus(name_at, n)?).ok_or_else(truncated)?;
        let name =
            if flags & 0x800 != 0 { String::from_utf8_lossy(name_bytes).into_owned() } else { cp437(name_bytes) };
        // Zip64 extra field: sizes and offset that overflowed 32 bits.
        let extra_at = plus(name_at, n)?;
        let extra = data.get(extra_at..plus(extra_at, x)?).ok_or_else(truncated)?;
        let mut j = 0;
        while j + 4 <= extra.len() {
            let id = u16_at(extra, j).unwrap_or(0);
            let len = u16_at(extra, j + 2).unwrap_or(0) as usize;
            if id == 1 {
                let mut k = j + 4;
                for slot in [&mut size, &mut compressed, &mut offset] {
                    if *slot == 0xFFFF_FFFF {
                        *slot = u64_at(extra, k).unwrap_or(*slot);
                        k += 8;
                    }
                }
            }
            j += 4 + len;
        }
        out.push(Member {
            name: name.replace('\\', "/").to_string(),
            flags,
            method,
            crc,
            compressed,
            size,
            offset: offset.checked_add(concat).ok_or_else(damaged)?,
        });
        at = plus(plus(extra_at, x)?, c)?;
    }
    Ok(out)
}

/// A member's bytes, refusing more than `limit` (returns `limit + 1` bytes when over).
pub fn read(data: &[u8], m: &Member, limit: usize) -> Result<Vec<u8>, ZipError> {
    if m.flags & 1 != 0 {
        return err("the member is encrypted");
    }
    let at = usize::try_from(m.offset).map_err(|_| truncated())?;
    if u32_at(data, at) != Some(0x0403_4b50) {
        return err("Bad magic number for file header");
    }
    let n = u16_at(data, plus(at, 26)?).ok_or_else(truncated)? as usize;
    let x = u16_at(data, plus(at, 28)?).ok_or_else(truncated)? as usize;
    let start = plus(plus(plus(at, 30)?, n)?, x)?;
    let end = plus(start, usize::try_from(m.compressed).map_err(|_| truncated())?)?;
    let body = data.get(start..end).ok_or(ZipError("the member runs past the end of the archive".into()))?;
    let mut out = Vec::new();
    match m.method {
        0 => out.extend_from_slice(&body[..body.len().min(limit + 1)]),
        8 => {
            let mut dec = flate2::read::DeflateDecoder::new(body).take(limit as u64 + 1);
            dec.read_to_end(&mut out).map_err(|e| ZipError(format!("Error -3 while decompressing data: {e}")))?;
        }
        other => return Err(ZipError(format!("That compression method is not supported ({other})"))),
    }
    if out.len() <= limit {
        let mut c = flate2::Crc::new();
        c.update(&out);
        if c.sum() != m.crc {
            return Err(ZipError(format!("Bad CRC-32 for file {:?}", m.name)));
        }
    }
    Ok(out)
}

/// Write a deflate zip (used by tests and to build `.drp`-shaped archives).
pub fn write(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, body) in entries {
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(body).expect("memory");
        let packed = enc.finish().expect("memory");
        let mut crc = flate2::Crc::new();
        crc.update(body);
        let offset = out.len() as u32;
        let head = |sig: u32| {
            let mut h = Vec::new();
            h.extend(sig.to_le_bytes());
            h
        };
        let mut local = head(0x0403_4b50);
        local.extend([20u8, 0, 0, 8, 8, 0, 0, 0, 0, 0]);
        local.extend(crc.sum().to_le_bytes());
        local.extend((packed.len() as u32).to_le_bytes());
        local.extend((body.len() as u32).to_le_bytes());
        local.extend((name.len() as u16).to_le_bytes());
        local.extend(0u16.to_le_bytes());
        local.extend(name.as_bytes());
        out.extend(&local);
        out.extend(&packed);
        let mut c = head(0x0201_4b50);
        c.extend([20u8, 0, 20, 0, 0, 8, 8, 0, 0, 0, 0, 0]);
        c.extend(crc.sum().to_le_bytes());
        c.extend((packed.len() as u32).to_le_bytes());
        c.extend((body.len() as u32).to_le_bytes());
        c.extend((name.len() as u16).to_le_bytes());
        c.extend([0u8; 12]);
        c.extend(offset.to_le_bytes());
        c.extend(name.as_bytes());
        central.extend(c);
    }
    let cd_offset = out.len() as u32;
    out.extend(&central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(cd_offset.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_bomb_bound() {
        let big = vec![b'a'; 10_000_000];
        let z = write(&[("project.xml", b"<SM_Project/>"), ("big.bin", &big)]);
        let m = members(&z, 100).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(read(&z, &m[0], 1000).unwrap(), b"<SM_Project/>");
        assert_eq!(read(&z, &m[1], 1000).unwrap().len(), 1001);
        assert!(z.len() < 100_000);
    }
}
