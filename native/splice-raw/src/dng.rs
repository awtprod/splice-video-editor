//! DNG / CinemaDNG frames: metadata (the reference's `parse_dng_bytes`, value for value) and
//! the Bayer plane (`_read_bayer_plane`, plus lossless JPEG and the linearisation table).
//!
//! IFD chains: every IFD is read at most once. A next-IFD chain that comes back to an IFD
//! already read ends there, and the file is parsed from what was read (the reference does the
//! same, so a camera's harmless loop still opens); reading a visited IFD otherwise, or more
//! than [`crate::tiff::MAX_IFDS`], is an error.
//!
//! Limits (the reference's): files up to [`MAX_DNG_BYTES`], sides up to [`MAX_SIDE`], at most
//! [`MAX_PIXELS`] pixels, at most one strip per row, at most the tile grid's tiles. Every
//! offset is checked against the file. A plane is at most `MAX_PIXELS` × 2 bytes.

use std::path::Path;

use crate::tiff::{self, Ifd, Reader, TagPolicy, int_list, scalar_int};
use crate::{Error, Result, malformed};

pub const MAX_DNG_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_SIDE: i64 = 16384;
pub const MAX_PIXELS: i64 = 64_000_000;
pub const MAX_IFD_DEPTH: usize = 4;
pub const MAX_METADATA_VALUES: usize = 64;
pub const MAX_STRING_BYTES: usize = 4096;
pub const MAX_LAYOUT_VALUES: usize = 65536;
pub const MAX_BASELINE_EXPOSURE: f64 = 16.0;

pub const TAG_NEW_SUBFILE_TYPE: u16 = 254;
pub const TAG_IMAGE_WIDTH: u16 = 256;
pub const TAG_IMAGE_LENGTH: u16 = 257;
pub const TAG_BITS_PER_SAMPLE: u16 = 258;
pub const TAG_COMPRESSION: u16 = 259;
pub const TAG_PHOTOMETRIC: u16 = 262;
pub const TAG_MAKE: u16 = 271;
pub const TAG_MODEL: u16 = 272;
pub const TAG_STRIP_OFFSETS: u16 = 273;
pub const TAG_SAMPLES_PER_PIXEL: u16 = 277;
pub const TAG_ROWS_PER_STRIP: u16 = 278;
pub const TAG_STRIP_BYTE_COUNTS: u16 = 279;
pub const TAG_TILE_WIDTH: u16 = 322;
pub const TAG_TILE_LENGTH: u16 = 323;
pub const TAG_TILE_OFFSETS: u16 = 324;
pub const TAG_TILE_BYTE_COUNTS: u16 = 325;
pub const TAG_SUB_IFDS: u16 = 330;
pub const TAG_CFA_REPEAT_DIM: u16 = 33421;
pub const TAG_CFA_PATTERN: u16 = 33422;
pub const TAG_EXIF_IFD: u16 = 34665;
pub const TAG_ISO_SPEED: u16 = 34855;
pub const TAG_DNG_VERSION: u16 = 50706;
pub const TAG_UNIQUE_CAMERA_MODEL: u16 = 50708;
pub const TAG_LINEARIZATION_TABLE: u16 = 50712;
pub const TAG_BLACK_LEVEL: u16 = 50714;
pub const TAG_WHITE_LEVEL: u16 = 50717;
pub const TAG_COLOR_MATRIX_1: u16 = 50721;
pub const TAG_COLOR_MATRIX_2: u16 = 50722;
pub const TAG_AS_SHOT_NEUTRAL: u16 = 50728;
pub const TAG_BASELINE_EXPOSURE: u16 = 50730;
pub const TAG_CALIBRATION_ILLUMINANT_1: u16 = 50778;
pub const TAG_CALIBRATION_ILLUMINANT_2: u16 = 50779;
pub const TAG_OPCODE_LIST_1: u16 = 51008;
pub const TAG_OPCODE_LIST_2: u16 = 51009;
pub const TAG_TIMECODES: u16 = 51043;
pub const TAG_FRAME_RATE: u16 = 51044;
pub const TAG_REEL_NAME: u16 = 51081;
pub const TAG_OPCODE_LIST_3: u16 = 51022;

/// The tags read and how many values each may declare (the reference's `_tag_limit`; the
/// linearisation table, which the reference does not read, may hold one entry per code).
struct DngTags;

