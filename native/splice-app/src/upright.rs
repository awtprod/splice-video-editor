//! Projects from before films stood upright ([`splice_engine::upright`]): their files are looked at on a
//! thread of its own, the clips that stand now are marked on the timeline and asked about before an
//! export ([`crate::standing`]), and the user says of a clip that it is right.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use splice_engine::upright as engine;
use splice_model::schema::Media;
use splice_model::{ClipId, Project, ValidProject, upright as model};

use crate::app::SpliceApp;

/// The looking at files.
#[derive(Default)]
pub struct Looking {
    /// The project whose files were looked for.
    of: Option<ValidProject>,
    running: Option<Receiver<()>>,
    /// The user was told of this project's clips.
    told: bool,
}

/// The name of the button that says that a clip is right.
pub(crate) const RIGHT: &str = "Right as it stands";

impl SpliceApp {
    /// Each frame: looks at the files of clips from such a project.
    pub(crate) fn take_upright(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.upright.running {
            if rx.try_recv() == Err(TryRecvError::Empty) {
                return ctx.request_repaint_after(Duration::from_millis(100));
            }
            self.upright.running = None;
            self.tell_upright();
        }
        let p = self.doc.project().clone();
        if self.upright.of.as_ref().is_some_and(|of| ValidProject::ptr_eq(of, &p)) {
            return;
        }
        let files = engine::unknown(&p);
        self.upright.of = Some(p);
        if files.is_empty() {
            return self.tell_upright();
        }
        let (view, base) = (self.proxies.view().clone(), self.doc.base_dir().map(Path::to_path_buf));
        let (tx, rx) = channel();
        let work = move || {
            for m in files {
                if let Some(file) = view.find(&m, base.as_deref()).and_then(|f| f.original().map(Path::to_path_buf)) {
                    engine::look(&m, &file);
                }
            }
            let _ = tx.send(());
        };
        if std::thread::Builder::new().name("upright".into()).spawn(work).is_ok() {
            self.upright.running = Some(rx);
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    /// Another project is open: of that one nothing was told.
    pub(crate) fn upright_anew(&mut self) {
        self.upright = Looking::default();
    }

    /// Says once how many clips of the project stand now.
    fn tell_upright(&mut self) {
        let p = self.doc.project();
        let n = p.clips.iter().filter(|c| engine::stands(p, c)).count();
        if n == 0 || std::mem::replace(&mut self.upright.told, true) {
            return;
        }
        let what = if n == 1 { "1 clip stands".into() } else { format!("{n} clips stand") };
        self.notify(format!(
            "{what} upright now that lay on the side when this project was last saved. Look at them: each says on the \
             timeline what to look at."
        ));
    }

    fn look_at_all(&self, p: &Project, base: Option<&Path>) {
        let find =
            |m: &Media| -> Option<PathBuf> { self.proxies.view().find(m, base)?.original().map(Path::to_path_buf) };
        engine::look_at_all(p, &find);
    }

    /// Makes sure before an export that it is known which clips of the open project stand now.
    pub(crate) fn know_upright(&self, p: &Project) {
        self.look_at_all(p, self.doc.base_dir());
    }

    /// Which of `ids` stand now, and nobody has said that they are right.
    pub(crate) fn stands_now(&self, ids: impl IntoIterator<Item = ClipId>) -> Vec<ClipId> {
        let p = self.doc.project();
        ids.into_iter().filter(|id| p.clip(id).is_some_and(|c| engine::stands(p, c))).collect()
    }

    /// The user says that these clips are right as they stand: one edit.
    pub(crate) fn right_upright(&mut self, ids: &[ClipId]) -> Result<(), String> {
        self.edit(|p, ctx, _| {
            let mut next = p.to_project();
            for id in ids {
                if let Some(i) = next.clips.position(id) {
                    model::looked_at(&mut next.clips.make_mut(i));
                }
            }
            splice_model::edit::commit(p, next, ctx)
        })
        .map(|_| ())
    }

    /// What is to be asked of the render queue's export `i`, a line for each clip: one that an earlier Splice
    /// left there. (Of one that was added since, it was asked then: [`agreed`].)
    pub(crate) fn job_stands(&self, i: usize) -> Vec<String> {
        let job = &self.queue.jobs[i];
        let Some((p, frames)) = job.drawn() else { return Vec::new() };
        self.look_at_all(&p, job.base());
        engine::told(&p, frames)
    }
}

/// `p` as one agreed to.
pub(crate) fn agreed(p: &ValidProject) -> ValidProject {
    if !model::any(p) {
        return p.clone();
    }
    let mut next = p.to_project();
    model::all_looked_at(&mut next);
    ValidProject::check(next).unwrap_or_else(|_| p.clone())
}
