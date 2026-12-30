//! Projects from before films stood upright ([`splice_engine::upright`]): their files are looked at on a
//! thread of its own, the clips that stand now are marked on the timeline and asked about before an
//! export ([`crate::standing`]), and the user says of a clip that it is right.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use splice_engine::upright as engine;
use splice_model::schema::Media;
use splice_model::{ClipId, ValidProject, upright as model};

use crate::app::SpliceApp;

/// A look at all files that a project needs for this.
struct Look {
    of: ValidProject,
    base: Option<PathBuf>,
    done: Receiver<()>,
}

impl Look {
    fn is_of(&self, p: &ValidProject, base: Option<&Path>) -> bool {
        ValidProject::ptr_eq(&self.of, p) && self.base.as_deref() == base
    }

    /// Whether it is over within `wait`.
    fn is_over(&self, wait: Duration) -> bool {
        self.done.recv_timeout(wait) != Err(RecvTimeoutError::Timeout)
    }
}

/// The looking at files.
#[derive(Default)]
pub struct Looking {
    /// The project, and its folder, whose files were looked for.
    of: Option<(ValidProject, Option<PathBuf>)>,
    running: Option<Look>,
    /// Those for exports, which wait for them.
    exports: Vec<Look>,
    /// The user was told of this project's clips.
    told: bool,
    ctx: Option<egui::Context>,
}

/// How long the interface waits for files that an export needs.
pub(crate) const WAIT: Duration = Duration::from_millis(500);

/// The name of the button that says that a clip is right.
pub(crate) const RIGHT: &str = "Right as it stands";

