//! Synthetic RAW files for tests and benchmarks (no camera files, no vendor code): the
//! reference's `write_synthetic_dng` (same patches, marker, tags and colour matrix) extended
//! with 8/10/14-bit packing, lossless JPEG tiles, a linearisation table and big sizes, and a
//! 16-bit RGB TIFF writer (what vendor tools stage).

use std::path::{Path, PathBuf};

/// The reference's six linear patches in a 3×2 grid.
pub const DEFAULT_PATCHES: [[f64; 3]; 6] = [
    [0.18, 0.18, 0.18],
    [0.45, 0.08, 0.07],
    [0.09, 0.38, 0.10],
    [0.08, 0.16, 0.48],
    [1.25, 0.72, 0.52],
    [0.06, 0.06, 0.06],
];

/// XYZ (D65) → linear sRGB: ColorMatrix1 of the synthetic camera (so camera RGB is sRGB).
pub const XYZ_TO_SRGB_D65: [[f64; 3]; 3] =
    [[3.2404542, -1.5371385, -0.4985314], [-0.9692660, 1.8760108, 0.0415560], [0.0556434, -0.2040259, 1.0572252]];

/// How a synthetic DNG is written.
#[derive(Clone, Debug)]
pub struct DngSpec {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u32,
    pub cfa: [u8; 4],
    pub black: u32,
    pub white: Option<u32>,
    pub patches: Vec<[f64; 3]>,
    pub fps: (i32, i32),
    pub timecode: [u8; 4],
    pub reel: String,
    pub camera: String,
    pub as_shot_neutral: [f64; 3],
    pub baseline_exposure: f64,
    pub frame_index: u32,
    pub big_endian: bool,
    pub iso: Option<u16>,
    /// Lossless JPEG (compression 7) in tiles of this size (two components per row, as most
    /// cameras write); `None`: one uncompressed strip.
    pub ljpeg_tile: Option<(u32, u32)>,
    /// A linearisation table: each sample is stored as the index of the table entry nearest
    /// the code it should have.
    pub linearization: Option<Vec<u16>>,
}

impl Default for DngSpec {
    fn default() -> Self {
        DngSpec {
            width: 96,
            height: 64,
            bit_depth: 12,
            cfa: [0, 1, 1, 2],
            black: 64,
            white: None,
            patches: DEFAULT_PATCHES.to_vec(),
            fps: (24, 1),
            timecode: [1, 0, 0, 0],
            reel: "A001".into(),
            camera: "Splice Synthetic CinemaDNG".into(),
            as_shot_neutral: [1.0, 1.0, 1.0],
            baseline_exposure: 0.0,
            frame_index: 0,
            big_endian: false,
            iso: Some(800),
            ljpeg_tile: None,
            linearization: None,
        }
    }
}

/// A scratch folder under `$TMPDIR` (or the system's temporary folder).
pub fn scratch_dir(name: &str) -> PathBuf {
    let base = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("splice-raw-{name}-{}-{:?}", std::process::id(), std::thread::current().id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch folder");
    dir
}

/// The sensor codes of a spec (row-major), as the reference computes them.
pub fn samples(s: &DngSpec) -> Vec<u16> {
    let (w, h) = (s.width as usize, s.height as usize);
    let white = s.white.unwrap_or(if s.bit_depth >= 16 { 65535 } else { (1 << s.bit_depth) - 1 }) as f64;
    let span = white - s.black as f64;
    let col_w = (w / 3).max(1);
    let row_h = (h / 2).max(1);
    let marker_x = ((s.frame_index * 4) as usize) % 4usize.max(w.saturating_sub(8));
    let mut out = vec![0u16; w * h];
    for y in 0..h {
        let py = if y < row_h { 0 } else { 1 };
        for x in 0..w {
            let px = (x / col_w).min(2);
            let mut rgb = s.patches[(py * 3 + px) % s.patches.len()];
            if y < 4 && (marker_x..marker_x + 4).contains(&x) {
                rgb = [0.95; 3];
            }
            let ch = s.cfa[((y & 1) << 1) | (x & 1)] as usize;
            let lin = rgb[ch].max(0.0);
            let code = (s.black as f64 + lin * span).round_ties_even();
            out[y * w + x] = code.clamp(0.0, white) as u16;
        }
    }
    out
}

fn pack(samples: &[u16], bits: u32, big_endian: bool) -> Vec<u8> {
    match bits {
        8 => samples.iter().map(|&v| v as u8).collect(),
        16 => samples.iter().flat_map(|&v| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() }).collect(),
        _ => {
            let mut out = Vec::with_capacity(samples.len() * bits as usize / 8 + 1);
            let (mut acc, mut n) = (0u64, 0u32);
            for &v in samples {
                acc = (acc << bits) | (v as u64 & ((1 << bits) - 1));
                n += bits;
                while n >= 8 {
                    out.push((acc >> (n - 8)) as u8);
                    n -= 8;
                }
            }
            if n > 0 {
                out.push((acc << (8 - n)) as u8);
            }
            out
        }
    }
}

