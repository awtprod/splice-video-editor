//! Put a new project into a Resolve disk library without ever touching an existing one
//! (`resolve/place.py`).
//!
//! * The folder must be a disk library: `Resolve Projects/Users/<user>/Projects`, with evidence
//!   Resolve made it (a `User.db`, or a project of Resolve's). No folder below the library may be
//!   a symbolic link, and the resolved `Projects` folder must lie inside the resolved library.
//! * The name must be new: compared after Unicode normalization and case folding, and one
//!   Windows and a share can hold.
//! * The project is built in `Resolve Projects/.splice-staging/build-<random>/` (the same file
//!   system as the projects), checked, given the modes and owner of the library's existing project
//!   folders, and moved into `Projects/<name>` with one rename that never replaces anything
//!   (Linux `renameat2(RENAME_NOREPLACE)`, else a rename right after a fresh check). Two saves of
//!   names that fold alike are serialised by an exclusive lock file; the second fails cleanly.
//! * On every failure path the build folder and the lock are removed. A killed save cannot clean
//!   up, so every save first removes what interrupted saves left ([`clean_stale`]): only Splice's
//!   own `build-*` folders (holding Splice's marker, or empty) and `lock-*` files (holding
//!   Splice's lock text, or empty), once older than [`STALE_SECONDS`] and not held by a live save.
//!
//! The reference never writes into an existing project, so it needs no "is Resolve using this
//! project" check: Resolve may have the library open; the new project appears beside the others.

#![allow(clippy::type_complexity)]

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use super::writer::{SResult, SaveError, strerror};

pub const STAGING: &str = ".splice-staging";
pub const STALE_SECONDS: f64 = 30.0;
pub const STALE_SECONDS_UNLOCKABLE: f64 = 24.0 * 3600.0;
pub const MARKER: &str = ".splice-build";
const MARKER_TEXT: &[u8] = b"Splice save in progress\n";
const LOCK_TEXT: &str = "splice-save ";
pub const MAX_NAME: usize = 200;
const FORBIDDEN: &str = "\\/:*?\"<>|";
const HIDDEN: [u32; 11] = [0x00AD, 0x034F, 0x061C, 0x115F, 0x1160, 0x17B4, 0x17B5, 0x180E, 0x3164, 0xFEFF, 0xFFA0];
pub const EVIDENCE_SCAN: usize = 64;

fn place_err(m: impl Into<String>) -> SaveError {
    SaveError::place(m)
}

