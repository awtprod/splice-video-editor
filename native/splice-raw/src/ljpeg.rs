//! Lossless JPEG (ITU-T T.81 process 14, SOF3): DNG compression 7.
//!
//! The decoder handles 1-4 interleaved components with 1×1 sampling, predictors 1-7, a point
//! transform, restart intervals and Huffman tables up to 16 bits (SSSS 16). Samples come out in
//! scan order (row by row, components interleaved), which is how DNG lays a tile's samples out
//! (a tile may be coded as fewer, wider rows; the stream is read as one run of samples).
//!
//! Memory is bounded by the caller's sample count: decoding stops once that many samples are
//! out, and a frame header larger than the image it codes for is refused.
//!
//! [`encode`] writes predictor-1 streams for test fixtures.

use crate::{Result, malformed};

#[derive(Clone, Default)]
struct Huffman {
    /// Per code length 1-16: the smallest code, the largest code (−1: none), and the index of
    /// the smallest code's value.
    min_code: [i32; 17],
    max_code: [i32; 17],
    val_ptr: [usize; 17],
    values: Vec<u8>,
    defined: bool,
}

impl Huffman {
    fn new(bits: &[u8; 16], values: Vec<u8>) -> Huffman {
        let mut h = Huffman { values, defined: true, ..Default::default() };
        let mut code = 0i32;
        let mut k = 0usize;
        for len in 1..=16 {
            let n = bits[len - 1] as usize;
            if n == 0 {
                h.max_code[len] = -1;
            } else {
                h.val_ptr[len] = k;
                h.min_code[len] = code;
                code += n as i32;
                k += n;
                h.max_code[len] = code - 1;
            }
            code <<= 1;
        }
        h
    }
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u32,
    n: u32,
    /// A marker was met: no more entropy-coded bytes until it is consumed.
    marker: Option<u8>,
    /// Zero bits appended after a marker (lowest in `acc`): look-ahead only. Consuming one
    /// means the scan ended before its picture did.
    pad: u32,
}

impl<'a> Bits<'a> {
    fn fill(&mut self) -> Result<()> {
        while self.n <= 24 {
            let byte = if self.marker.is_some() {
                // Past a marker: zeros, for look-ahead only (see `pad`).
                self.pad += 8;
                0
            } else {
                let b = *self.data.get(self.pos).ok_or_else(|| malformed("Truncated lossless JPEG data"))?;
                self.pos += 1;
                if b == 0xFF {
                    // (Before a marker there may be any number of 0xFF as filling.)
                    let next = loop {
                        let next = *self.data.get(self.pos).ok_or_else(|| malformed("Truncated lossless JPEG data"))?;
                        self.pos += 1;
                        if next != 0xFF {
                            break next;
                        }
                    };
                    if next != 0x00 {
                        self.marker = Some(next);
                        // The marker's bytes are not data.
                        continue;
                    }
                }
                b
            };
            self.acc |= (byte as u32) << (24 - self.n);
            self.n += 8;
        }
        Ok(())
    }

    fn bits(&mut self, k: u32) -> Result<u32> {
        if k == 0 {
            return Ok(0);
        }
        if self.n < k {
            self.fill()?;
        }
        let v = self.acc >> (32 - k);
        self.acc <<= k;
        self.n -= k;
        if self.n < self.pad {
            return Err(malformed("Lossless JPEG data ends before its picture (a marker inside the scan)"));
        }
        Ok(v)
    }

    fn symbol(&mut self, h: &Huffman) -> Result<u8> {
        let mut code = 0i32;
        for len in 1..=16 {
            code = (code << 1) | self.bits(1)? as i32;
            if h.max_code[len] >= 0 && code <= h.max_code[len] && code >= h.min_code[len] {
                let i = h.val_ptr[len] + (code - h.min_code[len]) as usize;
                return h.values.get(i).copied().ok_or_else(|| malformed("Bad lossless JPEG Huffman table"));
            }
        }
        Err(malformed("Bad lossless JPEG Huffman code"))
    }

