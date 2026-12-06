//! Untrusted AAF input: damaged, truncated and hostile files are errors, never panics, and never
//! make the reader take memory out of proportion to the file.

use serde_json::json;
use splice_aaf::cfb;
use splice_aaf::reader::Aaf;
use splice_aaf::turnover::{self, Export};

fn sample_aaf() -> Vec<u8> {
    let project = json!({
        "name": "Hostile", "fps": 25,
        "media": [{"id": "m", "name": "a.wav", "src": "", "type": "audio", "duration": 4, "path": "a.wav",
                   "sourcePath": "/nowhere/a.wav", "audioStreamDetails": [{"index": 0, "channels": 2}],
                   "audioSampleRate": 48000, "timeReference": null, "timecode": "00:00:00:00"}],
        "clips": [{"id": "c", "mediaId": "m", "type": "audio", "track": -1, "start": 0, "duration": 2, "in": 0.5,
                   "volume": 70, "fadeIn": 0.2, "transition": "none"}],
    });
    let ex = Export { seed: splice_aaf::ids::parse("00000000-0000-4000-8000-000000000001"), ..Export::default() };
    turnover::linked(&project, &ex).unwrap().0
}

/// Everything a reader of an untrusted file does: the objects, the composition, the import.
fn read_all(data: &[u8]) {
    if let Ok(aaf) = Aaf::read(data) {
        let _ = splice_aaf::inspect::composition(&aaf);
    }
    let _ = splice_aaf::import::project_json(data, None);
}

/// A small deterministic generator (xorshift), so failures reproduce.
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
fn the_sample_reads_back() {
    let data = sample_aaf();
    let aaf = Aaf::read(&data).unwrap();
    let comp = splice_aaf::inspect::composition(&aaf).unwrap();
    assert_eq!(comp.tracks.len(), 2);
    assert_eq!(comp.tracks[0].clips[0].length, 96000);
}

#[test]
fn flipped_bytes_never_panic() {
    let data = sample_aaf();
    let mut rng = Rng(0x5eed_1234_abcd_0001);
    for _ in 0..300 {
        let mut bad = data.clone();
        for _ in 0..1 + rng.next() % 8 {
            let at = (rng.next() % bad.len() as u64) as usize;
            bad[at] ^= 1 << (rng.next() % 8);
        }
        read_all(&bad);
    }
    // the header and FAT sectors, every 41st byte
    for at in (0..8192.min(data.len())).step_by(41) {
        let mut bad = data.clone();
        bad[at] = bad[at].wrapping_add(0x5A);
        read_all(&bad);
    }
}

#[test]
fn truncated_and_random_files_are_errors() {
    let data = sample_aaf();
    for cut in [0, 7, 8, 511, 512, 4096, 4097, 8192, data.len() / 2, data.len() - 1] {
        assert!(Aaf::read(&data[..cut]).is_err() || cut == data.len());
    }
    let mut rng = Rng(42);
    for size in [512usize, 4096, 4096 * 3, 70_000] {
        let mut noise: Vec<u8> = (0..size).map(|_| rng.next() as u8).collect();
        read_all(&noise);
        noise[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        read_all(&noise);
    }
}

#[test]
fn a_looping_sector_chain_is_found() {
    let mut root = cfb::Storage::root([0; 16]);
    root.stream("big", vec![1; 20_000]).unwrap();
    let mut data = cfb::write(root, [0; 16]);
    let file = cfb::File::open(&data).unwrap();
    assert_eq!(file.stream(file.child(0, "big").unwrap()).unwrap().len(), 20_000);
    // the FAT is sector 0: make the big stream's third sector point back to its first
    let fat = 4096;
    let entries: Vec<u32> = data[fat..fat + 4096].as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect();
    let first =
        (0..entries.len()).find(|&i| entries[i] == i as u32 + 1 && entries[i + 1] == i as u32 + 2 && i > 1).unwrap();
    data[fat + (first + 2) * 4..fat + (first + 2) * 4 + 4].copy_from_slice(&(first as u32).to_le_bytes());
    let file = cfb::File::open(&data).unwrap();
    let error = file.stream(file.child(0, "big").unwrap()).unwrap_err();
    assert!(error.0.contains("loops"), "{error}");
}

#[test]
fn a_huge_declared_stream_is_refused_without_allocating_it() {
    let mut root = cfb::Storage::root([0; 16]);
    root.stream("big", vec![1; 5000]).unwrap();
    let mut data = cfb::write(root, [0; 16]);
    // directory entry 1 ("big"): its size field claims 1 TB
    let dir = (u32::from_le_bytes(data[48..52].try_into().unwrap()) as usize + 1) * 4096;
    let entry = dir + 128;
    data[entry + 120..entry + 128].copy_from_slice(&(1u64 << 40).to_le_bytes());
    let file = cfb::File::open(&data).unwrap();
    assert!(file.stream(file.child(0, "big").unwrap()).is_err());
}

#[test]
fn a_directory_cycle_is_refused() {
    let mut root = cfb::Storage::root([0; 16]);
    root.stream("a", vec![1; 10]).unwrap();
    root.stream("b", vec![2; 10]).unwrap();
    let mut data = cfb::write(root, [0; 16]);
    let dir = (u32::from_le_bytes(data[48..52].try_into().unwrap()) as usize + 1) * 4096;
    // the root's child tree: point entry 1's left sibling at the root entry's child (itself or 2)
    for e in 1..3 {
        let at = dir + e * 128 + 68;
        data[at..at + 4].copy_from_slice(&(e as u32).to_le_bytes());
    }
    assert!(cfb::File::open(&data).is_err());
}