fn is_build(name: &str) -> bool {
    name.len() == 22
        && name.starts_with("build-")
        && name[6..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_lock(name: &str) -> bool {
    name.len() == 37
        && name.starts_with("lock-")
        && name[5..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Unicode general categories Cf, Zl, Zp and Zs (Unicode 15), as `unicodedata.category`.
fn format_or_space(c: char) -> Option<&'static str> {
    let u = c as u32;
    let cf = matches!(u, 0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2 | 0x180E
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB
        | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F);
    if cf {
        return Some("Cf");
    }
    match u {
        0x2028 => Some("Zl"),
        0x2029 => Some("Zp"),
        0x0020 | 0x00A0 | 0x1680 | 0x2000..=0x200A | 0x202F | 0x205F | 0x3000 => Some("Zs"),
        _ => None,
    }
}

fn casefold(s: &str) -> String {
    s.to_lowercase().replace('ς', "σ")
}

/// The form two folder names share when a share may treat them as one.
pub fn fold_name(name: &str) -> String {
    let nfd: String = name.nfd().collect();
    let folded = casefold(&casefold(&nfd).to_uppercase());
    let nfd: String = folded.nfd().collect();
    nfd.nfc().collect()
}

fn reserved(stem: &str) -> bool {
    let up = stem.trim().to_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&up.as_str()) {
        return true;
    }
    for p in ["COM", "LPT"] {
        if let Some(rest) = up.strip_prefix(p) {
            let mut chars = rest.chars();
            if let (Some(c), None) = (chars.next(), chars.next())
                && ("123456789".contains(c) || "¹²³".contains(c))
            {
                return true;
            }
        }
    }
    false
}

/// `name` if a new project folder may be named so; a refusal saying why otherwise.
pub fn check_name(name: Option<&str>) -> SResult<String> {
    let Some(name) = name.filter(|n| !n.is_empty()) else { return Err(place_err("Enter a name for the new project.")) };
    if name.chars().count() > MAX_NAME || name.len() > 255 || name.encode_utf16().count() > 255 {
        return Err(place_err(format!("The project name is longer than {MAX_NAME} characters.")));
    }
    if name.nfc().collect::<String>() != name {
        return Err(place_err("The project name is not in composed Unicode form (NFC); type it again."));
    }
    for c in name.chars() {
        let code = c as u32;
        if code < 32 || code == 127 || (0x80..0xA0).contains(&code) {
            return Err(place_err("The project name holds a control character."));
        }
        if FORBIDDEN.contains(c) {
            return Err(place_err("A project name cannot hold \\ / : * ? \" < > | (Windows and Resolve refuse them)."));
        }
        let cat = format_or_space(c);
        if HIDDEN.contains(&code)
            || matches!(cat, Some("Cf") | Some("Zl") | Some("Zp"))
            || (cat == Some("Zs") && c != ' ')
        {
            return Err(place_err(format!("The project name holds a character a reader cannot see (U+{code:04X}).")));
        }
    }
    let first = name.chars().next().expect("non-empty");
    let last = name.chars().last().expect("non-empty");
    if " .".contains(first) || " .".contains(last) {
        return Err(place_err("A project name cannot start with a space or a dot, or end with a space or a dot."));
    }
    if reserved(name.split('.').next().unwrap_or("")) {
        return Err(place_err(format!("“{name}” is a name Windows reserves for a device.")));
    }
    if casefold(name) == "project.db" {
        return Err(place_err("Choose another project name."));
    }
    Ok(name.to_string())
}

fn no_link(path: &Path, what: &str) -> SResult<fs::Metadata> {
    let info = match fs::symlink_metadata(path) {
        Ok(i) => i,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(place_err(format!("This folder is not a Resolve disk library: {what} is missing.")));
        }
        Err(e) => return Err(place_err(format!("The library cannot be read ({what}: {}).", strerror(&e)))),
    };
    if info.file_type().is_symlink() {
        return Err(place_err(format!("{what} is a link; Splice does not follow links out of a library.")));
    }
    if !info.is_dir() {
        return Err(place_err(format!("This folder is not a Resolve disk library: {what} is not a folder.")));
    }
    Ok(info)
}

/// Whether `path` is a regular file holding an SQLite database with `table` (read without
/// changing it).
fn resolve_database(path: &Path, table: &str) -> bool {
    let Ok(info) = fs::symlink_metadata(path) else { return false };
    if !info.is_file() || info.len() < 512 {
        return false;
    }
    let mut head = [0u8; 16];
    if fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_err() || &head != super::source::SQLITE_MAGIC {
        return false;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let Ok(conn) = super::source::connect(path, deadline) else { return false };
    let has: bool = conn
        .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", [table], |_| Ok(true))
        .unwrap_or(false);
    if !has {
        return false;
    }
    table != "SM_Project" || conn.query_row("SELECT 1 FROM \"SM_Project\" LIMIT 1", [], |_| Ok(true)).unwrap_or(false)
}

fn sorted_entries(dir: &Path) -> std::io::Result<Vec<fs::DirEntry>> {
    let mut list: Vec<fs::DirEntry> = fs::read_dir(dir)?.collect::<std::io::Result<_>>()?;
    list.sort_by_key(|e| e.file_name());
    Ok(list)
}

fn is_real_dir(e: &fs::DirEntry) -> bool {
    e.file_type().map(|t| t.is_dir()).unwrap_or(false)
}

/// Evidence that Resolve made this user's folder.
pub fn made_by_resolve(user_folder: &Path, projects: &Path) -> bool {
    if resolve_database(&user_folder.join("User.db"), "SM_User") {
        return true;
    }
    let Ok(entries) = sorted_entries(projects) else { return false };
    entries.iter().take(EVIDENCE_SCAN).any(|e| {
        !e.file_name().to_string_lossy().starts_with('.')
            && is_real_dir(e)
            && resolve_database(&e.path().join("Project.db"), "SM_Project")
    })
}

fn expand_user(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(p)
}

/// `(library, Resolve Projects folder, [(user, Projects folder)])` of a disk library.
pub fn library_users(library: &str) -> SResult<(PathBuf, PathBuf, Vec<(String, PathBuf)>)> {
    let library = expand_user(library);
    if !library.is_dir() {
        return Err(place_err("Choose the library folder (the folder that holds “Resolve Projects”)."));
    }
    let root = library.join("Resolve Projects");
    no_link(&root, "“Resolve Projects”")?;
    no_link(&root.join("Users"), "“Resolve Projects/Users”")?;
    let entries = sorted_entries(&root.join("Users"))
        .map_err(|e| place_err(format!("The library cannot be read ({}).", strerror(&e))))?;
    let (mut users, mut unproven) = (Vec::new(), Vec::new());
    for e in entries.iter().take(200) {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !is_real_dir(e) {
            continue;
        }
        let projects = e.path().join("Projects");
        if no_link(&projects, &format!("the Projects folder of user “{name}”")).is_err() {
            continue;
        }
        if !made_by_resolve(&e.path(), &projects) {
            unproven.push(name);
            continue;
        }
        users.push((name, projects));
    }
    if users.is_empty() {
        if !unproven.is_empty() {
            return Err(place_err(
                "This folder has the layout of a Resolve disk library, but nothing in it shows that Resolve made it (no \
                 user database, no Resolve project). Create the library in Resolve first (Project Manager → Project \
                 Libraries → Add Project Library), then save into it.",
            ));
        }
        return Err(place_err("This folder is not a Resolve disk library: no user in it has a Projects folder."));
    }
    let real =
        fs::canonicalize(&library).map_err(|e| place_err(format!("The library cannot be read ({}).", strerror(&e))))?;
    for (user, projects) in &users {
        let inside = fs::canonicalize(projects).is_ok_and(|p| p != real && p.starts_with(&real));
        if !inside {
            return Err(place_err(format!("The Projects folder of user “{user}” lies outside the library.")));
        }
    }
    Ok((library, root, users))
}

/// `path` resolved, when it names `<project folder>/Project.db` directly inside `projects` (no
/// link anywhere below it); None otherwise (every None is answered alike).
pub fn project_db_inside(path: &str, projects: &Path) -> Option<PathBuf> {
    let p = PathBuf::from(path);
    if !p.is_absolute()
        || p.file_name()? != "Project.db"
        || p.components().any(|c| c == std::path::Component::ParentDir)
    {
        return None;
    }
    let base = fs::canonicalize(projects).ok()?;
    for part in [p.parent()?, p.as_path()] {
        if fs::symlink_metadata(part).ok()?.file_type().is_symlink() {
            return None;
        }
    }
    let real = fs::canonicalize(&p).ok()?;
    if real.parent()?.parent()? != base || !fs::symlink_metadata(&real).ok()?.is_file() {
        return None;
    }
    Some(real)
}

/// The user a save is for.
pub fn pick_user(users: &[(String, PathBuf)], user: Option<&str>) -> SResult<usize> {
    if let Some(u) = user {
        return users
            .iter()
            .position(|(n, _)| n == u)
            .ok_or_else(|| place_err(format!("The library has no user “{u}” with a Projects folder.")));
    }
    if users.len() != 1 {
        return Err(place_err("The library has several users: choose which one the project is for."));
    }
    Ok(0)
}

fn existing_names(projects: &Path) -> SResult<Vec<(String, String)>> {
    let entries = fs::read_dir(projects)
        .map_err(|e| place_err(format!("The library's projects cannot be listed ({}).", strerror(&e))))?;
    let mut out = Vec::new();
    for e in entries {
        let e = e.map_err(|e| place_err(format!("The library's projects cannot be listed ({}).", strerror(&e))))?;
        let name = e.file_name().to_string_lossy().into_owned();
        out.push((fold_name(&name), name));
    }
    Ok(out)
}

/// Refuse a name the library already has (in any case or normal form).
pub fn check_new(projects: &Path, name: &str) -> SResult<()> {
    let folded = fold_name(name);
    if let Some((_, taken)) = existing_names(projects)?.into_iter().rev().find(|(f, _)| *f == folded) {
        return Err(place_err(format!(
            "The library already has a project named “{taken}”. Splice never changes or replaces an existing project: \
             choose a new name."
        )));
    }
    Ok(())
}

fn modes(projects: &Path) -> std::io::Result<(fs::Metadata, Option<fs::Metadata>)> {
    if let Ok(entries) = sorted_entries(projects) {
        for e in entries {
            if is_real_dir(&e) && !e.file_name().to_string_lossy().starts_with('.') {
                let folder = fs::symlink_metadata(e.path())?;
                let Ok(db) = fs::symlink_metadata(e.path().join("Project.db")) else { continue };
                if db.is_file() {
                    return Ok((folder, Some(db)));
                }
            }
        }
    }
    Ok((fs::metadata(projects)?, None))
}

/// How a no-replace rename failed.
#[derive(Debug)]
pub enum MoveError {
    /// The target exists.
    Exists,
    /// Another error.
    Os(std::io::Error),
}

/// Rename `folder` to `target` without replacing anything: an existing `target` (even an empty
/// folder) is never replaced and is reported as [`MoveError::Exists`], never as success.
///
/// Linux: `renameat2(RENAME_NOREPLACE)`. Windows: `MoveFileExW` without
/// `MOVEFILE_REPLACE_EXISTING` (the reference's `os.rename`). Elsewhere, or where the file system
/// refuses `RENAME_NOREPLACE`: [`claim_then_rename`].
pub fn move_no_replace(folder: &Path, target: &Path) -> Result<(), MoveError> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        use rustix::io::Errno;
        match renameat_with(CWD, folder, CWD, target, RenameFlags::NOREPLACE) {
            Ok(()) => return Ok(()),
            Err(e) if e == Errno::EXIST || e == Errno::NOTEMPTY => return Err(MoveError::Exists),
            Err(e) if [Errno::NOSYS, Errno::INVAL, Errno::PERM, Errno::OPNOTSUPP].contains(&e) => {}
            Err(e) => return Err(MoveError::Os(std::io::Error::from_raw_os_error(e.raw_os_error()))),
        }
    }
    #[cfg(windows)]
    {
        const ERROR_FILE_EXISTS: i32 = 80;
        const ERROR_ALREADY_EXISTS: i32 = 183;
        const ERROR_ACCESS_DENIED: i32 = 5;
        match super::win::move_no_replace(folder, target) {
            Ok(()) => Ok(()),
            Err(e) => match e.raw_os_error() {
                Some(ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS) => Err(MoveError::Exists),
                // A folder moved onto an existing folder is refused as access denied.
                Some(ERROR_ACCESS_DENIED) if fs::symlink_metadata(target).is_ok() => Err(MoveError::Exists),
                _ => Err(MoveError::Os(e)),
            },
        }
    }
    #[cfg(not(windows))]
    claim_then_rename(folder, target)
}

