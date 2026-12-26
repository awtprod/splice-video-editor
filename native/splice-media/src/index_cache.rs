//! A persistent on-disk cache of frame indexes, so a long-GOP file is scanned once.
//!
//! **Key.** An entry is keyed by the file's identity, not its path: size, modification time,
//! change time (Unix `ctime`, Windows `ChangeTime`: every write moves it, and no ordinary call
//! sets it back), the file's number on its volume (Unix inode, Windows volume serial
//! and file index), and a hash of the first and last 64 KiB. The entry stores the identity it
//! was built for and is only used when the current file matches it exactly, so a file that is
//! replaced in place (even with the same size and its old modification time restored) is
//! scanned again, never served a stale index. Entries also record the format version and the
//! libavformat version that built them.
//!
//! **Format.** One small binary file per entry (little-endian, a checksum at the end), written
//! to a temporary file and renamed, so a crash leaves either the old entry or the new one. A
//! damaged or truncated entry is ignored and rebuilt. The directory is pruned to
//! [`IndexCache::max_entries`] files, oldest first.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::index::{FrameIndex, IndexSource, Keyframe, Numbering};
use crate::time::Rational;

const MAGIC: &[u8; 8] = b"SPLIDX01";
const VERSION: u32 = 5;
const BLOCK: u64 = 64 * 1024;
/// Refuse entries claiming more frames than this (about 46 days at 60 fps).
const MAX_FRAMES: u64 = 1 << 28;
/// Refuse entry files larger than this before reading them (a 24-hour 60 fps index is
/// about 41 MB).
const MAX_ENTRY_BYTES: u64 = 256 << 20;
/// Makes temporary file names unique between threads of one process.
static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// FNV-1a, 64-bit: a stable hash for cache keys and the entry checksum (not cryptographic;
/// the identity's other fields, which are compared exactly, carry most of the weight).
fn fnv(mut h: u64, data: &[u8]) -> u64 {
    for b in data {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}
/// [`fnv`] of one piece of data.
pub(crate) fn fnv64(data: &[u8]) -> u64 {
    fnv(FNV_OFFSET, data)
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// What identifies one version of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    pub size: u64,
    /// Nanoseconds since the Unix epoch (0 if unknown).
    pub modified_ns: i128,
    /// Unix change time or Windows creation time, nanoseconds since the epoch (0 if unknown).
    pub changed_ns: i128,
    /// Inode (Unix; 0 elsewhere).
    pub inode: u64,
    pub head_hash: u64,
    pub tail_hash: u64,
}

fn ns_since_epoch(t: std::io::Result<SystemTime>) -> i128 {
    match t {
        Ok(t) => match t.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(d) => d.as_nanos() as i128,
            Err(e) => -(e.duration().as_nanos() as i128),
        },
        Err(_) => 0,
    }
}

impl FileIdentity {
    /// Reads the identity of the file at `path` (a stat and two 64 KiB reads).
    pub fn of(path: &Path) -> std::io::Result<FileIdentity> {
        let mut file = std::fs::File::open(path)?;
        let meta = file.metadata()?;
        let size = meta.len();
        #[cfg(unix)]
        let (changed_ns, inode) = {
            use std::os::unix::fs::MetadataExt;
            (meta.ctime() as i128 * 1_000_000_000 + meta.ctime_nsec() as i128, meta.ino())
        };
        #[cfg(windows)]
        let (changed_ns, inode) = windows_change(&file)?;
        #[cfg(not(any(unix, windows)))]
        let (changed_ns, inode) = (ns_since_epoch(meta.created()), 0u64);
        let modified_ns = ns_since_epoch(meta.modified());
        let mut buf = vec![0u8; BLOCK as usize];
        let head = read_block(&mut file, 0, &mut buf)?;
        let head_hash = fnv(FNV_OFFSET, &buf[..head]);
        let tail_at = size.saturating_sub(BLOCK);
        let tail = read_block(&mut file, tail_at, &mut buf)?;
        let tail_hash = fnv(FNV_OFFSET ^ 1, &buf[..tail]);
        Ok(FileIdentity { size, modified_ns, changed_ns, inode, head_hash, tail_hash })
    }

    /// The cache key: a hash of every field.
    pub fn key(&self) -> u64 {
        let mut h = FNV_OFFSET;
        for part in [
            &self.size.to_le_bytes()[..],
            &self.modified_ns.to_le_bytes(),
            &self.changed_ns.to_le_bytes(),
            &self.inode.to_le_bytes(),
            &self.head_hash.to_le_bytes(),
            &self.tail_hash.to_le_bytes(),
        ] {
            h = fnv(h, part);
        }
        h
    }
}

