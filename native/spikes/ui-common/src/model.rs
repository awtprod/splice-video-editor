//! An in-memory timeline with no engine behind it: tracks, clips with trims, linked
//! audio and video, markers. Generated from a seed so both spikes draw the same thing.

use serde::{Deserialize, Serialize};

/// 59.94 frames per second, as a rational.
pub const FPS_NUM: i64 = 60000;
pub const FPS_DEN: i64 = 1001;
pub const VIDEO_TRACKS: usize = 12;
pub const AUDIO_TRACKS: usize = 12;
pub const TRACKS: usize = VIDEO_TRACKS + AUDIO_TRACKS;

/// Colour labels, like an editor's label colours (sRGB).
pub const LABELS: [[u8; 3]; 8] = [
    [86, 132, 214],  // blue
    [92, 170, 120],  // green
    [214, 164, 70],  // mango
    [196, 92, 92],   // red
    [154, 108, 206], // violet
    [70, 176, 182],  // teal
    [210, 120, 168], // rose
    [140, 140, 150], // grey
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackKind {
    Video,
    Audio,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Track {
    pub name: String,
    pub kind: TrackKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub id: u32,
    pub track: u16,
    /// Timeline position in frames.
    pub start: i64,
    pub len: i64,
    /// First source frame used, and the length of the source (trims cannot pass either end).
    pub src_in: i64,
    pub src_len: i64,
    pub name: String,
    pub label: u8,
    /// The linked audio clip of a video clip, and the reverse.
    pub link: Option<u32>,
    /// Seed for the fake waveform or thumbnail strip.
    pub texture_seed: u32,
}

impl Clip {
    pub fn end(&self) -> i64 {
        self.start + self.len
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Marker {
    pub frame: i64,
    pub name: String,
    pub label: u8,
}

pub struct Timeline {
    pub tracks: Vec<Track>,
    /// Indexed by clip id.
    pub clips: Vec<Clip>,
    /// Per track, clip ids sorted by start.
    pub by_track: Vec<Vec<u32>>,
    pub markers: Vec<Marker>,
    /// Longest clip, so a visible-range search can start early enough.
    pub max_len: i64,
    pub playhead: i64,
}

/// SplitMix64: small, fast and the same on every platform.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next_u64() % ((hi - lo).max(1) as u64)) as i64
    }
}

const WORDS: [&str; 16] = [
    "Interview",
    "B-roll",
    "Wide",
    "Close",
    "Drone",
    "Street",
    "Kitchen",
    "Studio",
    "Crowd",
    "Insert",
    "Reverse",
    "Cutaway",
    "Sunset",
    "Lobby",
    "Stage",
    "Car",
];

impl Timeline {
    /// `n` clips over 12 video and 12 audio tracks. Each video clip has a linked audio clip
    /// on the matching audio track, so `n` is rounded up to even.
    pub fn generate(n: usize, seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let mut tracks = Vec::with_capacity(TRACKS);
        for i in 0..VIDEO_TRACKS {
            tracks.push(Track {
                name: format!("V{}", i + 1),
                kind: TrackKind::Video,
            });
        }
        for i in 0..AUDIO_TRACKS {
            tracks.push(Track {
                name: format!("A{}", i + 1),
                kind: TrackKind::Audio,
            });
        }
        let pairs = n.div_ceil(2);
        let mut clips = Vec::with_capacity(pairs * 2);
        let mut cursor = [0i64; VIDEO_TRACKS];
        let mut max_len = 0;
        for p in 0..pairs {
            let v = (rng.next_u64() % VIDEO_TRACKS as u64) as usize;
            let gap = if rng.next_u64() % 3 == 0 {
                rng.range(0, 240)
            } else {
                0
            };
            let len = rng.range(48, 900);
            let src_len = len + rng.range(0, 600);
            let src_in = rng.range(0, src_len - len + 1);
            let start = cursor[v] + gap;
            cursor[v] = start + len;
            max_len = max_len.max(len);
            let name = format!(
                "{} {} {:03}",
                WORDS[(rng.next_u64() % 16) as usize],
                WORDS[(rng.next_u64() % 16) as usize],
                p % 1000
            );
            let label = (rng.next_u64() % LABELS.len() as u64) as u8;
            let vid = clips.len() as u32;
            let texture_seed = rng.next_u64() as u32;
            clips.push(Clip {
                id: vid,
                track: v as u16,
                start,
                len,
                src_in,
                src_len,
                name: name.clone(),
                label,
                link: Some(vid + 1),
                texture_seed,
            });
            clips.push(Clip {
                id: vid + 1,
                track: (VIDEO_TRACKS + v) as u16,
                start,
                len,
                src_in,
                src_len,
                name,
                label,
                link: Some(vid),
                texture_seed: texture_seed ^ 0x5A5A,
            });
        }
        let end = cursor.iter().copied().max().unwrap_or(0);
        let mut markers = Vec::new();
        let mut f = 0;
        while f < end {
            f += rng.range(300, 3000);
            markers.push(Marker {
                frame: f,
                name: format!("Marker {}", markers.len() + 1),
                label: (rng.next_u64() % LABELS.len() as u64) as u8,
            });
        }
        let mut t = Timeline {
            tracks,
            clips,
            by_track: vec![Vec::new(); TRACKS],
            markers,
            max_len,
            playhead: 0,
        };
        t.reindex();
        t
    }

    pub fn reindex(&mut self) {
        for list in &mut self.by_track {
            list.clear();
        }
        let mut max_len = 0;
        for c in &self.clips {
            self.by_track[c.track as usize].push(c.id);
            max_len = max_len.max(c.len);
        }
        self.max_len = max_len;
        let clips = &self.clips;
        for list in &mut self.by_track {
            list.sort_by_key(|&id| clips[id as usize].start);
        }
    }

    /// Re-sort one track after its clips moved (cheaper than a full reindex while dragging).
    pub fn resort_track(&mut self, track: usize) {
        let clips = &self.clips;
        self.by_track[track].sort_by_key(|&id| clips[id as usize].start);
    }

    pub fn duration(&self) -> i64 {
        self.clips.iter().map(Clip::end).max().unwrap_or(0)
    }

    /// Clip ids on `track` that overlap the frame range `[from, to)`, in start order.
    /// Binary search, so the cost is the visible clips, not all of them.
    pub fn visible_on_track(
        &self,
        track: usize,
        from: i64,
        to: i64,
    ) -> impl Iterator<Item = u32> + '_ {
        let list = &self.by_track[track];
        let first = list.partition_point(|&id| self.clips[id as usize].start < from - self.max_len);
        list[first..]
            .iter()
            .copied()
            .take_while(move |&id| self.clips[id as usize].start < to)
            .filter(move |&id| self.clips[id as usize].end() > from)
    }

    pub fn clip_at(&self, track: usize, frame: i64) -> Option<u32> {
        // Last-drawn wins, like the drawing order.
        self.visible_on_track(track, frame, frame + 1).last()
    }
}

/// Timecode for a 59.94 timeline, non-drop-frame counting (HH:MM:SS:FF at 60 nominal).
pub fn timecode(frame: i64) -> String {
    let f = frame.max(0);
    let fps = 60;
    format!(
        "{:02}:{:02}:{:02}:{:02}",
        f / (fps * 3600),
        (f / (fps * 60)) % 60,
        (f / fps) % 60,
        f % fps
    )
}

/// A deterministic fake waveform: `count` peaks in 0..=1 for a clip, from its seed and
/// the source frame range, so trimming slides the waveform like real media.
pub fn waveform_peak(seed: u32, src_frame: i64) -> f32 {
    let mut x = (seed as u64) ^ ((src_frame as u64).wrapping_mul(0x9E37_79B9));
    x ^= x >> 13;
    x = x.wrapping_mul(0x5bd1_e995);
    x ^= x >> 15;
    let noise = (x & 0xffff) as f32 / 65535.0;
    let slow = ((src_frame as f32) * 0.05 + seed as f32 * 0.001).sin() * 0.5 + 0.5;
    (0.15 + 0.55 * slow + 0.3 * noise).min(1.0)
}

/// The fake thumbnail colour for a video clip's strip cell (sRGB).
pub fn thumb_color(seed: u32, cell: i64) -> [u8; 3] {
    let mut r = Rng::new(seed as u64 ^ (cell as u64).wrapping_mul(0x2545_F491));
    let base = (r.next_u64() % 60) as u8;
    [
        40 + base,
        50 + (r.next_u64() % 70) as u8,
        60 + (r.next_u64() % 90) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_is_deterministic_and_linked() {
        let a = Timeline::generate(2000, 7);
        let b = Timeline::generate(2000, 7);
        assert_eq!(a.clips, b.clips);
        assert_eq!(a.clips.len(), 2000);
        for c in &a.clips {
            let other = &a.clips[c.link.unwrap() as usize];
            assert_eq!(other.link, Some(c.id));
            assert_eq!(other.start, c.start);
            assert!(c.src_in >= 0 && c.src_in + c.len <= c.src_len);
        }
    }

    #[test]
    fn visible_query_matches_brute_force() {
        let t = Timeline::generate(10_000, 3);
        for (from, to) in [(0, 500), (12_345, 20_000), (100_000, 100_100)] {
            for tr in 0..TRACKS {
                let fast: Vec<u32> = t.visible_on_track(tr, from, to).collect();
                let mut slow: Vec<u32> = t.by_track[tr]
                    .iter()
                    .copied()
                    .filter(|&id| {
                        t.clips[id as usize].start < to && t.clips[id as usize].end() > from
                    })
                    .collect();
                slow.sort_by_key(|&id| t.clips[id as usize].start);
                assert_eq!(fast, slow);
            }
        }
    }
}