/// A TIFF entry: tag, type, count, payload bytes.
pub type Entry = (u16, u16, u32, Vec<u8>);

/// Writes a single-IFD TIFF with `entries` and `data` blocks (offset tags listed in
/// `offset_tags` get the data blocks' offsets, one per block, in order).
pub fn write_tiff(big_endian: bool, mut entries: Vec<Entry>, offset_tag: u16, blocks: &[Vec<u8>]) -> Vec<u8> {
    let u16b = |v: u16| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
    let u32b = |v: u32| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
    // The offsets entry, patched below.
    entries.retain(|e| e.0 != offset_tag);
    entries.push((offset_tag, 4, blocks.len() as u32, vec![0; 4 * blocks.len()]));
    entries.sort_by_key(|e| e.0);
    let header = 8usize;
    let ifd_size = 2 + entries.len() * 12 + 4;
    let extra_offset = header + ifd_size;
    let mut extra: Vec<u8> = Vec::new();
    let mut ifd: Vec<u8> = Vec::new();
    ifd.extend(u16b(entries.len() as u16));
    let mut patch_at = None;
    for (tag, typ, count, payload) in &entries {
        ifd.extend(u16b(*tag));
        ifd.extend(u16b(*typ));
        ifd.extend(u32b(*count));
        if payload.len() <= 4 {
            if *tag == offset_tag {
                patch_at = Some((header + ifd.len(), true));
            }
            let mut p = payload.clone();
            p.resize(4, 0);
            ifd.extend(p);
        } else {
            let off = extra_offset + extra.len();
            if *tag == offset_tag {
                patch_at = Some((off, false));
            }
            extra.extend(payload);
            if extra.len() % 2 == 1 {
                extra.push(0);
            }
            ifd.extend(u32b(off as u32));
        }
    }
    ifd.extend(u32b(0));
    let mut out = Vec::new();
    out.extend(if big_endian { b"MM" } else { b"II" });
    out.extend(u16b(42));
    out.extend(u32b(header as u32));
    out.extend(ifd);
    out.extend(extra);
    let (at, _) = patch_at.expect("offset tag");
    for (i, b) in blocks.iter().enumerate() {
        let off = out.len() as u32;
        out[at + 4 * i..at + 4 * i + 4].copy_from_slice(&u32b(off));
        out.extend(b);
        if out.len() % 2 == 1 {
            out.push(0);
        }
    }
    out
}

