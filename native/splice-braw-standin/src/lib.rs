//! **Test only.** A stand-in for the `BlackmagicRawAPI` library: the same interface, declared here
//! a second time from its published documentation (not shared with the bridge, so a mistake in one
//! shows), and none of Blackmagic's code, formats or data.
//!
//! * [`api`] is the library itself. Its "clips" are small JSON files ([`ClipFile`]); its pictures
//!   show their frame number as bits and the settings they were developed with as flat bands
//!   ([`read_number`], [`read_bands`]). It misbehaves where the clip file says so ([`Fault`]).
//! * The rest are helpers for tests: [`install`] puts a copy of the built library in a folder, as
//!   one of the releases in [`Release`].
//!
//! What it proves is that the bridge calls the interface *as documented*. Whether the real library
//! follows its documentation, only the real library can show.

pub mod api;

use std::path::{Path, PathBuf};

/// Which release a copy of the library plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// 6.0, the current interface.
    Six,
    /// 5.1: the interface of 3.0 to 5.x.
    Five,
    /// 2.8: refused.
    Two,
    /// 7.0 with 6.0's interface: used, after a proof.
    Seven,
    /// 7.0 that names 6.0's interface but calls back through another table: refused.
    Moved,
    /// 7.0 that never answers the proof, which says nothing against it: used.
    Mute,
    /// 7.0 that answers the proof after a second and a half, where [`Release::Moved`] does.
    MovedLate,
    /// 6.0's and 5.x's interface, and no usable number from either method: used.
    SixUnnamed,
    FiveUnnamed,
    /// 8.0 with an interface nobody knows: refused.
    Unknown,
    /// Goes down as soon as it is loaded.
    Broken,
    /// Its loading never ends.
    Hanging,
}

/// What each answers `GetVersion` and `GetCameraSupportVersion` with. The real 5.0 and 6.0 are said to
/// answer the first with "0.0" (braw-rs).
const RELEASES: [(Release, &str, &str); 12] = [
    (Release::Six, "0.0", "6.0.1"),
    (Release::Five, "0.0", "5.1"),
    (Release::Two, "2.8", ""),
    (Release::Seven, "7.0", "0.0"),
    (Release::Moved, "0.0", "7.0"),
    (Release::Mute, "0.0", "7.0"),
    (Release::Unknown, "0.0", "8.0"),
    (Release::Broken, "6.0", "6.0"),
    (Release::SixUnnamed, "0.0", "0.0"),
    (Release::FiveUnnamed, "0.0", ""),
    (Release::MovedLate, "0.0", "7.0"),
    (Release::Hanging, "6.0", "6.0"),
];

/// What this crate is made from, as a number: [`install`] takes the library built from the same.
const SOURCE: u64 = {
    let files: [&[u8]; 2] = [include_bytes!("lib.rs"), include_bytes!("api.rs")];
    let (mut h, mut f) = (0xcbf2_9ce4_8422_2325u64, 0);
    while f < files.len() {
        let mut i = 0;
        while i < files[f].len() {
            h = (h ^ files[f][i] as u64).wrapping_mul(0x0100_0000_01b3);
            i += 1;
        }
        f += 1;
    }
    h
};

/// Words found in the library's file, [`SOURCE`], and the number of the release it plays, which
/// [`install`] changes in its copy.
static MARK: [u8; 33] = {
    let mut m = *b"standin-release:0123456789abcdef0";
    let mut i = 0;
    while i < 16 {
        m[16 + i] = b"0123456789abcdef"[(SOURCE >> (60 - 4 * i) & 15) as usize];
        i += 1;
    }
    m
};

fn release() -> (Release, &'static str, &'static str) {
    // (Read so that it is the file's byte, not one the compiler knows.)
    let at = std::hint::black_box(&MARK)[32].wrapping_sub(b'0');
    RELEASES[usize::from(at).min(RELEASES.len() - 1)]
}