impl TagPolicy for DngTags {
    fn limit(&self, tag: u16) -> Option<usize> {
        Some(match tag {
            TAG_STRIP_OFFSETS | TAG_STRIP_BYTE_COUNTS | TAG_TILE_OFFSETS | TAG_TILE_BYTE_COUNTS => MAX_LAYOUT_VALUES,
            TAG_MAKE | TAG_MODEL | TAG_UNIQUE_CAMERA_MODEL | TAG_REEL_NAME => MAX_STRING_BYTES,
            TAG_TIMECODES => 80,
            TAG_LINEARIZATION_TABLE => 65536,
            TAG_NEW_SUBFILE_TYPE
            | TAG_IMAGE_WIDTH
            | TAG_IMAGE_LENGTH
            | TAG_BITS_PER_SAMPLE
            | TAG_COMPRESSION
            | TAG_PHOTOMETRIC
            | TAG_SAMPLES_PER_PIXEL
            | TAG_ROWS_PER_STRIP
            | TAG_TILE_WIDTH
            | TAG_TILE_LENGTH
            | TAG_SUB_IFDS
            | TAG_CFA_REPEAT_DIM
            | TAG_CFA_PATTERN
            | TAG_BLACK_LEVEL
            | TAG_WHITE_LEVEL
            | TAG_COLOR_MATRIX_1
            | TAG_COLOR_MATRIX_2
            | TAG_AS_SHOT_NEUTRAL
            | TAG_BASELINE_EXPOSURE
            | TAG_CALIBRATION_ILLUMINANT_1
            | TAG_CALIBRATION_ILLUMINANT_2
            | TAG_FRAME_RATE
            | TAG_EXIF_IFD
            | TAG_ISO_SPEED => MAX_METADATA_VALUES,
            // Opcode lists are only noted as present (`Reader::present`), not applied: neither
            // are the reference's.
            _ => return None,
        })
    }
}

/// A 3×3 matrix, rows.
pub type Mat3 = [[f64; 3]; 3];

/// One frame's metadata and image layout.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DngMeta {
    #[serde(skip)]
    pub endian: tiff::Endian,
    pub width: u32,
    pub height: u32,
    pub bits_per_sample: u32,
    pub compression: u32,
    pub photometric: u32,
    pub samples_per_pixel: u32,
    /// Colour at each position of the 2×2 repeat (row-major): 0 R, 1 G, 2 B.
    pub cfa_pattern: [u8; 4],
    pub cfa_name: &'static str,
    pub black_level: [f64; 4],
    pub white_level: f64,
    pub color_matrix_1: Option<Mat3>,
    pub color_matrix_2: Option<Mat3>,
    pub calibration_illuminant_1: i64,
    pub calibration_illuminant_2: i64,
    pub as_shot_neutral: Option<[f64; 3]>,
    pub baseline_exposure: f64,
    /// The as-shot white balance estimated from AsShotNeutral (5600 K, 0 without it).
    pub kelvin: f64,
    pub tint: f64,
    /// Frame rate as a fraction.
    pub fps: Option<(i64, i64)>,
    pub timecode: Option<String>,
    pub drop_frame: bool,
    pub reel: Option<String>,
    pub camera: String,
    pub camera_known: bool,
    pub white_balance_known: bool,
    pub iso: Option<i64>,
    /// Decoded here (uncompressed or lossless JPEG Bayer).
    pub builtin_decodable: bool,
    pub compressed: bool,
    /// The file carries a linearisation table (applied when unpacking).
    pub linearized: bool,
    /// The file carries opcode lists (not applied; nor are the reference's).
    pub opcode_lists: bool,
    #[serde(skip)]
    pub layout: Layout,
    #[serde(skip)]
    pub linearization: Option<Vec<u16>>,
}

/// Where the samples are.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub strip_offsets: Vec<i64>,
    pub strip_byte_counts: Vec<i64>,
    pub rows_per_strip: i64,
    pub tile_width: i64,
    pub tile_length: i64,
    pub tile_offsets: Vec<i64>,
    pub tile_byte_counts: Vec<i64>,
}

pub fn cfa_name(cfa: [u8; 4]) -> Option<&'static str> {
    Some(match cfa {
        [0, 1, 1, 2] => "RGGB",
        [1, 0, 2, 1] => "GRBG",
        [1, 2, 0, 1] => "GBRG",
        [2, 1, 1, 0] => "BGGR",
        _ => return None,
    })
}

