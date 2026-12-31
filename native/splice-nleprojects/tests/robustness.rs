//! Hostile input: bombs, deep nesting, entities, truncation and random damage are refused with
//! an error, never a panic or unbounded memory.

use std::io::Write;
use std::path::Path;

use splice_nleprojects::premiere::{OpenOptions, open_project};
use splice_nleprojects::resolve::{Pick, open_drp, zstd};
use splice_nleprojects::{xml, zip};

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// A small deterministic generator (xorshift) so damage is reproducible.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn gzip_bomb_is_refused_without_expanding_it() {
    // 300 MB of zeros compresses to about 300 KB; the reader stops at 250 MB + 1.
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    let block = vec![b' '; 1 << 20];
    for _ in 0..300 {
        e.write_all(&block).unwrap();
    }
    let bomb = e.finish().unwrap();
    assert!(bomb.len() < 1_000_000);
    let err = open_project(&bomb, 0, &OpenOptions::default()).unwrap_err();
    assert!(err.message.contains("expands beyond"), "{err}");
}

#[test]
fn entities_doctype_and_deep_nesting_are_refused() {
    let laughs = b"<?xml version=\"1.0\"?><!DOCTYPE l [<!ENTITY a \"aaaa\"><!ENTITY b \"&a;&a;&a;\">]><PremiereData>&b;</PremiereData>";
    assert!(open_project(&gzip(laughs), 0, &OpenOptions::default()).is_err());
    let deep = format!("<PremiereData>{}{}</PremiereData>", "<a>".repeat(10_000), "</a>".repeat(10_000));
    assert!(open_project(&gzip(deep.as_bytes()), 0, &OpenOptions::default()).is_err());
    assert!(xml::parse(b"<a>&undefined;</a>", xml::Limits::default()).is_err());
}

#[test]
fn damaged_premiere_projects_never_panic() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let mut rng = Rng(0x5eed_1234_abcd_0001);
    let mut refused = 0;
    for name in ["07_transitions.prproj", "29_captions.prproj", "66_eg_text.prproj", "74_subsequence.prproj"] {
        let original = std::fs::read(dir.join(name)).unwrap();
        let xml_bytes = {
            use std::io::Read;
            let mut d = flate2::read::GzDecoder::new(&original[..]);
            let mut v = Vec::new();
            d.read_to_end(&mut v).unwrap();
            v
        };
        for _ in 0..150 {
            // Damage the XML (so it still decompresses) and the compressed bytes.
            let mut x = xml_bytes.clone();
            for _ in 0..1 + rng.next() % 8 {
                let at = (rng.next() as usize) % x.len();
                x[at] = (rng.next() & 0xff) as u8;
            }
            if open_project(&gzip(&x), (rng.next() % 3) as i64, &OpenOptions::default()).is_err() {
                refused += 1;
            }
            let mut g = original.clone();
            let at = (rng.next() as usize) % g.len();
            g[at] ^= 0x5a;
            let _ = open_project(&g, 0, &OpenOptions::default());
            let cut = (rng.next() as usize) % original.len();
            assert!(open_project(&original[..cut], 0, &OpenOptions::default()).is_err() || cut == 0);
        }
    }
    assert!(refused > 0);
}

#[test]
fn damaged_drp_archives_never_panic() {
    let drp = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/sample.drp")).unwrap();
    let mut rng = Rng(0x0dd_ba11_cafe);
    for _ in 0..600 {
        let mut d = drp.clone();
        for _ in 0..1 + rng.next() % 6 {
            let at = (rng.next() as usize) % d.len();
            d[at] = (rng.next() & 0xff) as u8;
        }
        let _ = open_drp(&d, Pick::Index((rng.next() % 2) as i64), None);
        let cut = (rng.next() as usize) % drp.len();
        assert!(open_drp(&drp[..cut], Pick::Index(0), None).is_err());
    }
}

#[test]
fn zip_bomb_member_is_bounded() {
    let big = vec![b' '; 50_000_000];
    let mut body = b"<SM_Project>".to_vec();
    body.extend(&big);
    body.extend(b"</SM_Project>");
    let archive = zip::write(&[("project.xml", &body)]);
    assert!(archive.len() < 200_000);
    let m = zip::members(&archive, 10).unwrap();
    assert_eq!(zip::read(&archive, &m[0], 1_000_000).unwrap().len(), 1_000_001);
}