/// Windows: `ChangeTime` (100 ns units) and the volume serial number with the 64-bit file
/// index; an error when either query fails (no identity: nothing is shared or cached for the
/// file, rather than a weaker identity).
#[cfg(windows)]
pub(crate) fn windows_change(file: &std::fs::File) -> std::io::Result<(i128, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let h = file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
    // SAFETY: `h` is an open handle owned by `file` for this call; both structures are zeroed,
    // sized and written only by the calls.
    unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(h, &mut info) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut basic: FILE_BASIC_INFO = std::mem::zeroed();
        if GetFileInformationByHandleEx(
            h,
            FileBasicInfo,
            &mut basic as *mut FILE_BASIC_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
        let node = index ^ ((info.dwVolumeSerialNumber as u64) << 32).rotate_left(17);
        Ok((basic.ChangeTime as i128 * 100, node))
    }
}

fn read_block(file: &mut std::fs::File, at: u64, buf: &mut [u8]) -> std::io::Result<usize> {
    use std::io::Seek;
    file.seek(std::io::SeekFrom::Start(at))?;
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// An index as cached: the frame index plus what [`crate::VideoDecoder::open`] derived from
/// decoding the first picture.
#[derive(Clone, Debug)]
pub(crate) struct CachedIndex {
    pub stream: usize,
    pub field_coded: bool,
    pub index: FrameIndex,
}

/// Counters, for reports and tests.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct IndexCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub stores: u64,
    /// Entries found but not used: built for another version of the file, another format or
    /// libavformat version, or damaged.
    pub rejected: u64,
}

/// The on-disk index cache.
#[derive(Debug)]
pub struct IndexCache {
    dir: PathBuf,
    pub max_entries: usize,
    stats: std::sync::Mutex<IndexCacheStats>,
}

impl IndexCache {
    /// A cache in `dir` (created when the first entry is stored).
    pub fn new(dir: impl Into<PathBuf>) -> IndexCache {
        IndexCache { dir: dir.into(), max_entries: 4096, stats: Default::default() }
    }

    /// The per-user default: `SPLICE_INDEX_CACHE` if set, else `$XDG_CACHE_HOME/splice/index`
    /// or `~/.cache/splice/index` (Unix), `%LOCALAPPDATA%\Splice\index` (Windows).
    pub fn default_location() -> Option<PathBuf> {
        if let Some(d) = std::env::var_os("SPLICE_INDEX_CACHE") {
            return Some(PathBuf::from(d));
        }
        if cfg!(windows) {
            return std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Splice").join("index"));
        }
        if let Some(d) = std::env::var_os("XDG_CACHE_HOME") {
            return Some(PathBuf::from(d).join("splice").join("index"));
        }
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache").join("splice").join("index"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn stats(&self) -> IndexCacheStats {
        self.stats.lock().map(|s| *s).unwrap_or_default()
    }

    fn count(&self, f: impl FnOnce(&mut IndexCacheStats)) {
        if let Ok(mut s) = self.stats.lock() {
            f(&mut s);
        }
    }

    fn entry_path(&self, id: &FileIdentity) -> PathBuf {
        self.dir.join(format!("{:016x}.idx", id.key()))
    }