/// Reads and parses a DNG file.
pub fn read(path: &Path) -> Result<(Vec<u8>, DngMeta)> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let bytes = read_bounded(path, MAX_DNG_BYTES)
        .map_err(|e| match e {
            Error::Io(_, k) => Error::Malformed(format!("Cannot read DNG file {name}: {k}")),
            other => other,
        })?
        .map_err(|size| malformed(format!("{name} is not a valid CinemaDNG file (size {size} bytes)")))?;
    if bytes.len() < 16 {
        return Err(malformed(format!("{name} is not a valid CinemaDNG file (size {} bytes)", bytes.len())));
    }
    let meta = parse(&bytes, &name)?;
    Ok((bytes, meta))
}

/// Reads a file through one handle, at most `limit` bytes: `Ok(Err(n))` when it holds more
/// (`n` is the size seen; reading stops at `limit + 1`, so a growing or replaced file cannot
/// make Splice read past the budget).
pub fn read_bounded(path: &Path, limit: u64) -> Result<std::result::Result<Vec<u8>, u64>> {
    use std::io::Read;
    let f = std::fs::File::open(path).map_err(|e| Error::Io(path.to_path_buf(), e.kind()))?;
    let declared = f.metadata().map(|m| m.len()).unwrap_or(0);
    if declared > limit {
        return Ok(Err(declared));
    }
    let mut bytes = Vec::with_capacity(declared as usize);
    f.take(limit + 1).read_to_end(&mut bytes).map_err(|e| Error::Io(path.to_path_buf(), e.kind()))?;
    if bytes.len() as u64 > limit {
        return Ok(Err(bytes.len() as u64));
    }
    Ok(Ok(bytes))
}

fn area(ifd: &Ifd) -> i64 {
    let w = scalar_int(ifd, TAG_IMAGE_WIDTH, "", false).ok().flatten().unwrap_or(0);
    let h = scalar_int(ifd, TAG_IMAGE_LENGTH, "", false).ok().flatten().unwrap_or(0);
    w.saturating_mul(h)
}

fn matrix(ifd: &Ifd, tag: u16) -> Option<Mat3> {
    let v = ifd.get(&tag)?;
    if v.len() != 9 {
        return None;
    }
    let f = |i| v.float(i).unwrap_or(0.0);
    Some([[f(0), f(1), f(2)], [f(3), f(4), f(5)], [f(6), f(7), f(8)]])
}

/// DNG TimeCodes (SMPTE 12M BCD): `(timecode, drop frame)`.
fn timecode(ifd: &Ifd) -> (Option<String>, bool) {
    let Some(raw) = ifd.get(&TAG_TIMECODES).and_then(|v| v.bytes()) else { return (None, false) };
    if raw.len() < 4 {
        return (None, false);
    }
    let (b0, b1, b2, b3) = (raw[0] as u32, raw[1] as u32, raw[2] as u32, raw[3] as u32);
    let drop = b0 & 0x40 != 0;
    let frames = (b0 & 0x0F) + 10 * ((b0 >> 4) & 0x03);
    let secs = (b1 & 0x0F) + 10 * ((b1 >> 4) & 0x07);
    let mins = (b2 & 0x0F) + 10 * ((b2 >> 4) & 0x07);
    let hours = (b3 & 0x0F) + 10 * ((b3 >> 4) & 0x03);
    if hours > 23 || mins > 59 || secs > 59 || frames > 120 {
        return (None, false);
    }
    let sep = if drop { ';' } else { ':' };
    (Some(format!("{hours:02}:{mins:02}:{secs:02}{sep}{frames:02}")), drop)
}

/// A fraction for a float frame rate (`Fraction(str(v)).limit_denominator(1001)`).
fn limit_denominator(v: f64, max_den: i64) -> (i64, i64) {
    // Best rational approximation by continued fractions, as Python's limit_denominator.
    let (mut p0, mut q0, mut p1, mut q1) = (0i64, 1i64, 1i64, 0i64);
    let mut x = v;
    let mut best = (v.round() as i64, 1);
    for _ in 0..64 {
        let a = x.floor();
        let ai = a as i64;
        let q2 = q0 + ai * q1;
        if q2 > max_den {
            // Semiconvergent check, as Python's.
            let k = (max_den - q0) / q1.max(1);
            let (bp, bq) = (p0 + k * p1, q0 + k * q1);
            let d1 = (bp as f64 / bq as f64 - v).abs();
            let d2 = (p1 as f64 / q1 as f64 - v).abs();
            best = if d2 <= d1 { (p1, q1) } else { (bp, bq) };
            return best;
        }
        let p2 = p0 + ai * p1;
        (p0, q0, p1, q1) = (p1, q1, p2, q2);
        best = (p1, q1);
        let frac = x - a;
        if frac.abs() < 1e-12 {
            break;
        }
        x = 1.0 / frac;
    }
    best
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 { a.abs() } else { gcd(b, a % b) }
}

