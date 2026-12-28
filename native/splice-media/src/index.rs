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
    /// streams). The first picture out of a group (its keyframe's packet and those after it) has
    /// the group's first number, whatever came of the group before: so a group is right where the
    /// one before it was decoded too, which gives an open group's leading pictures their
    /// references.
    OutputOrder,
    /// By the packet each picture comes from (`FrameIndex::packet_pictures`): for program and
    /// transport streams whose packets lack presentation timestamps. The index is built from
    /// one decode of the whole stream, in the decoder's own output order; decoding then tags
    /// every packet with its ordinal and FFmpeg hands the tag back on the picture, so every
    /// picture is numbered exactly, whatever its timestamps, leading pictures included.
    Packets,
}

/// Where the index came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum IndexSource {
    /// The container's own index (MOV/MP4 and, for intra-only codecs, some others): no more than a
    /// few packets are read, so opening costs the same for a 10-second clip and a 10-hour one.
    Container,
    /// A demux pass over every packet of the stream (reads the file).
    PacketScan,
    /// The MXF file's index table segments (intra-only essence): read without demuxing.
    MxfIndexTable,
    /// One decode of the whole stream, numbering pictures in the decoder's output order
    /// ([`Numbering::Packets`]): program and transport streams whose packets lack timestamps.
    DecodePass,
}

/// What tells the packets of a stream apart, in demux order: a digest of where each is in the file
/// and how it begins. Their times do not: a demuxer makes them up where the file gives none, other
/// ones after a seek, and in files put together they come twice. The reverse index is rebuilt from
/// these same values when loading a disk cache.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct PacketMarks {
    values: Vec<i64>,
    #[serde(skip)]
    ordinals: std::collections::HashMap<i64, Option<u64>>,
}

impl PacketMarks {
    fn mark(packet: &ff::Packet) -> i64 {
        let data = packet.data().unwrap_or_default();
        // (Of pictures that share a pack only the first has a place, and what is left of a picture that
        // a seek came into the middle of can have the size of another.)
        let place = [packet.position() as i64, data.len() as i64].map(i64::to_le_bytes);
        crate::index_cache::fnv64(&[&place[0][..], &place[1], &data[..data.len().min(64)]].concat()) as i64
    }

    /// Which packet this is. `next`: the one it is if it follows the last one read. `None` if it is not
    /// as when the index was made (a demuxer that begins within a pack puts the rest of a picture
    /// before the next one).
    pub(crate) fn ordinal(&self, packet: &ff::Packet, next: Option<u64>) -> Option<u64> {
        let mark = Self::mark(packet);
        let is_next = |n: &u64| self.values.get(*n as usize) == Some(&mark);
        next.filter(is_next).or_else(|| self.ordinals.get(&mark).copied().flatten())
    }
}

impl From<Vec<i64>> for PacketMarks {
    fn from(values: Vec<i64>) -> Self {
        let mut ordinals = std::collections::HashMap::new();
        for (ordinal, &mark) in values.iter().enumerate() {
            ordinals.entry(mark).and_modify(|slot| *slot = None).or_insert(Some(ordinal as u64));
        }
        Self { values, ordinals }
    }
}

