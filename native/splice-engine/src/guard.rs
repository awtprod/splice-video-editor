//! One rule for every file Splice writes: the application's project saves, exports, AAF
//! turnovers (the AAF and its media folder) and Premiere save-back, and the `splice` command's
//! exports, frames, reports and converted projects.
//!
//! A destination is refused when it is, by identity (the same file through any path: a
//! symbolic or hard link, `..`, letter case on a case-insensitive file system), any file the
//! open project reads or was opened from:
//!
//! * a media file of the project (every path a media item names: the original, the proxy, one
//!   attached to it, the relative and absolute forms; nested sequences' media too),
//! * the open project's file, the reference project it was migrated from, the Premiere or
//!   Resolve project it was opened from,
//! * anything a Resolve library is made of (`Project.db` and its `-wal`, `-shm`, `-journal`
//!   files, or any file in a folder holding a `Project.db`).
//!
//! The one file an operation is meant to write (a project's own file for Save, the `.prproj`
//! for Save back to Premiere) is named as its own and allowed. Any other existing file is
//! replaced in the application only after the user confirms it ([`Guard::check`] says whether it
//! exists), and by the command as scripts expect.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use splice_media::place::Leave;
pub use splice_model::paths::{plain, plain_text};
use splice_model::schema::{Media, Project};

/// What a write may replace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dest {
    /// Nothing is there, or only the file the operation is meant to write (`own` of
    /// [`Guard::check`], which its own writer replaces; [`publish`] does not): the file to write (the
    /// path as the operating system resolves it).
    New(PathBuf),
    /// Another file is there: replace it only after the user confirms.
    Replaces(PathBuf),
}

/// Whether two versions of a media item name the same files.
fn same_files(a: &Arc<Media>, b: &Arc<Media>) -> bool {
    Arc::ptr_eq(a, b)
        || (&a.src, &a.path, &a.original_src, a.raw) == (&b.src, &b.path, &b.original_src, b.raw)
            && attached(a) == attached(b)
}

/// The proxies attached to a media item: the one Splice keeps, and the reference's.
fn attached(m: &Media) -> [Option<&str>; 2] {
    let ours = m.extra.get(splice_model::camera_raw::ATTACHED).and_then(|a| a.get("path"));
    [ours, m.extra.get("rawAttachedProxy")].map(|v| v.and_then(|v| v.as_str()))
}

/// Whether `project` reads a file that `before` did not: what [`Guard::since`] would look up. No
/// file is looked at.
pub fn reads_more(before: &Project, project: &Project) -> bool {
    let known: HashMap<_, _> = before.media.iter().map(|m| (&m.id, m)).collect();
    project.media.iter().any(|m| {
        !known.get(&m.id).is_some_and(|o| {
            same_files(o, m)
                && match (o.nested_project.as_deref(), m.nested_project.as_deref()) {
                    (_, None) => true,
                    (None, Some(_)) => false,
                    (Some(a), Some(b)) => std::ptr::eq(a, b) || !reads_more(a, b),
                }
        })
    })
}

/// The files the open project reads or came from, with what each is (for the refusal).
#[derive(Clone, Debug, Default)]
pub struct Guard {
    protected: Vec<(PathBuf, String)>,
    /// Camera RAW sequences the project reads: (folder, the frames' name prefix, extension,
    /// what it is). A file named as one of its frames would join it, so none is written there.
    sequences: Vec<(PathBuf, String, String, String)>,
}

/// Writes `data` as the file `dest` names (a checked destination, [`Guard::check`]): staged in
/// a temporary file of this write alone (created new beside it, never a path that exists),
/// synced, then put in place. A new file is placed only if still nothing is there (a file that
/// appeared since the check is never replaced); a replacement goes over the file the user
/// agreed to replace.
pub fn publish(dest: &Dest, data: &[u8]) -> Result<PathBuf, String> {
    let (Dest::New(path) | Dest::Replaces(path)) = dest;
    let placed = staged(path, data, |tmp| match dest {
        Dest::Replaces(_) => splice_media::place::replace(tmp, path),
        Dest::New(_) => splice_media::place::place_new(tmp, path),
    })?;
    match placed {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
            "{} appeared while it was being written: nothing was replaced; export again to choose.",
            path.display()
        )),
        done => done.map(|()| path.clone()).map_err(|e| format!("{}: {e}", path.display())),
    }
}