/// The built library's bytes, and where in them its release stands.
fn built() -> (Vec<u8>, Vec<usize>) {
    let name = if cfg!(windows) { "splice_braw_standin.dll" } else { "libsplice_braw_standin.so" };
    let exe = std::env::current_exe().expect("this test");
    // Cargo keeps it beside the test, or each crate in folders of its own
    // (`build/CRATE/HASH/out`), maybe with older ones.
    let mut places: Vec<PathBuf> = exe.ancestors().skip(1).take(2).map(|d| d.join(name)).collect();
    for up in exe.ancestors().skip(1).take(6) {
        if let Ok(all) = std::fs::read_dir(up.join("build").join("splice-braw-standin")) {
            places.extend(all.flatten().map(|e| e.path().join("out").join(name)));
        }
    }
    places
        .iter()
        .filter_map(|p| std::fs::read(p).ok())
        .find_map(|bytes| {
            let at: Vec<usize> = (0..bytes.len().saturating_sub(MARK.len()))
                .filter(|&i| bytes[i..].starts_with(&MARK[..32]) && bytes[i + 32] == b'0')
                .map(|i| i + 32)
                .collect();
            (!at.is_empty()).then_some((bytes, at))
        })
        .expect("the stand-in library, built with this test")
}

/// The name of the library file on this system.
pub fn file_name() -> &'static str {
    if cfg!(windows) { "BlackmagicRawAPI.dll" } else { "libBlackmagicRawAPI.so" }
}

/// The part it loads by its bare name when it starts, as the real one loads its decoders.
pub fn part_name() -> &'static str {
    if cfg!(windows) { "DecoderStandin.dll" } else { "libDecoderStandin.so" }
}

/// Puts the library into `folder` under its real name, as `release`, with its part beside it.
pub fn install(folder: &Path, release: Release) -> PathBuf {
    let (mut bytes, at) = built();
    let number = RELEASES.iter().position(|(r, ..)| *r == release).expect("listed") as u8;
    for i in at {
        bytes[i] = b'0' + number;
    }
    std::fs::create_dir_all(folder).expect("a folder for the stand-in");
    let to = folder.join(file_name());
    // (Any library will do as the part.)
    std::fs::write(folder.join(part_name()), &bytes).expect("the stand-in's part");
    std::fs::write(&to, bytes).expect("a copy of the stand-in");
    to
}

/// What goes wrong at a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Reading fails.
    Read,
    /// The camera dropped the frame.
    Dropped,
    /// Developing fails.
    Develop,
    /// Never answered.
    Hang,
    /// The process goes down.
    Crash,
    /// 16 pixels wider than it should be.
    Size,
    /// Says it has fewer bytes than its size needs.
    Short,
    /// Eight bits a channel.
    Format,
    /// Another frame than the one asked for.
    Index,
    /// Success, and no picture.
    Null,
    /// Developing fails with the code that means a dropped frame when reading.
    Odd,
    /// Called back twice.
    Twice,
}

const FAULTS: [(Fault, &str); 12] = [
    (Fault::Read, "read"),
    (Fault::Dropped, "dropped"),
    (Fault::Develop, "develop"),
    (Fault::Hang, "hang"),
    (Fault::Crash, "crash"),
    (Fault::Size, "size"),
    (Fault::Short, "short"),
    (Fault::Format, "format"),
    (Fault::Index, "index"),
    (Fault::Null, "null"),
    (Fault::Odd, "odd"),
    (Fault::Twice, "twice"),
];

/// A clip the stand-in opens.
#[derive(Clone, Debug)]
pub struct ClipFile {
    pub width: u32,
    pub height: u32,
    pub rate: f32,
    pub frames: u64,
    pub iso: u32,
    pub kelvin: u32,
    /// How long developing a frame takes. Odd frames take three times as long with `shuffle`, so
    /// answers come out of order.
    pub slow_ms: u64,
    pub shuffle: bool,
    /// Writes to the standard output with every frame.
    pub chatty: bool,
    pub faults: Vec<(u64, Fault)>,
    /// Frame settings it refuses, and ones it takes but changes ("iso", "exposure", …).
    /// "smaller": every size but the full one. "clipLut", "gamutCompression": switching them off.
    pub refuses: Vec<&'static str>,
    pub bends: Vec<&'static str>,
    /// "", "slow", "fail", "hang" or "crash".
    pub open: &'static str,
    /// It has an eighth. Asked for one of another clip the library gives a quarter, as Blackmagic's
    /// does (6.0, clips of a Cinema Camera 6K in 1080, 4K and 6K).
    pub eighth: bool,
}

