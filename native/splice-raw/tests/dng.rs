//! DNG parsing, unpacking and the CPU developer, against the reference itself where Python is
//! available (`raw_bayer.py` in the repository root): the same files, the same numbers.

use std::path::{Path, PathBuf};
use std::process::Command;

use splice_raw::develop::{Develop, Plane, Sensor};
use splice_raw::dng;
use splice_raw::fixtures::{DngSpec, dng_bytes, samples, scratch_dir, write_dng};
use splice_raw::settings::{RawFormat, RawSettings, RawSettingsInput};

/// The Python that runs the reference (`SPLICE_PYTHON`, else `python3`, else `python`).
fn python() -> Option<String> {
    let candidates = std::env::var("SPLICE_PYTHON").into_iter().chain(["python3".to_owned(), "python".to_owned()]);
    candidates.into_iter().find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
}

/// A command for Python with `SPLICE_TEST_FFMPEG`'s folder first on `PATH` (the reference
/// finds `ffmpeg` there).
fn python_cmd(python: &str) -> Command {
    let mut c = Command::new(python);
    if let Ok(ff) = std::env::var("SPLICE_TEST_FFMPEG")
        && let Some(dir) = Path::new(&ff).parent()
    {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let joined =
            std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&path))).unwrap();
        c.env("PATH", joined);
    }
    c
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn plane_of(bytes: &[u8]) -> (dng::DngMeta, Vec<u16>) {
    let meta = dng::parse(bytes, "t.dng").unwrap();
    let plane = dng::bayer_plane(bytes, &meta).unwrap();
    (meta, plane)
}

#[test]
fn every_bit_depth_byte_order_and_layout_unpacks_exactly() {
    for bits in [8, 10, 12, 14, 16] {
        for big_endian in [false, true] {
            let s = DngSpec { bit_depth: bits, big_endian, width: 98, height: 66, black: 4, ..Default::default() };
            let (meta, plane) = plane_of(&dng_bytes(&s));
            assert_eq!((meta.width, meta.height, meta.bits_per_sample), (98, 66, bits));
            assert_eq!(plane, samples(&s), "{bits}-bit big endian {big_endian}");
        }
    }
    // Lossless JPEG tiles (two components per row, edge tiles cropped).
    for bits in [12, 14, 16] {
        let s = DngSpec { bit_depth: bits, width: 100, height: 70, ljpeg_tile: Some((32, 16)), ..Default::default() };
        let (meta, plane) = plane_of(&dng_bytes(&s));
        assert_eq!(meta.compression, 7);
        assert!(meta.builtin_decodable);
        assert_eq!(plane, samples(&s), "lossless JPEG {bits}-bit");
    }
    // A linearisation table: stored indices come out as the table's values.
    let table: Vec<u16> = (0..1024u32).map(|i| (i * i / 256) as u16).collect();
    let s = DngSpec {
        bit_depth: 10,
        black: 0,
        white: Some(4092),
        linearization: Some(table.clone()),
        ..Default::default()
    };
    let (meta, plane) = plane_of(&dng_bytes(&s));
    assert!(meta.linearized);
    let want = samples(&s);
    for (got, want) in plane.iter().zip(&want) {
        let nearest = table.iter().min_by_key(|v| (**v as i32 - *want as i32).abs()).unwrap();
        assert_eq!(got, nearest);
    }
}

#[test]
fn metadata_matches_the_fixture() {
    let s = DngSpec {
        iso: Some(1600),
        as_shot_neutral: [0.5, 1.0, 0.8],
        timecode: [1, 2, 3, 4],
        fps: (24000, 1001),
        ..Default::default()
    };
    let meta = dng::parse(&dng_bytes(&s), "t.dng").unwrap();
    assert_eq!(meta.iso, Some(1600));
    assert_eq!(meta.timecode.as_deref(), Some("01:02:03:04"));
    assert_eq!(meta.fps, Some((24000, 1001)));
    assert_eq!(meta.reel.as_deref(), Some("A001"));
    assert_eq!(meta.camera, "Splice Synthetic CinemaDNG");
    assert!(meta.white_balance_known);
    assert_eq!(meta.calibration_illuminant_1, 21);
    assert_eq!(meta.black_level, [64.0; 4]);
    assert_eq!(meta.white_level, 4095.0);
}