/// [`publish`] of a file that replaces only the one `leave` was given for, and otherwise gets a
/// free name beside what is there: where it is.
pub fn publish_with(path: &Path, data: &[u8], leave: Option<&Leave>) -> Result<PathBuf, String> {
    staged(path, data, |tmp| splice_media::place::place_with(tmp, path, leave))?
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Writes `data` to a temporary file beside `path` and gives what putting it in place (`place`)
/// gave.
fn staged<T>(path: &Path, data: &[u8], place: impl FnOnce(&Path) -> T) -> Result<T, String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().ok_or(format!("{} has no folder", path.display()))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut tries = 0;
    let (tmp, mut file) = loop {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{name}.splice-{}-{stamp:x}-{n}.tmp", std::process::id()));
        match splice_media::place::create(&tmp, path) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < 16 => tries += 1,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    };
    let written = file.write_all(data).and_then(|_| file.sync_all()).map_err(|e| format!("{}: {e}", path.display()));
    drop(file);
    let done = written.map(|()| place(&tmp));
    let _ = std::fs::remove_file(&tmp);
    done
}

fn is_library_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "project.db" || n.ends_with("-wal") || n.ends_with("-shm") || n.ends_with("-journal")
}

/// The file the operating system will write for `p`: every component that exists is resolved
/// as the system resolves it (symbolic links followed, `..` taken from the real folder), and
/// the rest appended as written. A `..` after a component that does not exist is refused: its
/// meaning depends on folders a writer would create, which is how a path could reach a file
/// other than the one checked.
pub fn resolve(p: &Path) -> Result<PathBuf, String> {
    resolve_verbatim(p).map(|r| plain(&r))
}

fn resolve_verbatim(p: &Path) -> Result<PathBuf, String> {
    use std::path::Component;
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
    let text = p.to_string_lossy();
    let names_a_folder = text.ends_with('/') || (cfg!(windows) && text.ends_with('\\'));
    let mut out = PathBuf::new();
    let mut missing = false;
    for c in abs.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if missing {
                    return Err(format!(
                        "{} goes up (\"..\") from a folder that does not exist: write the path without it.",
                        p.display()
                    ));
                }
                if !out.is_dir() {
                    return Err(format!("{} goes up (\"..\") from a file: write the path without it.", p.display()));
                }
                out.pop();
            }
            Component::Normal(name) => {
                let next = out.join(name);
                if missing {
                    out = next;
                    continue;
                }
                match next.symlink_metadata() {
                    Ok(meta) => match std::fs::canonicalize(&next) {
                        Ok(real) => out = real,
                        Err(_) if meta.file_type().is_symlink() => {
                            return Err(format!("{} is a link to something that does not exist.", next.display()));
                        }
                        Err(_) => out = next,
                    },
                    Err(_) => {
                        missing = true;
                        out = next;
                    }
                }
            }
        }
    }
    if names_a_folder && !out.is_dir() {
        return Err(format!("{} ends with a separator, so it names a folder, not a file.", p.display()));
    }
    Ok(out)
}

fn same_name(a: &Path, b: &Path) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// Whether two paths name one file: by identity when both exist, else by the paths the system
/// resolves them to.
pub fn same_file(a: &Path, b: &Path) -> bool {
    if a.exists() && b.exists() {
        return same_file::is_same_file(a, b).unwrap_or(false);
    }
    match (resolve(a), resolve(b)) {
        (Ok(x), Ok(y)) => same_name(&x, &y),
        _ => false,
    }
}

impl Guard {
    /// The files `project` (with relative media paths against `base`) reads, plus `open`: the
    /// project files the document is or came from, with what each is. `files`: where a media item
    /// is looked for besides the paths it names (a media root).
    pub fn new(
        project: &Project,
        base: Option<&Path>,
        open: &[(PathBuf, String)],
        files: &dyn Fn(&Media) -> Vec<PathBuf>,
    ) -> Guard {
        Guard::since(None, project, base, open, files)
    }