impl Default for ClipFile {
    fn default() -> ClipFile {
        ClipFile {
            width: 640,
            height: 360,
            rate: 24.0,
            frames: 48,
            iso: 400,
            kelvin: 4300,
            slow_ms: 0,
            shuffle: false,
            chatty: false,
            faults: Vec::new(),
            refuses: Vec::new(),
            bends: Vec::new(),
            open: "",
            eighth: false,
        }
    }
}

impl ClipFile {
    pub fn write(&self, path: &Path) {
        let faults: serde_json::Map<String, serde_json::Value> = self
            .faults
            .iter()
            .map(|(n, f)| (n.to_string(), FAULTS.iter().find(|x| x.0 == *f).expect("listed").1.into()))
            .collect();
        let v = serde_json::json!({
            "standin": 1, "width": self.width, "height": self.height, "rate": self.rate, "frames": self.frames,
            "iso": self.iso, "kelvin": self.kelvin, "slowMs": self.slow_ms, "shuffle": self.shuffle,
            "chatty": self.chatty, "faults": faults, "refuses": self.refuses, "bends": self.bends, "open": self.open,
            "eighth": self.eighth,
        });
        std::fs::write(path, v.to_string()).expect("a stand-in clip");
    }
}

/// Bits of the frame number: columns over the left half, lowest first, white for one.
pub const BITS: u32 = 16;
/// The bands of the right half, from the top.
pub const BANDS: [&str; 9] =
    ["iso", "exposure", "kelvin", "tint", "colorSpace", "gamma", "highlightRecovery", "science", "afterwards"];

/// The frame number a picture shows, from the lightness (0 to 1) of its pixels; `None` when it is not
/// one of the stand-in's.
pub fn read_number(width: u32, height: u32, light: impl Fn(u32, u32) -> f64) -> Option<u64> {
    let mut n = 0;
    for b in 0..BITS {
        let x = (2 * b + 1) * width / (4 * BITS);
        // Three heights must agree.
        let l = [height / 4, height / 2, height * 3 / 4].map(|y| light(x, y));
        if l.iter().all(|v| *v > 0.75) {
            n |= 1 << b;
        } else if !l.iter().all(|v| *v < 0.25) {
            return None;
        }
    }
    Some(n)
}

/// The settings' numbers of a 16-bit picture, top to bottom as [`BANDS`].
pub fn read_bands(width: u32, height: u32, value: impl Fn(u32, u32) -> u16) -> [u16; 9] {
    std::array::from_fn(|i| value(width * 3 / 4, (2 * i as u32 + 1) * height / 18))
}

/// What the bands say for a look (the camera's unless said): ISO, exposure, Kelvin, tint, colour
/// space and gamma by the library's names, highlight recovery, colour science, and whether anything
/// of the clip's (a table, a squeezed gamut) is still applied afterwards.
pub fn bands(l: &api::Seen) -> [u16; 9] {
    let place =
        |list: &[&str], name: &str| list.iter().position(|n| *n == name).map_or(65535, |i| 4000 * (i as u16 + 1));
    [
        l.iso as u16,
        (32768.0 + l.exposure * 1000.0).round() as u16,
        l.kelvin as u16,
        (32768 + i32::from(l.tint)) as u16,
        place(&api::GAMUTS, &l.gamut),
        place(&api::GAMMAS, &l.gamma),
        l.highlights * 60000,
        l.science * 1000,
        if l.afterwards { 60000 } else { 0 },
    ]
}