/// [`move_no_replace`] for a file: `from` is given the name `target` only if nothing has it
/// (`Exists` otherwise, `from` stays). Where the file system has no no-replace rename, a hard link
/// (which fails when the name is taken) and then removing `from`; where it has no links either, a
/// rename right after a fresh look.
pub fn move_file_no_replace(from: &Path, target: &Path) -> Result<(), MoveError> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        use rustix::io::Errno;
        match renameat_with(CWD, from, CWD, target, RenameFlags::NOREPLACE) {
            Ok(()) => return Ok(()),
            Err(e) if e == Errno::EXIST => return Err(MoveError::Exists),
            Err(e) if [Errno::NOSYS, Errno::INVAL, Errno::PERM, Errno::OPNOTSUPP].contains(&e) => {}
            Err(e) => return Err(MoveError::Os(std::io::Error::from_raw_os_error(e.raw_os_error()))),
        }
    }
    #[cfg(windows)]
    {
        const ERROR_FILE_EXISTS: i32 = 80;
        const ERROR_ALREADY_EXISTS: i32 = 183;
        match super::win::move_no_replace(from, target) {
            Ok(()) => Ok(()),
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS)) => {
                Err(MoveError::Exists)
            }
            Err(e) => Err(MoveError::Os(e)),
        }
    }
    #[cfg(not(windows))]
    match fs::hard_link(from, target) {
        Ok(()) => {
            let _ = fs::remove_file(from);
            Ok(())
        }
        Err(_) if fs::symlink_metadata(target).is_ok() => Err(MoveError::Exists),
        Err(_) => fs::rename(from, target).map_err(MoveError::Os),
    }
}

