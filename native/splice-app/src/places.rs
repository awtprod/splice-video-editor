//! The file browser's places: the home folder and its usual folders, the mounted volumes (on
//! Windows the drive letters), as the system file dialogs list them.

use std::path::{Path, PathBuf};

/// A place to jump to.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub label: String,
    pub path: PathBuf,
}

fn place(label: impl Into<String>, path: impl Into<PathBuf>) -> Place {
    Place { label: label.into(), path: path.into() }
}

/// This machine's places, those that exist: Home, Desktop, Movies or Videos, Downloads, then the
/// volumes (Windows: every drive letter; Linux: `/` and what is mounted under `/media`,
/// `/run/media` and `/mnt`; macOS: `/Volumes`).
pub fn places() -> Vec<Place> {
    let mut out = Vec::new();
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    if let Some(home) = &home {
        let user_dirs = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("user-dirs.dirs");
        let text = std::fs::read_to_string(user_dirs).unwrap_or_default();
        out.extend(standard_places(home, &text).into_iter().filter(|p| p.path.is_dir()));
    }
    out.extend(volumes());
    out
}

/// Home and its usual folders: the XDG user folders where `user-dirs.dirs` names them (Linux),
/// else the conventional names (`Movies` on macOS, `Videos` elsewhere).
pub fn standard_places(home: &Path, user_dirs: &str) -> Vec<Place> {
    let named = |key: &str, fallback: &str| {
        user_dirs
            .lines()
            .find_map(|l| {
                let v = l.trim().strip_prefix(key)?.trim_start().strip_prefix('=')?.trim().trim_matches('"');
                let v = v.replace("$HOME", &home.to_string_lossy());
                // XDG names a folder that is not set as the home folder itself.
                (Path::new(&v) != home).then(|| PathBuf::from(v))
            })
            .unwrap_or_else(|| home.join(fallback))
    };
    let videos = if cfg!(target_os = "macos") { ("Movies", "Movies") } else { ("Videos", "Videos") };
    vec![
        place("Home", home),
        place("Desktop", named("XDG_DESKTOP_DIR", "Desktop")),
        place(videos.0, named("XDG_VIDEOS_DIR", videos.1)),
        place("Downloads", named("XDG_DOWNLOAD_DIR", "Downloads")),
    ]
}

/// The mounted volumes (Windows: the drive letters).
pub fn volumes() -> Vec<Place> {
    #[cfg(windows)]
    {
        // SAFETY: GetLogicalDrives takes nothing and returns a bit mask.
        let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
        drive_letters(mask)
    }
    #[cfg(target_os = "macos")]
    {
        volumes_in(&[PathBuf::from("/Volumes")])
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let user = std::env::var("USER").ok().filter(|u| !u.is_empty());
        let mut roots = Vec::new();
        if let Some(u) = &user {
            roots.push(Path::new("/media").join(u));
            roots.push(Path::new("/run/media").join(u));
        }
        roots.push(PathBuf::from("/mnt"));
        let mut out = vec![place("Computer (/)", "/")];
        out.extend(volumes_in(&roots));
        // Mounts made straight under /media (not in a per-user folder).
        out.extend(
            volumes_in(&[PathBuf::from("/media")])
                .into_iter()
                .filter(|p| user.as_deref().is_none_or(|u| p.path.file_name().is_none_or(|n| n != u))),
        );
        out
    }
}

/// The folders in each of `roots` (that exist), named after themselves.
pub fn volumes_in(roots: &[PathBuf]) -> Vec<Place> {
    let mut out = Vec::new();
    for root in roots {
        let Ok(rd) = std::fs::read_dir(root) else { continue };
        let mut found: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
            .collect();
        found.sort();
        out.extend(found.into_iter().map(|p| {
            let label = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            place(label, p)
        }));
    }
    out
}

/// The drives a `GetLogicalDrives` mask names: bit 0 is `A:`.
pub fn drive_letters(mask: u32) -> Vec<Place> {
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| {
            let letter = (b'A' + i) as char;
            place(format!("{letter}:"), format!("{letter}:\\"))
        })
        .collect()
}

/// Adds `dir` to the front of the recent folders (once), keeping the newest `keep`.
pub fn remember(recent: &mut Vec<PathBuf>, dir: &Path, keep: usize) {
    recent.retain(|d| d != dir);
    recent.insert(0, dir.to_path_buf());
    recent.truncate(keep);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_usual_folders_follow_xdg_names_or_conventions() {
        let home = Path::new("/home/ed");
        let p = standard_places(home, "");
        let labels: Vec<&str> = p.iter().map(|p| p.label.as_str()).collect();
        let videos = if cfg!(target_os = "macos") { "Movies" } else { "Videos" };
        assert_eq!(labels, ["Home", "Desktop", videos, "Downloads"]);
        assert_eq!(p[1].path, home.join("Desktop"));
        let named = standard_places(
            home,
            "# comment\nXDG_DESKTOP_DIR=\"$HOME/Schreibtisch\"\nXDG_VIDEOS_DIR=\"/data/Filme\"\nXDG_DOWNLOAD_DIR=\"$HOME\"\n",
        );
        assert_eq!(named[1].path, home.join("Schreibtisch"));
        assert_eq!(named[2].path, Path::new("/data/Filme"));
        assert_eq!(named[3].path, home.join("Downloads"), "a folder set to the home folder falls back");
    }

    #[test]
    fn drive_letters_come_from_the_mask() {
        let d = drive_letters(0b1101);
        assert_eq!(d.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(), ["A:", "C:", "D:"]);
        assert_eq!(d[1].path, PathBuf::from("C:\\"));
        assert_eq!(drive_letters(1 << 25)[0].label, "Z:");
    }

    #[test]
    fn volumes_are_the_folders_under_their_roots() {
        let root = std::env::temp_dir().join(format!("splice-places-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["CARD_A", "Backup", ".hidden"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("file"), b"x").unwrap();
        let v = volumes_in(&[root.clone(), root.join("missing")]);
        assert_eq!(v.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(), ["Backup", "CARD_A"]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recent_folders_are_newest_first_without_repeats() {
        let mut r = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        remember(&mut r, Path::new("/b"), 3);
        remember(&mut r, Path::new("/c"), 3);
        remember(&mut r, Path::new("/d"), 3);
        assert_eq!(r, [PathBuf::from("/d"), PathBuf::from("/c"), PathBuf::from("/b")]);
    }
}
