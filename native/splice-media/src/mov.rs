//! MOV/MP4 edit lists, read from the file itself.
//!
//! FFmpeg's MOV demuxer applies edit lists by discarding and re-stamping whole packets. For
//! video that is exact (an edit starts on a picture), but audio packets hold many samples
//! (1024 for PCM in FFmpeg's MOV demuxer), so an edit that starts inside a packet is applied up
//! to a packet early or late: a two-entry edit list on PCM played 128 samples early through
//! Splice and 448 samples late through FFmpeg's own command line. [`crate::AudioDecoder`]
//! therefore opens MOV/MP4 audio with `ignore_editlist` and maps media time to presentation
//! time itself, to the sample, with the edits read here.
//!
//! Bounded parsing: box sizes are checked against their parent, `moov` is read whole only up
//! to 64 MiB, and anything malformed means "no edit list" (FFmpeg's handling is used then).

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// One edit: `duration` of the presentation (movie timescale) shows the media from `media_time`
/// (media timescale), or nothing for an empty edit (`media_time` −1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Edit {
    pub duration: u64,
    pub media_time: i64,
    /// Playback rate (16.16 fixed point); only 1.0 (0x10000) is mapped.
    pub rate: i32,
}

/// The edits of one track, with the timescales that give them meaning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrackEdits {
    pub handler: [u8; 4],
    pub movie_timescale: u32,
    pub media_timescale: u32,
    pub edits: Vec<Edit>,
}

const MAX_MOOV: u64 = 64 << 20;

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn be64(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(d.get(at..at + 8)?.try_into().ok()?))
}

/// The child boxes of a box body: (type, body).
fn boxes(mut d: &[u8]) -> Option<Vec<([u8; 4], &[u8])>> {
    let mut out = Vec::new();
    while d.len() >= 8 {
        let size = be32(d, 0)? as u64;
        let kind: [u8; 4] = d[4..8].try_into().ok()?;
        let (header, size) = match size {
            1 => (16, be64(d, 8)?),
            0 => (8, d.len() as u64),
            s => (8, s),
        };
        if size < header as u64 || size > d.len() as u64 {
            return None;
        }
        out.push((kind, &d[header..size as usize]));
        d = &d[size as usize..];
    }
    Some(out)
}

fn child<'a>(d: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(d)?.into_iter().find(|(k, _)| k == kind).map(|(_, b)| b)
}

/// Timescale of an `mvhd` or `mdhd` body.
fn timescale(d: &[u8]) -> Option<u32> {
    match d.first()? {
        0 => be32(d, 12),
        1 => be32(d, 20),
        _ => None,
    }
}

fn parse_elst(d: &[u8]) -> Option<Vec<Edit>> {
    let version = *d.first()?;
    let count = be32(d, 4)? as usize;
    let each = if version == 1 { 20 } else { 12 };
    if count > (d.len().saturating_sub(8)) / each {
        return None;
    }
    let mut edits = Vec::with_capacity(count);
    for i in 0..count {
        let at = 8 + i * each;
        let (duration, media_time, rate_at) = if version == 1 {
            (be64(d, at)?, be64(d, at + 8)? as i64, at + 16)
        } else {
            (be32(d, at)? as u64, be32(d, at + 4)? as i32 as i64, at + 8)
        };
        edits.push(Edit { duration, media_time, rate: be32(d, rate_at)? as i32 });
    }
    Some(edits)
}

/// Opens a file on a disk to look into it beside FFmpeg, and nothing else: what is in a pipe can be
/// read only once, and opening it again waits for a writer that is gone.
pub(crate) fn open_plain(path: &Path) -> Option<std::fs::File> {
    std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    std::fs::File::open(path).ok()
}

/// The body of the first top-level box of `kind` (`None`: none, larger than `max`, or a box that
/// claims more than the file holds comes first).
fn top_box(path: &Path, kind: &[u8; 4], max: u64) -> Option<Vec<u8>> {
    let mut f = open_plain(path)?;
    let len = f.metadata().ok()?.len();
    let mut at = 0u64;
    let mut head = [0u8; 16];
    loop {
        if at + 8 > len {
            return None;
        }
        f.seek(SeekFrom::Start(at)).ok()?;
        let n = f.read(&mut head).ok()?;
        if n < 8 {
            return None;
        }
        let size = be32(&head, 0)? as u64;
        let (header, size) = match size {
            1 if n >= 16 => (16, be64(&head, 8)?),
            0 => (8, len - at),
            s => (8, s),
        };
        if size < header || size > len - at {
            return None;
        }
        if &head[4..8] == kind {
            if size - header > max {
                return None;
            }
            let mut body = vec![0u8; (size - header) as usize];
            f.seek(SeekFrom::Start(at + header)).ok()?;
            f.read_exact(&mut body).ok()?;
            return Some(body);
        }
        at += size;
    }
}

const MAX_XML: u64 = 1 << 20;

/// Whether this is a file on a disk that begins as a MOV or MP4 file does. (Nothing else is opened to
/// find out: what is in a pipe can be read only once.)
pub(crate) fn begins_as_one(path: &Path) -> bool {
    let kind = || {
        let mut head = [0u8; 8];
        open_plain(path)?.read_exact(&mut head).ok()?;
        head[4..].try_into().ok()
    };
    kind().is_some_and(|k: [u8; 4]| {
        [b"ftyp", b"moov", b"mdat", b"wide", b"free", b"skip", b"pnot", b"styp", b"uuid"].contains(&&k)
    })
}

/// Whether the file is written in fragments, its samples listed piece by piece.
pub(crate) fn is_fragmented(path: &Path) -> bool {
    top_box(path, b"moov", MAX_MOOV).is_some_and(|m| child(&m, b"mvex").is_some())
}