    /// [`Guard::new`] without the media `before` already read (the same item with the same
    /// files): what an edit made the project read. Looking up every file of a long RAW sequence
    /// takes tens of milliseconds, too long for each edit.
    pub fn since(
        before: Option<&Project>,
        project: &Project,
        base: Option<&Path>,
        open: &[(PathBuf, String)],
        files: &dyn Fn(&Media) -> Vec<PathBuf>,
    ) -> Guard {
        let mut g = Guard { protected: open.to_vec(), sequences: Vec::new() };
        g.add_media(before, project, base, files);
        g
    }

    fn add_media(
        &mut self,
        before: Option<&Project>,
        project: &Project,
        base: Option<&Path>,
        files: &dyn Fn(&Media) -> Vec<PathBuf>,
    ) {
        let known: HashMap<_, _> = before.iter().flat_map(|p| p.media.iter()).map(|m| (&m.id, m)).collect();
        for m in project.media.iter() {
            let old = known.get(&m.id).copied();
            if let Some(nested) = m.nested_project.as_deref() {
                self.add_media(old.and_then(|o| o.nested_project.as_deref()), nested, base, files);
            }
            if old.is_some_and(|o| same_files(o, m)) {
                continue;
            }
            let what = format!("the media file of \"{}\"", m.name);
            let named = [Some(m.src.as_str()), m.path.as_deref(), m.original_src.as_deref()];
            for s in named
                .into_iter()
                .chain(attached(m))
                .flatten()
                .filter(|s| !s.is_empty() && !s.contains("://") || s.starts_with("file://"))
            {
                let s = s.strip_prefix("file://").unwrap_or(s);
                if s.is_empty() {
                    continue;
                }
                let p = PathBuf::from(s);
                let p = if p.is_absolute() { p } else { base.map(|b| b.join(&p)).unwrap_or(p) };
                self.protected.push((p, what.clone()));
            }
            for f in files(m) {
                self.protect(f, &what, m.raw == Some(true));
            }
        }
    }

    /// Protects a source file. A camera RAW source reads more files than the one it names: every
    /// frame of its sequence (and its sound file), and any frame later added beside them.
    pub fn protect(&mut self, file: PathBuf, what: &str, raw: bool) {
        if file.is_file()
            && (raw || splice_raw::vendor::detect(&file).is_some())
            && let Ok(seq) = splice_raw::sequence::Sequence::detect(&file)
        {
            for p in seq.members.iter().chain(seq.audio_path.iter()) {
                self.protected.push((p.clone(), what.to_string()));
            }
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if let (Some(dir), Some((prefix, _, ext))) =
                (file.parent().and_then(|d| resolve(d).ok()), splice_raw::sequence::sequence_pattern(&name))
            {
                self.sequences.push((dir, prefix.to_string(), ext, what.to_string()));
            }
        }
        self.protected.push((file, what.to_string()));
    }

    /// Checks a destination, as the file the system will write for it ([`resolve`]): every
    /// check and the returned path are that file. `own` is the file this operation is meant to
    /// write (allowed).
    pub fn check(&self, dest: &Path, own: Option<&Path>) -> Result<Dest, String> {
        let real = resolve(dest)?;
        let shown = if real == dest {
            dest.display().to_string()
        } else {
            format!("{} (that is {})", dest.display(), real.display())
        };
        let name =
            real.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or(format!("{shown} names no file"))?;
        if real.is_dir() {
            return Err(format!("{shown} is a folder, not a file to write."));
        }
        let in_library = real.ancestors().skip(1).any(|d| d.join("Project.db").exists());
        if is_library_name(&name) || in_library {
            return Err(format!("{shown} is part of a Resolve library, which Splice never writes."));
        }
        let mine = own.is_some_and(|o| same_file(&real, o));
        if !mine {
            for (p, what) in &self.protected {
                if same_file(&real, p) {
                    return Err(format!("{shown} is {what}: choose another file, Splice will not write over it."));
                }
            }
        }
        // A new name among a RAW sequence's frames would become one of them.
        if let Some(dir) = real.parent() {
            for (folder, prefix, ext, what) in &self.sequences {
                let joins =
                    splice_raw::sequence::sequence_pattern(&name).is_some_and(|(p, _, e)| p == prefix && e == *ext);
                if joins && same_name(dir, folder) {
                    return Err(format!(
                        "{shown} would be a frame of {what}'s sequence: choose another name, Splice will not write among the frames it reads."
                    ));
                }
            }
        }
        if real.exists() && !mine { Ok(Dest::Replaces(real)) } else { Ok(Dest::New(real)) }
    }