#[test]
fn zstd_frames_are_bounded_and_checked() {
    // A frame declaring 1 GB is refused before decoding.
    let mut frame = zstd::MAGIC.to_vec();
    frame.push(0xE0);
    frame.extend((1_000_000_000u64).to_le_bytes());
    frame.extend([1, 0, 0]);
    assert!(zstd::decompress(&frame, 64 << 20).unwrap_err().0.contains("declares"));
    // An RLE block bigger than a block is refused.
    let mut rle = zstd::MAGIC.to_vec();
    rle.extend([0x00, 0x70]);
    let h: u32 = (200_000 << 3) | (1 << 1) | 1;
    rle.extend(&h.to_le_bytes()[..3]);
    rle.push(b'A');
    assert!(zstd::decompress(&rle, 1 << 30).is_err());
    // Dictionaries are refused; random damage never panics.
    let mut dict = zstd::MAGIC.to_vec();
    dict.extend([0x21, 0x07, 0x03]);
    assert!(zstd::decompress(&dict, 100).unwrap_err().0.contains("dictionary"));
    let good = zstd::raw_frame(&vec![7u8; 1000]).unwrap();
    let mut rng = Rng(77);
    for _ in 0..2000 {
        let mut d = good.clone();
        let at = 4 + (rng.next() as usize) % (d.len() - 4);
        d[at] = (rng.next() & 0xff) as u8;
        if let Ok(out) = zstd::decompress(&d, 2000) {
            assert!(out.len() <= 2000);
        }
    }
}

/// A zstd backward bitstream whose reads, in order, return `reads` (value, width): the
/// reference's `_bits` (tests/test_resolve.py).
fn bits(reads: &[(u64, u32)]) -> Vec<u8> {
    let total: u32 = reads.iter().map(|r| r.1).sum();
    let mut out = vec![0u8; (total as usize + 8) / 8];
    let mut at = total; // bit position of the next read's top bit + 1
    for &(value, width) in reads {
        at -= width;
        for b in 0..width {
            if value >> b & 1 == 1 {
                let p = (at + b) as usize;
                out[p / 8] |= 1 << (p % 8);
            }
        }
    }
    let p = total as usize;
    out[p / 8] |= 1 << (p % 8);
    out
}

/// One compressed block: `n` raw literals `A`, then `n` sequences coded with RLE tables
/// (literal length 1, offset 1, match length code 52 with its 16 extra bits all set: 131,074).
fn bomb_block(n: usize) -> Vec<u8> {
    let mut body = Vec::new();
    // Raw literals section, 20-bit size format.
    let h = (n << 4) | (3 << 2);
    body.extend([(h & 0xff) as u8, ((h >> 8) & 0xff) as u8, ((h >> 16) & 0xff) as u8]);
    body.extend(std::iter::repeat_n(b'A', n));
    if n < 128 {
        body.push(n as u8);
    } else {
        body.extend([((n >> 8) + 128) as u8, (n & 0xff) as u8]);
    }
    body.extend([0x54, 1, 2, 52]);
    let reads: Vec<(u64, u32)> = (0..n).flat_map(|_| [(0u64, 2u32), (65535, 16)]).collect();
    body.extend(bits(&reads));
    let h = (body.len() << 3) | (2 << 1) | 1;
    let mut block = vec![(h & 0xff) as u8, ((h >> 8) & 0xff) as u8, ((h >> 16) & 0xff) as u8];
    block.extend(body);
    block
}

fn peak_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find(|l| l.starts_with("VmHWM:"))?.split_whitespace().nth(1)?.parse().ok()
}