/// The no-replace rename without a no-replace system call: `target` is claimed by creating it (an
/// exclusive `mkdir`, which fails if anything is there), then `folder` is renamed onto that empty
/// folder of ours. Anything that appeared at `target` first makes the claim fail; anything put
/// into the claimed folder meanwhile makes the rename fail (not empty), and the claim is
/// withdrawn. Someone else's folder is never replaced.
#[cfg(not(windows))]
pub fn claim_then_rename(folder: &Path, target: &Path) -> Result<(), MoveError> {
    match fs::create_dir(target) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(MoveError::Exists),
        Err(e) => return Err(MoveError::Os(e)),
    }
    match fs::rename(folder, target) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_dir(target);
            if e.kind() == std::io::ErrorKind::DirectoryNotEmpty || e.kind() == std::io::ErrorKind::AlreadyExists {
                Err(MoveError::Exists)
            } else {
                Err(MoveError::Os(e))
            }
        }
    }
}

#[cfg(unix)]
fn open_nofollow(path: &Path) -> std::io::Result<fs::File> {
    use rustix::fs::{Mode, OFlags, open};
    let fd = open(path, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())
        .map_err(|e| std::io::Error::from_raw_os_error(e.raw_os_error()))?;
    Ok(fs::File::from(fd))
}

#[cfg(not(unix))]
fn open_nofollow(path: &Path) -> std::io::Result<fs::File> {
    if fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(std::io::Error::other("a link"));
    }
    fs::File::open(path)
}

/// Whether a live process holds the lock file's lock (`flock` on Unix, `LockFileEx` on
/// Windows): Some(true/false), or None where the file system cannot tell.
fn held(path: &Path) -> std::io::Result<Option<bool>> {
    let f = open_nofollow(path)?;
    match f.try_lock() {
        Ok(()) => {
            let _ = f.unlock();
            Ok(Some(false))
        }
        Err(fs::TryLockError::WouldBlock) => Ok(Some(true)),
        Err(fs::TryLockError::Error(_)) => Ok(None),
    }
}

/// The build folder a lock names, `""` for an empty lock, or None when it is not Splice's.
fn read_lock(path: &Path) -> std::io::Result<Option<String>> {
    let mut f = open_nofollow(path)?;
    let mut buf = Vec::new();
    (&mut f).take(256).read_to_end(&mut buf)?;
    let text: String = buf.iter().map(|&b| if b < 128 { b as char } else { '\u{fffd}' }).collect();
    if text.is_empty() {
        return Ok(Some(String::new()));
    }
    if let Some(rest) = text.strip_prefix(LOCK_TEXT)
        && is_build(rest)
    {
        return Ok(Some(rest.to_string()));
    }
    Ok(None)
}

fn ours(folder: &Path) -> bool {
    let Ok(mut names) = fs::read_dir(folder) else { return false };
    if names.next().is_none() {
        return true;
    }
    let marker = folder.join(MARKER);
    let Ok(info) = fs::symlink_metadata(&marker) else { return false };
    if !info.is_file() || info.len() != MARKER_TEXT.len() as u64 {
        return false;
    }
    let Ok(f) = open_nofollow(&marker) else { return false };
    let mut buf = Vec::new();
    f.take(64).read_to_end(&mut buf).is_ok() && buf == MARKER_TEXT
}

#[cfg(unix)]
fn my_file(info: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    info.uid() == rustix::process::getuid().as_raw()
}

#[cfg(not(unix))]
fn my_file(_info: &fs::Metadata) -> bool {
    true
}

fn age(info: &fs::Metadata, now: f64) -> f64 {
    let m = info
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64());
    now - m
}