/// Encodes a synthetic DNG.
pub fn dng_bytes(s: &DngSpec) -> Vec<u8> {
    let e = s.big_endian;
    let u16b = |v: u16| if e { v.to_be_bytes().to_vec() } else { v.to_le_bytes().to_vec() };
    let u32b = |v: u32| if e { v.to_be_bytes().to_vec() } else { v.to_le_bytes().to_vec() };
    let i32b = |v: i32| if e { v.to_be_bytes().to_vec() } else { v.to_le_bytes().to_vec() };
    let text = |t: &str| {
        let mut b = t.as_bytes().to_vec();
        b.push(0);
        b
    };
    let white = s.white.unwrap_or(if s.bit_depth >= 16 { 65535 } else { (1 << s.bit_depth) - 1 });
    let mut codes = samples(s);
    if let Some(table) = &s.linearization {
        // Store the index whose table entry is nearest the wanted code.
        for c in &mut codes {
            let want = *c;
            *c = table
                .iter()
                .enumerate()
                .min_by_key(|(_, v)| (**v as i32 - want as i32).abs())
                .map_or(0, |(i, _)| i as u16);
        }
    }
    let bcd = |v: u8| ((v.min(99) / 10) << 4) | (v.min(99) % 10);
    let [h, m, sec, f] = s.timecode;
    let tc = vec![bcd(f), bcd(sec), bcd(m), bcd(h), 0, 0, 0, 0];
    let srat = |v: f64, d: i32| [i32b((v * d as f64).round() as i32), i32b(d)].concat();
    let cm1: Vec<u8> = XYZ_TO_SRGB_D65.iter().flatten().flat_map(|v| srat(*v, 10000)).collect();
    let asn: Vec<u8> = s
        .as_shot_neutral
        .iter()
        .flat_map(|v| [u32b(((v * 10000.0).round() as u32).max(1)), u32b(10000)].concat())
        .collect();
    let mut entries: Vec<Entry> = vec![
        (254, 4, 1, u32b(0)),
        (256, 4, 1, u32b(s.width)),
        (257, 4, 1, u32b(s.height)),
        (258, 3, 1, u16b(s.bit_depth as u16)),
        (262, 3, 1, u16b(32803)),
        (271, 2, 7, text("Splice")),
        (272, 2, s.camera.len() as u32 + 1, text(&s.camera)),
        (277, 3, 1, u16b(1)),
        (33421, 3, 2, [u16b(2), u16b(2)].concat()),
        (33422, 1, 4, s.cfa.to_vec()),
        (50706, 1, 4, vec![1, 4, 0, 0]),
        (50708, 2, s.camera.len() as u32 + 1, text(&s.camera)),
        (50714, 4, 1, u32b(s.black)),
        (50717, 4, 1, u32b(white)),
        (50721, 10, 9, cm1),
        (50728, 5, 3, asn),
        (50730, 10, 1, srat(s.baseline_exposure, 1000)),
        (50778, 3, 1, u16b(21)),
        (51043, 1, 8, tc),
        (51044, 10, 1, [i32b(s.fps.0), i32b(s.fps.1)].concat()),
        (51081, 2, s.reel.len() as u32 + 1, text(&s.reel)),
    ];
    if let Some(iso) = s.iso {
        entries.push((34855, 3, 1, u16b(iso)));
    }
    if let Some(table) = &s.linearization {
        entries.push((50712, 3, table.len() as u32, table.iter().flat_map(|v| u16b(*v)).collect()));
    }
    let (w, h) = (s.width as usize, s.height as usize);
    match s.ljpeg_tile {
        None => {
            let pixels = pack(&codes, s.bit_depth, e);
            entries.push((259, 3, 1, u16b(1)));
            entries.push((278, 4, 1, u32b(s.height)));
            entries.push((279, 4, 1, u32b(pixels.len() as u32)));
            write_tiff(e, entries, 273, &[pixels])
        }
        Some((tw, tl)) => {
            let (tw, tl) = (tw as usize, tl as usize);
            let mut tiles = Vec::new();
            for ty in 0..h.div_ceil(tl) {
                for tx in 0..w.div_ceil(tw) {
                    let mut t = vec![0u16; tw * tl];
                    for r in 0..tl {
                        for c in 0..tw {
                            let (y, x) = ((ty * tl + r).min(h - 1), (tx * tw + c).min(w - 1));
                            t[r * tw + c] = codes[y * w + x];
                        }
                    }
                    tiles.push(crate::ljpeg::encode(&t, tw / 2, tl, 2, s.bit_depth as u8));
                }
            }
            let counts: Vec<u8> = tiles.iter().flat_map(|t| u32b(t.len() as u32)).collect();
            entries.push((259, 3, 1, u16b(7)));
            entries.push((322, 4, 1, u32b(tw as u32)));
            entries.push((323, 4, 1, u32b(tl as u32)));
            entries.push((325, 4, tiles.len() as u32, counts));
            write_tiff(e, entries, 324, &tiles)
        }
    }
}

pub fn write_dng(path: &Path, s: &DngSpec) -> std::io::Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(path, dng_bytes(s))
}

/// `frames` numbered DNGs `{prefix}{n:06}.dng` (n from 1), the marker moving per frame.
pub fn write_sequence(dir: &Path, prefix: &str, frames: u32, spec: &DngSpec) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for i in 0..frames {
        let p = dir.join(format!("{prefix}{:06}.dng", i + 1));
        let mut s = spec.clone();
        s.frame_index = i;
        let fps = (spec.fps.0 as f64 / spec.fps.1.max(1) as f64).round().max(1.0) as u32;
        let total = spec.timecode[3] as u32 + i;
        s.timecode = [spec.timecode[0], spec.timecode[1], spec.timecode[2] + (total / fps) as u8, (total % fps) as u8];
        write_dng(&p, &s)?;
        out.push(p);
    }
    Ok(out)
}

/// A 16-bit (or 8-bit) RGB TIFF (`rgb`: `w × h × 3` samples), little-endian, one strip.
pub fn rgb_tiff(w: u32, h: u32, rgb: &[u16], bits: u16) -> Vec<u8> {
    let data: Vec<u8> = if bits == 8 {
        rgb.iter().map(|&v| v as u8).collect()
    } else {
        rgb.iter().flat_map(|v| v.to_le_bytes()).collect()
    };
    let entries: Vec<Entry> = vec![
        (256, 4, 1, w.to_le_bytes().to_vec()),
        (257, 4, 1, h.to_le_bytes().to_vec()),
        (258, 3, 3, [bits.to_le_bytes(), bits.to_le_bytes(), bits.to_le_bytes()].concat()),
        (259, 3, 1, 1u16.to_le_bytes().to_vec()),
        (262, 3, 1, 2u16.to_le_bytes().to_vec()),
        (277, 3, 1, 3u16.to_le_bytes().to_vec()),
        (278, 4, 1, h.to_le_bytes().to_vec()),
        (279, 4, 1, (data.len() as u32).to_le_bytes().to_vec()),
    ];
    write_tiff(false, entries, 273, &[data])
}
