//! Broadcast WAV (EBU Tech 3285 v1) for an AAF turnover: PCM `fmt `, `bext`, `data`.
//!
//! The `bext` TimeReference is the file's first sample counted from midnight, which is how Pro
//! Tools, Fairlight and Nuendo place a file at its original source timecode.

use std::io::Read;
use std::path::Path;

pub const BEXT_FIXED: usize = 602;
const MAX_RIFF: u64 = 0xFFFF_FFFF;

/// A calendar time for the `bext` origination date and time.
#[derive(Clone, Copy, Debug)]
pub struct When {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl When {
    /// Now, in UTC (the reference writes the local time; the host's zone is not known here).
    pub fn now() -> When {
        let secs =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        When::from_unix(secs)
    }

    pub fn from_unix(secs: i64) -> When {
        let days = secs.div_euclid(86400);
        let rest = secs.rem_euclid(86400);
        // civil from days (Howard Hinnant's algorithm)
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        When {
            year: (if m <= 2 { y + 1 } else { y }) as i32,
            month: m as u32,
            day: d as u32,
            hour: (rest / 3600) as u32,
            minute: (rest / 60 % 60) as u32,
            second: (rest % 60) as u32,
        }
    }
}

pub fn fmt_chunk(channels: u16, rate: u32, bits: u16) -> Vec<u8> {
    let block = channels * bits / 8;
    let mut out = b"fmt ".to_vec();
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * block as u32).to_le_bytes());
    out.extend_from_slice(&block.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out
}

fn ascii(text: &str, size: usize) -> Vec<u8> {
    let mut out: Vec<u8> = text.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).take(size).collect();
    out.resize(size, 0);
    out
}

/// The `bext` chunk. `time_reference`: samples after midnight.
pub fn bext_chunk(
    description: &str,
    originator: &str,
    reference: &str,
    time_reference: u64,
    when: When,
    history: &str,
) -> Vec<u8> {
    let mut body = ascii(description, 256);
    body.extend(ascii(originator, 32));
    body.extend(ascii(reference, 32));
    body.extend_from_slice(format!("{:04}-{:02}-{:02}", when.year, when.month, when.day).as_bytes());
    body.extend_from_slice(format!("{:02}:{:02}:{:02}", when.hour, when.minute, when.second).as_bytes());
    body.extend_from_slice(&((time_reference & 0xFFFF_FFFF) as u32).to_le_bytes());
    body.extend_from_slice(&((time_reference >> 32) as u32).to_le_bytes());
    body.extend_from_slice(&1u16.to_le_bytes());
    body.resize(body.len() + 64 + 10 + 180, 0);
    debug_assert_eq!(body.len(), BEXT_FIXED);
    body.extend(history.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }));
    if body.len() % 2 == 1 {
        body.push(0);
    }
    let mut out = b"bext".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend(body);
    out
}

/// Everything before the sample data: RIFF/WAVE, `bext`, `fmt ` and the `data` chunk header.
pub fn header(channels: u16, rate: u32, bits: u16, samples: u64, bext: &[u8]) -> Result<Vec<u8>, String> {
    let data_size = samples * channels as u64 * bits as u64 / 8;
    let fmt = fmt_chunk(channels, rate, bits);
    let riff_size = 4 + bext.len() as u64 + fmt.len() as u64 + 8 + data_size + (data_size & 1);
    if riff_size > MAX_RIFF {
        return Err("A Broadcast WAV region is larger than 4 GB; shorten the handles or the clip".into());
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(riff_size as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(bext);
    out.extend(fmt);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_size as u32).to_le_bytes());
    Ok(out)
}

/// The AAF WAVEDescriptor Summary: the RIFF header, the `fmt ` chunk and the `data` chunk header
/// of the file (the 44-byte form Premiere and Resolve write for a 16-byte PCM `fmt `).
pub fn summary(head: &[u8]) -> Result<Vec<u8>, String> {
    let mut fmt: Option<&[u8]> = None;
    let mut data: Option<&[u8]> = None;
    let mut offset = 12usize;
    while offset + 8 <= head.len() {
        let kind = &head[offset..offset + 4];
        let size = u32::from_le_bytes(head[offset + 4..offset + 8].try_into().unwrap_or([0; 4])) as usize;
        if kind == b"fmt " && fmt.is_none() {
            fmt = head.get(offset..offset.saturating_add(8).saturating_add(size));
        } else if kind == b"data" {
            data = Some(&head[offset..offset + 8]);
            break;
        }
        offset = offset.saturating_add(8).saturating_add(size).saturating_add(size & 1);
    }
    match (fmt, data) {
        (Some(f), Some(d)) if head.len() >= 12 => {
            let mut out = head[..12].to_vec();
            out.extend_from_slice(f);
            out.extend_from_slice(d);
            Ok(out)
        }
        _ => Err("The WAV header has no fmt or data chunk".into()),
    }
}

/// What a PCM WAV file's header says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WavHeader {
    pub channels: u16,
    pub rate: u32,
    pub bits: u16,
    pub samples: u64,
    pub summary: Vec<u8>,
    pub time_reference: Option<u64>,
}