    fn diff(&mut self, h: &Huffman) -> Result<i32> {
        let s = self.symbol(h)? as u32;
        Ok(match s {
            0 => 0,
            16 => 32768,
            1..=15 => {
                let v = self.bits(s)? as i32;
                if v < (1 << (s - 1)) { v - (1 << s) + 1 } else { v }
            }
            _ => return Err(malformed("Bad lossless JPEG difference category")),
        })
    }

    /// Restart: drop the remaining bits and consume an RSTn marker.
    fn restart(&mut self) -> Result<()> {
        self.acc = 0;
        self.n = 0;
        self.pad = 0;
        if self.marker.take().is_some_and(|m| (0xD0..=0xD7).contains(&m)) {
            return Ok(());
        }
        // Find the marker in the bytes.
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF && (0xD0..=0xD7).contains(&self.data[self.pos + 1]) {
                self.pos += 2;
                return Ok(());
            }
            self.pos += 1;
        }
        Err(malformed("Missing lossless JPEG restart marker"))
    }
}

fn be16(d: &[u8], at: usize) -> Result<usize> {
    d.get(at..at + 2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]) as usize)
        .ok_or_else(|| malformed("Truncated lossless JPEG header"))
}

/// Decodes up to `count` samples of a lossless JPEG stream, appending them to `out`.
pub fn decode_into(data: &[u8], count: usize, out: &mut Vec<u16>) -> Result<()> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err(malformed("Not a lossless JPEG stream (no SOI)"));
    }
    let mut tables: [Huffman; 4] = Default::default();
    let mut pos = 2;
    let (mut precision, mut rows, mut cols, mut comps) = (0u32, 0usize, 0usize, 0usize);
    let mut comp_ids = [0u8; 4];
    let mut restart = 0usize;
    loop {
        // Skip fill bytes before a marker.
        while data.get(pos) == Some(&0xFF) && data.get(pos + 1) == Some(&0xFF) {
            pos += 1;
        }
        if data.get(pos) != Some(&0xFF) {
            return Err(malformed("Bad lossless JPEG marker"));
        }
        let marker = *data.get(pos + 1).ok_or_else(|| malformed("Truncated lossless JPEG header"))?;
        pos += 2;
        match marker {
            0xD9 => return Err(malformed("Lossless JPEG stream has no scan")),
            0xC4 => {
                let len = be16(data, pos)?;
                let end = pos + len;
                let seg = data.get(pos + 2..end).ok_or_else(|| malformed("Truncated lossless JPEG table"))?;
                let mut i = 0;
                while i < seg.len() {
                    let tc_th = seg[i];
                    let id = (tc_th & 0x0F) as usize;
                    let bits: [u8; 16] = seg
                        .get(i + 1..i + 17)
                        .and_then(|b| b.try_into().ok())
                        .ok_or_else(|| malformed("Truncated lossless JPEG table"))?;
                    let n: usize = bits.iter().map(|&b| b as usize).sum();
                    let values =
                        seg.get(i + 17..i + 17 + n).ok_or_else(|| malformed("Truncated lossless JPEG table"))?;
                    if id > 3 || n > 256 {
                        return Err(malformed("Bad lossless JPEG Huffman table"));
                    }
                    tables[id] = Huffman::new(&bits, values.to_vec());
                    i += 17 + n;
                }
                pos = end;
            }
            0xC3 => {
                let len = be16(data, pos)?;
                let seg =
                    data.get(pos + 2..pos + len).ok_or_else(|| malformed("Truncated lossless JPEG frame header"))?;
                if seg.len() < 6 {
                    return Err(malformed("Truncated lossless JPEG frame header"));
                }
                precision = seg[0] as u32;
                rows = u16::from_be_bytes([seg[1], seg[2]]) as usize;
                cols = u16::from_be_bytes([seg[3], seg[4]]) as usize;
                comps = seg[5] as usize;
                if !(2..=16).contains(&precision) || !(1..=4).contains(&comps) || rows == 0 || cols == 0 {
                    return Err(malformed("Unsupported lossless JPEG frame"));
                }
                if seg.len() < 6 + 3 * comps {
                    return Err(malformed("Truncated lossless JPEG frame header"));
                }
                for c in 0..comps {
                    comp_ids[c] = seg[6 + 3 * c];
                    if seg[7 + 3 * c] != 0x11 {
                        return Err(malformed("Lossless JPEG with subsampled components is not supported"));
                    }
                }
                // A frame much larger than the image it codes for is refused (bounded memory).
                if rows * cols * comps > count.saturating_mul(4).max(1 << 16) {
                    return Err(malformed("Lossless JPEG frame is larger than its tile"));
                }
                pos += len;
            }
            0xC0..=0xCF => return Err(malformed("DNG compression 7 holds a JPEG that is not lossless")),
            0xDD => {
                restart = be16(data, pos + 2)?;
                pos += be16(data, pos)?;
            }
            0xDA => {
                if comps == 0 {
                    return Err(malformed("Lossless JPEG scan before its frame header"));
                }
                let len = be16(data, pos)?;
                let seg =
                    data.get(pos + 2..pos + len).ok_or_else(|| malformed("Truncated lossless JPEG scan header"))?;
                let ns = *seg.first().ok_or_else(|| malformed("Truncated lossless JPEG scan header"))? as usize;
                if ns != comps || seg.len() < 1 + 2 * ns + 3 {
                    return Err(malformed("Lossless JPEG scans that are not interleaved are not supported"));
                }
                let mut table_of = [0usize; 4];
                for c in 0..ns {
                    let id = seg[1 + 2 * c];
                    let k = comp_ids[..comps].iter().position(|&x| x == id).unwrap_or(c);
                    table_of[k] = (seg[2 + 2 * c] >> 4) as usize;
                    if table_of[k] > 3 || !tables[table_of[k]].defined {
                        return Err(malformed("Lossless JPEG scan uses an undefined Huffman table"));
                    }
                }
                let predictor = seg[1 + 2 * ns] as u32;
                let pt = (seg[3 + 2 * ns] & 0x0F) as u32;
                if !(1..=7).contains(&predictor) || pt >= precision {
                    return Err(malformed("Unsupported lossless JPEG predictor"));
                }
                pos += len;
                return scan(
                    &data[pos..],
                    &tables,
                    &table_of,
                    Scan { rows, cols, comps, precision, predictor, pt, restart },
                    count,
                    out,
                );
            }
            _ => {
                // APPn, COM, DQT...: skip.
                pos += be16(data, pos)?;
            }
        }
    }
}

