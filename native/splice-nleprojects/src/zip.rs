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
    d.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    d.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64_at(d: &[u8], at: usize) -> Option<u64> {
    d.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().expect("8")))
}

const CP437_HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

fn cp437(bytes: &[u8]) -> String {
    let high: Vec<char> = CP437_HIGH.chars().collect();
    bytes.iter().map(|&b| if b < 0x80 { b as char } else { high[(b - 0x80) as usize] }).collect()
}

/// The archive's members, from its central directory.
pub fn members(data: &[u8], max_members: usize) -> Result<Vec<Member>, ZipError> {
    if data.len() < 22 {
        return err("not a zip archive");
    }
    let lowest = data.len().saturating_sub(22 + 65535);
    let mut eocd = None;
    let mut i = data.len() - 22;
    loop {
        if u32_at(data, i) == Some(0x0605_4b50) {
            eocd = Some(i);
            break;
        }
        if i == lowest {
            break;
        }
        i -= 1;
    }
    let Some(e) = eocd else { return err("not a zip archive") };
    let mut count = u16_at(data, e + 10).unwrap_or(0) as u64;
    let mut cd_size = u32_at(data, e + 12).unwrap_or(0) as u64;
    let mut cd_offset = u32_at(data, e + 16).unwrap_or(0) as u64;
    // Zip64: the locator sits just before the end record.
    if e >= 20 && u32_at(data, e - 20) == Some(0x0706_4b50) {
        let at = u64_at(data, e - 12).unwrap_or(u64::MAX) as usize;
        if u32_at(data, at) != Some(0x0606_4b50) {
            return err("damaged zip64 directory");
        }
        count = u64_at(data, at + 32).unwrap_or(0);
        cd_size = u64_at(data, at + 40).unwrap_or(0);
        cd_offset = u64_at(data, at + 48).unwrap_or(0);
    }
    if count > max_members as u64 {
        return err(TOO_MANY);
    }
    // Data before the archive (a self-extractor stub) shifts every offset.
    let concat = (e as u64).checked_sub(cd_size + cd_offset).ok_or_else(|| ZipError("damaged zip directory".into()))?;
    let mut at = (cd_offset + concat) as usize;
    let mut out = Vec::new();
    for _ in 0..count {
        if u32_at(data, at) != Some(0x0201_4b50) {
            return err("damaged zip directory");
        }
        let flags = u16_at(data, at + 8).ok_or(ZipError("truncated".into()))?;
        let method = u16_at(data, at + 10).ok_or(ZipError("truncated".into()))?;
        let crc = u32_at(data, at + 16).ok_or(ZipError("truncated".into()))?;
        let mut compressed = u32_at(data, at + 20).ok_or(ZipError("truncated".into()))? as u64;
        let mut size = u32_at(data, at + 24).ok_or(ZipError("truncated".into()))? as u64;
        let n = u16_at(data, at + 28).ok_or(ZipError("truncated".into()))? as usize;
        let x = u16_at(data, at + 30).ok_or(ZipError("truncated".into()))? as usize;
        let c = u16_at(data, at + 32).ok_or(ZipError("truncated".into()))? as usize;
        let mut offset = u32_at(data, at + 42).ok_or(ZipError("truncated".into()))? as u64;
        let name_bytes = data.get(at + 46..at + 46 + n).ok_or(ZipError("truncated".into()))?;
        let name =
            if flags & 0x800 != 0 { String::from_utf8_lossy(name_bytes).into_owned() } else { cp437(name_bytes) };
        // Zip64 extra field: sizes and offset that overflowed 32 bits.
        let extra = data.get(at + 46 + n..at + 46 + n + x).ok_or(ZipError("truncated".into()))?;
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
            offset: offset + concat,
        });
        at += 46 + n + x + c;
    }
    Ok(out)
}

/// A member's bytes, refusing more than `limit` (returns `limit + 1` bytes when over).
pub fn read(data: &[u8], m: &Member, limit: usize) -> Result<Vec<u8>, ZipError> {
    if m.flags & 1 != 0 {
        return err("the member is encrypted");
    }
    let at = m.offset as usize;
    if u32_at(data, at) != Some(0x0403_4b50) {
        return err("Bad magic number for file header");
    }
    let n = u16_at(data, at + 26).ok_or(ZipError("truncated".into()))? as usize;
    let x = u16_at(data, at + 28).ok_or(ZipError("truncated".into()))? as usize;
    let start = at + 30 + n + x;
    let end = start.checked_add(m.compressed as usize).ok_or(ZipError("truncated".into()))?;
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
