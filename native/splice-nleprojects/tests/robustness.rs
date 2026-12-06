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
