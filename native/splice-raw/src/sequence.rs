//! Numbered frame sequences (CinemaDNG; ARRIRAW `.ari`/`.arx` use the same rules without gap
//! filling) and their sidecar WAV, as the reference's `detect_dng_sequence` after its fix for
//! missing frame numbers: in a DNG sequence each missing number holds the previous picture, so
//! every later frame keeps its time against the recorder's sound.
//!
//! [`Sequence::fingerprint`] covers every member's name, size and modification time (and the
//! WAV's), so replacing or repairing any frame changes it (the reference's other fix: its
//! fingerprint covered only the count and the first and last files).

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::{Error, Result};

pub const MAX_SEQUENCE_FRAMES: usize = 500_000;

/// `name` ends in at least two digits before its extension: `(prefix, digits, lowercase ext)`.
pub fn sequence_pattern(name: &str) -> Option<(&str, &str, String)> {
    let dot = name.rfind('.')?;
    let (stem, ext) = (&name[..dot], &name[dot..]);
    if ext.len() < 2 {
        return None;
    }
    let digits_start = stem.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let digits = &stem[digits_start..];
    if digits.len() < 2 {
        return None;
    }
    Some((&stem[..digits_start], digits, ext.to_lowercase()))
}

/// A sequence (or a single frame).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sequence {
    /// One entry per frame of the timeline (a held frame repeats the previous file).
    pub frames: Vec<PathBuf>,
    /// The files themselves, in number order.
    pub members: Vec<PathBuf>,
    pub is_sequence: bool,
    pub prefix: String,
    pub audio_path: Option<PathBuf>,
    /// Frame numbers absent between the first and last frame.
    pub missing_frames: i64,
    /// The missing numbers as text (`4`, `4–6`, joined by `, `).
    pub missing_frame_ranges: String,
    pub audio_warning: Option<String>,
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// What identifies a file's content on disk short of reading it: its size, modification time
/// and the file system's own identity of it (device and inode with the status-change time on
/// Unix; volume serial number, file index and change time on Windows). Two files on two cards with the same name,
/// size and time still differ here, and a file copied over in place with its time preserved
/// changes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stamp {
    pub len: u64,
    pub modified_ns: i128,
    pub node: u64,
}

fn ns(t: std::io::Result<std::time::SystemTime>) -> i128 {
    match t.map(|t| t.duration_since(UNIX_EPOCH)) {
        Ok(Ok(d)) => d.as_nanos() as i128,
        Ok(Err(e)) => -(e.duration().as_nanos() as i128),
        Err(_) => 0,
    }
}

/// A file's [`Stamp`], or `None` when it cannot be read.
pub fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let node = {
        use std::os::unix::fs::MetadataExt;
        crate::fnv1a(0, format!("{}:{}:{}:{}", m.dev(), m.ino(), m.ctime(), m.ctime_nsec()).as_bytes())
    };
    #[cfg(windows)]
    let node = windows_node(path)?;
    #[cfg(not(any(unix, windows)))]
    let node = 0;
    Some(Stamp { len: m.len(), modified_ns: ns(m.modified()), node })
}

/// Windows: the volume serial number and 64-bit file index (the file's identity on its
/// volume) and `ChangeTime`, which every write moves even when the modification time is put
/// back afterwards.
#[cfg(windows)]
fn windows_node(path: &Path) -> Option<u64> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    // Attributes only, sharing everything, and backup semantics: a folder opens too (its stamp
    // is what shows a frame copied back into a sequence).
    let f = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let h = f.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
    // SAFETY: `h` is an open handle owned by `f` for this block; both structures are zeroed,
    // sized and written only by the calls.
    let (info, basic) = unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(h, &mut info) == 0 {
            return None;
        }
        let mut basic: FILE_BASIC_INFO = std::mem::zeroed();
        if GetFileInformationByHandleEx(
            h,
            FileBasicInfo,
            &mut basic as *mut FILE_BASIC_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        ) == 0
        {
            return None;
        }
        (info, basic)
    };
    Some(crate::fnv1a(
        0,
        format!("{}:{}:{}:{}", info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow, basic.ChangeTime)
            .as_bytes(),
    ))
}

/// The real path of a file or folder (as given when it cannot be resolved).
fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// One file's identity: its real path and its [`Stamp`] (a vendor clip, a ProRes RAW file).
pub fn file_identity(path: &Path) -> Option<u64> {
    let s = stamp(path)?;
    let mut h = crate::fnv1a(0, canonical(path).to_string_lossy().as_bytes());
    h = crate::fnv1a(h, format!("|{}:{}:{}", s.len, s.modified_ns, s.node).as_bytes());
    Some(h)
}