impl std::ops::Deref for PacketMarks {
    type Target = [i64];
    fn deref(&self) -> &[i64] {
        &self.values
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct FrameIndex {
    /// Presentation timestamps of the shown frames, ascending. Frame N is `pts[N]`.
    pub pts: Vec<i64>,
    /// Pictures that are never on the screen, because the next has the same timestamp: that
    /// timestamp once for each, ascending. The last of them is the frame.
    pub covered: Vec<i64>,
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
    /// With [`Numbering::Packets`]: for every packet of the stream in read order, the picture
    /// it produces (`-1` for none). Empty otherwise.
    pub packet_pictures: Vec<i32>,
    /// With [`Numbering::Packets`]: what a packet read after a seek is recognised by.
    pub packet_marks: PacketMarks,
    /// The packets the file gives no time (those before zero in Matroska), by their place in it,
    /// ascending, and the time each has here. The demuxer's guess at it depends on where it began
    /// to read, so [`FrameIndex::time_packet`] puts this one in its place. Empty for most files.
    pub early: Vec<(i64, i64)>,
}

/// Sorts timestamps and leaves one of each; those left out are returned (`FrameIndex::covered`).
fn one_each(pts: &mut Vec<i64>) -> Vec<i64> {
    pts.sort_unstable();
    let covered = pts.windows(2).filter(|w| w[0] == w[1]).map(|w| w[0]).collect();
    pts.dedup();
    covered
}

/// A packet of a stream, as a MOV or MP4 file lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Listed {
    pts: i64,
    dts: i64,
    pos: i64,
    key: bool,
    /// Only there for the ones after it (an edit list begins later).
    discard: bool,
}

/// Whether the file holds every packet its table lists. (Cut off, it lists more than it has.)
fn all_there(path: &std::path::Path, entries: &[ffi::IndexEntry]) -> bool {
    let Ok(length) = std::fs::metadata(path).map(|m| m.len()) else { return false };
    let end = |e: &ffi::IndexEntry| u64::try_from(e.pos).ok()?.checked_add(u64::try_from(e.size).ok()?);
    entries.iter().all(|e| end(e).is_some_and(|end| end <= length))
}

/// The packets of a stream from the sample table of a MOV or MP4 file, without reading them (the
/// pictures of a camera's file can be a hundred gigabytes). FFmpeg has the table, its edits applied,
/// but does not give the time a picture is shown at: the file says how far that is from the time it
/// is decoded at. Some packets are then read, at the beginning and at three places further on, and
/// must be exactly what is listed; else, and for whatever is out of the ordinary, there is no list
/// (of several edits FFmpeg's table can leave a picture out; a table that has no key frame at the
/// beginning would leave out all before its first; with a single one there is nowhere to look
/// further on).
/// (A packet may say it is a key frame where none is listed: Sony's cameras list the closed groups'
/// only. Seeking goes by what is listed, so that is what counts.)
fn listed(path: &std::path::Path, stream: usize, codec: ff::codec::Id, options: &InputOptions) -> Option<Vec<Listed>> {
    // (Whether these are shown is in the packets.)
    if matches!(codec, ff::codec::Id::VP8 | ff::codec::Id::VP9) {
        return None;
    }
    let mut input = crate::input::open(path, options).ok()?;
    if !ffi::input_is(&input, "mov") || crate::mov::is_fragmented(path) {
        return None;
    }
    ffi::read_only(&mut input, stream);
    let entries = ffi::stream_index_entries(&mut input, stream);
    let later = crate::mov::composition_offsets(path, stream)?;
    let edits = crate::mov::read_tracks(path)?.into_iter().nth(stream)?.edits;
    if edits.iter().filter(|e| e.media_time >= 0).count() > 1 {
        return None;
    }
    // (An edit list can leave some out, or have some twice.)
    if entries.is_empty() || entries.len() != later.len() {
        return None;
    }
    if !all_there(path, &entries) {
        return None;
    }
    let mut all: Vec<Listed> = (entries.iter().zip(&later))
        .map(|(e, later)| {
            let pts = e.timestamp.checked_add(*later)?;
            Some(Listed { pts, dts: e.timestamp, pos: e.pos, key: e.keyframe, discard: e.discard })
        })
        .collect::<Option<_>>()?;
    let keys: Vec<usize> = (0..all.len()).filter(|i| all[*i].key).collect();
    if keys.len() < 2 || keys[0] != 0 {
        return None;
    }
    let next = |input: &mut MediaInput| {
        loop {
            input.arm();
            let mut packet = ff::Packet::empty();
            packet.read(input).ok()?;
            if packet.stream() == stream {
                return Some(Listed {
                    pts: packet.pts()?,
                    dts: packet.dts()?,
                    pos: packet.position() as i64,
                    key: packet.is_key(),
                    discard: ffi::packet_is_discard(&packet),
                });
            }
        }
    };
    let is = |got: Option<Listed>, l: &Listed| got.is_some_and(|got| Listed { key: got.key && l.key, ..got } == *l);
    // Where a file counts from is the demuxer's affair: the first packet says it.
    let first = next(&mut input)?;
    let by = first.pts.checked_sub(all[0].pts)?;
    for l in &mut all {
        l.pts = l.pts.checked_add(by)?;
    }
    if !is(Some(first), &all[0]) || !all.iter().take(24).skip(1).all(|l| is(next(&mut input), l)) {
        return None;
    }
    for part in 1..=3 {
        let at = *keys.get((keys.len() * part / 3).max(1) - 1)?;
        input.arm();
        ffi::seek_stream(&mut input, stream, all[at].pts, ffi::SEEK_BACKWARD).ok()?;
        let got = next(&mut input)?;
        let from = all.iter().position(|l| l.pos == got.pos)?;
        if !is(Some(got), &all[from]) || !all[from + 1..].iter().take(7).all(|l| is(next(&mut input), l)) {
            return None;
        }
    }
    Some(all)
}

impl FrameIndex {
    /// The container's index when it can be trusted (intra-only codec, so pts = dts and every
    /// sample is a keyframe; one that is known to list them all), else the times the container lists
    /// or, where it lists none, a packet scan.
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
        Self::made_of(path, stream, intra_only, options, true)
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
        // Keep the expanded table within the same budget as the source index metadata.
        let bytes_per_frame = (size_of::<i64>() + size_of::<Keyframe>()) as u64;
        if mxf.duration > crate::mxf::MAX_INDEX_BYTES / bytes_per_frame
            || first.checked_add(mxf.duration as i64 - 1).is_none()
        {
            return Ok(None);
        }
        let n = mxf.duration as usize;
        let pts: Vec<i64> = (0..n as i64).map(|i| first + i).collect();
        let keyframes =
            pts.iter().enumerate().map(|(i, &p)| Keyframe { pts: p, dts: p, pos: -1, decode_index: i }).collect();
        Ok(Some(FrameIndex {
            pts,
            covered: Vec::new(),
            keyframes,
            time_base: Rational::from_ff(tb).ok_or(crate::Error::Unsupported("zero time base".into()))?,
            missing_timestamps: 0,
            leading_dropped: 0,
            numbering: Numbering::Timestamps,
            source: IndexSource::MxfIndexTable,
            build_time: started.elapsed(),
            cached: false,
            packet_pictures: Vec::new(),
            packet_marks: Default::default(),
            early: Vec::new(),
        }))
    }