/// An oversize file given to `open_any` (and `inspect`) is refused without being read: the kind
/// is told from its first bytes and a file over that kind's limit is refused by its size (it was
/// read up to 600 MB first, then up to the limit). Sparse files: no disk is used. Each open runs
/// in a child process (this test binary, filtered to this test) that reports its own peak memory,
/// so tests running beside it in this process cannot move the measure.
#[test]
fn an_oversize_project_is_refused_without_reading_it_whole() {
    const CHILD: &str = "SPLICE_NLE_OVERSIZE_CHILD";
    if let Ok(path) = std::env::var(CHILD) {
        let e =
            splice_nleprojects::cli::open_any(std::path::Path::new(&path), &Default::default()).expect_err("refused");
        println!("REFUSED {}", e.to_string().replace('\n', " "));
        println!("PEAK_KIB {}", peak_rss_kib().unwrap_or(0));
        return;
    }
    let dir = std::env::temp_dir().join(format!("splice-nle-oversize-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, head, words) in [
        ("big.prproj", &b"\x1f\x8b"[..], "Premiere project is too large"),
        ("big.drp", &b"PK\x03\x04"[..], "larger than Splice opens"),
    ] {
        let path = dir.join(name);
        let f = std::fs::File::create(&path).unwrap();
        use std::io::Write;
        (&f).write_all(head).unwrap();
        f.set_len(700 << 20).unwrap();
        drop(f);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "an_oversize_project_is_refused_without_reading_it_whole",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, &path)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{name}: the child failed: {text}{}", String::from_utf8_lossy(&out.stderr));
        // (libtest prints "test <name> ... " before the test's own output, on the same line.)
        let line = |key: &str| text.lines().find_map(|l| l.split_once(key).map(|(_, v)| v.to_string()));
        let refused = line("REFUSED ").unwrap_or_default();
        assert!(refused.contains(words), "{name}: {refused}");
        if cfg!(target_os = "linux") {
            let peak: u64 = line("PEAK_KIB ").and_then(|v| v.trim().parse().ok()).unwrap_or(0);
            // A fresh process opening a 700 MB file: well under the smallest limit (50 MB).
            assert!(peak > 0 && peak < 48 << 10, "{name}: the child's peak memory was {} MiB", peak >> 10);
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_block_decompressing_past_the_block_maximum_is_refused_without_allocating_it() {
    // RUSTSEC-2026-0344: one compressed block whose sequences expand far past
    // Block_Maximum_Size (128 KiB). 20,000 sequences of 131,075 bytes each would be 2.6 GB from
    // a frame of about 65 KB; it must be refused, quickly and without the allocation.
    let mut frame = zstd::MAGIC.to_vec();
    frame.extend([0x00, 0x70]);
    frame.extend(bomb_block(20_000));
    assert!(frame.len() < 128 * 1024);
    let before = peak_rss_kib();
    let started = std::time::Instant::now();
    assert!(zstd::decompress(&frame, 1 << 30).is_err());
    assert!(zstd::decompress(&frame, 64 << 20).is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    if let (Some(a), Some(b)) = (before, peak_rss_kib()) {
        assert!(b.saturating_sub(a) < 300 * 1024, "peak memory grew by {} KiB", b - a);
    }
    // The reference's own case: the first of two sequences already passes the block maximum.
    let mut small = zstd::MAGIC.to_vec();
    small.extend([0x00, 0x70]);
    small.extend(bomb_block(2));
    assert!(zstd::decompress(&small, 1 << 30).is_err());
    // A legal block decodes: a valid sequence well under the maximum.
    let mut ok = zstd::MAGIC.to_vec();
    ok.extend([0x20, 4]);
    let mut body = vec![1 << 3, b'A', 1, 0x54, 1, 2, 0];
    body.extend(bits(&[(0, 2)]));
    let h = (body.len() << 3) | (2 << 1) | 1;
    ok.extend([(h & 0xff) as u8, ((h >> 8) & 0xff) as u8, ((h >> 16) & 0xff) as u8]);
    ok.extend(body);
    assert_eq!(zstd::decompress(&ok, 100).unwrap(), b"AAAA");
}

#[test]
fn refusals_name_the_cause_as_the_reference_does() {
    // A frame declaring fewer bytes than its block holds, and one declaring more.
    for size in [2u8, 4] {
        let mut f = zstd::MAGIC.to_vec();
        f.extend([0x20, size]);
        let h: u32 = (3 << 3) | 1;
        f.extend(&h.to_le_bytes()[..3]);
        f.extend(b"abc");
        assert!(zstd::decompress(&f, 100).unwrap_err().0.contains("does not match"), "size {size}");
    }
}

/// A zip of stored members built by hand: `zip64` writes the Zip64 end record and locator between
/// the directory and the end record, `prefix` data in front, `comment` after the end record.
fn stored_zip(entries: &[(&str, &[u8])], zip64: bool, prefix: &[u8], comment: &[u8]) -> Vec<u8> {
    let mut out = prefix.to_vec();
    let mut central = Vec::new();
    for (name, body) in entries {
        let mut crc = flate2::Crc::new();
        crc.update(body);
        let offset = (out.len() - prefix.len()) as u32;
        out.extend(0x0403_4b50u32.to_le_bytes());
        out.extend([20u8, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend(crc.sum().to_le_bytes());
        out.extend((body.len() as u32).to_le_bytes());
        out.extend((body.len() as u32).to_le_bytes());
        out.extend((name.len() as u16).to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend(name.as_bytes());
        out.extend(*body);
        central.extend(0x0201_4b50u32.to_le_bytes());
        central.extend([20u8, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        central.extend(crc.sum().to_le_bytes());
        central.extend((body.len() as u32).to_le_bytes());
        central.extend((body.len() as u32).to_le_bytes());
        central.extend((name.len() as u16).to_le_bytes());
        central.extend([0u8; 12]);
        central.extend(offset.to_le_bytes());
        central.extend(name.as_bytes());
    }
    let cd_offset = (out.len() - prefix.len()) as u64;
    out.extend(&central);
    if zip64 {
        let z64_at = (out.len() - prefix.len()) as u64;
        out.extend(0x0606_4b50u32.to_le_bytes());
        out.extend(44u64.to_le_bytes());
        out.extend([45u8, 0, 45, 0]);
        out.extend([0u8; 8]);
        out.extend((entries.len() as u64).to_le_bytes());
        out.extend((entries.len() as u64).to_le_bytes());
        out.extend((central.len() as u64).to_le_bytes());
        out.extend(cd_offset.to_le_bytes());
        out.extend(0x0706_4b50u32.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend(z64_at.to_le_bytes());
        out.extend(1u32.to_le_bytes());
    }
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    let (n, size, at) = if zip64 {
        (0xFFFFu16, 0xFFFF_FFFFu32, 0xFFFF_FFFFu32)
    } else {
        (entries.len() as u16, central.len() as u32, cd_offset as u32)
    };
    out.extend(n.to_le_bytes());
    out.extend(n.to_le_bytes());
    out.extend(size.to_le_bytes());
    out.extend(at.to_le_bytes());
    out.extend((comment.len() as u16).to_le_bytes());
    out.extend(comment);
    out
}

fn contents(archive: &[u8]) -> Result<Vec<(String, Vec<u8>)>, zip::ZipError> {
    zip::members(archive, 100)?.iter().map(|m| Ok((m.name.clone(), zip::read(archive, m, 1000)?))).collect()
}

#[test]
fn a_valid_zip64_archive_opens_with_or_without_data_before_it() {
    let entries: [(&str, &[u8]); 2] = [("a.xml", b"<a/>"), ("b/c.xml", b"<c>text</c>")];
    let want: Vec<(String, Vec<u8>)> = entries.iter().map(|(n, b)| (n.to_string(), b.to_vec())).collect();
    for prefix in [&b""[..], &b"MZ stub that is not part of the archive"[..]] {
        assert_eq!(
            contents(&stored_zip(&entries, true, prefix, b"")).unwrap(),
            want,
            "zip64, {} bytes before",
            prefix.len()
        );
        assert_eq!(
            contents(&stored_zip(&entries, false, prefix, b"")).unwrap(),
            want,
            "zip, {} bytes before",
            prefix.len()
        );
    }
}

#[test]
fn a_hostile_zip64_locator_is_refused_without_a_panic() {
    let entries: [(&str, &[u8]); 1] = [("a.xml", b"<a/>")];
    let good = stored_zip(&entries, true, b"", b"");
    // The locator sits 20 bytes before the end record; its offset field is 8 bytes into it.
    let locator = good.len() - 22 - 20;
    for hostile in [u64::MAX, u64::MAX - 3, 1 << 63, good.len() as u64, 0] {
        let mut d = good.clone();
        d[locator + 8..locator + 16].copy_from_slice(&hostile.to_le_bytes());
        // (A locator that is wrong but whose record is where records go is still read.)
        let _ = zip::members(&d, 100);
    }
    let mut d = good.clone();
    d[locator + 8..locator + 16].copy_from_slice(&u64::MAX.to_le_bytes());
    // Break the record the standard place holds too: nothing is left to find.
    let record = locator - 56;
    d[record..record + 4].copy_from_slice(&[0; 4]);
    assert!(zip::members(&d, 100).is_err());
    // A whole archive in the comment, its record past the locator: that is none of this one.
    for size in [u64::MAX, u64::MAX - 11, 44, 0] {
        let mut comment = good[..record + 56].to_vec();
        comment[record + 4..record + 12].copy_from_slice(&size.to_le_bytes());
        let mut d = stored_zip(&entries, true, b"", &comment);
        d[record..record + 4].copy_from_slice(&[0; 4]);
        d[locator + 8..locator + 16].copy_from_slice(&((good.len() + record) as u64).to_le_bytes());
        assert!(zip::members(&d, 100).is_err(), "a record after the locator, of {size}");
    }
    // Hostile numbers inside the record.
    for field in [32usize, 40, 48] {
        for hostile in [u64::MAX, u64::MAX - 40, 1 << 63] {
            let mut d = good.clone();
            d[record + field..record + field + 8].copy_from_slice(&hostile.to_le_bytes());
            assert!(contents(&d).is_err(), "field {field} = {hostile}");
        }
    }
}

#[test]
fn a_comment_holding_the_end_marker_does_not_hide_the_archive() {
    let entries: [(&str, &[u8]); 1] = [("a.xml", b"<a/>")];
    let mut comment = b"see PK\x05\x06".to_vec();
    comment.extend([0u8; 30]);
    let want = vec![("a.xml".to_string(), b"<a/>".to_vec())];
    assert_eq!(contents(&stored_zip(&entries, false, b"", &comment)).unwrap(), want);
    assert_eq!(contents(&stored_zip(&entries, true, b"", &comment)).unwrap(), want);
}

/// The project `name` with a chain of `levels` effect components below one of its own, each
/// naming the next one twice: a small file that expands to 2^levels components if every reference
/// is followed.
fn doubling_effects(name: &str, levels: usize) -> Vec<u8> {
    use std::io::Read;
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let mut xml = String::new();
    flate2::read::GzDecoder::new(&std::fs::read(dir.join(name)).unwrap()[..]).read_to_string(&mut xml).unwrap();
    let refs = |next: usize| {
        format!(
            "<SubComponents Version=\"1\"><SubComponent Index=\"0\" ObjectRef=\"{next}\"/>\
             <SubComponent Index=\"1\" ObjectRef=\"{next}\"/></SubComponents>"
        )
    };
    // Component 150 (a clip's opacity) gets the first of the chain.
    let start = xml.find("<VideoFilterComponent ObjectID=\"150\"").expect("a component to start from");
    let end = start + xml[start..].find("</Component>").expect("its end") + "</Component>".len();
    xml.insert_str(end, &refs(9001));
    let mut chain = String::new();
    for n in 0..levels {
        let sub = if n + 1 < levels { refs(9002 + n) } else { String::new() };
        chain.push_str(&format!(
            "<VideoFilterComponent ObjectID=\"{}\" ClassID=\"d10da199-beea-4dd1-b941-ed3a78766d50\" Version=\"9\">\
             <Component Version=\"7\"><Params Version=\"1\"/><ID>2</ID><DisplayName>Opacity</DisplayName></Component>\
             {sub}<MatchName>AE.ADBE Opacity</MatchName><VideoFilterType>2</VideoFilterType></VideoFilterComponent>",
            9001 + n
        ));
    }
    let close = xml.rfind("</PremiereData>").expect("the end");
    xml.insert_str(close, &chain);
    gzip(xml.as_bytes())
}

#[test]
fn effects_that_double_at_every_level_are_refused_not_expanded() {
    // Small ones still open (and the chain is really read: 2^8 components).
    assert!(open_project(&doubling_effects("09_keyframes.prproj", 8), 0, &OpenOptions::default()).is_ok());
    // 2^22 components is far past any project: refused with a plain reason, in bounded time.
    let hostile = doubling_effects("09_keyframes.prproj", 22);
    assert!(hostile.len() < 20_000, "{} bytes", hostile.len());
    let started = std::time::Instant::now();
    let e = open_project(&hostile, 0, &OpenOptions::default()).expect_err("refused");
    assert!(e.message.contains("effects expand to far more than a real project"), "{}", e.message);
    assert!(!e.message.contains('`'));
    assert!(started.elapsed() < std::time::Duration::from_secs(60));
}
