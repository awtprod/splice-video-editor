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

/// Where the index came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum IndexSource {
    /// The container's own index (intra-only codecs in MOV/MP4): no packet is read, so opening
    /// costs the same for a 10-second clip and a 10-hour one.
    Container,
    /// A demux pass over every packet of the stream (reads the file).
    PacketScan,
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
    pub source: IndexSource,
    /// Seconds the demux pass took.
    pub build_seconds: f64,
}

impl FrameIndex {
    /// The container's index when it can be trusted (intra-only codec, so pts = dts and every
    /// sample is a keyframe; not a transport stream), else a packet scan.
    pub(crate) fn build(path: &std::path::Path, stream: usize, intra_only: bool) -> Result<FrameIndex, ff::Error> {
        if intra_only && let Some(index) = Self::from_container(path, stream)? {
            return Ok(index);
        }
        Self::scan(path, stream, intra_only)
    }

    /// The index from the container's sample table, if it has a complete one.
    pub fn from_container(path: &std::path::Path, stream: usize) -> Result<Option<FrameIndex>, ff::Error> {
        let started = std::time::Instant::now();
        let mut input = ff::format::input(path)?;
        if ffi::input_is_stream_format(&input) {
            return Ok(None);
        }
        let time_base = input.stream(stream).ok_or(ff::Error::StreamNotFound)?.time_base();
        let entries = ffi::stream_index_entries(&mut input, stream);
        if entries.is_empty() || entries.iter().any(|e| !e.discard && !e.keyframe) {
            return Ok(None);
        }
        let mut pts = Vec::with_capacity(entries.len());
        let mut keyframes = Vec::with_capacity(entries.len());
        for e in entries.iter().filter(|e| !e.discard) {
            keyframes.push(Keyframe { pts: e.timestamp, dts: e.timestamp, pos: e.pos, decode_index: pts.len() });
            pts.push(e.timestamp);
        }
        pts.sort_unstable();
        pts.dedup();
        keyframes.sort_by_key(|k| k.pts);
        Ok(Some(FrameIndex {
            pts,
            keyframes,
            time_base: (time_base.numerator(), time_base.denominator()),
            missing_timestamps: 0,
            numbering: Numbering::Timestamps,
            source: IndexSource::Container,
            build_seconds: started.elapsed().as_secs_f64(),
        }))
    }

    /// The index from one demux pass over the stream's packets.
    pub fn scan(path: &std::path::Path, stream: usize, intra_only: bool) -> Result<FrameIndex, ff::Error> {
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
            source: IndexSource::PacketScan,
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