impl Sequence {
    /// The sequence `path` belongs to.
    pub fn detect(path: &Path) -> Result<Sequence> {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let name = file_name(path);
        let mut frames = vec![path.to_path_buf()];
        let mut members = frames.clone();
        let mut missing = 0i64;
        let mut ranges: Vec<String> = Vec::new();
        let mut prefix = Path::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some((pfx, _, ext)) = sequence_pattern(&name)
            && parent.is_dir()
        {
            let trimmed = pfx.trim_end_matches(['_', '-', ' ', '.']);
            prefix = if trimmed.is_empty() { pfx.to_owned() } else { trimmed.to_owned() };
            let mut found: Vec<(u128, PathBuf, String)> = Vec::new();
            if let Ok(listing) = std::fs::read_dir(parent) {
                for entry in listing.flatten() {
                    if !entry.file_type().is_ok_and(|t| t.is_file() || t.is_symlink()) || !entry.path().is_file() {
                        continue;
                    }
                    let en = entry.file_name().to_string_lossy().into_owned();
                    if let Some((p2, d2, e2)) = sequence_pattern(&en)
                        && p2 == pfx
                        && e2 == ext
                        && let Ok(n) = d2.parse::<u128>()
                    {
                        found.push((n, entry.path(), en));
                        if found.len() > MAX_SEQUENCE_FRAMES {
                            return Err(Error::Unsupported("Camera RAW sequence exceeds the frame limit".into()));
                        }
                    }
                }
            }
            if found.len() > 1 {
                found.sort_by(|a, b| (a.0, &a.2).cmp(&(b.0, &b.2)));
                members = found.iter().map(|f| f.1.clone()).collect();
                frames = members.clone();
                let mut unique: Vec<u128> = found.iter().map(|f| f.0).collect();
                unique.dedup();
                let (lo, hi) = (found[0].0, found[found.len() - 1].0);
                // Sorted, so hi ≥ lo; the span is checked before anything is added to it.
                let span = hi - lo;
                missing = span.saturating_add(1).saturating_sub(unique.len() as u128).min(i64::MAX as u128) as i64;
                if missing > 0 && ext == ".dng" {
                    if span >= MAX_SEQUENCE_FRAMES as u128 {
                        return Err(Error::Unsupported(
                            "CinemaDNG frame-number span exceeds the sequence limit".into(),
                        ));
                    }
                    frames = Vec::new();
                    // Numbers relative to the first, which fit easily now (span < 500 000).
                    let base = lo;
                    let mut previous: i64 = -1;
                    for (number, frame, _) in &found {
                        let number = (*number - base) as i64;
                        let gap = number - previous - 1;
                        if gap > 0 {
                            let at = |rel: i64| base + rel as u128;
                            ranges.push(if gap == 1 {
                                format!("{}", at(previous + 1))
                            } else {
                                format!("{}–{}", at(previous + 1), at(number - 1))
                            });
                            let last = frames.last().cloned().unwrap_or_else(|| frame.clone());
                            frames.extend(std::iter::repeat_n(last, gap as usize));
                        }
                        if number > previous {
                            frames.push(frame.clone());
                        }
                        previous = number;
                    }
                }
            }
        }
        let (audio_path, audio_warning) = if frames.len() > 1 { sidecar_wav(parent, &prefix) } else { (None, None) };
        Ok(Sequence {
            is_sequence: frames.len() > 1,
            frames,
            members,
            prefix,
            audio_path,
            missing_frames: missing,
            missing_frame_ranges: ranges.join(", "),
            audio_warning,
        })
    }

    pub fn first_frame(&self) -> &Path {
        &self.frames[0]
    }

    /// The folder's real path, then every member's (and the WAV's) name and [`Stamp`], hashed:
    /// the same names, sizes and times in another folder (another card) are another source.
    /// `None` when a member cannot be read any more.
    pub fn fingerprint(&self) -> Option<u64> {
        let dir = self.members.first().and_then(|m| m.parent()).map(canonical).unwrap_or_default();
        let mut h = crate::fnv1a(0, dir.to_string_lossy().as_bytes());
        let wav = self.audio_path.iter().map(|p| p.as_path());
        for member in self.members.iter().map(|p| p.as_path()).chain(wav) {
            let s = stamp(member)?;
            h = crate::fnv1a(h, file_name(member).as_bytes());
            h = crate::fnv1a(h, &[0]);
            h = crate::fnv1a(h, format!("{}:{}:{};", s.len, s.modified_ns, s.node).as_bytes());
        }
        Some(h)
    }
}

