//! The frame index: every shown frame's presentation timestamp, and every keyframe's position.
//!
//! Frame-exact seeking needs to know which timestamp *is* frame N. Containers disagree on how
//! they number frames (edit lists, B-frame reordering, variable frame rate, transport streams
//! that start at an arbitrary clock), so the index is taken from the packets themselves: one
//! demux pass, no decoding.
//!
//! Only frames that can be decoded are numbered. A stream cut in the middle of a GOP (a
//! transport stream recorded from a broadcast, a file split at a byte offset) starts with
//! packets that reference pictures that are not in the file; they are dropped from the index
//! up to the first keyframe, and [`crate::VideoDecoder::open`] then decodes the first picture
//! to drop any leading pictures the decoder will not output either (open-GOP pictures that
//! reference the previous GOP). Frame 0 is the first picture the decoder produces.

use std::time::Duration;

use ffmpeg_next as ff;
use serde::Serialize;

use crate::ffi;
use crate::input::{InputOptions, MediaInput};
use crate::time::{Rational, Timestamp};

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
    /// The MXF file's index table segments (intra-only essence): read without demuxing.
    MxfIndexTable,
}

#[derive(Clone, Debug, Serialize)]
pub struct FrameIndex {
    /// Presentation timestamps of the shown frames, ascending. Frame N is `pts[N]`.
    pub pts: Vec<i64>,
    /// Keyframes, ascending by presentation timestamp.
    pub keyframes: Vec<Keyframe>,
    /// Stream time base.
    pub time_base: Rational,
    /// Packets without a timestamp (the index is approximate if this is not zero).
    pub missing_timestamps: u64,
    /// Leading packets that cannot be decoded (before the first keyframe, or pictures the
    /// decoder does not output) and are not numbered.
    pub leading_dropped: usize,
    pub numbering: Numbering,
    pub source: IndexSource,
    /// How long building the index took (loading it, when it came from the cache).
    pub build_time: Duration,
    /// Loaded from the [`crate::IndexCache`] rather than built.
    pub cached: bool,
}

impl FrameIndex {
    /// The container's index when it can be trusted (intra-only codec, so pts = dts and every
    /// sample is a keyframe; not a transport stream), else a packet scan.
    pub(crate) fn build(
        path: &std::path::Path,
        stream: usize,
        intra_only: bool,
        options: &InputOptions,
    ) -> crate::Result<FrameIndex> {
        if intra_only && let Some(index) = Self::from_container_with(path, stream, options)? {
            return Ok(index);
        }
        if intra_only && let Some(index) = Self::from_mxf(path, stream, options)? {
            return Ok(index);
        }
        Self::scan_with(path, stream, intra_only, options)
    }

    /// The index from an MXF file's index tables, for intra-only essence (every edit unit a
    /// key frame). Frame N is edit unit N: its timestamp is the stream's first timestamp plus N
    /// in the stream time base, which FFmpeg's MXF demuxer sets to 1 / edit rate. Anything that
    /// does not fit that (another time base, a duration the demuxer disagrees with) falls back
    /// to the packet scan.
    fn from_mxf(path: &std::path::Path, stream: usize, options: &InputOptions) -> crate::Result<Option<FrameIndex>> {
        let started = std::time::Instant::now();
        let mut input = crate::input::open(path, options)?;
        if !input.format().name().split(',').any(|n| n == "mxf") {
            return Ok(None);
        }
        let Some(mxf) = crate::mxf::read_index(path) else { return Ok(None) };
        let st = input.stream(stream).ok_or(ff::Error::StreamNotFound)?;
        let tb = st.time_base();
        let duration = st.duration();
        // Every frame of an intra-only codec is a key frame, whatever the entries' flags say
        // (FFmpeg's own MXF writer leaves the random-access flag clear on ProRes entries).
        if (tb.numerator() as i64, tb.denominator() as i64) != (mxf.edit_rate.1 as i64, mxf.edit_rate.0 as i64)
            || (duration > 0 && duration as u64 != mxf.duration)
            || (!mxf.exact && duration <= 0)
        {
            return Ok(None);
        }
        // The first packet of the stream gives the timestamp of edit unit 0.
        let first = loop {
            input.arm();
            let mut packet = ff::Packet::empty();
            match packet.read(&mut input) {
                Ok(()) if packet.stream() == stream => break packet.pts().or(packet.dts()),
                Ok(()) | Err(ff::Error::InvalidData) => continue,
                Err(_) => break None,
            }
        };
        let Some(first) = first else { return Ok(None) };
        let n = mxf.duration as usize;
        let pts: Vec<i64> = (0..n as i64).map(|i| first + i).collect();
        let keyframes =
            pts.iter().enumerate().map(|(i, &p)| Keyframe { pts: p, dts: p, pos: -1, decode_index: i }).collect();
        Ok(Some(FrameIndex {
            pts,
            keyframes,
            time_base: Rational::from_ff(tb).ok_or(crate::Error::Unsupported("zero time base".into()))?,
            missing_timestamps: 0,
            leading_dropped: 0,
            numbering: Numbering::Timestamps,
            source: IndexSource::MxfIndexTable,
            build_time: started.elapsed(),
            cached: false,
        }))
    }