    /// The index from the container's sample table, if it is known to list every picture. Most
    /// containers' is only there to seek by, and names a few of them, or those read so far:
    /// Matroska's has one picture until the file is sought in.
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
        let entries = ffi::stream_index_entries(&mut input, stream);
        let st = input.stream(stream).ok_or(ff::Error::StreamNotFound)?;
        let time_base = st.time_base();
        let mov = ffi::input_is(&input, "mov");
        let fragmented = mov && crate::mov::is_fragmented(path);
        let complete = match entries[..] {
            // The sample table, with the edits applied. That of a file written in fragments grows
            // as they are read, which can be the first only: does it go on to the end?
            [first, .., last] if fragmented => {
                let (count, end) = (entries.len() as i64, first.timestamp.saturating_add(st.duration()));
                let period = last.timestamp.saturating_sub(first.timestamp) / (count - 1);
                st.duration() > 0 && last.timestamp.saturating_add(period + period / 2) >= end
            }
            // As many as its header counts (else it was cut short, or never finished).
            _ if ffi::input_is(&input, "avi") => entries.len() as i64 == st.frames(),
            _ => mov && !fragmented,
        };
        // (A pipe has no length to compare with.)
        let whole = || !mov || !std::fs::metadata(path).is_ok_and(|m| m.is_file()) || all_there(path, &entries);
        let complete = complete && !entries.is_empty() && whole();
        if !complete || entries.iter().any(|e| !e.discard && !e.keyframe) {
            return Ok(None);
        }
        let mut pts = Vec::with_capacity(entries.len());
        let mut keyframes = Vec::with_capacity(entries.len());
        for e in entries.iter().filter(|e| !e.discard) {
            keyframes.push(Keyframe { pts: e.timestamp, dts: e.timestamp, pos: e.pos, decode_index: pts.len() });
            pts.push(e.timestamp);
        }
        let covered = one_each(&mut pts);
        keyframes.sort_by_key(|k| k.pts);
        Ok(Some(FrameIndex {
            pts,
            covered,
            keyframes,
            time_base: Rational::from_ff(time_base).ok_or(crate::Error::Unsupported("zero time base".into()))?,
            missing_timestamps: 0,
            leading_dropped: 0,
            numbering: Numbering::Timestamps,
            source: IndexSource::Container,
            build_time: started.elapsed(),
            cached: false,
            packet_pictures: Vec::new(),
            packet_marks: Default::default(),
            early: Vec::new(),
        }))
    }

    /// The index from one demux pass over the stream's packets.
    pub fn scan(path: &std::path::Path, stream: usize, intra_only: bool) -> crate::Result<FrameIndex> {
        Self::made_of(path, stream, intra_only, &InputOptions::default(), false)
    }

    /// The index from the packets' times: all of them read, or (`table`) from the container's list
    /// of them where it has one that proves right.
    fn made_of(
        path: &std::path::Path,
        stream: usize,
        intra_only: bool,
        options: &InputOptions,
        table: bool,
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
            /// The packet had a presentation timestamp of its own (not only a DTS).
            has_pts: bool,
            /// It makes a picture that is shown.
            shown: bool,
        }
        let started = std::time::Instant::now();
        let mut input: MediaInput = crate::input::open(path, options)?;
        let st = input.stream(stream).ok_or(ff::Error::StreamNotFound)?;
        let (time_base, codec) = (st.time_base(), st.parameters().id());
        let frame_rate = Rational::from_ff(st.avg_frame_rate())
            .filter(|r| r.num > 0)
            .or_else(|| Rational::from_ff(st.rate()).filter(|r| r.num > 0));
        // Matroska gives a picture its time or, before zero, none: that is what counts here, not
        // what FFmpeg makes up for those.
        let matroska = ffi::input_is(&input, "matroska");
        if matroska {
            input = crate::input::open_with_options(path, options, &Default::default(), &[("fflags", "nofillin")])?;
        }
        let mut entries = Vec::new();
        let mut missing = 0u64;
        let mut last_dts: Option<i64> = None;
        let mut all_pts_equal_dts = true;
        let mut seen_key = false;
        ffi::read_only(&mut input, stream);
        let listed = if table { listed(path, stream, codec, options) } else { None };
        let source = if listed.is_some() { IndexSource::Container } else { IndexSource::PacketScan };
        for l in listed.iter().flatten() {
            seen_key |= l.key;
            if !l.discard {
                all_pts_equal_dts &= l.pts == l.dts;
                let (timed, has_pts, shown) = (true, true, true);
                let Listed { pts, dts, pos, key, .. } = *l;
                entries.push(Entry { pts, dts, pos, key, decodable: seen_key, timed, has_pts, shown });
            }
        }
        while listed.is_none() {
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
                has_pts: packet.pts().is_some(),
                shown: ffi::packet_is_shown(codec, &packet),
            });
        }
        let tb = Rational::from_ff(time_base).ok_or(crate::Error::Unsupported("zero time base".into()))?;
        let period = frame_rate.and_then(|r| r.recip()).map_or(1, |p| crate::time::rescale(1, p, tb).max(1));
        let mut early = Vec::new();
        if matroska && missing > 0 && entries.iter().all(|e| e.has_pts || !e.timed) {
            // Those without a time come one after the other up to the first that has one, in the
            // order the decoder hands them out, which only it knows where pictures are reordered.
            let order = if ffi::codec_reorders(codec) {
                Self::order_without_times(path, stream, options)?
            } else {
                // The order they are in. (A picture shown again comes out as that of its first packet.)
                entries.iter().filter(|e| !e.timed && e.shown).map(|e| e.pos).collect()
            };
            let first = entries.iter().filter(|e| e.timed).map(|e| e.pts).min();
            let first = first.unwrap_or(order.len() as i64 * period);
            let place: std::collections::HashMap<i64, i64> = order.iter().copied().zip(0..).collect();
            for e in entries.iter_mut().filter(|e| !e.timed) {
                let place = place.get(&e.pos);
                e.shown = place.is_some();
                e.pts = first - (order.len() as i64 - place.unwrap_or(&-1)) * period;
                (e.dts, e.timed) = (e.pts, true);
                early.push((e.pos, e.pts));
            }
            early.sort_unstable();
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
            if e.shown {
                pts.push(e.pts);
            }
        }
        // A program or transport stream whose packets do not each carry their own presentation
        // timestamp (or whose timestamps do not give one entry per packet) cannot be indexed
        // from the packets: presentation order is never guessed from decode timestamps. Index
        // it from the decoder's own output instead (review: 13 MPEG-2 B-picture packets with a
        // DTS and no PTS made 70 pictures 63 index entries).
        let shown = &entries[leading..];
        let mut unique: Vec<i64> = shown.iter().map(|e| e.pts).collect();
        unique.sort_unstable();
        unique.dedup();
        // One whose time is a tick off another's (of 90,000), with its own place empty beside them: which
        // of the two comes first is not what the times say. (Further off it is a camera's own time.)
        let near = |w: &[i64]| w[2] - w[1] < 3 && w[1] - w[0] > period * 3 / 2;
        let moved = unique.windows(3).any(|w| near(w) || near(&[-w[2], -w[1], -w[0]]));
        if ffi::input_is_stream_format(&input)
            && !intra_only
            && shown.len() > 1
            && (shown.iter().any(|e| !e.has_pts) || unique.len() != shown.len() || moved)
        {
            drop(input);
            return Self::decode_pass(path, stream, options, missing, started);
        }
        let mut numbering = if all_pts_equal_dts && ffi::codec_reorders(codec) && pts.len() > 1 {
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
            pts = (0..pts.len() as i64).map(|k| base + k * period).collect();
            for k in &mut keyframes {
                k.pts = pts[k.decode_index];
            }
            numbering = Numbering::OutputOrder;
        }
        let covered = one_each(&mut pts);
        keyframes.sort_by_key(|k| k.pts);
        Ok(FrameIndex {
            pts,
            covered,
            keyframes,
            time_base: tb,
            missing_timestamps: missing,
            leading_dropped: leading,
            numbering,
            source,
            build_time: started.elapsed(),
            cached: false,
            packet_pictures: Vec::new(),
            packet_marks: Default::default(),
            early,
        })
    }

    /// The places in a Matroska file of the packets without a time, in the order their pictures
    /// come out of the decoder; of those that make one. Decodes no further than them.
    fn order_without_times(path: &std::path::Path, stream: usize, options: &InputOptions) -> crate::Result<Vec<i64>> {
        let mut input = crate::input::open_with_options(path, options, &Default::default(), &[("fflags", "nofillin")])?;
        let mut decoder =
            crate::video::open_decoder(&input, stream, None, 4, crate::ThreadKind::Frame, 0, true, false)?;
        let (mut order, mut ended) = (Vec::new(), false);
        loop {
            let mut frame = ff::frame::Video::empty();
            match decoder.receive_frame(&mut frame) {
                Ok(()) if frame.pts().is_some() => return Ok(order),
                Ok(()) => order.push(ffi::frame_tag(&frame) as i64),
                Err(ff::Error::Eof) => return Ok(order),
                Err(ff::Error::Other { errno }) if errno == ff::ffi::EAGAIN && ended => return Ok(order),
                Err(ff::Error::Other { errno }) if errno == ff::ffi::EAGAIN => {
                    input.arm();
                    let mut packet = ff::Packet::empty();
                    match packet.read(&mut input) {
                        Ok(()) if packet.stream() == stream => {
                            let pos = packet.position() as u64;
                            ffi::set_packet_tag(&mut packet, pos);
                            let _ = decoder.send_packet(&packet);
                        }
                        Ok(()) | Err(ff::Error::InvalidData) => {}
                        Err(ff::Error::Eof) => {
                            let _ = decoder.send_eof();
                            ended = true;
                        }
                        Err(e) => return Err(crate::input::map_err(e)),
                    }
                }
                // (A damaged picture is not shown.)
                Err(_) => {}
            }
        }
    }

    /// The time a packet at `pos` has here, if the file gives it none ([`FrameIndex::early`]).
    pub(crate) fn early_time(&self, pos: i64) -> Option<i64> {
        self.early.binary_search_by_key(&pos, |e| e.0).ok().map(|i| self.early[i].1)
    }

    /// Gives a packet just read that time.
    pub(crate) fn time_packet(&self, packet: &mut ff::Packet) {
        if let Some(pts) = self.early_time(packet.position() as i64) {
            packet.set_pts(Some(pts));
        }
    }

    /// The times of the pictures a decoder handed out (each the number of its packet, of `packets`,
    /// and its own time), one per frame and rising, and the frame each packet's picture is, -1 for
    /// none. Of several pictures at one time the last is the frame. One without a time comes a
    /// `period` after the one before it. So does one far back (the clock began anew); one that is
    /// only a little back, as muxers leave it that move single times, comes right after it, and
    /// those that follow keep their own.
    fn output_times(pictures: &[(u64, Option<i64>)], packets: usize, period: i64) -> (Vec<i64>, Vec<i32>) {
        let mut packet_pictures = vec![-1i32; packets];
        let mut pts: Vec<i64> = Vec::with_capacity(pictures.len());
        let base = pictures.iter().find_map(|p| p.1).unwrap_or(0);
        let mut last: Option<(usize, Option<i64>)> = None;
        for &(tag, own) in pictures {
            let before = pts.last().copied();
            let again = own.is_some() && last.is_some_and(|l| l.1 == own);
            if again {
                pts.pop();
                if let Some(slot) = last.and_then(|l| packet_pictures.get_mut(l.0)) {
                    *slot = -1;
                }
            }
            last = Some((tag as usize, own));
            if let Some(slot) = packet_pictures.get_mut(tag as usize)
                && *slot < 0
            {
                *slot = pts.len() as i32;
            }
            pts.push(match (own, before) {
                (_, Some(b)) if again => b,
                (Some(t), Some(b)) if t > b => t,
                (Some(t), Some(b)) if b.saturating_sub(t) < period => b + 1,
                (_, Some(b)) => b + period,
                (own, None) => own.unwrap_or(base),
            });
        }
        (pts, packet_pictures)
    }

    /// The index from one decode of the whole stream ([`Numbering::Packets`]): every packet
    /// is tagged with its ordinal, FFmpeg copies the tag to the picture it produces, and the
    /// pictures are numbered in the order the decoder outputs them. Timestamps are the
    /// pictures' own where they have one and rise monotonically; elsewhere they continue the
    /// grid at the frame rate (only for timing: numbering does not depend on them).
    fn decode_pass(
        path: &std::path::Path,
        stream: usize,
        options: &InputOptions,
        missing: u64,
        started: std::time::Instant,
    ) -> crate::Result<FrameIndex> {
        let mut input = crate::input::open(path, options)?;
        let st = input.stream(stream).ok_or(ff::Error::StreamNotFound)?;
        let time_base = st.time_base();
        let tb = Rational::from_ff(time_base).ok_or(crate::Error::Unsupported("zero time base".into()))?;
        let period = Rational::from_ff(st.avg_frame_rate())
            .filter(|r| r.num > 0)
            .or_else(|| Rational::from_ff(st.rate()).filter(|r| r.num > 0))
            .and_then(|r| r.recip())
            .map_or(1, |p| crate::time::rescale(1, p, tb).max(1));
        let mut ctx = ff::codec::Context::from_parameters(st.parameters())?;
        ctx.set_threading(ff::codec::threading::Config { kind: ff::codec::threading::Type::Frame, count: 4 });
        ctx.set_time_base(time_base);
        ffi::set_copy_opaque(&mut ctx);
        let mut decoder = ctx.decoder();
        decoder.set_packet_time_base(time_base);
        let mut decoder = decoder.video()?;
        // (byte position, dts, keyframe) of every packet of the stream, in read order.
        let mut packets: Vec<(i64, Option<i64>, bool)> = Vec::new();
        let mut marks: Vec<i64> = Vec::new();
        // (tag, pts) of every picture, in output order.
        let mut pictures: Vec<(u64, Option<i64>)> = Vec::new();
        let drain = |decoder: &mut ff::decoder::Video, pictures: &mut Vec<(u64, Option<i64>)>| loop {
            let mut frame = ff::frame::Video::empty();
            match decoder.receive_frame(&mut frame) {
                Ok(()) => pictures.push((ffi::frame_tag(&frame), frame.pts())),
                Err(ff::Error::Other { errno }) if errno == ff::ffi::EAGAIN => break,
                Err(ff::Error::Eof) => break,
                // A picture that fails to decode is not shown: not indexed either.
                Err(_) => continue,
            }
        };
        loop {
            input.arm();
            let mut packet = ff::Packet::empty();
            match packet.read(&mut input) {
                Ok(()) => {}
                Err(ff::Error::Eof) => break,
                Err(ff::Error::InvalidData) => continue,
                Err(e) => return Err(crate::input::map_err(e)),
            }
            if packet.stream() != stream {
                continue;
            }
            ffi::set_packet_tag(&mut packet, packets.len() as u64);
            packets.push((packet.position() as i64, packet.dts(), packet.is_key()));
            marks.push(PacketMarks::mark(&packet));
            let _ = decoder.send_packet(&packet);
            drain(&mut decoder, &mut pictures);
        }
        let _ = decoder.send_eof();
        drain(&mut decoder, &mut pictures);
        if pictures.is_empty() {
            return Err(crate::Error::NoVideo);
        }
        let (pts, packet_pictures) = Self::output_times(&pictures, packets.len(), period);
        let mut keyframes: Vec<Keyframe> = packets
            .iter()
            .enumerate()
            .filter(|(p, (_, _, key))| *key && packet_pictures[*p] >= 0)
            .map(|(p, &(pos, dts, _))| {
                let t = pts[packet_pictures[p] as usize];
                Keyframe { pts: t, dts: dts.unwrap_or(t), pos, decode_index: p }
            })
            .collect();
        keyframes.sort_by_key(|k| k.pts);
        Ok(FrameIndex {
            pts,
            covered: Vec::new(),
            keyframes,
            time_base: tb,
            missing_timestamps: missing,
            leading_dropped: 0,
            numbering: Numbering::Packets,
            source: IndexSource::DecodePass,
            build_time: started.elapsed(),
            cached: false,
            packet_marks: marks.into(),
            packet_pictures,
            early: Vec::new(),
        })
    }

    /// Drops frames presented before `pts` (pictures the decoder never outputs).
    pub fn drop_before(&mut self, pts: i64) {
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

    /// Whether another picture may follow the one just decoded at the same `pts`, and be the
    /// frame in its place.
    pub(crate) fn may_be_covered(&self, pts: i64) -> bool {
        self.covered.binary_search(&pts).is_ok()
    }

    /// Which picture of the stream frame `n` is, in presentation order.
    fn output_of(&self, n: usize) -> usize {
        let to = self.pts.get(n).map_or(self.covered.len(), |p| self.covered.partition_point(|c| c <= p));
        n + to
    }

    /// The frame that picture `output` of the stream is (or that covers it), and whether it is
    /// that frame. The inverse of `output_of`.
    pub(crate) fn frame_of_output(&self, output: usize) -> (usize, bool) {
        let (mut from, mut to) = (output.saturating_sub(self.covered.len()), output);
        while from < to {
            let middle = (from + to) / 2;
            if self.output_of(middle) < output { from = middle + 1 } else { to = middle }
        }
        (from, self.output_of(from) == output)
    }

    /// Index (into `keyframes`) of the last keyframe at or before frame `n` in decode order.
    pub fn keyframe_before_number(&self, n: usize) -> Option<usize> {
        match self.keyframes.binary_search_by_key(&self.output_of(n), |k| k.decode_index) {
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

    /// The keyframe whose packet is at `pos` in the file: `next` mostly.
    pub(crate) fn keyframe_at(&self, pos: i64, next: usize) -> Option<usize> {
        let is = |k: &Keyframe| k.pos == pos;
        if self.keyframes.get(next).is_some_and(is) { Some(next) } else { self.keyframes.iter().position(is) }
    }

    /// The frame a decode must start from to reach frame `n`.
    pub fn gop_start(&self, n: u64) -> u64 {
        match self.numbering {
            // Keyframe timestamps are their pictures' (Packets indexes number by packet, but
            // keep pictures and keyframes in timestamp order).
            Numbering::Timestamps | Numbering::Packets => {
                let Some(&pts) = self.pts.get(n as usize) else { return 0 };
                self.keyframe_before(pts).map_or(0, |k| self.keyframe_number(k))
            }
            Numbering::OutputOrder => self.keyframe_before_number(n as usize).map_or(0, |k| self.keyframe_number(k)),
        }
    }

    /// The frame a seek to frame `n` begins to decode at, or one before it. (Where pictures do not
    /// carry their own times that is a group earlier: see `VideoDecoder::seek_frame`.)
    pub fn seek_start(&self, n: u64) -> u64 {
        let start = self.gop_start(n);
        match self.numbering {
            Numbering::Timestamps => start,
            Numbering::Packets | Numbering::OutputOrder => start.checked_sub(1).map_or(0, |k| self.gop_start(k)),
        }
    }

    /// The first frame at or after `n` that a decode can start from.
    pub fn next_gop_start(&self, n: u64) -> Option<u64> {
        let k = match self.numbering {
            Numbering::Timestamps | Numbering::Packets => {
                let pts = *self.pts.get(n as usize)?;
                self.keyframes.partition_point(|k| k.pts < pts)
            }
            Numbering::OutputOrder => {
                let output = self.output_of(n as usize);
                self.keyframes.partition_point(|k| k.decode_index < output)
            }
        };
        (k < self.keyframes.len()).then(|| self.keyframe_number(k)).filter(|&g| g >= n)
    }

    /// The frame number of keyframe `k` of `keyframes`.
    fn keyframe_number(&self, k: usize) -> u64 {
        let key = &self.keyframes[k];
        match self.numbering {
            Numbering::OutputOrder => self.frame_of_output(key.decode_index).0 as u64,
            _ => self.number_of(key.pts).unwrap_or_else(|| self.shown_at(key.pts)) as u64,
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

    /// [`FrameIndex::time_of`] as a project [`crate::Time`], losslessly (see [`crate::time`]).
    pub fn time_of_model(&self, pts: i64) -> std::result::Result<crate::Time, crate::InexactTime> {
        self.time_of(pts).to_time()
    }

    /// The frame shown at project time `time` from the first frame: the last frame whose
    /// timestamp is at or before it (the time is rounded down to the time base, exactly).
    pub fn frame_at_time(&self, time: crate::Time) -> usize {
        let first = self.pts.first().copied().unwrap_or(0);
        let ticks = crate::Timestamp::from_time_floor(time, self.time_base).pts;
        self.shown_at(first.saturating_add(ticks))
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

    #[test]
    fn only_unique_marks_identify_a_packet() {
        let packet = |data: &[u8]| ff::Packet::copy(data);
        let marks: Vec<i64> = [&b"one"[..], b"two", b"three", b"two"].map(|d| PacketMarks::mark(&packet(d))).into();
        let marks = PacketMarks::from(marks);
        assert_eq!(marks.ordinal(&packet(b"three"), None), Some(2));
        assert_eq!(marks.ordinal(&packet(b"two"), None), None);
        assert_eq!(marks.ordinal(&packet(b"two"), Some(1)), Some(1));
        assert_eq!(marks.ordinal(&packet(b"two"), Some(3)), Some(3));
        assert_eq!(marks.ordinal(&packet(b"one"), Some(3)), Some(0));
        assert_eq!(marks.ordinal(&packet(b"six"), Some(3)), None, "of the size of others");
    }

    /// Pictures 100 apart. One a little back comes right after the one before it, and those after
    /// it are neither late nor taken for another at the same time.
    #[test]
    fn one_time_out_of_order_moves_no_other() {
        let times = |own: &[Option<i64>]| {
            let pictures: Vec<_> = own.iter().enumerate().map(|(k, t)| (k as u64, *t)).collect();
            FrameIndex::output_times(&pictures, own.len(), 100)
        };
        let some = |t: &[i64]| times(&t.iter().map(|t| Some(*t)).collect::<Vec<_>>());
        assert_eq!(some(&[0, 100, 200]), (vec![0, 100, 200], vec![0, 1, 2]));
        assert_eq!(some(&[0, 101, 100, 200, 300]), (vec![0, 101, 102, 200, 300], vec![0, 1, 2, 3, 4]));
        // The next is where the one before it would have been moved to; right after it.
        assert_eq!(some(&[0, 101, 100, 201, 300]), (vec![0, 101, 102, 201, 300], vec![0, 1, 2, 3, 4]));
        assert_eq!(some(&[0, 101, 100, 102, 300]), (vec![0, 101, 102, 103, 300], vec![0, 1, 2, 3, 4]));
        // Two and three at one time, also at one a little back: the last is the frame.
        assert_eq!(some(&[0, 100, 100, 200, 200, 200, 300]), (vec![0, 100, 200, 300], vec![0, -1, 1, -1, -1, 2, 3]));
        assert_eq!(some(&[0, 101, 100, 100, 200]), (vec![0, 101, 102, 200], vec![0, 1, -1, 2, 3]));
        // The clock begins anew; none of its own, at the start and later.
        assert_eq!(some(&[900, 1000, 0, 100, 1300]).0, vec![900, 1000, 1100, 1200, 1300]);
        assert_eq!(times(&[None, Some(200), None, Some(400)]).0, vec![200, 201, 301, 400]);
        assert_eq!(times(&[Some(0), None, None, Some(300)]).0, vec![0, 100, 200, 300]);
    }

    /// A 25 fps grid with every fifth frame dropped (20 shown per second): one second in is
    /// frame 20, not 25 (review: the monitor used the nominal rate); 2.16 s is frame 43.
    #[test]
    fn frames_are_due_by_their_timestamps() {
        let pts: Vec<i64> = (0..100).filter(|n| n % 5 != 0).map(|n| n * 512).collect();
        let index = FrameIndex {
            pts,
            covered: Vec::new(),
            keyframes: vec![],
            time_base: Rational::new(1, 12800).unwrap(),
            missing_timestamps: 0,
            leading_dropped: 0,
            numbering: Numbering::Timestamps,
            source: IndexSource::PacketScan,
            build_time: Duration::ZERO,
            cached: false,
            packet_pictures: Vec::new(),
            packet_marks: Default::default(),
            early: Vec::new(),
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
