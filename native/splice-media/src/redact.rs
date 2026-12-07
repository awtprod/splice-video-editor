//! Keeping folder names out of what Splice logs (and so out of crash reports, which carry the
//! last log lines and are meant to be pasted into public bug reports).
//!
//! Two layers live here; crash reports add a third (`splice_app::crashlog::redact`):
//!
//! - **At the source.** A log message that names a file, a folder or a user's text (a project,
//!   a media item, an export target, a recent folder, a command's arguments) formats it through
//!   [`Redacted`], which prints the file name only (`Cut.splice`, never the folders above it).
//!   `splice-app/tests/redaction_lint.rs` fails on a log call that formats a path any other way.
//! - **Known paths.** Messages Splice does not write itself (FFmpeg's, the system's, an error that
//!   carries a path) are passed through [`scrub`] before they are logged: every path Splice has
//!   opened or written ([`remember`]: projects, media, export targets, the folders browsed) is
//!   replaced by its file name, every folder above one by `<folder>`, and the home folder and the
//!   user name wherever they appear.

use std::path::Path;
use std::sync::Mutex;

/// A path (or a user's name for something) as it may be logged: its last part only.
pub struct Redacted<'a>(pub &'a Path);

impl<'a> Redacted<'a> {
    /// A user's text (a media item's or a project's name) as it may be logged: its last part.
    pub fn name(s: &'a str) -> Redacted<'a> {
        Redacted(Path::new(s))
    }
}

impl std::fmt::Display for Redacted<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = self.0.to_string_lossy();
        // Either separator: a Windows path read on Linux is still a path.
        let last = s.rsplit(['/', '\\']).find(|p| !p.is_empty()).unwrap_or("");
        if last.is_empty() { f.write_str("<path>") } else { f.write_str(last) }
    }
}

impl std::fmt::Debug for Redacted<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "\"{self}\"")
    }
}

/// The paths Splice knows (what each is replaced by), longest first.
static KNOWN: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
/// At most this many known paths are kept (the oldest go).
const MAX_KNOWN: usize = 4096;

/// Notes a path Splice opened or wrote (a project, a media file, an export target, a folder
/// browsed): from now on [`scrub`] replaces it by its file name, and each folder above it by
/// `<folder>`, wherever a message names them, with either separator.
pub fn remember(path: &Path) {
    let mut add: Vec<(String, String)> = Vec::new();
    let full = path.to_string_lossy().into_owned();
    if full.len() < 3 {
        return;
    }
    add.push((full.clone(), Redacted(path).to_string()));
    // The folders above it (not the root, nor a drive's).
    let mut dir = path.parent();
    while let Some(d) = dir {
        let s = d.to_string_lossy().into_owned();
        if s.trim_end_matches(['/', '\\']).len() <= 2 {
            break;
        }
        add.push((s, "<folder>".to_string()));
        dir = d.parent();
    }
    let mut both = Vec::new();
    for (from, to) in add {
        let other = if from.contains('\\') { from.replace('\\', "/") } else { from.replace('/', "\\") };
        both.push((other, to.clone()));
        both.push((from, to));
    }
    let Ok(mut known) = KNOWN.lock() else { return };
    for (from, to) in both {
        if !known.iter().any(|(f, _)| *f == from) {
            known.push((from, to));
        }
    }
    if known.len() > MAX_KNOWN {
        let extra = known.len() - MAX_KNOWN;
        known.drain(..extra);
    }
    known.sort_by_key(|(f, _)| std::cmp::Reverse(f.len()));
}

/// `text` with every known path replaced ([`remember`]), then the home folder by `~` and the user
/// name by `<user>`. Never waits: if another thread is noting a path just now, the known paths
/// are skipped for this message (the crash report's own pass still runs).
pub fn scrub(text: &str) -> String {
    scrub_person(&scrub_known(text))
}

/// `text` with every known path replaced ([`remember`]) and nothing else.
pub fn scrub_known(text: &str) -> String {
    let mut t = text.to_string();
    if t.contains(['/', '\\'])
        && let Ok(known) = KNOWN.try_lock()
    {
        for (from, to) in known.iter() {
            if t.contains(from.as_str()) {
                t = t.replace(from.as_str(), to);
            }
        }
    }
    t
}

/// `text` with the home folder replaced by `~` and the user name by `<user>`.
pub fn scrub_person(text: &str) -> String {
    let home = std::env::var("HOME").ok().or_else(|| std::env::var("USERPROFILE").ok());
    let user = std::env::var("USER").ok().or_else(|| std::env::var("USERNAME").ok());
    scrub_person_with(text, home.as_deref(), user.as_deref())
}

/// [`scrub_person`] with the home folder and user name given.
pub fn scrub_person_with(text: &str, home: Option<&str>, user: Option<&str>) -> String {
    let mut t = text.to_string();
    if let Some(h) = home.map(|h| h.trim_end_matches(['/', '\\'])).filter(|h| h.len() > 1) {
        t = t.replace(h, "~");
        t = t.replace(&h.replace('\\', "/"), "~");
    }
    if let Some(u) = user.filter(|u| u.len() >= 2) {
        t = t.replace(u, "<user>");
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_prints_the_file_name_only() {
        assert_eq!(Redacted(Path::new("/vault/SecretClient/Cut.splice")).to_string(), "Cut.splice");
        assert_eq!(Redacted(Path::new("C:\\Users\\ed\\Acme North America\\clip.mov")).to_string(), "clip.mov");
        assert_eq!(Redacted::name("Acme North America/clip.mov").to_string(), "clip.mov");
        assert_eq!(Redacted(Path::new("/")).to_string(), "<path>");
        assert_eq!(format!("{:?}", Redacted(Path::new("/a/b.mov"))), "\"b.mov\"");
    }

    #[test]
    fn known_paths_and_their_folders_are_scrubbed() {
        remember(Path::new("/vault/Acme North America Projects/SecretClient/ReviewCut.mov"));
        let ffmpeg =
            "Error opening input file:///vault/Acme North America Projects/SecretClient/ReviewCut.mov: No such file";
        let out = scrub(ffmpeg);
        assert_eq!(out, "Error opening input file://ReviewCut.mov: No such file");
        let other = scrub("in /vault/Acme North America Projects/SecretClient/other.mov and C:\\x");
        assert_eq!(other, "in <folder>/other.mov and C:\\x");
        assert!(!scrub("/vault/Acme North America Projects").contains("Acme"));
    }

    #[test]
    fn the_home_folder_and_the_user_name_go() {
        assert_eq!(scrub_person_with("/home/ed/x and ed's", Some("/home/ed/"), Some("ed")), "~/x and <user>'s");
    }
}
