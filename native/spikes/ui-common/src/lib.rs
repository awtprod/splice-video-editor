//! Shared by the egui and GPUI interface spikes. Nothing here depends on a UI toolkit.

pub mod bench;
pub mod editor;
pub mod keymap;
pub mod metrics;
pub mod model;
#[cfg(feature = "gpu")]
pub mod pattern;

/// The bin: 5,000 rows of fake media.
pub fn bin_items(n: usize, seed: u64) -> Vec<BinItem> {
    let mut r = model::Rng::new(seed);
    let kinds = [
        "ProRes 422 HQ",
        "H.264",
        "HEVC 10-bit",
        "DNxHR HQX",
        "WAV 48k",
        "BRAW",
    ];
    (0..n)
        .map(|i| BinItem {
            name: format!(
                "A{:03}_C{:03}_{:04}{}",
                r.range(1, 40),
                r.range(1, 300),
                i,
                if i % 7 == 0 { "_INTERVIEW" } else { "" }
            ),
            kind: kinds[(r.next_u64() % kinds.len() as u64) as usize],
            duration: model::timecode(r.range(120, 60 * 60 * 20)),
        })
        .collect()
}

pub struct BinItem {
    pub name: String,
    pub kind: &'static str,
    pub duration: String,
}

/// Inspector values, shared so both inspectors edit the same things.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Inspector {
    pub opacity: f32,
    pub scale: f32,
    pub position: [f32; 2],
    pub rotation: f32,
    pub color: [f32; 3],
    pub blend: usize,
}

pub const BLEND_MODES: [&str; 6] = [
    "Normal",
    "Add",
    "Multiply",
    "Screen",
    "Overlay",
    "Difference",
];

impl Default for Inspector {
    fn default() -> Self {
        Inspector {
            opacity: 100.0,
            scale: 100.0,
            position: [0.0, 0.0],
            rotation: 0.0,
            color: [0.9, 0.6, 0.2],
            blend: 0,
        }
    }
}