struct Scan {
    rows: usize,
    cols: usize,
    comps: usize,
    precision: u32,
    predictor: u32,
    pt: u32,
    restart: usize,
}

fn scan(
    data: &[u8],
    tables: &[Huffman; 4],
    table_of: &[usize; 4],
    s: Scan,
    count: usize,
    out: &mut Vec<u16>,
) -> Result<()> {
    let mut bits = Bits { data, pos: 0, acc: 0, n: 0, marker: None, pad: 0 };
    let width = s.cols * s.comps;
    let mut prev = vec![0i32; width];
    let mut cur = vec![0i32; width];
    let initial = 1i32 << (s.precision - s.pt - 1);
    let mask = 0xFFFFi32;
    let mut written = 0usize;
    // Restart intervals count MCUs (one pixel of every component).
    let mut mcus = 0usize;
    // The first line, and the line a restart interval begins on, predict from the left; the
    // first pixel after the start or a restart takes the initial value.
    let mut first_row = true;
    for _y in 0..s.rows {
        for x in 0..s.cols {
            let mut fresh = mcus == 0;
            if s.restart > 0 && mcus > 0 && mcus.is_multiple_of(s.restart) {
                bits.restart()?;
                first_row = true;
                fresh = true;
            }
            mcus += 1;
            for c in 0..s.comps {
                let i = x * s.comps + c;
                let diff = bits.diff(&tables[table_of[c]])?;
                let pred = if fresh || (first_row && x == 0) {
                    initial
                } else if first_row {
                    cur[i - s.comps]
                } else if x == 0 {
                    prev[i]
                } else {
                    let (ra, rb, rc) = (cur[i - s.comps], prev[i], prev[i - s.comps]);
                    match s.predictor {
                        1 => ra,
                        2 => rb,
                        3 => rc,
                        4 => ra + rb - rc,
                        5 => ra + ((rb - rc) >> 1),
                        6 => rb + ((ra - rc) >> 1),
                        _ => (ra + rb) >> 1,
                    }
                };
                cur[i] = (pred + diff) & mask;
            }
        }
        for &v in &cur {
            if written == count {
                return Ok(());
            }
            out.push(((v << s.pt) & mask) as u16);
            written += 1;
        }
        first_row = false;
        std::mem::swap(&mut prev, &mut cur);
    }
    Ok(())
}

