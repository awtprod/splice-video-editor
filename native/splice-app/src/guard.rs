//! The write rule ([`splice_engine::guard`]) for the open document.

use std::path::PathBuf;

pub use splice_engine::guard::*;
use splice_model::ValidProject;

/// What the open document reads and came from.
#[derive(Clone)]
pub struct Reads {
    /// The files it is or came from, with what each is.
    open: Vec<(PathBuf, String)>,
    /// The whole project, or every level of open nests that do not write back.
    levels: Vec<ValidProject>,
    /// The folder its relative media paths are against.
    base: Option<PathBuf>,
}

impl Reads {
    /// What a project in `base` reads.
    pub fn of(project: &ValidProject, base: Option<PathBuf>) -> Reads {
        Reads { open: Vec::new(), levels: vec![project.clone()], base }
    }

    /// Whether nothing changed since `before` (cheap: it compares no media).
    pub fn same(&self, before: &Reads) -> bool {
        self.open == before.open
            && self.base == before.base
            && self.levels.len() == before.levels.len()
            && self.levels.iter().zip(&before.levels).all(|(a, b)| ValidProject::ptr_eq(a, b))
    }

    /// Whether it reads a file that `before` did not (it compares media, and looks at no file).
    pub fn more_than(&self, before: &Reads) -> bool {
        self.open != before.open
            || self.base != before.base
            || self.levels.len() != before.levels.len()
            || self.levels.iter().zip(&before.levels).any(|(now, was)| reads_more(was, now))
    }

    /// Its guard; with `before`, only over the media not read then.
    pub fn guard(&self, before: Option<&Reads>) -> Guard {
        let before = before.filter(|b| b.base == self.base && b.levels.len() == self.levels.len());
        let base = self.base.as_deref();
        let mut guard = Guard::default();
        for (i, p) in self.levels.iter().enumerate() {
            guard.add(&Guard::since(before.map(|b| &*b.levels[i]), p, base, &self.open, &|m| {
                let plays = crate::document::resolve_media(m, base).map(|f| f.path);
                plays.into_iter().chain(crate::raw_attached::files(m, base)).collect()
            }));
        }
        guard
    }
}

impl crate::app::SpliceApp {
    /// What the open document reads and came from, now.
    pub fn reads(&self) -> Reads {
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
        let levels = match self.doc.root_project() {
            Ok(root) => vec![root],
            Err(_) => {
                self.doc.nests.iter().map(|f| f.parent.project().clone()).chain([self.doc.project().clone()]).collect()
            }
        };
        Reads { open, levels, base: self.doc.base_dir().map(PathBuf::from) }
    }

    /// The write rule over what the open document reads and came from.
    pub fn guard(&self) -> Guard {
        self.reads().guard(None)
    }
}
