//! One rule for every file the application writes: project saves, exports, AAF turnovers (the
//! AAF and its media folder) and Premiere save-back.
//!
//! A destination is refused when it is, by identity (the same file through any path: a
//! symbolic or hard link, `..`, letter case on a case-insensitive file system), any file the
//! open project reads or was opened from:
//!
//! * a media file of the project (every path a media item names: the original, the proxy, the
//!   relative and absolute forms; nested sequences' media too),
//! * the open project's file, the reference project it was migrated from, the Premiere or
//!   Resolve project it was opened from,
//! * anything a Resolve library is made of (`Project.db` and its `-wal`, `-shm`, `-journal`
//!   files, or any file in a folder holding a `Project.db`).
//!
//! The one file an operation is meant to write (a project's own file for Save, the `.prproj`
//! for Save back to Premiere) is named as its own and allowed. Any other existing file is
//! replaced only after the user confirms it: [`Guard::check`] says whether it exists.

use std::path::{Path, PathBuf};

use splice_model::schema::Project;

/// What a write may replace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dest {
    /// Nothing is there: the file to write (the path as the operating system resolves it).
    New(PathBuf),
    /// Another file is there: replace it only after the user confirms.
    Replaces(PathBuf),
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
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let (path, replace) = match dest {
        Dest::New(p) => (p, false),
        Dest::Replaces(p) => (p, true),
    };
    let dir = path.parent().ok_or(format!("{} has no folder", path.display()))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut tries = 0;
    let (tmp, mut file) = loop {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{name}.splice-{}-{stamp:x}-{n}.tmp", std::process::id()));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < 16 => tries += 1,
            Err(e) => return Err(format!("{}: {e}", tmp.display())),
        }
    };
    let done = (|| -> Result<(), String> {
        file.write_all(data).and_then(|_| file.sync_all()).map_err(|e| format!("{}: {e}", tmp.display()))?;
        drop(file);
        if replace {
            return std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()));
        }
        // Placed only where nothing is: a hard link fails if the name is taken.
        match std::fs::hard_link(&tmp, path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
                "{} appeared while it was being written: nothing was replaced; export again to choose.",
                path.display()
            )),
            // A file system without hard links: the name is checked once more, then renamed.
            Err(_) if !path.exists() && path.symlink_metadata().is_err() => {
                std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
            }
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    })();
    let _ = std::fs::remove_file(&tmp);
    done.map(|_| path.clone())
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

/// A Windows verbatim path (`\\?\C:\x`, `\\?\UNC\server\share\x`, which `canonicalize`
/// returns) in its ordinary form (`C:\x`, `\\server\share\x`), for anything shown or stored in a
/// file (an AAF locator, a project's media path, a report); other paths unchanged.
pub fn plain(p: &Path) -> PathBuf {
    if cfg!(windows) { PathBuf::from(plain_text(&p.to_string_lossy())) } else { p.to_path_buf() }
}

/// [`plain`] on text (on every system, so it is tested everywhere).
pub fn plain_text(p: &str) -> String {
    if let Some(rest) = p.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = p.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        // Only a drive path: other verbatim forms (`\\?\Volume{..}`) have no ordinary spelling.
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return rest.to_string();
        }
    }
    p.to_string()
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
    /// project files the document is or came from, with what each is.
    pub fn new(project: &Project, base: Option<&Path>, open: &[(PathBuf, String)]) -> Guard {
        let mut g = Guard { protected: open.to_vec(), sequences: Vec::new() };
        g.add_media(project, base);
        g
    }

    fn add_media(&mut self, project: &Project, base: Option<&Path>) {
        for m in project.media.iter() {
            let what = format!("the media file of \"{}\"", m.name);
            let named = [Some(m.src.as_str()), m.path.as_deref(), m.original_src.as_deref()];
            for s in
                named.into_iter().flatten().filter(|s| !s.is_empty() && !s.contains("://") || s.starts_with("file://"))
            {
                let s = s.strip_prefix("file://").unwrap_or(s);
                if s.is_empty() {
                    continue;
                }
                let p = PathBuf::from(s);
                let p = if p.is_absolute() { p } else { base.map(|b| b.join(&p)).unwrap_or(p) };
                self.protected.push((p, what.clone()));
            }
            if let Some(f) = crate::document::resolve_media(m, base) {
                // A camera RAW source reads more files than the one it names: every frame of
                // its sequence (and its sound file), and any frame later added beside them.
                if (m.raw == Some(true) || splice_raw::vendor::detect(&f.path).is_some())
                    && let Ok(seq) = splice_raw::sequence::Sequence::detect(&f.path)
                {
                    for p in seq.members.iter().chain(seq.audio_path.iter()) {
                        self.protected.push((p.clone(), what.clone()));
                    }
                    let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    if let (Some(dir), Some((prefix, _, ext))) =
                        (f.path.parent().and_then(|d| resolve(d).ok()), splice_raw::sequence::sequence_pattern(&name))
                    {
                        self.sequences.push((dir, prefix.to_string(), ext, what.clone()));
                    }
                }
                self.protected.push((f.path, what.clone()));
            }
            if let Some(nested) = m.nested_project.as_deref() {
                self.add_media(nested, base);
            }
        }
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

    /// [`Guard::check`], and an existing file only once `replace` confirms it: the file to write.
    pub fn confirmed(&self, path: &Path, replace: Option<&Path>) -> Result<PathBuf, String> {
        match self.check(path, None)? {
            Dest::New(p) => Ok(p),
            Dest::Replaces(p) => {
                // Consent counts only for the very file it was given for.
                if replace.is_some_and(|r| same_file(r, &p)) {
                    Ok(p)
                } else {
                    Err(format!("{} already exists. Replace it?", p.display()))
                }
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
        for (p, what) in &self.protected {
            if same_file(&f, p) {
                return Err(format!("{} is {what}, not a Resolve library.", library.display()));
            }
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
        for (p, what) in &self.protected {
            let Some(dir) = resolve(p).ok().and_then(|r| r.parent().map(Path::to_path_buf)) else { continue };
            let same = if dir.exists() && f.exists() {
                same_file::is_same_file(&dir, &f).unwrap_or(false)
            } else {
                same_name(&dir, &f)
            };
            if same {
                return Err(format!(
                    "{} holds {what} ({}): choose another media folder, Splice will not write files beside the media it reads.",
                    folder.display(),
                    p.display()
                ));
            }
        }
        Ok(f)
    }
}

impl crate::app::SpliceApp {
    /// The write rule for the open document (see the module documentation).
    pub fn guard(&self) -> Guard {
        let mut open = Vec::new();
        if let Some(p) = &self.doc.path {
            open.push((p.clone(), "the open project".to_string()));
        }
        if let Some(f) = &self.doc.foreign {
            open.push((f.path.clone(), format!("the {} project this one was opened from", f.kind.name())));
        }
        if let Some(p) = &self.doc.source_path {
            open.push((p.clone(), "the project this one was opened from".to_string()));
        }
        // The whole project, every open nest written back (the sequence open alone would leave
        // out media only the sequences around it use); every level when they do not write back.
        let levels: Vec<splice_model::ValidProject> = match self.doc.root_project() {
            Ok(root) => vec![root],
            Err(_) => {
                self.doc.nests.iter().map(|f| f.parent.project().clone()).chain([self.doc.project().clone()]).collect()
            }
        };
        let mut guard = Guard::default();
        for p in &levels {
            let g = Guard::new(p, self.doc.base_dir(), &open);
            guard.add(&g);
        }
        guard
    }
}
