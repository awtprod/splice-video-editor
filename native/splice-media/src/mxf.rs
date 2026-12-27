//! MXF index tables (SMPTE ST 377-1), read without demuxing, so opening a long MXF file does not
//! scan its essence.
//!
//! FFmpeg's MXF demuxer seeks with the file's index tables but does not expose them as stream
//! index entries, so [`crate::FrameIndex`] would otherwise read every packet. Here the Random
//! Index Pack at the end of the file lists the partitions; each partition pack says how many
//! bytes of index table segments follow its header metadata; the segments give the number of
//! edit units and, for VBR essence, one entry per edit unit with its key-frame flag and temporal
//! offset.
//!
//! Only what is needed for an intra-only video stream is used: the edit-unit count (from the
//! segments' durations, or for a CBR segment of unknown duration from the essence size). Anything
//! unexpected (no RIP, overlapping or inconsistent segments, more than one indexed body) returns
//! `None` and the caller scans packets instead. All reads are bounded by the file size and by fixed limits;
//! the parser never trusts a length without checking it.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// The key prefix shared by partition packs, the RIP and index table segments.
const PREFIX: [u8; 4] = [0x06, 0x0e, 0x2b, 0x34];
/// Most partitions and segments read before giving up.
const MAX_PARTITIONS: usize = 1 << 16;
pub(crate) const MAX_INDEX_BYTES: u64 = 256 << 20;

/// What the index tables say about the indexed essence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MxfIndex {
    /// Edit rate (numerator, denominator).
    pub edit_rate: (i32, i32),
    /// Number of edit units (frames) indexed, contiguous from 0.
    pub duration: u64,
    /// Every edit unit is a random-access point (always true for CBR / intra-only essence).
    pub all_key: bool,
    /// The count comes from explicit segment durations; `false` when it was derived from the
    /// essence size of a CBR body (the caller then requires the demuxer's duration to agree).
    pub exact: bool,
}

fn read_at(f: &mut std::fs::File, at: u64, buf: &mut [u8]) -> Option<()> {
    f.seek(SeekFrom::Start(at)).ok()?;
    f.read_exact(buf).ok()
}

/// A BER length at `data[0..]`: (length, bytes used).
fn ber(data: &[u8]) -> Option<(u64, usize)> {
    let first = *data.first()?;
    if first < 0x80 {
        return Some((first as u64, 1));
    }
    let n = (first & 0x7f) as usize;
    if n == 0 || n > 8 {
        return None;
    }
    let bytes = data.get(1..1 + n)?;
    Some((bytes.iter().fold(0u64, |v, b| (v << 8) | *b as u64), 1 + n))
}

fn be_u32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn be_u64(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(d.get(at..at + 8)?.try_into().ok()?))
}

fn is_partition_pack(key: &[u8]) -> bool {
    key.len() == 16
        && key[..4] == PREFIX
        && key[4] == 0x02
        && key[5] == 0x05
        && key[12] == 0x01
        && matches!(key[13], 0x02..=0x04)
}

fn is_index_segment(key: &[u8]) -> bool {
    key.len() == 16
        && key[..4] == PREFIX
        && key[4] == 0x02
        && key[5] == 0x53
        && key[12] == 0x01
        && key[13] == 0x10
        && key[14] == 0x01
}

fn is_rip(key: &[u8]) -> bool {
    key.len() == 16 && key[..4] == PREFIX && key[4] == 0x02 && key[5] == 0x05 && key[12] == 0x01 && key[13] == 0x11
}

/// One index table segment's fields.
#[derive(Debug, Default)]
struct Segment {
    edit_rate: (i32, i32),
    start: i64,
    duration: i64,
    edit_unit_bytes: u32,
    index_sid: u32,
    body_sid: u32,
    /// Entries (flags of each), when the segment has an entry array.
    key_flags: Vec<bool>,
}

fn parse_segment(v: &[u8]) -> Option<Segment> {
    let mut s = Segment::default();
    let mut at = 0;
    while at + 4 <= v.len() {
        let tag = u16::from_be_bytes([v[at], v[at + 1]]);
        let len = u16::from_be_bytes([v[at + 2], v[at + 3]]) as usize;
        let val = v.get(at + 4..at + 4 + len)?;
        match tag {
            0x3f0b if len == 8 => s.edit_rate = (be_u32(val, 0)? as i32, be_u32(val, 4)? as i32),
            0x3f0c if len == 8 => s.start = be_u64(val, 0)? as i64,
            0x3f0d if len == 8 => s.duration = be_u64(val, 0)? as i64,
            0x3f05 if len == 4 => s.edit_unit_bytes = be_u32(val, 0)?,
            0x3f06 if len == 4 => s.index_sid = be_u32(val, 0)?,
            0x3f07 if len == 4 => s.body_sid = be_u32(val, 0)?,
            0x3f0a => {
                // Batch: count, size of each, then entries of TemporalOffset (i8),
                // KeyFrameOffset (i8), Flags (u8), StreamOffset (u64), slices, pos table.
                let count = be_u32(val, 0)? as usize;
                let each = be_u32(val, 4)? as usize;
                if each < 11 || count.checked_mul(each)? > val.len().saturating_sub(8) {
                    return None;
                }
                s.key_flags = (0..count).map(|i| val[8 + i * each + 2] & 0x80 != 0).collect();
            }
            _ => {}
        }
        at += 4 + len;
    }
    Some(s)
}