    /// [`Guard::check`], and an existing file only once `agreed` says the user agreed to replace
    /// it: the file to write.
    pub fn confirmed(&self, path: &Path, agreed: impl Fn(&Path) -> bool) -> Result<PathBuf, String> {
        match self.check(path, None)? {
            Dest::New(p) => Ok(p),
            Dest::Replaces(p) => {
                // Consent counts only for the very file it was given for.
                if agreed(&p) { Ok(p) } else { Err(format!("{} already exists. Replace it?", p.display())) }
            }
        }
    }

    /// Protects what `other` protects too.
    pub fn add(&mut self, other: &Guard) {
        self.protected.extend(other.protected.iter().cloned());
        self.sequences.extend(other.sequences.iter().cloned());
    }

    /// Checks a Resolve library a new project is added to (the only way Splice writes into
    /// one): a folder, not inside a project, and not one the project's media live in.
    pub fn check_library(&self, library: &Path) -> Result<PathBuf, String> {
        let f = resolve(library)?;
        if !f.is_dir() {
            return Err(format!("{} is not a folder.", library.display()));
        }
        if f.ancestors().any(|d| d.join("Project.db").exists()) {
            return Err(format!("{} is inside a Resolve project: choose the library folder.", library.display()));
        }
        if let Some((_, what)) = self.held_by(&f) {
            return Err(format!(
                "{} holds {what}, so it is no Resolve library: choose the library folder.",
                library.display()
            ));
        }
        Ok(f)
    }

    /// Checks a folder that new files are published into (a consolidated AAF's media folder),
    /// as the folder the system will use ([`resolve`]): refused when it holds a file the project
    /// reads or is in a Resolve library. Returns that folder.
    pub fn check_folder(&self, folder: &Path) -> Result<PathBuf, String> {
        let f = resolve(folder)?;
        if f.ancestors().any(|d| d.join("Project.db").exists()) {
            return Err(format!("{} is part of a Resolve library, which Splice never writes.", folder.display()));
        }
        if let Some((p, what)) = self.held_by(&f) {
            return Err(format!(
                "{} holds {what} ({}): choose another media folder, Splice will not write files beside the media it reads.",
                folder.display(),
                p.display()
            ));
        }
        Ok(f)
    }

