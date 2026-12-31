//! Bounded zstd for Resolve blobs (`resolve/zstd.py`): the reference's frame checks (one frame,
//! no dictionary, block walk, declared size) in front of the `ruzstd` decoder, which decodes one
//! block at a time so output never passes the caller's limit by more than one block.

use std::io::Cursor;

use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};

/// The frame magic.
pub const MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
/// Largest zstd block.
pub const MAX_BLOCK: usize = 128 * 1024;
/// Largest window accepted (memory bound for the decoder's history).
pub const MAX_WINDOW: u64 = 64 * 1024 * 1024;

/// A malformed, unsupported or oversized frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZstdError(pub String);

impl std::fmt::Display for ZstdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn err<T>(m: impl Into<String>) -> Result<T, ZstdError> {
    Err(ZstdError(m.into()))
}

/// `(offset of the first block, declared size, has checksum)`.
pub fn header(frame: &[u8]) -> Result<(usize, Option<u64>, bool), ZstdError> {
    if frame.len() < 6 || frame[..4] != MAGIC {
        return err("not a zstd frame");
    }
    let fhd = frame[4];
    if fhd & 0x08 != 0 {
        return err("zstd frame header has its reserved bit set");
    }
    let single = (fhd >> 5) & 1 == 1;
    let dict_size = [0usize, 1, 2, 4][(fhd & 3) as usize];
    let fcs_size = [if single { 1usize } else { 0 }, 2, 4, 8][(fhd >> 6) as usize];
    let mut offset = 5 + if single { 0 } else { 1 };
    if offset + dict_size + fcs_size > frame.len() {
        return err("zstd: truncated frame header");
    }
    if dict_size > 0 && frame[offset..offset + dict_size].iter().any(|&b| b != 0) {
        return err("zstd frame needs a dictionary");
    }
    offset += dict_size;
    let mut size = None;
    if fcs_size > 0 {
        let mut v = 0u64;
        for (i, b) in frame[offset..offset + fcs_size].iter().enumerate() {
            v |= (*b as u64) << (8 * i);
        }
        size = Some(v + if fcs_size == 2 { 256 } else { 0 });
    }
    if !single {
        let wd = frame[5];
        let exponent = (wd >> 3) as u32;
        let window_log = 10 + exponent;
        let base = 1u64 << window_log;
        let window = base + (base / 8) * (wd & 7) as u64;
        if window > MAX_WINDOW {
            return err(format!("zstd: window of {window} bytes is larger than Splice decodes"));
        }
    }
    Ok((offset + fcs_size, size, fhd & 0x04 != 0))
}

/// Where the frame ends, from its block headers.
pub fn frame_end(frame: &[u8], mut offset: usize, checksum: bool) -> Result<usize, ZstdError> {
    loop {
        if offset + 3 > frame.len() {
            return err("zstd: truncated block header");
        }
        let h = frame[offset] as usize | (frame[offset + 1] as usize) << 8 | (frame[offset + 2] as usize) << 16;
        offset += 3;
        let (last, kind, size) = (h & 1, (h >> 1) & 3, h >> 3);
        if kind == 3 {
            return err("zstd: reserved block type");
        }
        if size > MAX_BLOCK {
            return err("zstd: block larger than 128 KiB");
        }
        offset += if kind == 1 { 1 } else { size };
        if offset > frame.len() {
            return err("zstd: truncated block");
        }
        if last == 1 {
            break;
        }
    }
    if checksum {
        offset += 4;
        if offset > frame.len() {
            return err("zstd: truncated frame checksum");
        }
    }
    Ok(offset)
}

/// `frame_length`: the frame's length when the input is exactly one frame.
pub fn frame_length(frame: &[u8]) -> Result<usize, ZstdError> {
    if frame.len() >= 5 && frame[..4] == MAGIC && frame[4] & 0x03 != 0 {
        return err("zstd frame uses a dictionary");
    }
    let (offset, _, checksum) = header(frame)?;
    let end = frame_end(frame, offset, checksum)?;
    if end != frame.len() {
        return err(format!("{} byte(s) follow the zstd frame", frame.len() - end));
    }
    Ok(end)
}

/// A decoder error in the reference's words where the cause is the same one it names.
fn describe(debug: &str, display: &str) -> String {
    let what = if debug.contains("TooManyBytesGenerated") {
        "block output too large"
    } else if debug.contains("DecompressedSizeTooLarge") {
        "frame size does not match its header"
    } else if debug.contains("ExtraBits") {
        "the sequence bitstream is not fully consumed"
    } else if debug.contains("LiteralsSectionParseError") && debug.contains("NotEnoughBytes") {
        "truncated literals header"
    } else {
        "the frame is damaged"
    };
    format!("zstd: {what} ({display})")
}