/// Reads the index tables of an MXF file. `None` if it has none we can use.
pub(crate) fn read_index(path: &Path) -> Option<MxfIndex> {
    let mut f = crate::mov::open_plain(path)?;
    let size = f.metadata().ok()?.len();
    if size < 64 {
        return None;
    }
    // The header partition pack starts the file (allowing no run-in).
    let mut head = [0u8; 16];
    read_at(&mut f, 0, &mut head)?;
    if !is_partition_pack(&head) {
        return None;
    }
    // The Random Index Pack ends the file; its last four bytes are its length.
    let mut tail = [0u8; 4];
    read_at(&mut f, size - 4, &mut tail)?;
    let rip_len = u32::from_be_bytes(tail) as u64;
    if rip_len < 20 || rip_len > size || rip_len > 16 * MAX_PARTITIONS as u64 + 64 {
        return None;
    }
    let mut rip = vec![0u8; rip_len as usize];
    read_at(&mut f, size - rip_len, &mut rip)?;
    if !is_rip(&rip[..16]) {
        return None;
    }
    let (len, used) = ber(&rip[16..])?;
    let body = rip.get(16 + used..)?.get(..usize::try_from(len).ok()?)?;
    // (BodySID u32, ByteOffset u64) pairs, then the overall length u32.
    let pairs = body.len().saturating_sub(4) / 12;
    let mut segments = Vec::new();
    let mut index_bytes = 0u64;
    let mut offsets: Vec<u64> =
        (0..pairs.min(MAX_PARTITIONS)).map(|i| be_u64(body, i * 12 + 4)).collect::<Option<_>>()?;
    offsets.sort_unstable();
    // Per partition: its body SID and where its essence starts, if it has any.
    let mut partitions: Vec<(u64, u32, Option<u64>)> = Vec::new();
    for &offset in &offsets {
        if offset >= size {
            return None;
        }
        // Partition pack: key, BER length, then fixed fields (HeaderByteCount at 32,
        // IndexByteCount at 40 of the value).
        let mut pp = [0u8; 16 + 9 + 64];
        let n = (size - offset).min(pp.len() as u64) as usize;
        read_at(&mut f, offset, &mut pp[..n])?;
        if !is_partition_pack(&pp[..16]) {
            return None;
        }
        let (plen, pused) = ber(&pp[16..n])?;
        let value = pp.get(16 + pused..n)?;
        let header_bytes = be_u64(value, 32)?;
        let idx_bytes = be_u64(value, 40)?;
        let body_sid = be_u32(value, 60)?;
        index_bytes = index_bytes.checked_add(idx_bytes)?.checked_add(header_bytes)?;
        if index_bytes > MAX_INDEX_BYTES {
            return None;
        }
        // The index segments follow the header metadata (if this partition repeats it), with
        // KLV fill possibly before, between and after: walk the KLVs after the partition pack
        // through header metadata, fill and index, stopping at essence or the next partition.
        let pack_end = offset.checked_add(16 + pused as u64)?.checked_add(plen)?;
        let region = header_bytes.checked_add(idx_bytes)?.checked_add(64 << 10)?.min(size.saturating_sub(pack_end));
        let mut data = vec![0u8; region as usize];
        read_at(&mut f, pack_end, &mut data)?;
        let mut at = 0usize;
        let mut essence = None;
        while at + 17 <= data.len() {
            let key = &data[at..at + 16];
            if key[4] == 0x01 && key[5] == 0x02 && key[..4] == PREFIX {
                essence = Some(pack_end + at as u64);
                break;
            }
            if key[..4] != PREFIX || is_partition_pack(key) {
                break;
            }
            let Some((l, u)) = ber(&data[at + 16..]) else { break };
            let value = usize::try_from(l).ok().and_then(|l| data.get(at + 16 + u..)?.get(..l));
            let Some(v) = value else { break };
            if is_index_segment(key) {
                segments.push(parse_segment(v)?);
            }
            at += 16 + u + v.len();
        }
        partitions.push((offset, body_sid, essence));
    }
    if segments.is_empty() {
        return None;
    }
    // One indexed body; segments ordered by start, the same segment may be repeated in several
    // partitions (header and footer copies).
    let sid = (segments[0].index_sid, segments[0].body_sid);
    if segments.iter().any(|s| (s.index_sid, s.body_sid) != sid) {
        return None;
    }
    segments.sort_by_key(|s| s.start);
    segments.dedup_by_key(|s| (s.start, s.duration));
    let edit_rate = segments[0].edit_rate;
    if edit_rate.0 <= 0 || edit_rate.1 <= 0 || segments.iter().any(|s| s.edit_rate != edit_rate) {
        return None;
    }
    // Essence bytes of the indexed body: from each of its partitions' first essence KLV to the
    // next partition (or the RIP).
    let body_bytes = || -> Option<u64> {
        let mut total = 0u64;
        for (i, &(offset, sid_of, essence)) in partitions.iter().enumerate() {
            if sid_of != sid.1 || sid_of == 0 {
                continue;
            }
            let end = partitions.get(i + 1).map_or(size - rip_len, |p| p.0);
            let start = essence?;
            if start < offset || start > end {
                return None;
            }
            total += end - start;
        }
        Some(total)
    };
    // A CBR segment with no duration (FFmpeg writes one before the essence) covers the whole
    // body: its edit units are the essence bytes over the edit unit size.
    // The last edit unit may lack its trailing KLV fill (FFmpeg omits it), so the count is
    // rounded up when the shortfall is less than one KAG-aligned fill.
    let mut exact = true;
    if segments.len() == 1 && segments[0].duration == 0 && segments[0].edit_unit_bytes > 0 {
        let eub = segments[0].edit_unit_bytes as u64;
        let bytes = body_bytes()?;
        let short = (eub - bytes % eub) % eub;
        if bytes == 0 || short >= 64 << 10 || short >= eub / 2 {
            return None;
        }
        segments[0].duration = bytes.div_ceil(eub) as i64;
        exact = false;
    }
    let mut next = 0i64;
    let mut all_key = true;
    let mut cbr_bytes = 0u64;
    for (i, s) in segments.iter().enumerate() {
        if s.start != next || s.duration < 0 {
            return None;
        }
        if s.edit_unit_bytes == 0 {
            // VBR: one entry per edit unit.
            if s.key_flags.len() as i64 != s.duration {
                return None;
            }
            all_key &= s.key_flags.iter().all(|k| *k);
        } else if s.duration > 0 {
            let unit = u64::from(s.edit_unit_bytes);
            let mut bytes = (s.duration as u64).checked_mul(unit)?;
            if i + 1 == segments.len() {
                // Only the trailing fill of the final unit may be absent.
                bytes -= (unit / 2).min(64 << 10).saturating_sub(1);
            }
            cbr_bytes = cbr_bytes.checked_add(bytes)?;
        }
        next = next.checked_add(s.duration)?;
    }
    if cbr_bytes > 0 && cbr_bytes > body_bytes()? {
        return None;
    }
    (next > 0).then_some(MxfIndex { edit_rate, duration: next as u64, all_key, exact })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ber_lengths() {
        assert_eq!(ber(&[0x05]), Some((5, 1)));
        assert_eq!(ber(&[0x83, 0x01, 0x00, 0x00]), Some((65536, 4)));
        assert_eq!(ber(&[0x80]), None);
        assert_eq!(ber(&[0x89, 0, 0, 0, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(ber(&[0x82, 0x01]), None);
    }

    #[test]
    fn hostile_segments_are_refused() {
        // An entry array claiming more entries than it holds.
        let mut v = vec![0x3f, 0x0a, 0x00, 0x08];
        v.extend_from_slice(&1000u32.to_be_bytes());
        v.extend_from_slice(&11u32.to_be_bytes());
        assert!(parse_segment(&v).is_none());
        // A local tag running past the end.
        assert!(parse_segment(&[0x3f, 0x0d, 0x00, 0x08, 0, 0]).is_none());
        // Garbage files.
        let dir = std::env::temp_dir().join(format!("splice-mxf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.mxf");
        std::fs::write(&p, [0u8; 100]).unwrap();
        assert!(read_index(&p).is_none());
        let mut fake = PREFIX.to_vec();
        fake.extend_from_slice(&[0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, 0x02, 0x04, 0x00]);
        fake.resize(200, 0xff);
        std::fs::write(&p, &fake).unwrap();
        assert!(read_index(&p).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