/// Writes a predictor-1 lossless JPEG of `rows` × `cols` pixels with `comps` interleaved
/// components (`samples` in scan order) at `precision` bits (test fixtures).
pub fn encode(samples: &[u16], cols: usize, rows: usize, comps: usize, precision: u8) -> Vec<u8> {
    assert_eq!(samples.len(), cols * rows * comps);
    // Symbols 0-14 take 4-bit codes, 15 and 16 6-bit codes.
    let mut bits = [0u8; 16];
    bits[3] = 15;
    bits[5] = 2;
    let values: Vec<u8> = (0..=16).collect();
    let mut codes = [(0u32, 0u32); 17];
    for (s, c) in codes.iter_mut().enumerate().take(15) {
        *c = (s as u32, 4);
    }
    codes[15] = (0b111100, 6);
    codes[16] = (0b111101, 6);
    let mut out = vec![0xFF, 0xD8];
    out.extend([0xFF, 0xC4]);
    out.extend(((2 + 1 + 16 + values.len()) as u16).to_be_bytes());
    out.push(0x00);
    out.extend(bits);
    out.extend(&values);
    out.extend([0xFF, 0xC3]);
    out.extend(((8 + 3 * comps) as u16).to_be_bytes());
    out.push(precision);
    out.extend((rows as u16).to_be_bytes());
    out.extend((cols as u16).to_be_bytes());
    out.push(comps as u8);
    for c in 0..comps {
        out.extend([c as u8 + 1, 0x11, 0]);
    }
    out.extend([0xFF, 0xDA]);
    out.extend(((6 + 2 * comps) as u16).to_be_bytes());
    out.push(comps as u8);
    for c in 0..comps {
        out.extend([c as u8 + 1, 0x00]);
    }
    out.extend([1, 0, 0]);
    let mut w = Writer { acc: 0, n: 0 };
    let initial = 1i32 << (precision - 1);
    let width = cols * comps;
    for y in 0..rows {
        for x in 0..cols {
            for c in 0..comps {
                let i = y * width + x * comps + c;
                let pred = if x == 0 {
                    if y == 0 { initial } else { samples[i - width] as i32 }
                } else {
                    samples[i - comps] as i32
                };
                let mut d = samples[i] as i32 - pred;
                // Modulo 2^16, into −32767..32768.
                d = ((d + 32767).rem_euclid(65536)) - 32767;
                let s = if d == 0 { 0 } else { 32 - (d.unsigned_abs()).leading_zeros() };
                let (code, len) = codes[s as usize];
                w.put(&mut out, code, len);
                if (1..16).contains(&s) {
                    let v = if d < 0 { (d + (1 << s) - 1) as u32 } else { d as u32 };
                    w.put(&mut out, v, s);
                }
            }
        }
    }
    if w.n > 0 {
        let pad = 8 - w.n;
        w.put(&mut out, (1 << pad) - 1, pad);
    }
    out.extend([0xFF, 0xD9]);
    out
}

struct Writer {
    acc: u64,
    n: u32,
}