    /// A protected file that is directly in `folder` (resolved), and what it is.
    fn held_by(&self, folder: &Path) -> Option<(&Path, &str)> {
        let in_it = |p: &Path| {
            let Some(dir) = resolve(p).ok().and_then(|r| r.parent().map(Path::to_path_buf)) else { return false };
            if dir.exists() && folder.exists() {
                same_file::is_same_file(&dir, folder).unwrap_or(false)
            } else {
                same_name(&dir, folder)
            }
        };
        self.protected.iter().find(|(p, _)| in_it(p)).map(|(p, what)| (p.as_path(), what.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small output over a private file is private while it is written, too.
    #[cfg(unix)]
    #[test]
    fn a_small_output_over_a_private_file_is_private_while_it_is_written() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        splice_testmedia::usual_umask();
        let dir = std::env::temp_dir().join(format!("splice-staged-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("report.json");
        std::fs::write(&out, "old").unwrap();
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mode = staged(&out, b"new", |tmp| tmp.metadata().unwrap().mode() & 0o777).unwrap();
        assert_eq!(mode, 0o600);
        publish(&Dest::Replaces(out.clone()), b"new").unwrap();
        assert_eq!((std::fs::read(&out).unwrap(), out.metadata().unwrap().mode() & 0o777), (b"new".to_vec(), 0o600));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A folder that holds what the project reads is no library to write into, by whatever name it is
    /// given; one beside it is.
    #[test]
    fn a_folder_that_holds_the_projects_media_is_no_library() {
        let dir = std::env::temp_dir().join(format!("splice-library-{}", std::process::id()));
        let (footage, library) = (dir.join("footage"), dir.join("library"));
        for d in [&footage, &library] {
            std::fs::create_dir_all(d).unwrap();
        }
        let clip = footage.join("clip.mov");
        std::fs::write(&clip, "x").unwrap();
        let mut guard = Guard::default();
        guard.protect(clip, "the project's media clip.mov", false);
        let refused = guard.check_library(&library.join("../footage"));
        let taken = guard.check_library(&library);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(refused.unwrap_err().contains("holds the project's media clip.mov"));
        assert!(taken.is_ok());
    }

    #[test]
    fn a_guard_since_covers_what_an_edit_made_the_project_read() {
        let project = |v: serde_json::Value| {
            let options = splice_model::migrate::ImportOptions { validate: false, rate: None };
            splice_model::migrate::import_reference(&v, options).unwrap().project
        };
        let item =
            |id: &str, src: &str| serde_json::json!({"id": id, "name": id, "src": src, "type": "video", "duration": 1});
        let of = |media: Vec<serde_json::Value>, inner: Vec<serde_json::Value>| {
            let nested =
                serde_json::json!({"name": "n", "width": 64, "height": 36, "fps": 25, "media": inner, "clips": []});
            let mut nest = item("nest", "");
            nest["nestedProject"] = nested;
            let media: Vec<_> = media.into_iter().chain([nest]).collect();
            project(serde_json::json!({"name": "p", "width": 64, "height": 36, "fps": 25, "media": media, "clips": []}))
        };
        let dir = std::env::temp_dir().join("splice-guard-since");
        let at = |n: &str| dir.join(n).to_string_lossy().into_owned();
        let before =
            of(vec![item("kept", &at("kept.mov")), item("moved", &at("old.mov"))], vec![item("in", &at("in.mov"))]);
        let now = of(
            vec![item("kept", &at("kept.mov")), item("moved", &at("relinked.mov")), item("new", &at("new.mov"))],
            vec![item("in", &at("in.mov")), item("in2", &at("in2.mov"))],
        );
        assert!(reads_more(&before, &now) && !reads_more(&now, &now.clone()));
        assert!(!reads_more(&now, &of(vec![item("kept", &at("kept.mov"))], vec![])), "less is not more");
        assert!(reads_more(&before, &of(vec![], vec![item("in3", &at("in3.mov"))])), "in a nest only");
        // A proxy attached to a camera's clip is a file of the project too.
        for key in [splice_model::camera_raw::ATTACHED, "rawAttachedProxy"] {
            let film = at("film.mov");
            let mut raw = item("raw", &at("raw.braw"));
            let without = of(vec![raw.clone()], vec![]);
            let is_ours = key == splice_model::camera_raw::ATTACHED;
            raw[key] = if is_ours { serde_json::json!({"path": film}) } else { serde_json::json!(film) };
            let with = of(vec![raw], vec![]);
            assert!(reads_more(&without, &with), "{key}");
            for before in [None, Some(&without)] {
                let guard = Guard::since(before, &with, None, &[], &|_| Vec::new());
                assert!(guard.check(Path::new(&film), None).is_err(), "{key}");
            }
        }
        let since = Guard::since(Some(&before), &now, None, &[], &|_| Vec::new());
        let all = Guard::new(&now, None, &[], &|_| Vec::new());
        for (name, changed) in
            [("relinked.mov", true), ("new.mov", true), ("in2.mov", true), ("kept.mov", false), ("in.mov", false)]
        {
            assert!(all.check(&dir.join(name), None).is_err(), "{name}");
            assert_eq!(since.check(&dir.join(name), None).is_err(), changed, "{name}");
        }
    }
}
