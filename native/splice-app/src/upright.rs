//! Projects from before films stood upright ([`splice_engine::upright`]): their files are looked at on a
//! thread of its own, the clips that stand now are marked on the timeline and asked about before an
//! export ([`crate::standing`]), and the user says of a clip that it is right.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use splice_engine::upright as engine;
use splice_model::schema::{Clip, Media};
use splice_model::{ClipId, Project, ValidProject, upright as model};

use crate::app::SpliceApp;

/// The looking at files.
#[derive(Default)]
pub struct Looking {
    /// The project, and its folder, whose files were looked for.
    of: Option<(ValidProject, Option<PathBuf>)>,
    /// Ends when a look does.
    running: Option<Receiver<()>>,
    /// The interface has waited for that one already.
    waited: bool,
    /// The user was told of this project's clips.
    told: bool,
    ctx: Option<egui::Context>,
}

/// How long the interface waits for files before an export.
const WAIT: Duration = Duration::from_millis(500);

fn is_over(look: &Receiver<()>, wait: Duration) -> bool {
    look.recv_timeout(wait) != Err(RecvTimeoutError::Timeout)
}

/// The name of the button that says that a clip is right.
pub(crate) const RIGHT: &str = "Right as it stands";

impl SpliceApp {
    /// Each frame: looks at the files of clips from such a project.
    pub(crate) fn take_upright(&mut self, ctx: &egui::Context) {
        self.upright.ctx.get_or_insert_with(|| ctx.clone());
        let (p, base) = (self.doc.project().clone(), self.doc.base_dir().map(Path::to_path_buf));
        self.timeline.marks.stand_in(base.as_deref());
        if let Some(look) = &self.upright.running {
            if !is_over(look, Duration::ZERO) {
                return;
            }
            self.upright.running = None;
            self.tell_upright();
        }
        if self.upright.of.as_ref().is_some_and(|(of, at)| ValidProject::ptr_eq(of, &p) && *at == base) {
            return;
        }
        self.upright.of = Some((p.clone(), base.clone()));
        if engine::before(&p).iter().all(|m| engine::lies(m, base.as_deref()).is_some()) {
            return self.tell_upright();
        }
        self.upright.running = self.look_for_upright(p, base);
        self.upright.waited = false;
    }

    /// Looks at the files of `p`, a project in the folder `base`, on a thread of its own: a drive may be slow, or
    /// not answer at all.
    fn look_for_upright(&self, p: ValidProject, base: Option<PathBuf>) -> Option<Receiver<()>> {
        let (view, ctx) = (self.proxies.view().clone(), self.upright.ctx.clone());
        let (tx, done) = channel();
        let work = move || {
            let find = |m: &Media| view.find(m, base.as_deref())?.original().map(Path::to_path_buf);
            engine::look_at_all(&p, base.as_deref(), &find);
            let _ = tx.send(());
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        };
        std::thread::Builder::new().name("upright".into()).spawn(work).ok().map(|_| done)
    }

    /// Another project is open: of that one nothing was told.
    pub(crate) fn upright_anew(&mut self) {
        let ctx = self.upright.ctx.take();
        self.upright = Looking { ctx, ..Default::default() };
    }

    /// Says once how many clips of the project stand now.
    fn tell_upright(&mut self) {
        if self.upright.told {
            return;
        }
        let (p, base) = (self.doc.project(), self.doc.base_dir());
        let n = p.clips.iter().filter(|c| engine::stands(p, base, c)).count();
        if n == 0 {
            return;
        }
        self.upright.told = true;
        let what = if n == 1 { "1 clip stands".into() } else { format!("{n} clips stand") };
        self.notify_too(format!(
            "{what} upright now that lay on the side when this project was last saved. Look at them: each says on the \
             timeline what to look at."
        ));
    }

    /// Before the question about an export of `p`: looks which of its clips stand now, for a moment. What is not
    /// known by then the export asks about itself, when it reads the files ([`engine::told_now`]).
    pub(crate) fn know_upright(&mut self, p: &ValidProject, base: Option<&Path>) {
        if !model::any(p) {
            return;
        }
        let began = Instant::now();
        // (One at a time, and waited for once: on a drive that does not answer none comes to an end.)
        let wait = if self.upright.waited { Duration::ZERO } else { WAIT };
        if self.upright.running.as_ref().is_some_and(|look| !is_over(look, wait)) {
            self.upright.waited = true;
            return;
        }
        if self.upright.running.take().is_some() {
            // (What it found of the open project is still to be told.)
            self.upright.of = None;
        }
        let look = self.look_for_upright(p.clone(), base.map(Path::to_path_buf));
        self.upright.running = look.filter(|look| !is_over(look, WAIT.saturating_sub(began.elapsed())));
        self.upright.waited = self.upright.running.is_some();
    }

    /// The same for the render queue's export `i`.
    pub(crate) fn know_job(&mut self, i: usize) {
        let job = &self.queue.jobs[i];
        let (p, base) = (job.project().clone(), job.base().map(Path::to_path_buf));
        self.know_upright(&p, base.as_deref());
    }