impl Writer {
    fn put(&mut self, out: &mut Vec<u8>, v: u32, k: u32) {
        self.acc = (self.acc << k) | (v as u64 & ((1u64 << k) - 1));
        self.n += k;
        while self.n >= 8 {
            let b = (self.acc >> (self.n - 8)) as u8;
            out.push(b);
            if b == 0xFF {
                out.push(0);
            }
            self.n -= 8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_component_count_and_extremes() {
        for comps in 1..=4 {
            let (cols, rows) = (13, 7);
            let samples: Vec<u16> = (0..cols * rows * comps)
                .map(|i| ((i * 7919) % 4096) as u16 ^ if i % 11 == 0 { 4095 } else { 0 })
                .collect();
            let data = encode(&samples, cols, rows, comps, 12);
            let mut out = Vec::new();
            decode_into(&data, samples.len(), &mut out).unwrap();
            assert_eq!(out, samples, "{comps} components");
        }
        let samples: Vec<u16> = (0..64).map(|i| if i % 2 == 0 { 0 } else { 65535 }).collect();
        let data = encode(&samples, 8, 8, 1, 16);
        let mut out = Vec::new();
        decode_into(&data, 64, &mut out).unwrap();
        assert_eq!(out, samples);
    }

    /// A scan cut short by a marker (here the end of image) is refused: the zeros read past it
    /// for look-ahead would otherwise decode as valid symbols and fill the tile.
    #[test]
    fn a_marker_inside_the_scan_is_an_error_not_zeros() {
        let samples: Vec<u16> = (0..64 * 16).map(|i| (i * 37 % 4096) as u16).collect();
        let good = encode(&samples, 64, 16, 1, 12);
        let mut out = Vec::new();
        decode_into(&good, samples.len(), &mut out).unwrap();
        assert_eq!(out, samples);
        let scan = good.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        for cut in [scan + 14, (scan + good.len()) / 2, good.len() - 4] {
            let mut short = good[..cut].to_vec();
            short.extend([0xFF, 0xD9]);
            let mut out = Vec::new();
            let r = decode_into(&short, samples.len(), &mut out);
            assert!(r.is_err(), "cut at {cut} of {}: decoded {} samples", good.len(), out.len());
        }
    }

    /// Restart markers, with filling bytes before them (T.81, B.1.1.2) as without.
    #[test]
    fn a_restart_marker_may_have_filling_before_it() {
        let (cols, rows) = (16, 12);
        let samples: Vec<u16> = (0..cols * rows).map(|i| (i * 397 % 4096) as u16).collect();
        for filling in 0..3 {
            let mut data = Vec::new();
            // Each line as a picture of its own: every interval begins anew.
            for (y, line) in samples.chunks(cols).enumerate() {
                let one = encode(line, cols, 1, 1, 12);
                let sos = one.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
                if y == 0 {
                    data.extend(&one[..sos]);
                    let sof = data.windows(2).position(|w| w == [0xFF, 0xC3]).unwrap();
                    data[sof + 5..sof + 7].copy_from_slice(&(rows as u16).to_be_bytes());
                    data.extend([0xFF, 0xDD, 0, 4]);
                    data.extend((cols as u16).to_be_bytes());
                    data.extend(&one[sos..sos + 10]);
                } else {
                    data.extend(vec![0xFF; filling]);
                    data.extend([0xFF, 0xD0 + ((y - 1) % 8) as u8]);
                }
                data.extend(&one[sos + 10..one.len() - 2]);
            }
            data.extend([0xFF, 0xD9]);
            let mut out = Vec::new();
            decode_into(&data, samples.len(), &mut out).unwrap_or_else(|e| panic!("{filling} bytes: {e}"));
            assert_eq!(out, samples, "{filling} bytes of filling");
        }
    }

    #[test]
    fn hostile_streams_fail_without_panicking() {
        let samples: Vec<u16> = (0..256).map(|i| (i * 13 % 1024) as u16).collect();
        let good = encode(&samples, 16, 16, 1, 10);
        for cut in 0..good.len() {
            let mut out = Vec::new();
            let _ = decode_into(&good[..cut], 256, &mut out);
            assert!(out.len() <= 256);
        }
        let mut state = 1617u32;
        for _ in 0..2000 {
            let mut bad = good.clone();
            for _ in 0..4 {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let at = (state >> 8) as usize % bad.len();
                bad[at] = (state >> 16) as u8;
            }
            let mut out = Vec::new();
            let _ = decode_into(&bad, 256, &mut out);
            assert!(out.len() <= 256);
        }
    }
}