    /// The cached index for this version of the file, if there is a valid one.
    pub(crate) fn load(&self, id: &FileIdentity) -> Option<CachedIndex> {
        let started = Instant::now();
        // Check the size before reading: a damaged or foreign file is not read whole.
        let path = self.entry_path(id);
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_ENTRY_BYTES) {
            self.count(|s| {
                s.rejected += 1;
                s.misses += 1
            });
            return None;
        }
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => {
                self.count(|s| s.misses += 1);
                return None;
            }
        };
        match decode(&bytes, id) {
            Some(mut c) => {
                c.index.build_time = started.elapsed();
                c.index.cached = true;
                self.count(|s| s.hits += 1);
                Some(c)
            }
            None => {
                self.count(|s| {
                    s.rejected += 1;
                    s.misses += 1
                });
                None
            }
        }
    }

    /// Stores an index for this version of the file. Failures are logged, not returned: the
    /// cache is an optimisation.
    pub(crate) fn store(&self, id: &FileIdentity, stream: usize, field_coded: bool, index: &FrameIndex) {
        let result = (|| -> std::io::Result<()> {
            std::fs::create_dir_all(&self.dir)?;
            let bytes = encode(stream, field_coded, index, id);
            let path = self.entry_path(id);
            let n = TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tmp = self.dir.join(format!(".{:016x}.{}.{n}.tmp", id.key(), std::process::id()));
            std::fs::write(&tmp, &bytes)?;
            std::fs::rename(&tmp, &path)?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.count(|s| s.stores += 1);
                self.prune();
            }
            Err(e) => log::warn!("index cache {}: {e}", crate::redact::Redacted(&self.dir)),
        }
    }

    /// Deletes the oldest entries beyond `max_entries`.
    fn prune(&self) {
        let Ok(dir) = std::fs::read_dir(&self.dir) else { return };
        let mut entries: Vec<(SystemTime, PathBuf)> = dir
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "idx"))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        if entries.len() <= self.max_entries {
            return;
        }
        entries.sort();
        let excess = entries.len() - self.max_entries;
        for (_, p) in entries.into_iter().take(excess) {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn libavformat_version() -> u32 {
    crate::ffi::library_info().get("libavformat").map_or(0, |l| fnv(FNV_OFFSET, l.version.as_bytes()) as u32)
}

struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i128(&mut self, v: i128) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_at_checked(N)?;
        self.0 = rest;
        head.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take::<1>()?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take()?))
    }
    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take()?))
    }
    fn i128(&mut self) -> Option<i128> {
        Some(i128::from_le_bytes(self.take()?))
    }
}

fn write_identity(w: &mut Writer, id: &FileIdentity) {
    w.u64(id.size);
    w.i128(id.modified_ns);
    w.i128(id.changed_ns);
    w.u64(id.inode);
    w.u64(id.head_hash);
    w.u64(id.tail_hash);
}

fn encode(stream: usize, field_coded: bool, ix: &FrameIndex, id: &FileIdentity) -> Vec<u8> {
    let mut w = Writer(Vec::with_capacity(128 + ix.pts.len() * 8 + ix.keyframes.len() * 32));
    w.0.extend_from_slice(MAGIC);
    w.u32(VERSION);
    w.u32(libavformat_version());
    write_identity(&mut w, id);
    w.u32(stream as u32);
    w.u8(field_coded as u8);
    w.u8(match ix.numbering {
        Numbering::Timestamps => 0,
        Numbering::OutputOrder => 1,
        Numbering::Packets => 2,
    });
    w.u8(match ix.source {
        IndexSource::Container => 0,
        IndexSource::PacketScan => 1,
        IndexSource::MxfIndexTable => 2,
        IndexSource::DecodePass => 3,
    });
    w.i64(ix.time_base.num);
    w.i64(ix.time_base.den);
    w.u64(ix.missing_timestamps);
    w.u64(ix.leading_dropped as u64);
    w.u64(ix.pts.len() as u64);
    for p in &ix.pts {
        w.i64(*p);
    }
    w.u64(ix.covered.len() as u64);
    for p in &ix.covered {
        w.i64(*p);
    }
    w.u64(ix.keyframes.len() as u64);
    for k in &ix.keyframes {
        w.i64(k.pts);
        w.i64(k.dts);
        w.i64(k.pos);
        w.u64(k.decode_index as u64);
    }
    w.u64(ix.packet_pictures.len() as u64);
    for p in &ix.packet_pictures {
        w.u32(*p as u32);
    }
    for (i, _) in ix.packet_pictures.iter().enumerate() {
        w.i64(ix.packet_marks.get(i).copied().unwrap_or_default());
    }
    w.u64(ix.early.len() as u64);
    for (pos, pts) in &ix.early {
        w.i64(*pos);
        w.i64(*pts);
    }
    let sum = fnv(FNV_OFFSET, &w.0);
    w.u64(sum);
    w.0
}