    /// Which of `ids` stand now, and nobody has said that they are right.
    pub(crate) fn stands_now(&self, ids: impl IntoIterator<Item = ClipId>) -> Vec<ClipId> {
        let (p, base) = (self.doc.project(), self.doc.base_dir());
        ids.into_iter().filter(|id| p.clip(id).is_some_and(|c| engine::stands(p, base, c))).collect()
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

    /// What is to be asked of the render queue's export `i`, a line for each clip, as far as its files are known.
    pub(crate) fn job_stands(&self, i: usize) -> Vec<String> {
        let job = &self.queue.jobs[i];
        job.drawn().map(|(p, frames)| engine::told(&p, job.base(), frames)).unwrap_or_default()
    }

    /// Which clips that is about, by the names of their sequences and their own ids. (A line calls a multicam clip
    /// as the film of its angle is called.)
    pub(crate) fn job_standing(&self, i: usize) -> HashSet<(String, ClipId)> {
        let (job, mut all) = (&self.queue.jobs[i], HashSet::new());
        if let Some((p, frames)) = job.drawn() {
            engine::each_told(&p, job.base(), frames, &mut |seq, c| {
                all.insert((seq.name.clone(), c.id.clone()));
            });
        }
        all
    }
}

/// `p` when the user has said that its clips `yes` are right as they stand ([`engine::agreed`]).
pub(crate) fn agreed(p: &ValidProject, yes: &dyn Fn(&Project, &Clip) -> bool) -> ValidProject {
    if !model::any(p) {
        return p.clone();
    }
    let mut next = p.to_project();
    engine::agreed(&mut next, yes);
    ValidProject::check(next).unwrap_or_else(|_| p.clone())
}

#[cfg(test)]
mod tests {
    use splice_engine::upright::STANDS;

    use super::*;
    use crate::commands::Command;
    use crate::export::ExportSettings;

    /// A drive that does not answer does not hold up the interface, and nobody is taken to have agreed to what
    /// could not be asked: the export asks that itself (tests/upright.rs).
    #[test]
    fn an_export_is_asked_about_as_far_as_the_files_are_known() {
        let dir = splice_testmedia::scratch("upright-slow");
        let (flat, phone, file) = (dir.join("flat.mov"), dir.join("phone.mov"), dir.join("p.splice"));
        let of = ["-f", "lavfi", "-i", "testsrc2=s=64x36:r=25:d=1", "-c:v", "libx264", "-pix_fmt", "yuv420p"];
        splice_testmedia::ffmpeg(&[&of[..], &[flat.to_str().unwrap()]].concat());
        let p = serde_json::json!({"name": "p", "width": 64, "height": 36, "fps": 25,
            "media": [{"id": "m", "name": "m", "src": phone.to_str(), "type": "video", "duration": 1}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]});
        // (As 0.2.0-alpha.3 saved it.)
        let now = splice_model::migrate::save_native(&splice_model::migrate::open_any(&p.to_string()).unwrap().project);
        let mut old: serde_json::Value = serde_json::from_str(&now).unwrap();
        old["writtenBy"] = "0.2.0-alpha.3".into();
        std::fs::write(&file, old.to_string()).unwrap();

        let startup = crate::app::Startup {
            config_dir: Some(dir.join("config")),
            no_recovery: true,
            audio: Some(crate::sound::null_opener(48_000, 2)),
            ..Default::default()
        };
        let mut app = SpliceApp::new(startup, None);
        app.run(Command::Open(file)).unwrap();
        app.wait_background(Duration::from_secs(60));
        let settings = |name: &str| ExportSettings { preset: "prores_proxy".into(), ..ExportSettings::new(name, &dir) };
        let small = Some((32, 18));
        // The file is not there yet, and a look at the files goes on and on.
        let (_answers, look) = channel();
        (app.upright.running, app.upright.waited) = (Some(look), false);
        for (name, size) in [("one", None), ("two", small)] {
            let began = Instant::now();
            app.queue_export(ExportSettings { lost: true, size, ..settings(name) }).unwrap();
            assert!(began.elapsed() < WAIT * 6, "{:?}", began.elapsed());
        }
        // However many are asked about, that look is waited for once.
        let began = Instant::now();
        (0..40).for_each(|i| app.know_job(i % 2));
        assert!(began.elapsed() < WAIT * 6, "{:?}", began.elapsed());
        let turn = ["-display_rotation", "-90", "-i", flat.to_str().unwrap(), "-c", "copy", phone.to_str().unwrap()];
        splice_testmedia::ffmpeg(&turn);
        app.upright.running = None;
        app.know_job(0);
        assert_eq!([0, 1].map(|i| app.job_stands(i).len()), [1, 1], "neither is agreed to");
        // The assistant's yes is to nothing that was said yet, and the next one is to that.
        assert!(app.job_maps_ready(0, true).unwrap_err().contains(STANDS));
        assert_eq!((app.job_maps_ready(0, true), app.job_stands(0)), (Ok(()), Vec::new()));
        // The same of new ones, at any size.
        for (name, size) in [("three", None), ("four", small)] {
            app.timeline.marks.told.clear();
            // (A yes is only to what was told: a file may be known a moment after the question.)
            let (p, clip) = (app.doc.project().clone(), app.doc.project().clips[0].clone());
            assert!(!app.told_upright(&p, app.doc.base_dir())(&p, &clip));
            let s = || ExportSettings { lost: true, size, ..settings(name) };
            assert!(app.queue_export(s()).unwrap_err().contains(STANDS));
            app.queue_export(s()).unwrap();
            assert_eq!(app.job_stands(app.queue.jobs.len() - 1), [""; 0]);
        }
        // Both things that are found at the start can be read.
        app.notify("An export from last time not finished: see the render queue.");
        app.tell_upright();
        let said = app.status.as_ref().unwrap().text.clone();
        assert!(said.starts_with("1 clip stands upright now") && said.contains("An export from last time"), "{said}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