/// Parses DNG metadata. Any malformed header is [`Error::Malformed`].
pub fn parse(data: &[u8], name: &str) -> Result<DngMeta> {
    let mut r = Reader::new(data, name, DngTags)?;
    let endian = r.endian;
    let (ifd0, mut next) = r.read_ifd(r.first_ifd)?;
    let mut candidates: Vec<Ifd> = vec![ifd0.clone()];

    fn walk_sub(r: &mut Reader<'_, DngTags>, ifd: &Ifd, depth: usize, out: &mut Vec<Ifd>) -> Result<()> {
        if depth >= MAX_IFD_DEPTH {
            return Ok(());
        }
        let offs: Vec<i64> = ifd.get(&TAG_SUB_IFDS).and_then(|v| v.ints()).unwrap_or_default();
        for off in offs {
            if off > 0 && off <= u32::MAX as i64 && !r.seen(off as u32) {
                let (sub, _) = r.read_ifd(off as u32)?;
                out.push(sub.clone());
                walk_sub(r, &sub, depth + 1, out)?;
            }
        }
        Ok(())
    }

    walk_sub(&mut r, &ifd0, 0, &mut candidates)?;
    let mut exif = Ifd::new();
    if let Some(tiff::Value::Int(v)) = ifd0.get(&TAG_EXIF_IFD)
        && v.len() == 1
        && v[0] > 0
        && v[0] <= u32::MAX as i64
        && !r.seen(v[0] as u32)
    {
        // Only ISO is read from it: a damaged EXIF IFD leaves ISO unknown, not the frame unreadable.
        exif = r.read_ifd(v[0] as u32).map(|(t, _)| t).unwrap_or_default();
    }
    while next != 0 && candidates.len() < 16 {
        if r.seen(next) {
            break;
        }
        let (nxt, after) = r.read_ifd(next)?;
        next = after;
        candidates.push(nxt.clone());
        walk_sub(&mut r, &nxt, 0, &mut candidates)?;
    }

    // Prefer the full-resolution CFA IFD (Photometric 32803, SubfileType 0), then the largest CFA
    // IFD, then the largest IFD. Ties keep the first, as Python's max.
    let is_cfa = |i: &Ifd| matches!(i.get(&TAG_PHOTOMETRIC), Some(tiff::Value::Int(v)) if v.as_slice() == [32803]);
    let subfile0 = |i: &Ifd| match i.get(&TAG_NEW_SUBFILE_TYPE) {
        None => true,
        Some(v) => v.len() == 1 && v.int(0) == Some(0),
    };
    let pick = |items: Vec<&Ifd>, key: &dyn Fn(&Ifd) -> (bool, i64)| -> Ifd {
        let mut best: Option<(&Ifd, (bool, i64))> = None;
        for i in items {
            let k = key(i);
            if best.as_ref().is_none_or(|(_, b)| k > *b) {
                best = Some((i, k));
            }
        }
        best.map(|(i, _)| i.clone()).unwrap_or_default()
    };
    let cfa_ifds: Vec<&Ifd> = candidates.iter().filter(|i| is_cfa(i)).collect();
    let primary = if !cfa_ifds.is_empty() {
        pick(cfa_ifds, &|i| (subfile0(i), area(i)))
    } else {
        pick(candidates.iter().collect(), &|i| (false, area(i)))
    };
    let mut merged = ifd0.clone();
    for (k, v) in &primary {
        merged.insert(*k, v.clone());
    }

    let width = scalar_int(&merged, TAG_IMAGE_WIDTH, name, false)?.unwrap_or(0);
    let height = scalar_int(&merged, TAG_IMAGE_LENGTH, name, false)?.unwrap_or(0);
    if !((2..=MAX_SIDE).contains(&width) && (2..=MAX_SIDE).contains(&height) && width * height <= MAX_PIXELS) {
        return Err(malformed(format!("{name} has unsupported dimensions ({width}x{height})")));
    }
    let bps = scalar_int(&merged, TAG_BITS_PER_SAMPLE, name, true)?.unwrap_or(12);
    let compression = scalar_int(&merged, TAG_COMPRESSION, name, false)?.unwrap_or(1);
    let photometric = scalar_int(&merged, TAG_PHOTOMETRIC, name, false)?.unwrap_or(32803);
    let samples = scalar_int(&merged, TAG_SAMPLES_PER_PIXEL, name, false)?.unwrap_or(1);

    let cfa_raw = int_list(&merged, TAG_CFA_PATTERN, name)?;
    let repeat = int_list(&merged, TAG_CFA_REPEAT_DIM, name)?;
    let cfa: [u8; 4] = match cfa_raw[..] {
        [] => [0, 1, 1, 2],
        [a, b, c, d] if (repeat.is_empty() || repeat == [2, 2]) && cfa_raw.iter().all(|v| (0..=255).contains(v)) => {
            [a as u8, b as u8, c as u8, d as u8]
        }
        // Another layout than two by two (X-Trans, Quad Bayer), or no byte pattern: unsupported.
        _ => [255, 255, 255, 255],
    };

    let black_level = match merged.get(&TAG_BLACK_LEVEL) {
        None => [0.0; 4],
        Some(v) if v.is_empty() => [0.0; 4],
        Some(v) => {
            let f = |i| v.float(i).unwrap_or(0.0);
            if v.len() >= 4 { [f(0), f(1), f(2), f(3)] } else { [f(0); 4] }
        }
    };
    let max_val = if (1..=16).contains(&bps) { ((1i64 << bps) - 1) as f64 } else { 65535.0 };
    let white_level = match merged.get(&TAG_WHITE_LEVEL) {
        None => max_val,
        Some(v) if v.is_empty() => max_val,
        Some(v) => {
            let w = v.float(0).unwrap_or(max_val);
            if w <= black_level.iter().cloned().fold(f64::MIN, f64::max) { max_val } else { w }
        }
    };
    let cm1 = matrix(&merged, TAG_COLOR_MATRIX_1);
    let cm2 = matrix(&merged, TAG_COLOR_MATRIX_2);
    let illum1 = scalar_int(&merged, TAG_CALIBRATION_ILLUMINANT_1, name, false)?.filter(|v| *v != 0).unwrap_or(17);
    let illum2 = scalar_int(&merged, TAG_CALIBRATION_ILLUMINANT_2, name, false)?.filter(|v| *v != 0).unwrap_or(21);
    let as_shot_neutral = merged.get(&TAG_AS_SHOT_NEUTRAL).filter(|v| v.len() == 3).and_then(|v| {
        let n = [v.float(0).unwrap_or(1.0), v.float(1).unwrap_or(1.0), v.float(2).unwrap_or(1.0)];
        n.iter().all(|x| *x > 0.0).then_some(n)
    });
    let baseline_exposure = merged
        .get(&TAG_BASELINE_EXPOSURE)
        .filter(|v| v.len() == 1)
        .and_then(|v| v.float(0))
        .unwrap_or(0.0)
        .clamp(-MAX_BASELINE_EXPOSURE, MAX_BASELINE_EXPOSURE);
    let fps = merged.get(&TAG_FRAME_RATE).filter(|v| v.len() == 1).and_then(|v| match v {
        tiff::Value::Rational(r) => {
            let (n, d) = r[0];
            if d == 0 {
                return None;
            }
            let g = gcd(n, d).max(1);
            let (mut n, mut d) = (n / g, d / g);
            if d < 0 {
                (n, d) = (-n, -d);
            }
            (n > 0 && n <= 1000 * d).then_some((n, d))
        }
        tiff::Value::Int(i) => (i[0] > 0 && i[0] <= 1000).then_some((i[0], 1)),
        tiff::Value::Float(f) => {
            let f = f[0];
            (f.is_finite() && f > 0.0 && f <= 1000.0).then(|| limit_denominator(f, 1001))
        }
        _ => None,
    });
    let opcode_lists =
        r.present.iter().any(|t| matches!(*t, TAG_OPCODE_LIST_1 | TAG_OPCODE_LIST_2 | TAG_OPCODE_LIST_3));
    let (tc, drop_frame) = timecode(&merged);
    let reel = merged.get(&TAG_REEL_NAME).and_then(|v| v.text()).filter(|s| !s.is_empty()).map(str::to_owned);
    let unique = merged.get(&TAG_UNIQUE_CAMERA_MODEL).and_then(|v| v.text()).unwrap_or("");
    let camera_model = if !unique.is_empty() {
        unique.to_owned()
    } else {
        [TAG_MAKE, TAG_MODEL]
            .iter()
            .filter_map(|t| merged.get(t).and_then(|v| v.text()).filter(|s| !s.is_empty()))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let camera_model = camera_model.trim().to_owned();
    let mut iso = None;
    for source in [&merged, &exif] {
        if let Ok(Some(v)) = scalar_int(source, TAG_ISO_SPEED, name, true)
            && v > 0
            && v <= 409_600
        {
            iso = Some(v);
            break;
        }
    }

    let layout = Layout {
        strip_offsets: int_list(&primary, TAG_STRIP_OFFSETS, name)?,
        strip_byte_counts: int_list(&primary, TAG_STRIP_BYTE_COUNTS, name)?,
        rows_per_strip: scalar_int(&primary, TAG_ROWS_PER_STRIP, name, false)?.filter(|v| *v != 0).unwrap_or(height),
        tile_width: scalar_int(&primary, TAG_TILE_WIDTH, name, false)?.unwrap_or(0),
        tile_length: scalar_int(&primary, TAG_TILE_LENGTH, name, false)?.unwrap_or(0),
        tile_offsets: int_list(&primary, TAG_TILE_OFFSETS, name)?,
        tile_byte_counts: int_list(&primary, TAG_TILE_BYTE_COUNTS, name)?,
    };
    if layout.strip_offsets.len() as i64 > height || layout.strip_byte_counts.len() as i64 > height {
        return Err(malformed(format!("{name} declares more strips than image rows")));
    }
    let (tw, tl) = (layout.tile_width, layout.tile_length);
    if tw < 0 || tl < 0 || tw > MAX_SIDE || tl > MAX_SIDE {
        return Err(malformed(format!("{name} has unsupported tile size ({tw}x{tl})")));
    }
    if tw > 0 && tl > 0 {
        let total = ((width + tw - 1) / tw) * ((height + tl - 1) / tl);
        if layout.tile_offsets.len() as i64 > total || layout.tile_byte_counts.len() as i64 > total {
            return Err(malformed(format!("{name} declares more tiles than its {total}-tile layout")));
        }
    }
    let linearization = merged.get(&TAG_LINEARIZATION_TABLE).and_then(|v| v.ints()).and_then(|t| {
        (!t.is_empty() && t.iter().all(|v| (0..=65535).contains(v))).then(|| t.iter().map(|&v| v as u16).collect())
    });
    let has_data = !layout.strip_offsets.is_empty() || (!layout.tile_offsets.is_empty() && tw > 0 && tl > 0);
    let builtin_decodable = (compression == 1 || compression == 7)
        && photometric == 32803
        && samples == 1
        && (compression == 7 || [8, 10, 12, 14, 16].contains(&bps))
        && (1..=16).contains(&bps)
        && cfa_name(cfa).is_some()
        && has_data;
    let (kelvin, tint) = crate::color::as_shot_to_kelvin_tint(as_shot_neutral, cm1, cm2, illum1, illum2);
    Ok(DngMeta {
        endian,
        width: width as u32,
        height: height as u32,
        bits_per_sample: bps.clamp(0, 64) as u32,
        compression: compression.clamp(0, u32::MAX as i64) as u32,
        photometric: photometric.clamp(0, u32::MAX as i64) as u32,
        samples_per_pixel: samples.clamp(0, u32::MAX as i64) as u32,
        cfa_pattern: cfa,
        cfa_name: cfa_name(cfa).unwrap_or("not Bayer"),
        black_level,
        white_level,
        color_matrix_1: cm1,
        color_matrix_2: cm2,
        calibration_illuminant_1: illum1,
        calibration_illuminant_2: illum2,
        as_shot_neutral,
        baseline_exposure,
        kelvin,
        tint,
        fps,
        timecode: tc,
        drop_frame,
        reel,
        camera: if camera_model.is_empty() { "CinemaDNG Camera".into() } else { camera_model.clone() },
        camera_known: !camera_model.is_empty(),
        white_balance_known: as_shot_neutral.is_some(),
        iso,
        builtin_decodable,
        compressed: compression != 1,
        linearized: linearization.is_some(),
        opcode_lists,
        layout,
        linearization,
    })
}

// ---------------------------------------------------------------------------------------------
// Unpacking
// ---------------------------------------------------------------------------------------------

/// Unpacks `count` samples (MSB-first packing for 10/12/14 bits, the file's byte order for 16)
/// into `out`.
pub fn unpack(buf: &[u8], count: usize, bps: u32, endian: tiff::Endian, out: &mut Vec<u16>) -> Result<()> {
    match bps {
        16 => {
            let need = count * 2;
            let src = buf.get(..need).ok_or_else(|| malformed("Truncated 16-bit Bayer strip/tile"))?;
            out.extend(src.as_chunks::<2>().0.iter().map(|c| match endian {
                tiff::Endian::Little => u16::from_le_bytes([c[0], c[1]]),
                tiff::Endian::Big => u16::from_be_bytes([c[0], c[1]]),
            }));
        }
        8 => {
            let src = buf.get(..count).ok_or_else(|| malformed("Truncated 8-bit Bayer strip/tile"))?;
            out.extend(src.iter().map(|&b| b as u16));
        }
        10 | 12 | 14 => {
            let need = (count * bps as usize).div_ceil(8);
            let src = buf.get(..need).ok_or_else(|| malformed(format!("Truncated {bps}-bit Bayer strip/tile")))?;
            out.reserve(count);
            if bps == 12 {
                let pairs = count / 2;
                for c in src[..pairs * 3].as_chunks::<3>().0.iter() {
                    let (b0, b1, b2) = (c[0] as u16, c[1] as u16, c[2] as u16);
                    out.push((b0 << 4) | (b1 >> 4));
                    out.push(((b1 & 0x0F) << 8) | b2);
                }
                if count & 1 == 1 {
                    let bi = pairs * 3;
                    out.push(((src[bi] as u16) << 4) | (src[bi + 1] as u16 >> 4));
                }
            } else {
                // A generic MSB-first bit reader (10 and 14 bits).
                let mask = (1u32 << bps) - 1;
                let (mut acc, mut bits, mut i) = (0u64, 0u32, 0usize);
                for _ in 0..count {
                    while bits < bps {
                        acc = (acc << 8) | src[i] as u64;
                        i += 1;
                        bits += 8;
                    }
                    bits -= bps;
                    out.push(((acc >> bits) as u32 & mask) as u16);
                }
            }
        }
        _ => return Err(Error::Unsupported(format!("Unsupported CinemaDNG bit depth: {bps}"))),
    }
    Ok(())
}

fn slice<'a>(data: &'a [u8], off: i64, len: Option<i64>, what: &str) -> Result<&'a [u8]> {
    let len = len.unwrap_or(data.len() as i64 - off);
    if off < 0 || len < 0 || off.checked_add(len).is_none_or(|end| end > data.len() as i64) {
        return Err(malformed(format!("DNG {what} offset out of bounds")));
    }
    Ok(&data[off as usize..(off + len) as usize])
}