/// The sound recorded with a sequence: a WAV named like it (an exact name wins; ties go to the
/// first in name order, with a warning), else the only WAV in the folder.
fn sidecar_wav(dir: &Path, prefix: &str) -> (Option<PathBuf>, Option<String>) {
    let Ok(listing) = std::fs::read_dir(dir) else { return (None, None) };
    let wavs: Vec<PathBuf> = listing
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")))
        .collect();
    if wavs.is_empty() {
        return (None, None);
    }
    let low = prefix.to_lowercase();
    let stem = |p: &PathBuf| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    let exact: Vec<&PathBuf> = wavs.iter().filter(|w| stem(w) == low).collect();
    let matching: Vec<&PathBuf> =
        if !exact.is_empty() { exact } else { wavs.iter().filter(|w| stem(w).starts_with(&low)).collect() };
    if let Some(pick) = matching.iter().min_by_key(|w| (file_name(w).to_lowercase(), file_name(w))) {
        let warning =
            (matching.len() > 1).then(|| format!("Multiple matching sidecar WAVs. Using {}.", file_name(pick)));
        return (Some((*pick).clone()), warning);
    }
    if wavs.len() == 1 {
        return (Some(wavs[0].clone()), None);
    }
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file rewritten in place with its size and modification time put back still has a new
    /// stamp (Unix: the change time; Windows: the file's ChangeTime), and the same name, size
    /// and time in another folder is another identity.
    #[test]
    fn stamps_see_in_place_rewrites_and_other_folders() {
        let dir = crate::fixtures::scratch_dir("stamp");
        let p = dir.join("A001.braw");
        std::fs::write(&p, [1u8; 64]).unwrap();
        let before = stamp(&p).unwrap();
        let t = std::fs::metadata(&p).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(&p, [2u8; 64]).unwrap();
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        let after = stamp(&p).unwrap();
        assert_eq!((after.len, after.modified_ns), (before.len, before.modified_ns));
        assert_ne!(after, before, "an in-place rewrite changes the stamp");
        let other = dir.join("card2");
        std::fs::create_dir_all(&other).unwrap();
        let q = other.join("A001.braw");
        std::fs::copy(&p, &q).unwrap();
        std::fs::File::options().write(true).open(&q).unwrap().set_modified(t).unwrap();
        assert_ne!(file_identity(&p), file_identity(&q));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder has a stamp (on Windows it must be opened with backup semantics), and it moves
    /// when a file is added: a missing frame copied back is seen.
    #[test]
    fn folders_have_stamps_that_move_when_a_file_is_added() {
        let dir = crate::fixtures::scratch_dir("dir-stamp");
        let before = stamp(&dir);
        assert!(before.is_some(), "a folder's stamp can be read");
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(dir.join("A001_000004.dng"), [0u8; 16]).unwrap();
        let after = stamp(&dir);
        assert!(after.is_some());
        assert_ne!(after, before, "adding a file changes the folder's stamp");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn patterns() {
        assert_eq!(sequence_pattern("A001_000004.dng"), Some(("A001_", "000004", ".dng".into())));
        assert_eq!(sequence_pattern("frame7.dng"), None);
        assert_eq!(sequence_pattern("noext"), None);
    }

    #[test]
    fn gaps_hold_the_previous_frame_and_fingerprints_see_every_member() {
        let dir = crate::fixtures::scratch_dir("seq-gaps");
        for n in [1, 2, 3, 5, 6, 9] {
            std::fs::write(dir.join(format!("A003_{n:06}.dng")), [n as u8; 32]).unwrap();
        }
        std::fs::write(dir.join("A003.wav"), b"x").unwrap();
        std::fs::write(dir.join("A003-b.wav"), b"x").unwrap();
        let s = Sequence::detect(&dir.join("A003_000005.dng")).unwrap();
        assert_eq!(s.frames.len(), 9);
        assert_eq!(s.members.len(), 6);
        assert_eq!(s.missing_frames, 3);
        assert_eq!(s.missing_frame_ranges, "4, 7–8");
        let names: Vec<String> = s.frames.iter().map(|p| file_name(p)[5..11].to_owned()).collect();
        assert_eq!(names, ["000001", "000002", "000003", "000003", "000005", "000006", "000006", "000006", "000009"]);
        assert_eq!(s.audio_path.as_deref().map(file_name).as_deref(), Some("A003.wav"));
        assert_eq!(s.audio_warning, None);
        let before = s.fingerprint().unwrap();
        // Repair a middle frame: same name, same count, first and last untouched.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("A003_000003.dng"), [99u8; 40]).unwrap();
        assert_ne!(Sequence::detect(&dir.join("A003_000001.dng")).unwrap().fingerprint().unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