/// The XML document a camera leaves in the file's own `meta` box (Sony's XAVC clip metadata).
pub(crate) fn camera_xml(path: &Path) -> Option<String> {
    let meta = top_box(path, b"meta", MAX_XML)?;
    // A full box (version and flags first), or a plain one as QuickTime writes it.
    let xml = [4, 0].into_iter().find_map(|skip| child(meta.get(skip..)?, b"xml "))?;
    let text = xml.get(4..)?;
    Some(String::from_utf8_lossy(text).trim_end_matches('\0').to_owned())
}

/// The edit lists of every track of a MOV/MP4 file, in track order (`None` if there is no
/// readable `moov`). Tracks without an edit list have an empty `edits`.
pub(crate) fn read_tracks(path: &Path) -> Option<Vec<TrackEdits>> {
    let moov = top_box(path, b"moov", MAX_MOOV)?;
    let movie_timescale = timescale(child(&moov, b"mvhd")?)?;
    let mut tracks = Vec::new();
    for (kind, trak) in boxes(&moov)? {
        if &kind != b"trak" {
            continue;
        }
        let mdia = child(trak, b"mdia")?;
        let media_timescale = timescale(child(mdia, b"mdhd")?)?;
        let handler: [u8; 4] = child(mdia, b"hdlr").and_then(|h| h.get(8..12)?.try_into().ok()).unwrap_or(*b"    ");
        let edits = child(trak, b"edts").and_then(|e| child(e, b"elst")).and_then(parse_elst).unwrap_or_default();
        tracks.push(TrackEdits { handler, movie_timescale, media_timescale, edits });
    }
    Some(tracks)
}

/// How much later than it is decoded each picture of a track is shown (media timescale), in the
/// order the file lists them; `None` where that cannot be read, or the track is no picture's.
pub(crate) fn composition_offsets(path: &Path, track: usize) -> Option<Vec<i64>> {
    let moov = top_box(path, b"moov", MAX_MOOV)?;
    let trak = boxes(&moov)?.into_iter().filter(|(k, _)| k == b"trak").nth(track)?.1;
    let mdia = child(trak, b"mdia")?;
    if child(mdia, b"hdlr")?.get(8..12)? != b"vide" {
        return None;
    }
    offsets(child(child(mdia, b"minf")?, b"stbl")?)
}

fn offsets(stbl: &[u8]) -> Option<Vec<i64>> {
    let sizes = child(stbl, b"stsz")?;
    let count = be32(sizes, 8)? as usize;
    // (With one size for all there is no list to hold the count against.)
    if be32(sizes, 4)? != 0 || count > sizes.len().saturating_sub(12) / 4 {
        return None;
    }
    let Some(ctts) = child(stbl, b"ctts") else { return Some(vec![0; count]) };
    let runs = be32(ctts, 4)? as usize;
    if runs > ctts.len().saturating_sub(8) / 8 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..runs {
        let (n, by) = (be32(ctts, 8 + i * 8)? as usize, be32(ctts, 12 + i * 8)? as i32);
        if n > count - out.len() {
            return None;
        }
        out.resize(out.len() + n, i64::from(by));
    }
    (out.len() == count).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_table_that_lies_gives_no_offsets() {
        let boxed = |kind: &[u8; 4], words: &[u32]| {
            let mut v = (words.len() as u32 * 4 + 8).to_be_bytes().to_vec();
            v.extend_from_slice(kind);
            words.iter().for_each(|w| v.extend_from_slice(&w.to_be_bytes()));
            v
        };
        let stbl = |sizes: &[u32], ctts: &[u32]| [boxed(b"stsz", sizes), boxed(b"ctts", ctts)].concat();
        let five = [0, 0, 5, 9, 9, 9, 9, 9];
        let below = (-2i32) as u32;
        assert_eq!(offsets(&stbl(&five, &[0, 2, 2, 3, 3, below])), Some(vec![3, 3, -2, -2, -2]));
        assert_eq!(offsets(&boxed(b"stsz", &five)), Some(vec![0; 5]));
        for (sizes, ctts) in [
            (&[0, 0, 6, 9, 9, 9, 9, 9][..], &[0, 1, 5, 0][..]), // more samples than sizes
            (&[0, 9, u32::MAX][..], &[0, 1, 5, 0][..]),         // one size for all
            (&five[..], &[0, 1, 4, 0][..]),                     // too few
            (&five[..], &[0, 1, u32::MAX, 0][..]),              // too many
            (&five[..], &[0, 9, 5, 0][..]),                     // more runs than there are
        ] {
            assert_eq!(offsets(&stbl(sizes, ctts)), None, "{sizes:?} {ctts:?}");
        }
    }

    #[test]
    fn hostile_boxes_are_refused() {
        // A box claiming more than its parent holds.
        let mut d = 100u32.to_be_bytes().to_vec();
        d.extend_from_slice(b"trak");
        d.extend_from_slice(&[0; 8]);
        assert!(boxes(&d).is_none());
        // An elst claiming more entries than it holds.
        let mut e = vec![0u8, 0, 0, 0];
        e.extend_from_slice(&1_000_000u32.to_be_bytes());
        assert!(parse_elst(&e).is_none());
        let mut ok = vec![0u8, 0, 0, 0];
        ok.extend_from_slice(&1u32.to_be_bytes());
        ok.extend_from_slice(&24000u32.to_be_bytes());
        ok.extend_from_slice(&(-1i32).to_be_bytes());
        ok.extend_from_slice(&0x10000u32.to_be_bytes());
        assert_eq!(parse_elst(&ok), Some(vec![Edit { duration: 24000, media_time: -1, rate: 0x10000 }]));
    }
}