    /// The index from the container's sample table, if it has a complete one.
    pub fn from_container(path: &std::path::Path, stream: usize) -> crate::Result<Option<FrameIndex>> {
        Self::from_container_with(path, stream, &InputOptions::default())
    }

    fn from_container_with(
        path: &std::path::Path,
        stream: usize,
        options: &InputOptions,
    ) -> crate::Result<Option<FrameIndex>> {
        let started = std::time::Instant::now();
        let mut input = crate::input::open(path, options)?;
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
            time_base: Rational::from_ff(time_base).ok_or(crate::Error::Unsupported("zero time base".into()))?,
            missing_timestamps: 0,
            leading_dropped: 0,
            numbering: Numbering::Timestamps,
            source: IndexSource::Container,
            build_time: started.elapsed(),
            cached: false,
        }))
    }

    /// The index from one demux pass over the stream's packets.
    pub fn scan(path: &std::path::Path, stream: usize, intra_only: bool) -> crate::Result<FrameIndex> {
        Self::scan_with(path, stream, intra_only, &InputOptions::default())
    }

    fn scan_with(
        path: &std::path::Path,
        stream: usize,
        intra_only: bool,
        options: &InputOptions,
    ) -> crate::Result<FrameIndex> {
        struct Entry {
            pts: i64,
            dts: i64,
            pos: i64,
            key: bool,
            /// A keyframe (possibly a discarded one) came at or before this packet.
            decodable: bool,
            /// The packet had a timestamp of its own.
            timed: bool,
        }
        let started = std::time::Instant::now();
        let mut input: MediaInput = crate::input::open(path, options)?;
        let st = input.stream(stream).ok_or(ff::Error::StreamNotFound)?;
        let time_base = st.time_base();
        let frame_rate = Rational::from_ff(st.avg_frame_rate())
            .filter(|r| r.num > 0)
            .or_else(|| Rational::from_ff(st.rate()).filter(|r| r.num > 0));
        let mut entries = Vec::new();
        let mut missing = 0u64;
        let mut last_dts: Option<i64> = None;
        let mut all_pts_equal_dts = true;
        let mut seen_key = false;
        loop {
            input.arm();
            // A fresh packet per read: av_read_frame does not unref the packet it fills.
            let mut packet = ff::Packet::empty();
            match packet.read(&mut input) {
                Ok(()) => {}
                Err(ff::Error::Eof) => break,
                // A damaged chunk of the container: skip it like the decoder will.
                Err(ff::Error::InvalidData) => continue,
                Err(e) => return Err(crate::input::map_err(e)),
            }
            if packet.stream() != stream {
                continue;
            }
            seen_key |= packet.is_key();
            // Discarded packets (an edit list starting after a keyframe) only prime the
            // decoder; their keyframe still makes what follows decodable.
            if ffi::packet_is_discard(&packet) {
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
            entries.push(Entry {
                pts: p,
                dts: dts.unwrap_or(p),
                pos: packet.position() as i64,
                key: packet.is_key(),
                decodable: seen_key,
                timed: packet.pts().or(dts).is_some(),
            });
        }
        // Nothing before the first keyframe (in decode order) can be decoded. If the demuxer
        // flags no keyframe at all, keep everything and let the decode probe decide.
        let leading = entries.iter().position(|e| e.decodable).unwrap_or(0);
        let mut pts = Vec::with_capacity(entries.len() - leading);
        let mut keyframes = Vec::new();
        for e in &entries[leading..] {
            if e.key {
                keyframes.push(Keyframe { pts: e.pts, dts: e.dts, pos: e.pos, decode_index: pts.len() });
            }
            pts.push(e.pts);
        }
        let tb = Rational::from_ff(time_base).ok_or(crate::Error::Unsupported("zero time base".into()))?;
        let mut numbering = if all_pts_equal_dts && !intra_only && pts.len() > 1 {
            Numbering::OutputOrder
        } else {
            Numbering::Timestamps
        };
        // Packets without timestamps of their own (an MPEG program stream carrying a PTS only
        // on the first packet, say) cannot be numbered by timestamp: the decoder hands their
        // pictures back without one. Number the pictures in decoder output order instead, on
        // a constant-rate grid from the first timestamp the stream does give. (Placing them a
        // tick after the last DTS put them before the first picture's PTS, and the decode
        // probe then dropped them as leading pictures: three pictures indexed as one.)
        if entries[leading..].iter().any(|e| !e.timed) && pts.len() > 1 {
            let base = entries[leading..].iter().filter(|e| e.timed).map(|e| e.pts).min().unwrap_or(0);
            let period = frame_rate.and_then(|r| r.recip()).map_or(1, |p| crate::time::rescale(1, p, tb).max(1));
            pts = (0..pts.len() as i64).map(|k| base + k * period).collect();
            for k in &mut keyframes {
                k.pts = pts[k.decode_index];
            }
            numbering = Numbering::OutputOrder;
        }
        pts.sort_unstable();
        pts.dedup();
        keyframes.sort_by_key(|k| k.pts);
        Ok(FrameIndex {
            pts,
            keyframes,
            time_base: tb,
            missing_timestamps: missing,
            leading_dropped: leading,
            numbering,
            source: IndexSource::PacketScan,
            build_time: started.elapsed(),
            cached: false,
        })
    }

    /// Drops frames presented before `pts` (pictures the decoder never outputs).
    pub(crate) fn drop_before(&mut self, pts: i64) {
        let cut = self.pts.partition_point(|&p| p < pts);
        if cut == 0 {
            return;
        }
        self.pts.drain(..cut);
        // Keyframes before the first output picture stay: decoding from one of them is how the
        // decoder reaches frame 0. Their decode_index is only used for output-order numbering,
        // which this is never applied to.
        self.leading_dropped += cut;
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

    /// The timestamp of frame `n`.
    pub fn timestamp(&self, n: usize) -> Option<Timestamp> {
        self.pts.get(n).map(|&p| Timestamp::new(p, self.time_base))
    }

    /// Exact seconds from the first frame to `pts`.
    pub fn time_of(&self, pts: i64) -> Rational {
        Rational::from_int(pts - self.pts.first().copied().unwrap_or(0)) * self.time_base
    }

    /// The frame due `elapsed` seconds after playback started at frame `from`, at `rate`
    /// (1 normal speed, 2 double, −1 reverse): through the presentation timestamps, so
    /// variable frame rate plays at its own pace rather than at a nominal rate.
    pub fn frame_due(&self, from: u64, elapsed: f64, rate: f64) -> u64 {
        let Some(&start) = self.pts.get(from as usize) else { return from };
        let t0 = self.time_of(start).to_f64();
        let t = (t0 + elapsed * rate).max(0.0);
        let n = self.frame_at(Rational::from_f64_with_den(t, 1_000_000)) as u64;
        n.min(self.len().saturating_sub(1) as u64)
    }

    /// The frame shown at `time` seconds from the first frame.
    pub fn frame_at(&self, time: Rational) -> usize {
        let first = self.pts.first().copied().unwrap_or(0);
        let ticks = time.checked_div(self.time_base).map(|t| t.mul_int_floor(1)).unwrap_or(0);
        self.shown_at(first.saturating_add(ticks))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 25 fps grid with every fifth frame dropped (20 shown per second): one second in is
    /// frame 20, not 25 (review: the monitor used the nominal rate); 2.16 s is frame 43.
    #[test]
    fn frames_are_due_by_their_timestamps() {
        let pts: Vec<i64> = (0..100).filter(|n| n % 5 != 0).map(|n| n * 512).collect();
        let index = FrameIndex {
            pts,
            keyframes: vec![],
            time_base: Rational::new(1, 12800).unwrap(),
            missing_timestamps: 0,
            leading_dropped: 0,
            numbering: Numbering::Timestamps,
            source: IndexSource::PacketScan,
            build_time: Duration::ZERO,
            cached: false,
        };
        // Frame k of the index is grid frame g with g % 5 != 0; time 0 is grid frame 1.
        assert_eq!(index.frame_due(0, 0.0, 1.0), 0);
        assert_eq!(index.frame_due(0, 0.96, 1.0), 19, "grid frame 25 at 1.00 s is dropped: 24 (index 19) is shown");
        assert_eq!(index.frame_due(0, 1.0, 1.0), 20);
        assert_eq!(index.frame_due(0, 2.16, 1.0), 43);
        // Reverse and double speed through the same timestamps.
        assert_eq!(index.frame_due(43, 1.2, -1.0), 19, "2.12 s − 1.2 s = 0.92 s: grid frame 24");
        assert_eq!(index.frame_due(0, 0.5, 2.0), 20);
    }
}
