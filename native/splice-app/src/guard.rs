//! The write rule ([`splice_engine::guard`]) for the open document.

pub use splice_engine::guard::*;

impl crate::app::SpliceApp {
    /// What the open document reads and came from.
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
            let g = Guard::new(p, self.doc.base_dir(), &open, &|m| {
                crate::document::resolve_media(m, self.doc.base_dir()).map(|f| f.path).into_iter().collect()
            });
            guard.add(&g);
        }
        guard
    }
}