impl SpliceApp {
    /// Each frame: looks at the files of clips from such a project.
    pub(crate) fn take_upright(&mut self, ctx: &egui::Context) {
        self.upright.ctx.get_or_insert_with(|| ctx.clone());
        let (p, base) = (self.doc.project().clone(), self.doc.base_dir().map(Path::to_path_buf));
        self.timeline.marks.stand_in(base.as_deref());
        if let Some(look) = &self.upright.running {
            if !look.is_over(Duration::ZERO) {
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
    }

    /// Looks at the files of `p`, a project in the folder `base`, on a thread of its own: a drive may be slow, or
    /// not answer at all.
    fn look_for_upright(&self, p: ValidProject, base: Option<PathBuf>) -> Option<Look> {
        let (view, ctx) = (self.proxies.view().clone(), self.upright.ctx.clone());
        let (tx, done) = channel();
        let look = Look { of: p.clone(), base: base.clone(), done };
        let work = move || {
            let find = |m: &Media| view.find(m, base.as_deref())?.original().map(Path::to_path_buf);
            engine::look_at_all(&p, base.as_deref(), &find);
            let _ = tx.send(());
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        };
        std::thread::Builder::new().name("upright".into()).spawn(work).ok().map(|_| look)
    }

    /// Whether the files of `p`, which an export is to draw, are looked at as they are now, within `wait`. If
    /// not: the next time it is asked it may be so.
    fn is_known(&mut self, p: &ValidProject, base: Option<&Path>, wait: Duration) -> bool {
        if !model::any(p) {
            return true;
        }
        let began = Instant::now();
        let all = &mut self.upright.exports;
        let look = match all.iter().position(|l| l.is_of(p, base)) {
            Some(i) => all.swap_remove(i),
            None => match self.look_for_upright(p.clone(), base.map(Path::to_path_buf)) {
                Some(look) => look,
                None => return false,
            },
        };
        let over = look.is_over(wait.saturating_sub(began.elapsed()));
        if !over {
            // (Those of projects that nobody exports any more end by themselves.)
            self.upright.exports.retain(|l| !l.is_over(Duration::ZERO));
            self.upright.exports.push(look);
        }
        over
    }

    /// Another project is open: of that one nothing was told.
    pub(crate) fn upright_anew(&mut self) {
        let ctx = self.upright.ctx.take();
        self.upright = Looking { ctx, ..Default::default() };
    }

    /// Says once how many clips of the project stand now.
    fn tell_upright(&mut self) {
        let (p, base) = (self.doc.project(), self.doc.base_dir());
        let n = p.clips.iter().filter(|c| engine::stands(p, base, c)).count();
        if n == 0 || std::mem::replace(&mut self.upright.told, true) {
            return;
        }
        let what = if n == 1 { "1 clip stands".into() } else { format!("{n} clips stand") };
        self.notify(format!(
            "{what} upright now that lay on the side when this project was last saved. Look at them: each says on the \
             timeline what to look at."
        ));
    }

    /// Makes sure before an export of `p` that it is known which of its clips stand now, or says why it is not.
    pub(crate) fn know_upright(&mut self, p: &ValidProject, base: Option<&Path>) -> Result<(), String> {
        match self.is_known(p, base, WAIT) {
            true => Ok(()),
            false => Err("Splice is still looking at the files of this project. Try again in a moment.".into()),
        }
    }

    /// The same for the render queue's export `i`.
    pub(crate) fn know_job(&mut self, i: usize) -> Result<(), String> {
        let job = &self.queue.jobs[i];
        let (p, base) = (job.project().clone(), job.base().map(Path::to_path_buf));
        self.know_upright(&p, base.as_deref())
    }

    /// Whether it is known for that one, within `wait`.
    pub(crate) fn job_looked(&mut self, i: usize, wait: Duration) -> bool {
        let job = &self.queue.jobs[i];
        let (p, base) = (job.project().clone(), job.base().map(Path::to_path_buf));
        self.is_known(&p, base.as_deref(), wait)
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

    /// What is to be asked of the render queue's export `i`, a line for each clip, as far as its files are known
    /// ([`Self::job_looked`]): one that an earlier Splice left there, or a file was not there when it was added.
    pub(crate) fn job_stands(&self, i: usize) -> Vec<String> {
        let job = &self.queue.jobs[i];
        job.drawn().map(|(p, frames)| engine::told(&p, job.base(), frames)).unwrap_or_default()
    }
}

/// `p`, in the folder `base`, as one agreed to: whatever was asked about it, and no more.
pub(crate) fn agreed(p: &ValidProject, base: Option<&Path>) -> ValidProject {
    if !model::any(p) {
        return p.clone();
    }
    let mut next = p.to_project();
    engine::agreed(&mut next, base);
    ValidProject::check(next).unwrap_or_else(|_| p.clone())
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Sender;

    use splice_engine::upright::STANDS;

    use super::*;
    use crate::commands::Command;
    use crate::export::ExportSettings;
    use crate::queue::State;

    /// A drive that does not answer holds up the export and nothing else, and no export goes past it.
    #[test]
    fn an_export_waits_for_files_and_the_interface_does_not() {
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
        // Its file is not there when it is queued: nobody can be asked about it.
        app.queue_export(settings("one")).unwrap();
        // The drive is there again, and slow.
        let slow = |app: &mut SpliceApp, p: ValidProject| -> Sender<()> {
            let (tx, done) = channel();
            let base = app.doc.base_dir().map(Path::to_path_buf);
            app.upright.exports.push(Look { of: p, base, done });
            tx
        };
        let of = app.queue.jobs[0].project().clone();
        let answers = slow(&mut app, of);
        let began = Instant::now();
        (0..20).for_each(|_| app.take_export());
        assert!(app.queue.jobs[0].state == State::Waiting && began.elapsed() < WAIT, "{:?}", began.elapsed());
        answers.send(()).unwrap();
        app.take_export();
        // (Without a GPU it goes no further.)
        assert!(matches!(&app.queue.jobs[0].state, State::Failed(why, _) if why.contains("needs a GPU")));

        // The one that is started now does not wait for long, whatever was agreed to.
        let turn = ["-display_rotation", "-90", "-i", flat.to_str().unwrap(), "-c", "copy", phone.to_str().unwrap()];
        splice_testmedia::ffmpeg(&turn);
        for lost in [false, true] {
            app.upright.exports.clear();
            let p = app.doc.project().clone();
            let _answers = slow(&mut app, p);
            let began = Instant::now();
            let why = app.queue_export(ExportSettings { lost, ..settings("two") }).unwrap_err();
            assert!(why.contains("still looking at the files") && began.elapsed() < WAIT * 6, "{why}");
        }
        // Then it asks: a yes before is to nothing that was said.
        app.upright.exports.clear();
        for lost in [true, false] {
            app.timeline.marks.told.clear();
            let why = app.queue_export(ExportSettings { lost, ..settings("two") }).unwrap_err();
            assert!(why.contains(STANDS), "{why}");
        }
        app.queue_export(ExportSettings { lost: true, ..settings("two") }).unwrap();
        // The same of the one in the queue, whose file nobody could be asked about.
        app.timeline.marks.told.clear();
        assert!(app.job_maps_ready(0, true).unwrap_err().contains(STANDS));
        assert_eq!((app.job_maps_ready(0, true), app.job_stands(0)), (Ok(()), Vec::new()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