/// Decompress exactly one frame, refusing output over `max_output` bytes.
pub fn decompress(frame: &[u8], max_output: usize) -> Result<Vec<u8>, ZstdError> {
    if frame.len() < 4 || frame[..4] != MAGIC {
        return err("not a zstd frame");
    }
    let (offset, declared, checksum) = header(frame)?;
    if declared.is_some_and(|d| d > max_output as u64) {
        return err(format!("zstd frame declares {} bytes, over the {max_output} byte limit", declared.unwrap_or(0)));
    }
    if frame[4] & 0x20 != 0 && declared.is_some_and(|d| d > MAX_WINDOW) {
        // A single-segment frame's window is its whole content.
        return err("zstd: frame is larger than Splice decodes");
    }
    let end = frame_end(frame, offset, checksum)?;
    // One frame and nothing after it, as `frame_length` (the writer's check) holds.
    if end != frame.len() {
        return err(format!("{} byte(s) follow the zstd frame", frame.len() - end));
    }
    let mut source = Cursor::new(&frame[..end]);
    let mut decoder = FrameDecoder::new();
    decoder.init(&mut source).map_err(|e| ZstdError(format!("zstd: {e}")))?;
    let mut out: Vec<u8> = Vec::new();
    let mut blocks = 0usize;
    loop {
        let finished = decoder
            .decode_blocks(&mut source, BlockDecodingStrategy::UptoBlocks(1))
            .map_err(|e| ZstdError(describe(&format!("{e:?}"), &e.to_string())))?;
        blocks += 1;
        if let Some(chunk) = decoder.collect() {
            out.extend_from_slice(&chunk);
        }
        if out.len() > max_output {
            return err(format!("zstd output exceeds {max_output} bytes"));
        }
        if finished || decoder.is_finished() {
            break;
        }
        if blocks > frame.len() + 1 {
            return err("zstd: the frame is damaged");
        }
    }
    if let Some(chunk) = decoder.collect() {
        out.extend_from_slice(&chunk);
    }
    if out.len() > max_output {
        return err(format!("zstd output exceeds {max_output} bytes"));
    }
    if declared.is_some_and(|d| d != out.len() as u64) {
        return err("zstd: frame size does not match its header");
    }
    if checksum {
        let stored = decoder.get_checksum_from_data();
        let calculated = decoder.get_calculated_checksum();
        if stored.is_none() || stored != calculated {
            return err("zstd: frame checksum does not match (the data is damaged)");
        }
    }
    Ok(out)
}

/// One frame holding `payload` in raw blocks (single segment, size declared, no checksum).
pub fn raw_frame(payload: &[u8]) -> Result<Vec<u8>, ZstdError> {
    let size = payload.len();
    let mut out = MAGIC.to_vec();
    if size < 256 {
        out.extend([0x20, size as u8]);
    } else if size < 65536 + 256 {
        out.push(0x60);
        out.extend(((size - 256) as u16).to_le_bytes());
    } else if size <= u32::MAX as usize {
        out.push(0xA0);
        out.extend((size as u32).to_le_bytes());
    } else {
        return err("payload too large for one zstd frame written here");
    }
    let mut position = 0;
    loop {
        let chunk = &payload[position..(position + MAX_BLOCK).min(size)];
        position += chunk.len();
        let last = position >= size;
        let h = (chunk.len() << 3) | last as usize;
        out.extend([(h & 0xff) as u8, ((h >> 8) & 0xff) as u8, ((h >> 16) & 0xff) as u8]);
        out.extend_from_slice(chunk);
        if last {
            return Ok(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_frames_round_trip_and_bound() {
        for n in [0usize, 5, 255, 256, 70_000, 300_000] {
            let data: Vec<u8> = (0..n).map(|i| (i * 7) as u8).collect();
            let f = raw_frame(&data).unwrap();
            assert_eq!(decompress(&f, n).unwrap(), data);
            if n > 0 {
                assert!(decompress(&f, n - 1).is_err());
            }
            assert_eq!(frame_length(&f).unwrap(), f.len());
        }
    }

    #[test]
    fn truncation_and_trailing_bytes_are_refused() {
        let f = raw_frame(b"hello world").unwrap();
        for cut in 0..f.len() {
            assert!(decompress(&f[..cut], 100).is_err());
        }
        let mut longer = f.clone();
        longer.push(0);
        assert!(frame_length(&longer).is_err());
        // The decoder holds to it too: a second frame is not silently dropped.
        let mut two = f.clone();
        two.extend(raw_frame(b"more").unwrap());
        assert!(decompress(&two, 100).unwrap_err().0.contains("follow the zstd frame"));
        assert!(decompress(&longer, 100).is_err());
    }
}