/// Hostile files: IFD loops, huge dimensions and counts, bad offsets, truncations, random
/// damage. Nothing panics; every error is an error.
#[test]
fn malformed_files_fail_cleanly() {
    let good = dng_bytes(&DngSpec::default());
    let check = |b: &[u8]| {
        if let Ok(meta) = dng::parse(b, "bad.dng") {
            let _ = dng::bayer_plane(b, &meta);
        }
    };
    // An IFD whose next pointer is itself.
    let mut looped = good.clone();
    let ifd = 8usize;
    let n = u16::from_le_bytes([looped[ifd], looped[ifd + 1]]) as usize;
    let next = ifd + 2 + n * 12;
    looped[next..next + 4].copy_from_slice(&8u32.to_le_bytes());
    // The chain stops where it loops and the image already read is the frame (as the
    // reference): asserted, not just survived.
    let meta = dng::parse(&looped, "loop.dng").expect("a looping chain keeps its first image");
    assert_eq!((meta.width, meta.height), (96, 64));
    assert_eq!(dng::bayer_plane(&looped, &meta).unwrap(), samples(&DngSpec::default()));
    // A SubIFD pointing back at IFD0 is skipped the same way; one pointing at itself too.
    let mut sub = good.clone();
    let tag_at = ifd + 2 + (n - 1) * 12;
    sub[tag_at..tag_at + 2].copy_from_slice(&330u16.to_le_bytes());
    sub[tag_at + 2..tag_at + 4].copy_from_slice(&4u16.to_le_bytes());
    sub[tag_at + 4..tag_at + 8].copy_from_slice(&1u32.to_le_bytes());
    sub[tag_at + 8..tag_at + 12].copy_from_slice(&8u32.to_le_bytes());
    assert!(dng::parse(&sub, "sub.dng").is_ok());
    // Tiles too large for their image are refused before anything is allocated for them.
    let tiled = dng_bytes(&DngSpec { width: 16, height: 16, ljpeg_tile: Some((16, 16)), ..Default::default() });
    let mut huge = tiled.clone();
    let tn = u16::from_le_bytes([huge[ifd], huge[ifd + 1]]) as usize;
    for e in 0..tn {
        let at = ifd + 2 + e * 12;
        let tag = u16::from_le_bytes([huge[at], huge[at + 1]]);
        if tag == 322 || tag == 323 {
            huge[at + 8..at + 12].copy_from_slice(&16384u32.to_le_bytes());
        }
    }
    let meta = dng::parse(&huge, "tiles.dng").unwrap();
    let err = dng::bayer_plane(&huge, &meta).unwrap_err().to_string();
    assert!(err.contains("larger than Splice reads"), "{err}");
    // Huge dimensions.
    let huge = dng_bytes(&DngSpec { width: 16, height: 16, ..Default::default() });
    let mut h = huge.clone();
    for e in 0..n {
        let at = ifd + 2 + e * 12;
        let tag = u16::from_le_bytes([h[at], h[at + 1]]);
        if tag == 256 || tag == 257 {
            h[at + 8..at + 12].copy_from_slice(&100_000u32.to_le_bytes());
        }
        if tag == 273 {
            h[at + 8..at + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        }
    }
    assert!(dng::parse(&h, "huge.dng").unwrap_err().to_string().contains("unsupported dimensions"));
    // A tag declaring a million values.
    let mut c = good.clone();
    for e in 0..n {
        let at = ifd + 2 + e * 12;
        if u16::from_le_bytes([c[at], c[at + 1]]) == 50721 {
            c[at + 4..at + 8].copy_from_slice(&1_000_000u32.to_le_bytes());
        }
    }
    assert!(dng::parse(&c, "bomb.dng").unwrap_err().to_string().contains("declares 1000000 values"));
    // Bad strip offset.
    let mut o = good.clone();
    for e in 0..n {
        let at = ifd + 2 + e * 12;
        if u16::from_le_bytes([o[at], o[at + 1]]) == 273 {
            o[at + 8..at + 12].copy_from_slice(&(good.len() as u32 - 10).to_le_bytes());
        }
    }
    let meta = dng::parse(&o, "o.dng").unwrap();
    assert!(dng::bayer_plane(&o, &meta).is_err());
    for cut in (0..good.len()).step_by(37) {
        check(&good[..cut]);
    }
    let lj = dng_bytes(&DngSpec { ljpeg_tile: Some((32, 16)), ..Default::default() });
    let mut state = 1617u32;
    for base in [&good, &lj] {
        for _ in 0..400 {
            let mut bad = base.clone();
            for _ in 0..6 {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let at = (state >> 8) as usize % bad.len().min(4096);
                bad[at] = (state >> 16) as u8;
            }
            check(&bad);
        }
    }
}

fn settings(json: &str) -> RawSettings {
    let input: RawSettingsInput = serde_json::from_str(json).unwrap();
    RawSettings::normalize(Some(&input), RawFormat::Cinemadng, None).unwrap()
}

const CASES: [&str; 8] = [
    r#"{}"#,
    r#"{"decodeUsing":"clip","exposure":1.0,"iso":800}"#,
    r#"{"decodeUsing":"clip","kelvin":3200,"tint":-60}"#,
    r#"{"decodeUsing":"clip","kelvin":8500,"tint":60,"highlightRecovery":true}"#,
    r#"{"decodeUsing":"clip","iso":1600,"exposure":-0.5,"gamma":"cinemadng_log"}"#,
    r#"{"gamma":"log3g10","colorSpace":"red_wide_gamut"}"#,
    r#"{"gamma":"arri_logc4","colorSpace":"arri_wide_gamut_4"}"#,
    r#"{"decodeUsing":"clip","kelvin":7200,"tint":10,"gamma":"linear","colorSpace":"rec2020","highlightRecovery":true}"#,
];

/// The CPU developer agrees with the reference's `decode_dng_frame` on the same file, to the
/// 16-bit code (rounding at exact halves may differ by one), at every scale.
#[test]
fn cpu_developer_matches_the_reference() {
    let Some(python) = python() else {
        assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none(), "python is required");
        eprintln!("skipped: no python");
        return;
    };
    let dir = scratch_dir("vs-reference");
    let specs = [
        DngSpec { width: 48, height: 32, ..Default::default() },
        DngSpec {
            width: 50,
            height: 34,
            bit_depth: 16,
            cfa: [2, 1, 1, 0],
            black: 200,
            as_shot_neutral: [0.6, 1.0, 0.7],
            baseline_exposure: 0.5,
            ..Default::default()
        },
        DngSpec { width: 40, height: 28, cfa: [1, 0, 2, 1], iso: None, ..Default::default() },
        DngSpec { width: 40, height: 28, bit_depth: 16, cfa: [1, 2, 0, 1], big_endian: true, ..Default::default() },
    ];
    for (i, spec) in specs.iter().enumerate() {
        let path = dir.join(format!("f{i}.dng"));
        write_dng(&path, spec).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let meta = dng::parse(&bytes, "f.dng").unwrap();
        let plane = Plane { width: meta.width, height: meta.height, data: dng::bayer_plane(&bytes, &meta).unwrap() };
        for case in CASES {
            for scale in [1u32, 2, 4] {
                let s = settings(case);
                let d = Develop::new(&Sensor::from(&meta), &s, scale, "f.dng").unwrap();
                let ours = d.develop_cpu(&plane).unwrap();
                let script = format!(
                    "import sys,json; sys.path.insert(0, {root:?}); import raw_bayer as rb, raw_decode as rd\n\
                     s = rd.normalize_raw_settings(json.loads({case:?}), 'cinemadng')\n\
                     w,h,b = rb.decode_dng_frame({path:?}, s, scale={scale})\n\
                     sys.stdout.buffer.write(b)",
                    root = repo_root().display().to_string(),
                    path = path.display().to_string(),
                );
                let out = python_cmd(&python).arg("-c").arg(&script).output().unwrap();
                assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
                let theirs: Vec<u16> =
                    out.stdout.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                assert_eq!(ours.len(), theirs.len(), "spec {i} {case} scale {scale}");
                let worst = ours.iter().zip(&theirs).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
                assert!(worst <= 1, "spec {i} {case} scale {scale}: off by {worst}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Lossless-JPEG DNGs: the reference develops them through FFmpeg's TIFF decoder (which
/// unpacks, linearises and scales the plane to 16 bits) and its own colour pipeline; Splice
/// decodes the lossless JPEG itself. The reference's own test of its FFmpeg route against its
/// built-in unpacker allows 257 16-bit codes (one 8-bit code); FFmpeg rounds the plane to 16
/// bits once more before the curve (measured: at most 14 codes on these frames, 0.05 of an 8-bit code).
#[test]
fn lossless_jpeg_matches_the_reference_ffmpeg_route() {
    let ffmpeg = std::env::var("SPLICE_TEST_FFMPEG").unwrap_or_else(|_| "ffmpeg".into());
    let have_ffmpeg = Command::new(&ffmpeg).arg("-version").output().is_ok_and(|o| o.status.success());
    let Some(python) = python().filter(|_| have_ffmpeg) else {
        assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none(), "python and ffmpeg are required");
        eprintln!("skipped: no python or ffmpeg");
        return;
    };
    let dir = scratch_dir("lj-vs-reference");
    for (i, bits) in [12u32, 14, 16].into_iter().enumerate() {
        let spec = DngSpec { width: 64, height: 48, bit_depth: bits, ljpeg_tile: Some((32, 16)), ..Default::default() };
        let path = dir.join(format!("lj{i}.dng"));
        write_dng(&path, &spec).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let meta = dng::parse(&bytes, "lj.dng").unwrap();
        let plane = Plane { width: meta.width, height: meta.height, data: dng::bayer_plane(&bytes, &meta).unwrap() };
        for case in [CASES[0], CASES[3]] {
            let s = settings(case);
            let ours = Develop::new(&Sensor::from(&meta), &s, 1, "lj.dng").unwrap().develop_cpu(&plane).unwrap();
            let script = format!(
                "import sys,json; sys.path.insert(0, {root:?}); from pathlib import Path; import raw_decode as rd\n\
                 s = rd.normalize_raw_settings(json.loads({case:?}), 'cinemadng')\n\
                 w,h,b = rd.decode_dng(Path({path:?}), s, 1, via_ffmpeg=True)\n\
                 sys.stdout.buffer.write(b)",
                root = repo_root().display().to_string(),
                path = path.display().to_string(),
            );
            let out = python_cmd(&python).arg("-c").arg(&script).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            let theirs: Vec<u16> =
                out.stdout.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            assert_eq!(ours.len(), theirs.len());
            let worst = ours.iter().zip(&theirs).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
            eprintln!("lossless JPEG {bits}-bit {case}: worst {worst}");
            assert!(worst <= 257, "{bits}-bit {case}: off by {worst}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sensor whose colours are not laid out two by two (X-Trans, Quad Bayer), or are others than
/// red, green and blue, is not read as if it were: LibRaw may, or the user is told.
#[test]
fn a_sensor_that_is_not_bayer_is_not_developed_as_one() {
    let good = dng_bytes(&DngSpec::default());
    let entry = |tag: u16| {
        let tag = tag.to_le_bytes();
        good.windows(4).position(|w| w[..2] == tag && matches!(w[2..], [1 | 3, 0])).unwrap()
    };
    let (dim, pattern) = (entry(33421), entry(33422));
    let read = |bytes: &[u8]| splice_raw::dng::parse(bytes, "a.dng").unwrap();
    assert!(read(&good).builtin_decodable);
    let mut other = good.clone();
    other[pattern + 8..pattern + 12].copy_from_slice(&[0, 1, 3, 2]);
    // Four by four: sixteen bytes, elsewhere in the file.
    let mut quad = good.clone();
    let at = quad.len() as u32;
    quad.extend([0, 0, 1, 1, 0, 0, 1, 1, 1, 1, 2, 2, 1, 1, 2, 2]);
    quad[pattern + 4..pattern + 8].copy_from_slice(&16u32.to_le_bytes());
    quad[pattern + 8..pattern + 12].copy_from_slice(&at.to_le_bytes());
    quad[dim + 8..dim + 12].copy_from_slice(&[4, 0, 4, 0]);
    // Four in a row are no square either.
    let mut row = good.clone();
    row[dim + 8..dim + 12].copy_from_slice(&[1, 0, 4, 0]);
    for (what, bytes) in [("other colours", other), ("four by four", quad), ("one by four", row)] {
        let m = read(&bytes);
        assert!(!m.builtin_decodable && m.cfa_name == "not Bayer", "{what}: {} {:?}", m.cfa_name, m.cfa_pattern);
    }
}