/// Remove what interrupted saves left in `<Resolve Projects>/.splice-staging`; returns the names
/// removed. Never fails for an entry it cannot remove.
pub fn clean_stale(root: &Path, now: Option<f64>, limit: Option<f64>) -> Vec<String> {
    let staging = root.join(STAGING);
    let mut removed = Vec::new();
    let Ok(info) = fs::symlink_metadata(&staging) else { return removed };
    if !info.is_dir() || info.file_type().is_symlink() || !my_file(&info) {
        return removed;
    }
    let now = now
        .unwrap_or_else(|| SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()));
    let Ok(entries) = fs::read_dir(&staging).and_then(|r| r.collect::<std::io::Result<Vec<_>>>()) else {
        return removed;
    };
    let builds: Vec<&fs::DirEntry> = entries.iter().filter(|e| is_build(&e.file_name().to_string_lossy())).collect();
    let locks: Vec<&fs::DirEntry> = entries.iter().filter(|e| is_lock(&e.file_name().to_string_lossy())).collect();
    let mut live: Vec<String> = Vec::new();
    let mut unlockable = false;
    let mut unknown_live = false;
    for e in locks {
        let path = e.path();
        let Ok(st) = fs::symlink_metadata(&path) else { continue };
        if !st.is_file() || !my_file(&st) {
            continue;
        }
        let Ok(h) = held(&path) else { continue };
        let named = match read_lock(&path) {
            Ok(Some(n)) => n,
            Ok(None) => continue,
            // Windows locks are mandatory: a lock a live save holds cannot be read, so which
            // build folder is its own is unknown, and none is removed this time.
            Err(_) if h == Some(true) => {
                unknown_live = true;
                continue;
            }
            Err(_) => continue,
        };
        unlockable = unlockable || h.is_none();
        let lim = if h.is_none() { STALE_SECONDS_UNLOCKABLE } else { limit.unwrap_or(STALE_SECONDS) };
        if h == Some(true) || age(&st, now) < lim {
            live.push(named);
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => removed.push(e.file_name().to_string_lossy().into_owned()),
            Err(_) => live.push(named),
        }
    }
    for e in builds {
        let path = e.path();
        let Ok(st) = fs::symlink_metadata(&path) else { continue };
        if !st.is_dir() || !my_file(&st) || !ours(&path) {
            continue;
        }
        let lim = if unlockable { STALE_SECONDS_UNLOCKABLE } else { limit.unwrap_or(STALE_SECONDS) };
        let name = e.file_name().to_string_lossy().into_owned();
        if unknown_live || live.contains(&name) || age(&st, now) < lim {
            continue;
        }
        if fs::remove_dir_all(&path).is_ok() {
            removed.push(name);
        }
    }
    let _ = fs::remove_dir(&staging);
    removed
}

#[cfg(unix)]
fn writable(path: &Path) -> bool {
    use rustix::fs::{Access, access};
    access(path, Access::WRITE_OK | Access::EXEC_OK).is_ok()
}

#[cfg(not(unix))]
fn writable(path: &Path) -> bool {
    fs::metadata(path).map(|m| !m.permissions().readonly()).unwrap_or(false)
}

fn mkdir_private(path: &Path) -> std::io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(path)
}

fn create_new_private(path: &Path) -> std::io::Result<fs::File> {
    let mut o = fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

#[cfg(unix)]
fn same_device(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::metadata(a)?.dev() == fs::metadata(b)?.dev())
}

#[cfg(not(unix))]
fn same_device(_a: &Path, _b: &Path) -> std::io::Result<bool> {
    Ok(true)
}

/// A build folder in the library's staging folder, holding the project folder under its new
/// name, and the lock of the name; removed on every path by [`Staging::close`].
pub struct Staging {
    /// The name.
    pub name: String,
    /// The library.
    pub library: PathBuf,
    /// `Resolve Projects`.
    pub root: PathBuf,
    /// The user's `Projects`.
    pub projects: PathBuf,
    /// `.splice-staging`.
    pub staging: PathBuf,
    lock: Option<PathBuf>,
    lock_file: Option<fs::File>,
    work: Option<PathBuf>,
    /// The project folder being built.
    pub folder: PathBuf,
    /// Where the project went.
    pub placed: Option<PathBuf>,
    /// What interrupted saves had left.
    pub cleaned: Vec<String>,
    /// Notes.
    pub notes: Vec<String>,
    /// The user's Projects folder as it was when the save began.
    projects_id: DirId,
    /// That folder, held open: the last rename goes into it, not into whatever the path names then.
    #[cfg(target_os = "linux")]
    anchor: Option<rustix::fd::OwnedFd>,
}

/// Which folder a path named, without following a link: (device, inode) where there are such
/// things, the resolved path elsewhere.
#[derive(Debug, PartialEq, Eq, Clone)]
struct DirId(Vec<u64>, Option<PathBuf>);

