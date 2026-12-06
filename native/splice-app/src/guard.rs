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
    /// Nothing is there.
    New,
    /// Another file is there: replace it only after the user confirms.
    Replaces(PathBuf),
}

/// The files the open project reads or came from, with what each is (for the refusal).
#[derive(Clone, Debug, Default)]
pub struct Guard {
    protected: Vec<(PathBuf, String)>,
}

fn is_library_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "project.db" || n.ends_with("-wal") || n.ends_with("-shm") || n.ends_with("-journal")
}

/// `p` made absolute (against the current folder) with `.` and `..` folded away, and its
/// existing folder resolved through links: a path for files that may not exist yet.
fn normal(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
    if let Ok(c) = std::fs::canonicalize(&abs) {
        return c;
    }
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    match (out.parent().and_then(|d| std::fs::canonicalize(d).ok()), out.file_name()) {
        (Some(dir), Some(name)) => dir.join(name),
        _ => out,
    }
}

fn same_name(a: &Path, b: &Path) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// Whether two paths name one file: by identity when both exist, else by their normal paths.
pub fn same_file(a: &Path, b: &Path) -> bool {
    if a.exists() && b.exists() {
        return same_file::is_same_file(a, b).unwrap_or(false);
    }
    same_name(&normal(a), &normal(b))
}

impl Guard {
    /// The files `project` (with relative media paths against `base`) reads, plus `open`: the
    /// project files the document is or came from, with what each is.
    pub fn new(project: &Project, base: Option<&Path>, open: &[(PathBuf, String)]) -> Guard {
        let mut g = Guard { protected: open.to_vec() };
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
                self.protected.push((f.path, what.clone()));
            }
            if let Some(nested) = m.nested_project.as_deref() {
                self.add_media(nested, base);
            }
        }
    }

    /// Checks a destination. `own` is the file this operation is meant to write (allowed).
    pub fn check(&self, dest: &Path, own: Option<&Path>) -> Result<Dest, String> {
        let shown = dest.display();
        let name =
            dest.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or(format!("{shown} names no file"))?;
        if dest.is_dir() {
            return Err(format!("{shown} is a folder, not a file to write."));
        }
        let folder = normal(dest).parent().map(Path::to_path_buf);
        if is_library_name(&name) || folder.as_ref().is_some_and(|d| d.join("Project.db").exists()) {
            return Err(format!("{shown} is part of a Resolve library, which Splice never writes."));
        }
        let mine = own.is_some_and(|o| same_file(dest, o));
        if !mine {
            for (p, what) in &self.protected {
                if same_file(dest, p) {
                    return Err(format!("{shown} is {what}: choose another file, Splice will not write over it."));
                }
            }
        }
        if dest.exists() && !mine { Ok(Dest::Replaces(dest.to_path_buf())) } else { Ok(Dest::New) }
    }

    /// Checks a folder that new files are published into (a consolidated AAF's media folder):
    /// refused when it holds a file the project reads or is a Resolve library's.
    pub fn check_folder(&self, folder: &Path) -> Result<(), String> {
        let f = normal(folder);
        if f.join("Project.db").exists() {
            return Err(format!("{} is part of a Resolve library, which Splice never writes.", folder.display()));
        }
        for (p, what) in &self.protected {
            if normal(p).parent().is_some_and(|d| same_name(d, &f)) {
                return Err(format!(
                    "{} holds {what} ({}): choose another media folder, Splice will not write files beside the media it reads.",
                    folder.display(),
                    p.display()
                ));
            }
        }
        Ok(())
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
        Guard::new(self.doc.project(), self.doc.base_dir(), &open)
    }
}