fn decode(bytes: &[u8], id: &FileIdentity) -> Option<CachedIndex> {
    let (body, sum) = bytes.split_at_checked(bytes.len().checked_sub(8)?)?;
    if fnv(FNV_OFFSET, body) != u64::from_le_bytes(sum.try_into().ok()?) {
        return None;
    }
    let mut r = Reader(body);
    if &r.take::<8>()? != MAGIC || r.u32()? != VERSION || r.u32()? != libavformat_version() {
        return None;
    }
    let stored = FileIdentity {
        size: r.u64()?,
        modified_ns: r.i128()?,
        changed_ns: r.i128()?,
        inode: r.u64()?,
        head_hash: r.u64()?,
        tail_hash: r.u64()?,
    };
    if stored != *id {
        return None;
    }
    let stream = r.u32()? as usize;
    let field_coded = r.u8()? != 0;
    let numbering = match r.u8()? {
        0 => Numbering::Timestamps,
        1 => Numbering::OutputOrder,
        2 => Numbering::Packets,
        _ => return None,
    };
    let source = match r.u8()? {
        0 => IndexSource::Container,
        1 => IndexSource::PacketScan,
        2 => IndexSource::MxfIndexTable,
        3 => IndexSource::DecodePass,
        _ => return None,
    };
    let time_base = Rational::new(r.i64()?, r.i64()?)?;
    let missing_timestamps = r.u64()?;
    let leading_dropped = r.u64()? as usize;
    let n = r.u64()?;
    if n == 0 || n > MAX_FRAMES || n as usize > r.0.len() / 8 {
        return None;
    }
    let mut pts = Vec::with_capacity(n as usize);
    for _ in 0..n {
        pts.push(r.i64()?);
    }
    let c = r.u64()?;
    if c > MAX_FRAMES || c as usize > r.0.len() / 8 {
        return None;
    }
    let covered = (0..c).map(|_| r.i64()).collect::<Option<Vec<i64>>>()?;
    let k = r.u64()?;
    if k > n + c || k as usize > r.0.len() / 32 {
        return None;
    }
    let mut keyframes = Vec::with_capacity(k as usize);
    for _ in 0..k {
        keyframes.push(Keyframe { pts: r.i64()?, dts: r.i64()?, pos: r.i64()?, decode_index: r.u64()? as usize });
    }
    let np = r.u64()?;
    if np > 4 * MAX_FRAMES || np as usize > r.0.len() / 12 {
        return None;
    }
    let mut packet_pictures = Vec::with_capacity(np as usize);
    for _ in 0..np {
        let v = r.u32()? as i32;
        if v >= n as i32 || v < -1 {
            return None;
        }
        packet_pictures.push(v);
    }
    if np as usize > r.0.len() / 8 {
        return None;
    }
    let mut packet_marks = Vec::with_capacity(np as usize);
    for _ in 0..np {
        packet_marks.push(r.i64()?);
    }
    let e = r.u64()?;
    if e > MAX_FRAMES || e as usize > r.0.len() / 16 {
        return None;
    }
    let early = (0..e).map(|_| Some((r.i64()?, r.i64()?))).collect::<Option<Vec<_>>>()?;
    if !early.is_sorted()
        || !r.0.is_empty()
        || !pts.is_sorted()
        || !covered.is_sorted()
        || !keyframes.is_sorted_by_key(|k| k.pts)
    {
        return None;
    }
    if (numbering == Numbering::Packets) == packet_pictures.is_empty() {
        return None;
    }
    Some(CachedIndex {
        stream,
        field_coded,
        index: FrameIndex {
            pts,
            covered,
            keyframes,
            time_base,
            missing_timestamps,
            leading_dropped,
            numbering,
            source,
            build_time: Duration::ZERO,
            cached: false,
            packet_pictures,
            packet_marks: packet_marks.into(),
            early,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> CachedIndex {
        CachedIndex {
            stream: 0,
            field_coded: false,
            index: FrameIndex {
                pts: (0..1000).map(|i| i * 1001).collect(),
                covered: vec![1001, 1001, 5005],
                keyframes: (0..10)
                    .map(|i| Keyframe {
                        pts: i * 100_100,
                        dts: i * 100_100 - 2002,
                        pos: i * 12345,
                        decode_index: i as usize * 100,
                    })
                    .collect(),
                time_base: Rational::new(1, 60000).unwrap(),
                missing_timestamps: 0,
                leading_dropped: 3,
                numbering: Numbering::Timestamps,
                source: IndexSource::PacketScan,
                build_time: Duration::from_millis(1),
                cached: false,
                packet_pictures: Vec::new(),
                packet_marks: Default::default(),
                early: vec![(100, -2002), (200, -1001)],
            },
        }
    }

    /// Re-seals an entry's body with a valid checksum after `edit` changes it.
    fn reseal(bytes: &[u8], edit: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut body = bytes[..bytes.len() - 8].to_vec();
        edit(&mut body);
        let sum = fnv(FNV_OFFSET, &body);
        body.extend_from_slice(&sum.to_le_bytes());
        body
    }

    /// An entry written by another cache format version or another libavformat is refused,
    /// even with a valid checksum (mutation survivors of the review).
    #[test]
    fn other_format_and_library_versions_are_refused() {
        let id = FileIdentity { size: 10, modified_ns: 1, changed_ns: 2, inode: 3, head_hash: 4, tail_hash: 5 };
        let e = entry();
        let bytes = encode(e.stream, e.field_coded, &e.index, &id);
        assert!(decode(&bytes, &id).is_some());
        for (at, what) in [(8usize, "format version"), (12, "libavformat version")] {
            for v in [0u32, 1, 2, 3, 0xffff_ffff] {
                let forged = reseal(&bytes, |b| {
                    let old = u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
                    let new = if v == old { v.wrapping_add(1) } else { v };
                    b[at..at + 4].copy_from_slice(&new.to_le_bytes());
                });
                assert!(decode(&forged, &id).is_none(), "{what} {v} accepted");
            }
        }
    }

    /// Every part of the identity is in the key (mutation survivors: change time and tail hash
    /// were left out without a test noticing).
    #[test]
    fn every_identity_field_changes_the_key() {
        let id = FileIdentity { size: 10, modified_ns: 1, changed_ns: 2, inode: 3, head_hash: 4, tail_hash: 5 };
        let variants = [
            FileIdentity { size: 11, ..id },
            FileIdentity { modified_ns: 9, ..id },
            FileIdentity { changed_ns: 9, ..id },
            FileIdentity { inode: 9, ..id },
            FileIdentity { head_hash: 9, ..id },
            FileIdentity { tail_hash: 9, ..id },
        ];
        for v in variants {
            assert_ne!(v.key(), id.key(), "{v:?} has the same key as {id:?}");
        }
    }

    /// What is looked up by halves must be in order: an entry where it is not is refused.
    #[test]
    fn an_entry_out_of_order_is_refused() {
        let id = FileIdentity { size: 10, modified_ns: 1, changed_ns: 2, inode: 3, head_hash: 4, tail_hash: 5 };
        type Edit = fn(&mut FrameIndex);
        let edits: [(&str, Edit); 4] = [
            ("pictures", |i| i.pts.swap(3, 4)),
            ("covered pictures", |i| i.covered.swap(1, 2)),
            ("keyframes", |i| i.keyframes.swap(1, 2)),
            ("early packets", |i| i.early.swap(0, 1)),
        ];
        for (what, edit) in edits {
            let mut e = entry();
            edit(&mut e.index);
            assert!(decode(&encode(e.stream, e.field_coded, &e.index, &id), &id).is_none(), "{what}");
        }
    }

    #[test]
    fn entries_round_trip_and_damage_is_refused() {
        let id = FileIdentity { size: 10, modified_ns: 1, changed_ns: 2, inode: 3, head_hash: 4, tail_hash: 5 };
        let e = entry();
        let bytes = encode(e.stream, e.field_coded, &e.index, &id);
        let back = decode(&bytes, &id).unwrap();
        assert_eq!(back.index.pts, e.index.pts);
        assert_eq!(back.index.keyframes.len(), 10);
        assert_eq!(back.index.keyframes[3].pos, 3 * 12345);
        assert_eq!(back.index.leading_dropped, 3);
        assert_eq!((&back.index.covered, &back.index.early), (&e.index.covered, &e.index.early));
        // Another version of the file.
        assert!(decode(&bytes, &FileIdentity { tail_hash: 6, ..id }).is_none());
        assert!(decode(&bytes, &FileIdentity { changed_ns: 7, ..id }).is_none());
        // Truncated, flipped, empty.
        assert!(decode(&bytes[..bytes.len() - 1], &id).is_none());
        let mut flipped = bytes.clone();
        flipped[100] ^= 1;
        assert!(decode(&flipped, &id).is_none());
        assert!(decode(&[], &id).is_none());
        // A forged count with a valid checksum is refused, not allocated.
        let mut forged = bytes[..bytes.len() - 8].to_vec();
        // (Back from the end: the early packets, the packets, the keyframes, the covered, the pictures.)
        let at = forged.len() - ((8 + 2 * 16) + 8 + (8 + 10 * 32) + (8 + 3 * 8) + (8 + 8 * 1000));
        assert_eq!(forged[at..at + 8], 1000u64.to_le_bytes());
        forged[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        let sum = fnv(FNV_OFFSET, &forged);
        forged.extend_from_slice(&sum.to_le_bytes());
        assert!(decode(&forged, &id).is_none());
    }
}