fn dir_id(path: &Path) -> std::io::Result<DirId> {
    let info = fs::symlink_metadata(path)?;
    if info.file_type().is_symlink() || !info.is_dir() {
        return Err(std::io::Error::other("not a plain folder"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(DirId(vec![info.dev(), info.ino()], None))
    }
    #[cfg(not(unix))]
    {
        Ok(DirId(Vec::new(), Some(fs::canonicalize(path)?)))
    }
}

impl Staging {
    /// Make the build folder (after cleaning what killed saves left) and take the name's lock.
    pub fn new(library: &str, name: &str, user: Option<&str>) -> SResult<Staging> {
        let name = check_name(Some(name))?;
        let (library, root, users) = library_users(library)?;
        let u = pick_user(&users, user)?;
        let projects = users[u].1.clone();
        check_new(&projects, &name)?;
        if !writable(&projects) || !writable(&root) {
            return Err(place_err("The library is not writable by Splice (no permission to add a project)."));
        }
        let staging = root.join(STAGING);
        let cleaned = clean_stale(&root, None, None);
        let projects_id = dir_id(&projects)
            .map_err(|e| place_err(format!("The Projects folder of the library cannot be read ({}).", strerror(&e))))?;
        #[cfg(target_os = "linux")]
        let anchor = rustix::fs::open(
            &projects,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .ok();
        let mut s = Staging {
            name: name.clone(),
            library,
            root,
            projects,
            staging: staging.clone(),
            lock: None,
            lock_file: None,
            work: None,
            folder: PathBuf::new(),
            placed: None,
            cleaned,
            notes: Vec::new(),
            projects_id,
            #[cfg(target_os = "linux")]
            anchor,
        };
        let build = format!("build-{}", &super::uuid4().replace('-', "")[..16]);
        let made = (|| -> Result<(), Result<SaveError, std::io::Error>> {
            s.take_lock(&build).map_err(Ok)?;
            let work = s.staging.join(&build);
            mkdir_private(&work).map_err(Err)?;
            s.work = Some(work.clone());
            let mut marker = create_new_private(&work.join(MARKER)).map_err(Err)?;
            marker.write_all(MARKER_TEXT).map_err(Err)?;
            drop(marker);
            if !same_device(&work, &s.projects).map_err(Err)? {
                return Err(Ok(place_err(
                    "The staging folder is on another file system than the projects, so the project could not be moved in \
                     with one rename.",
                )));
            }
            s.folder = work.join(&s.name);
            mkdir_private(&s.folder).map_err(Err)?;
            Ok(())
        })();
        match made {
            Ok(()) => Ok(s),
            Err(e) => {
                s.close();
                Err(match e {
                    Ok(err) => err,
                    Err(io) => place_err(format!(
                        "Splice cannot write in the library's staging folder {} ({}); nothing was placed.",
                        staging.display(),
                        strerror(&io)
                    )),
                })
            }
        }
    }

    fn take_lock(&mut self, build: &str) -> SResult<()> {
        let digest: String =
            Sha256::digest(fold_name(&self.name).as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        let lock = self.staging.join(format!("lock-{}", &digest[..32]));
        let io = |e: std::io::Error, staging: &Path| {
            place_err(format!(
                "Splice cannot write in the library's staging folder {} ({}); nothing was placed.",
                staging.display(),
                strerror(&e)
            ))
        };
        for _ in 0..8 {
            match mkdir_private(&self.staging) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    no_link(&self.staging, "the staging folder")?;
                    let info = fs::metadata(&self.staging).map_err(|e| io(e, &self.staging))?;
                    if !my_file(&info) {
                        return Err(place_err(format!(
                            "The library's staging folder belongs to another user; remove {} when no save is running.",
                            self.staging.display()
                        )));
                    }
                }
                Err(e) => return Err(io(e, &self.staging)),
            }
            let mut f = match create_new_private(&lock) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(place_err(format!(
                        "Another save of a project named “{}” is running. Try again when it has finished (what an \
                         interrupted save left is removed after 30 seconds).",
                        self.name
                    )));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io(e, &self.staging)),
            };
            self.lock = Some(lock.clone());
            let _ = f.try_lock();
            f.write_all(format!("{LOCK_TEXT}{build}").as_bytes()).map_err(|e| io(e, &self.staging))?;
            self.lock_file = Some(f);
            return Ok(());
        }
        Err(place_err("The library's staging folder keeps disappearing; try the save again."))
    }

    /// The project database being built.
    pub fn db(&self) -> PathBuf {
        self.folder.join("Project.db")
    }

    /// Give the project the library's modes and owner, then move it into `Projects`.
    pub fn finish(&mut self) -> SResult<PathBuf> {
        self.finish_with(&|_| Ok(()))
    }

    /// [`Staging::finish`], calling `before_move` with the folder right before the move.
    pub fn finish_with(&mut self, before_move: &dyn Fn(&Path) -> SResult<()>) -> SResult<PathBuf> {
        let db = self.db();
        for suffix in ["-journal", "-wal", "-shm"] {
            let mut side = db.clone().into_os_string();
            side.push(suffix);
            if fs::symlink_metadata(&side).is_ok() {
                return Err(place_err(format!(
                    "Project.db{suffix} was left beside the written project; nothing was placed."
                )));
            }
        }
        let (folder_info, db_info) = modes(&self.projects).map_err(|e| SaveError::os(&e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let file_mode = match &db_info {
                Some(d) => d.mode() & 0o7777,
                None => folder_info.mode() & 0o7777 & 0o666,
            };
            fs::set_permissions(&db, fs::Permissions::from_mode(file_mode)).map_err(|e| SaveError::os(&e))?;
            fs::set_permissions(&self.folder, fs::Permissions::from_mode(folder_info.mode() & 0o7777))
                .map_err(|e| SaveError::os(&e))?;
            for (path, info, label) in [
                (db.clone(), db_info.as_ref().unwrap_or(&folder_info), "Project.db".to_string()),
                (self.folder.clone(), &folder_info, self.name.clone()),
            ] {
                let current = fs::symlink_metadata(&path).map_err(|e| SaveError::os(&e))?;
                if (current.uid(), current.gid()) == (info.uid(), info.gid()) {
                    continue;
                }
                if std::os::unix::fs::lchown(&path, Some(info.uid()), Some(info.gid())).is_err() {
                    self.notes.push(format!(
                        "The owner of {label} could not be set to match the library's projects (not permitted); it keeps \
                         Splice's."
                    ));
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (&folder_info, &db_info);
        }
        // The user's Projects folder must still be the folder the save began with: a folder moved
        // aside and replaced by a link would take the project out of the library.
        let (_, _, users) = library_users(&self.library.to_string_lossy())?;
        if !users.iter().any(|(_, p)| *p == self.projects)
            || dir_id(&self.projects).ok().as_ref() != Some(&self.projects_id)
        {
            return Err(place_err(
                "The library's Projects folder was replaced while the project was being saved; nothing was placed.",
            ));
        }
        check_new(&self.projects, &self.name)?;
        let target = self.projects.join(&self.name);
        before_move(&self.folder)?;
        match self.move_in(&target) {
            Ok(()) => {}
            Err(MoveError::Exists) => {
                return Err(place_err(format!(
                    "A project named “{}” appeared in the library while saving; nothing was replaced. Choose another name.",
                    self.name
                )));
            }
            Err(MoveError::Os(e)) => {
                return Err(place_err(format!("The project could not be moved into the library ({}).", strerror(&e))));
            }
        }
        self.placed = Some(target.clone());
        Ok(target)
    }

    /// The last rename: into the folder held open where the system can, else by path.
    fn move_in(&self, target: &Path) -> Result<(), MoveError> {
        #[cfg(target_os = "linux")]
        if let Some(anchor) = &self.anchor {
            use rustix::fs::{CWD, RenameFlags, renameat_with};
            use rustix::io::Errno;
            match renameat_with(CWD, &self.folder, anchor, self.name.as_str(), RenameFlags::NOREPLACE) {
                Ok(()) => return Ok(()),
                Err(e) if e == Errno::EXIST || e == Errno::NOTEMPTY => return Err(MoveError::Exists),
                Err(e) if [Errno::NOSYS, Errno::INVAL, Errno::PERM, Errno::OPNOTSUPP].contains(&e) => {}
                Err(e) => return Err(MoveError::Os(std::io::Error::from_raw_os_error(e.raw_os_error()))),
            }
        }
        move_no_replace(&self.folder, target)
    }

    /// Remove the build folder, the lock and an empty staging folder; returns what could not be
    /// removed.
    pub fn close(&mut self) -> Vec<String> {
        let mut left = Vec::new();
        if let Some(work) = self.work.take()
            && fs::symlink_metadata(&work).is_ok()
            && fs::remove_dir_all(&work).is_err()
        {
            left.push(work.display().to_string());
        }
        // The lock is released before its file is removed: Windows cannot remove an open file's
        // name at once, which would keep the staging folder from going.
        self.lock_file = None;
        if let Some(lock) = self.lock.take() {
            match fs::remove_file(&lock) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => left.push(lock.display().to_string()),
            }
        }
        let _ = fs::remove_dir(&self.staging);
        left
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if self.work.is_some() || self.lock.is_some() {
            self.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for bad in [
            "a/b",
            "a\\b",
            "..",
            "x:y",
            "CON",
            "com1.txt",
            "trail.",
            "trail ",
            " lead",
            ".hidden",
            "a\u{0}b",
            "tab\there",
            "Project.db",
            "",
            "a*b",
            "q?",
            "<>",
            "zero\u{200b}width",
        ] {
            assert!(check_name(Some(bad)).is_err(), "{bad:?}");
        }
        assert!(check_name(Some(&"x".repeat(201))).is_err());
        assert!(check_name(Some("Cafe\u{301}")).is_err());
        assert!(check_name(Some("Café")).is_ok());
        assert_eq!(fold_name("CAFÉ"), fold_name("Cafe\u{301}"));
        assert_eq!(fold_name("Straße"), fold_name("STRASSE"));
    }

    fn library() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("splice-place-{}", crate::resolve::uuid4()));
        let user = dir.join("Resolve Projects").join("Users").join("guest");
        fs::create_dir_all(user.join("Projects")).unwrap();
        let conn = rusqlite::Connection::open(user.join("User.db")).unwrap();
        conn.execute_batch("CREATE TABLE SM_User (SM_User_id TEXT)").unwrap();
        drop(conn);
        dir
    }

    #[test]
    fn the_rename_never_replaces_even_an_empty_folder() {
        let dir = library();
        let target = dir.join("taken");
        fs::create_dir(&target).unwrap();
        let folder = dir.join("mine");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("Project.db"), b"mine").unwrap();
        assert!(matches!(move_no_replace(&folder, &target), Err(MoveError::Exists)));
        assert!(fs::read_dir(&target).unwrap().next().is_none());
        assert!(folder.join("Project.db").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_second_save_of_a_name_that_folds_alike_waits_for_the_first() {
        let dir = library();
        let lib = dir.to_string_lossy().into_owned();
        let mut first = Staging::new(&lib, "Race", None).unwrap();
        let second = Staging::new(&lib, "RACE", None);
        assert!(second.as_ref().err().is_some_and(|e| e.message.contains("Another save")), "{:?}", second.err());
        // A live save's lock and build folder are never removed as stale.
        assert!(clean_stale(&dir.join("Resolve Projects"), Some(f64::MAX), Some(0.0)).is_empty());
        fs::write(first.db(), b"x").unwrap();
        let placed = first.finish().unwrap();
        assert_eq!(placed, dir.join("Resolve Projects/Users/guest/Projects/Race"));
        assert!(first.close().is_empty());
        assert!(!dir.join("Resolve Projects").join(STAGING).exists());
        let again = Staging::new(&lib, "RACE", None);
        assert!(again.as_ref().err().is_some_and(|e| e.message.contains("already has a project")));
        fs::remove_dir_all(dir).unwrap();
    }

    /// The user's Projects folder moved aside and replaced by a link while the project is built:
    /// the save is refused and nothing lands behind the link (or anywhere else).
    #[cfg(unix)]
    #[test]
    fn a_projects_folder_swapped_while_saving_is_refused() {
        let dir = library();
        // A second user keeps the library valid, as in a library with several.
        let other = dir.join("Resolve Projects/Users/other");
        fs::create_dir_all(other.join("Projects")).unwrap();
        let conn = rusqlite::Connection::open(other.join("User.db")).unwrap();
        conn.execute_batch("CREATE TABLE SM_User (SM_User_id TEXT)").unwrap();
        drop(conn);
        let lib = dir.to_string_lossy().into_owned();
        let mut s = Staging::new(&lib, "Mine", Some("guest")).unwrap();
        fs::write(s.db(), b"x").unwrap();
        let projects = dir.join("Resolve Projects/Users/guest/Projects");
        let outside = dir.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::rename(&projects, dir.join("moved-aside")).unwrap();
        std::os::unix::fs::symlink(&outside, &projects).unwrap();
        let e = s.finish().unwrap_err();
        assert!(e.message.contains("was replaced while"), "{}", e.message);
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
        assert!(!dir.join("moved-aside/Mine").exists());
        s.close();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_a_killed_save_left_is_removed_and_nothing_else() {
        let dir = library();
        let root = dir.join("Resolve Projects");
        let staging = root.join(STAGING);
        fs::create_dir(&staging).unwrap();
        let ours = staging.join("build-0123456789abcdef");
        fs::create_dir(&ours).unwrap();
        fs::write(ours.join(MARKER), MARKER_TEXT).unwrap();
        let empty = staging.join("build-fedcba9876543210");
        fs::create_dir(&empty).unwrap();
        let foreign = staging.join("build-00000000000000aa");
        fs::create_dir(&foreign).unwrap();
        fs::write(foreign.join("somebody's"), b"x").unwrap();
        let lock = staging.join("lock-0123456789abcdef0123456789abcdef");
        fs::write(&lock, b"splice-save build-0123456789abcdef").unwrap();
        let other = staging.join("lock-ffffffffffffffffffffffffffffffff");
        fs::write(&other, b"not ours").unwrap();
        // Too young: kept.
        assert!(clean_stale(&root, None, None).is_empty());
        let mut removed = clean_stale(&root, Some(f64::MAX), None);
        removed.sort();
        assert_eq!(
            removed,
            ["build-0123456789abcdef", "build-fedcba9876543210", "lock-0123456789abcdef0123456789abcdef"]
        );
        assert!(foreign.exists() && other.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn the_fallback_claims_the_name_first_and_never_replaces() {
        let dir = library();
        let folder = dir.join("mine");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("Project.db"), b"mine").unwrap();
        for existing in ["empty", "full", "file"] {
            let target = dir.join(existing);
            match existing {
                "empty" => fs::create_dir(&target).unwrap(),
                "full" => {
                    fs::create_dir(&target).unwrap();
                    fs::write(target.join("Project.db"), b"theirs").unwrap();
                }
                _ => fs::write(&target, b"theirs").unwrap(),
            }
            assert!(matches!(claim_then_rename(&folder, &target), Err(MoveError::Exists)), "{existing}");
            assert!(folder.join("Project.db").exists());
        }
        assert_eq!(fs::read(dir.join("full/Project.db")).unwrap(), b"theirs");
        assert!(fs::read_dir(dir.join("empty")).unwrap().next().is_none());
        claim_then_rename(&folder, &dir.join("new")).unwrap();
        assert_eq!(fs::read(dir.join("new/Project.db")).unwrap(), b"mine");
        assert!(!folder.exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
