//! The frame index: every shown frame's presentation timestamp, and every keyframe's position.
//!
//! Frame-exact seeking needs to know which timestamp *is* frame N. Containers disagree on how
//! they number frames (edit lists, B-frame reordering, variable frame rate, transport streams
//! that start at an arbitrary clock), so the index is taken from the packets themselves: one
//! demux pass, no decoding.

use ffmpeg_next as ff;
use serde::Serialize;

use crate::ffi;

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Keyframe {
    pub pts: i64,
    pub dts: i64,
    /// Byte position of the packet in the file (-1 if the demuxer does not report it).
    pub pos: i64,
    /// Position of the packet in decode order among the stream's shown packets.
    pub decode_index: usize,
}

/// How frames are numbered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Numbering {
    /// By presentation timestamp (the normal case).
    Timestamps,
    /// By decoder output order counted from each keyframe: used when every packet's pts equals
    /// its dts but the codec can reorder pictures, so the timestamps say nothing about display
    /// order (FFmpeg's own MXF writer stores long-GOP H.264 like this; so do raw elementary
    /// streams). Exact for closed GOPs; open-GOP leading pictures cannot be numbered this way.
    OutputOrder,
}

#[derive(Clone, Debug, Serialize)]
pub struct FrameIndex {
    /// Presentation timestamps of the shown frames, ascending. Frame N is `pts[N]`.
    pub pts: Vec<i64>,
    /// Keyframes, ascending by presentation timestamp.
    pub keyframes: Vec<Keyframe>,
    /// Stream time base (numerator, denominator).
    pub time_base: (i32, i32),
    /// Packets without a timestamp (the index is approximate if this is not zero).
    pub missing_timestamps: u64,
    pub numbering: Numbering,
    /// Seconds the demux pass took.
    pub build_seconds: f64,
}

impl FrameIndex {
    pub(crate) fn build(path: &std::path::Path, stream: usize, intra_only: bool) -> Result<FrameIndex, ff::Error> {
        let started = std::time::Instant::now();
        let mut input = ff::format::input(path)?;
        let time_base = input.stream(stream).ok_or(ff::Error::StreamNotFound)?.time_base();
        let mut pts = Vec::new();
        let mut keyframes = Vec::new();
        let mut missing = 0u64;
        let mut last_dts: Option<i64> = None;
        let mut all_pts_equal_dts = true;
        for (s, packet) in input.packets() {
            if s.index() != stream || ffi::packet_is_discard(&packet) {
                continue;
            }
            let dts = packet.dts();
            let p = match packet.pts().or(dts) {
                Some(p) => p,
                None => {
                    missing += 1;
                    // Without a timestamp, place it one tick after the last one seen.
                    match last_dts {
                        Some(d) => d + 1,
                        None => 0,
                    }
                }
            };
            last_dts = dts.or(Some(p));
            if packet.pts().is_some() && packet.pts() != dts {
                all_pts_equal_dts = false;
            }
            if packet.is_key() {
                keyframes.push(Keyframe {
                    pts: p,
                    dts: dts.unwrap_or(p),
                    pos: packet.position() as i64,
                    decode_index: pts.len(),
                });
            }
            pts.push(p);
        }
        let numbering = if all_pts_equal_dts && !intra_only && pts.len() > 1 {
            Numbering::OutputOrder
        } else {
            Numbering::Timestamps
        };
        pts.sort_unstable();
        pts.dedup();
        keyframes.sort_by_key(|k| k.pts);
        Ok(FrameIndex {
            pts,
            keyframes,
            time_base: (time_base.numerator(), time_base.denominator()),
            missing_timestamps: missing,
            numbering,
            build_seconds: started.elapsed().as_secs_f64(),
        })
    }

    pub fn len(&self) -> usize {
        self.pts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pts.is_empty()
    }

    /// The frame number with exactly this timestamp.
    pub fn number_of(&self, pts: i64) -> Option<usize> {
        self.pts.binary_search(&pts).ok()
    }

    /// The frame shown at `pts`: the last one starting at or before it.
    pub fn shown_at(&self, pts: i64) -> usize {
        match self.pts.binary_search(&pts) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        }
    }

    /// Index (into `keyframes`) of the last keyframe at or before frame `n` in decode order.
    pub fn keyframe_before_number(&self, n: usize) -> Option<usize> {
        match self.keyframes.binary_search_by_key(&n, |k| k.decode_index) {
            Ok(i) => Some(i),
            Err(0) => None,
            Err(i) => Some(i - 1),
        }
    }

    /// Index (into `keyframes`) of the last keyframe presented at or before `pts`.
    pub fn keyframe_before(&self, pts: i64) -> Option<usize> {
        match self.keyframes.binary_search_by_key(&pts, |k| k.pts) {
            Ok(i) => Some(i),
            Err(0) => None,
            Err(i) => Some(i - 1),
        }
    }

    pub fn seconds(&self, pts: i64) -> f64 {
        let (n, d) = self.time_base;
        (pts - self.pts.first().copied().unwrap_or(0)) as f64 * n as f64 / d as f64
    }
}