/// The header of a PCM WAV file (RIFF only; RF64 and compressed WAV are refused).
pub fn read_header(path: &Path) -> Result<WavHeader, String> {
    let shown = path.display();
    let mut file = std::fs::File::open(path).map_err(|e| format!("{shown}: {e}"))?;
    let mut head = [0u8; 12];
    file.read_exact(&mut head).map_err(|_| format!("{shown} is not a RIFF WAVE file"))?;
    if &head[..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return Err(format!("{shown} is not a RIFF WAVE file"));
    }
    let mut chunks = head.to_vec();
    let mut fmt: Option<[u8; 16]> = None;
    // The sample format an extensible `fmt ` chunk names (its `SubFormat`), when it is that long.
    let mut sub_format: Option<[u8; 16]> = None;
    let mut reference = None;
    let mut data_size = None;
    for _ in 0..64 {
        let mut top = [0u8; 8];
        if file.read_exact(&mut top).is_err() {
            break;
        }
        let size = u32::from_le_bytes(top[4..8].try_into().unwrap_or([0; 4])) as u64;
        if &top[..4] == b"data" {
            data_size = Some(size);
            chunks.extend_from_slice(&top);
            break;
        }
        let want = size + (size & 1);
        if want > 1 << 24 {
            return Err(format!("{shown} has a {size}-byte chunk before its data"));
        }
        let mut body = vec![0u8; want as usize];
        file.read_exact(&mut body).map_err(|_| format!("{shown} ends inside a chunk"))?;
        if &top[..4] == b"fmt " && body.len() >= 16 {
            fmt = body[..16].try_into().ok();
            sub_format = (size >= 40).then(|| body[24..40].try_into().ok()).flatten();
            chunks.extend_from_slice(&top);
            chunks.extend_from_slice(&body[..size as usize]);
        } else if &top[..4] == b"bext" && body.len() >= 346 {
            let low = u32::from_le_bytes(body[338..342].try_into().unwrap_or([0; 4])) as u64;
            let high = u32::from_le_bytes(body[342..346].try_into().unwrap_or([0; 4])) as u64;
            reference = Some(low | high << 32);
        }
    }
    let (Some(fmt), Some(data_size)) = (fmt, data_size) else {
        return Err(format!("{shown} has no fmt or data chunk"));
    };
    let tag = u16::from_le_bytes([fmt[0], fmt[1]]);
    let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
    let rate = u32::from_le_bytes(fmt[4..8].try_into().unwrap_or([0; 4]));
    let block = u16::from_le_bytes([fmt[12], fmt[13]]);
    let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
    // KSDATAFORMAT_SUBTYPE_PCM
    const PCM: [u8; 16] = [1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71];
    let pcm = tag == 1 || (tag == 0xFFFE && sub_format == Some(PCM));
    if !pcm || channels == 0 || block == 0 {
        return Err(format!("{shown} is not PCM"));
    }
    Ok(WavHeader {
        channels,
        rate,
        bits,
        samples: data_size / block as u64,
        summary: summary(&chunks)?,
        time_reference: reference,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_layout_matches_the_reference() {
        let when = When { year: 2026, month: 11, day: 29, hour: 12, minute: 30, second: 5 };
        let head = header(1, 48000, 24, 10, &bext_chunk("d", "Splice", "ref", (1 << 33) + 5, when, "")).unwrap();
        assert_eq!(&head[..4], b"RIFF");
        assert_eq!(&head[12..16], b"bext");
        let body = &head[20..20 + 602];
        assert_eq!(&body[320..338], b"2026-11-2912:30:05");
        assert_eq!(u32::from_le_bytes(body[338..342].try_into().unwrap()), 5);
        assert_eq!(u32::from_le_bytes(body[342..346].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(body[346..348].try_into().unwrap()), 1);
        let s = summary(&head).unwrap();
        assert_eq!(s.len(), 44);
        assert_eq!((&s[..4], &s[8..16], &s[36..40]), (&b"RIFF"[..], &b"WAVEfmt "[..], &b"data"[..]));
        assert_eq!(u32::from_le_bytes(s[40..44].try_into().unwrap()), 30);
    }

    /// A WAV file of one sample whose `fmt ` chunk is `fmt`.
    fn wav_with(name: &str, fmt: &[u8]) -> std::path::PathBuf {
        let mut body = b"WAVE".to_vec();
        body.extend_from_slice(b"fmt ");
        body.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
        body.extend_from_slice(fmt);
        body.extend_from_slice(b"data");
        body.extend_from_slice(&4u32.to_le_bytes());
        body.extend_from_slice(&[0; 4]);
        let mut file = b"RIFF".to_vec();
        file.extend_from_slice(&(body.len() as u32).to_le_bytes());
        file.extend_from_slice(&body);
        let path = std::env::temp_dir().join(format!("splice-aaf-bwf-{name}-{}.wav", std::process::id()));
        std::fs::write(&path, file).unwrap();
        path
    }

    #[test]
    fn an_extensible_wav_must_hold_pcm() {
        let extensible = |sub_format: u8| {
            let mut fmt = Vec::new();
            fmt.extend_from_slice(&0xFFFEu16.to_le_bytes());
            fmt.extend_from_slice(&2u16.to_le_bytes());
            fmt.extend_from_slice(&48000u32.to_le_bytes());
            fmt.extend_from_slice(&(48000u32 * 8).to_le_bytes());
            fmt.extend_from_slice(&[4, 0, 16, 0]);
            fmt.extend_from_slice(&[22, 0, 16, 0, 3, 0, 0, 0]);
            fmt.extend_from_slice(&[sub_format, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]);
            fmt
        };
        let pcm = wav_with("pcm", &extensible(1));
        assert_eq!(read_header(&pcm).unwrap().channels, 2);
        let float = wav_with("float", &extensible(3));
        let error = read_header(&float).unwrap_err();
        assert!(error.ends_with("is not PCM"), "{error}");
        // (the extension is missing altogether)
        let short = wav_with("short", &extensible(1)[..16]);
        assert!(read_header(&short).is_err());
        for p in [pcm, float, short] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[test]
    fn calendar() {
        let w = When::from_unix(1_795_955_405); // 2026-11-29 12:30:05 UTC
        assert_eq!((w.year, w.month, w.day, w.hour, w.minute, w.second), (2026, 11, 29, 12, 30, 5));
    }
}