/// Decodes one strip or tile's samples (`count` of them) into `out`.
fn segment(seg: &[u8], count: usize, meta: &DngMeta, out: &mut Vec<u16>) -> Result<()> {
    match meta.compression {
        1 => unpack(seg, count, meta.bits_per_sample, meta.endian, out),
        7 => {
            let before = out.len();
            crate::ljpeg::decode_into(seg, count, out)?;
            if out.len() - before < count {
                return Err(malformed("Lossless JPEG tile holds fewer samples than its size"));
            }
            out.truncate(before + count);
            Ok(())
        }
        c => Err(Error::Unsupported(format!("DNG compression {c} is not decoded here"))),
    }
}

/// The full `width × height` Bayer plane from strips or tiles, linearised by the file's table.
pub fn bayer_plane(data: &[u8], meta: &DngMeta) -> Result<Vec<u16>> {
    if !meta.builtin_decodable {
        return Err(Error::Unsupported(format!(
            "compressed DNG (compression={}) requires LibRaw/dcraw_emu",
            meta.compression
        )));
    }
    let (w, h) = (meta.width as usize, meta.height as usize);
    let l = &meta.layout;
    let mut plane: Vec<u16> = Vec::with_capacity(w * h);
    if !l.strip_offsets.is_empty() {
        let rps = l.rows_per_strip.max(1) as usize;
        if l.strip_offsets.len() == 1 {
            let seg = slice(data, l.strip_offsets[0], l.strip_byte_counts.first().copied(), "strip")?;
            segment(seg, w * h, meta, &mut plane)?;
        } else {
            let mut rows_left = h;
            for (i, &off) in l.strip_offsets.iter().enumerate() {
                let rows = rps.min(rows_left);
                if rows == 0 {
                    break;
                }
                let seg = slice(data, off, l.strip_byte_counts.get(i).copied(), "strip")?;
                segment(seg, w * rows, meta, &mut plane)?;
                rows_left -= rows;
            }
            if plane.len() < w * h {
                return Err(malformed("Incomplete DNG strip data"));
            }
        }
    } else {
        let (tw, tl) = (l.tile_width as usize, l.tile_length as usize);
        // Each side may reach 16384 while the image is tiny: the tile itself is bounded too,
        // before anything is allocated for it.
        if tw.saturating_mul(tl) > MAX_PIXELS as usize {
            return Err(malformed(format!("DNG tiles of {tw}x{tl} are larger than Splice reads")));
        }
        let tiles_x = w.div_ceil(tw);
        let tiles_y = h.div_ceil(tl);
        plane.resize(w * h, 0);
        let mut tile = Vec::with_capacity(tw * tl);
        let mut idx = 0;
        for ty in 0..tiles_y {
            let y0 = ty * tl;
            let rh = tl.min(h - y0);
            for tx in 0..tiles_x {
                let x0 = tx * tw;
                let rw = tw.min(w - x0);
                let off = *l.tile_offsets.get(idx).ok_or_else(|| malformed("Missing DNG tile offsets"))?;
                let seg = slice(data, off, l.tile_byte_counts.get(idx).copied(), "tile")?;
                tile.clear();
                segment(seg, tw * tl, meta, &mut tile)?;
                for row in 0..rh {
                    let dst = (y0 + row) * w + x0;
                    plane[dst..dst + rw].copy_from_slice(&tile[row * tw..row * tw + rw]);
                }
                idx += 1;
            }
        }
    }
    plane.truncate(w * h);
    if let Some(table) = &meta.linearization {
        let last = table.len() - 1;
        for v in &mut plane {
            *v = table[(*v as usize).min(last)];
        }
    }
    Ok(plane)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file larger than the budget is refused by its size before it is read.
    #[test]
    fn a_file_past_the_limit_is_refused_by_its_size() {
        let d = crate::fixtures::scratch_dir("bounded-size");
        let p = d.join("big.dng");
        std::fs::write(&p, vec![0u8; 5000]).unwrap();
        assert_eq!(read_bounded(&p, 1000).unwrap(), Err(5000));
        assert_eq!(read_bounded(&p, 5000).unwrap().unwrap().len(), 5000);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A file that grows while it is read (here a FIFO, whose size reads as 0, fed without end):
    /// reading stops at the budget plus one byte.
    #[cfg(unix)]
    #[test]
    fn a_growing_file_is_read_at_most_to_the_limit_plus_one() {
        use std::io::Write;
        let d = crate::fixtures::scratch_dir("bounded-fifo");
        let p = d.join("growing.dng");
        let c = std::ffi::CString::new(p.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: mkfifo(3) with a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let writer_path = p.clone();
        let written = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let count = written.clone();
        let writer = std::thread::spawn(move || {
            let mut f = std::fs::OpenOptions::new().write(true).open(&writer_path).unwrap();
            let chunk = [7u8; 4096];
            // Up to 64 MiB, or until the reader stops reading.
            for _ in 0..(64 << 20) / 4096 {
                if f.write_all(&chunk).is_err() {
                    break;
                }
                count.fetch_add(4096, std::sync::atomic::Ordering::Relaxed);
            }
        });
        let limit = 100_000u64;
        let got = read_bounded(&p, limit).unwrap();
        assert_eq!(got, Err(limit + 1), "stopped at the limit plus one byte");
        // The reader is closed: the writer stops at a full pipe buffer, far below 64 MiB.
        writer.join().unwrap();
        assert!(written.load(std::sync::atomic::Ordering::Relaxed) < limit + (4 << 20));
        let _ = std::fs::remove_dir_all(&d);
    }
}
