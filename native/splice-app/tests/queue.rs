//! Delivery through the interface, on the software GPU: the render queue (jobs keep the project
//! as it was, one at a time, the write rule again when a job starts, cancel, retry, reveal, the
//! question before quitting drops them, files that appear, take another's place or come to be read meanwhile, an
//! FFmpeg that goes, changes or stops answering) and the Export dialog (presets, quality, bit rate and
//! size, the encoder named, Browse…, what is remembered).

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{browse_to, gpu_app, gpu_app_started, harness, press, shoot, step_until};
use egui::{Event, Modifiers, PointerButton, Pos2, Role};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::dialogs::Dialog;
use splice_app::export::{Colour, ExportSettings, Mixdown, Span};
use splice_app::guard::Leave;
use splice_app::keymap::Action;
use splice_app::queue::State;
use splice_app::recipe::VideoRate;
use splice_app::sound_fx::FxTarget;
use splice_app::system_clipboard::{Backend, Contents, Reply, SystemClipboard};
use splice_model::FrameRate;
use splice_model::edit::captions::CaptionFile;
use splice_model::edit::ops::PlaceMode;

/// One software GPU: one test at a time.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The FFmpeg a test's preferences name: the one the tests make their media with, which CI does
/// not have on PATH (`None`: look there).
fn users_ffmpeg() -> Option<PathBuf> {
    std::env::var_os("SPLICE_TEST_FFMPEG").map(PathBuf::from)
}

/// A ProRes clip with sound (`frames` at 23.976), made once for all tests: making media and
/// rendering large pictures on a software GPU is what these tests would spend their time on.
fn source(width: u32, height: u32, frames: u32) -> PathBuf {
    static MADE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
    let mut dir = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = dir.get_or_insert_with(|| common::scratch("queue-media"));
    let path = dir.join(format!("{width}x{height}-{frames}.mov"));
    if !path.exists() {
        let picture = format!("testsrc2=s={width}x{height}:r=24000/1001");
        let (count, to) = (frames.to_string(), path.to_str().unwrap());
        let mut args = vec!["-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", "sine=r=48000:f=440"];
        args.extend([
            "-frames:v",
            &count,
            "-shortest",
            "-c:v",
            "prores_ks",
            "-profile:v",
            "1",
            "-c:a",
            "pcm_s16le",
            to,
        ]);
        splice_testmedia::ffmpeg(&args);
    }
    path
}

/// The clip most sequences here are made of: 12 frames.
fn clip() -> PathBuf {
    source(160, 90, 12)
}

/// A clip of a minute, for exports that are cancelled or dropped before their end.
fn long() -> PathBuf {
    let clip = clip();
    let path = clip.with_file_name("long.mov");
    if !path.exists() {
        let (from, to) = (clip.to_str().unwrap(), path.to_str().unwrap());
        splice_testmedia::ffmpeg(&["-stream_loop", "119", "-i", from, "-c", "copy", to]);
    }
    path
}

/// `repeats` of `clip` in a small sequence.
fn cut(app: &mut SpliceApp, clip: &Path, repeats: usize) {
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Delivery".into(), width: 160, height: 90, rate }).unwrap();
    app.run(Command::Import(vec![clip.to_path_buf()])).unwrap();
    common::wait_probes(app);
    app.run(Command::OpenSource(common::media_id(app, clip))).unwrap();
    for _ in 0..repeats {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
}

fn settings(dir: &Path, name: &str) -> ExportSettings {
    let mut s = ExportSettings::new(name, dir);
    s.preset = "prores_proxy".into();
    s
}

fn frames(path: &Path) -> String {
    splice_testmedia::ffprobe_json(&[
        "-v",
        "error",
        "-count_frames",
        "-select_streams",
        "v",
        "-show_entries",
        "stream=nb_read_frames",
        "-of",
        "csv=p=0",
        path.to_str().unwrap(),
    ])
    .trim()
    .trim_end_matches(',')
    .to_string()
}

fn steps(h: &mut Harness<'_, SpliceApp>, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

fn click(h: &mut Harness<'_, SpliceApp>, label: &str) {
    // A new modal sizes itself invisibly on its first frame.
    steps(h, 2);
    h.get_by_role_and_label(Role::Button, label).click();
    steps(h, 2);
}

/// Presses and releases at `at`, a frame each.
fn press_at(h: &mut Harness<'_, SpliceApp>, at: Pos2) {
    h.event(Event::PointerMoved(at));
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
}

/// The question before quitting takes a moment before it can be answered with Quit.
fn drop_them(h: &mut Harness<'_, SpliceApp>) {
    steps(h, 6);
    click(h, "Quit and drop them");
}

fn failed(a: &SpliceApp, job: usize) -> (String, Vec<Leave>) {
    match &a.queue.jobs[job].state {
        State::Failed(why, files) => (why.clone(), files.clone()),
        other => panic!("refused, not {other:?}"),
    }
}

fn warnings(a: &SpliceApp, job: usize) -> Vec<String> {
    match &a.queue.jobs[job].state {
        State::Done(_, warnings) => warnings.clone(),
        other => panic!("done, not {other:?}"),
    }
}

/// The status bar says `what`, in the colour of a failure, and still does after an edit (nobody may
/// have looked at it yet).
fn stays_in_the_status_bar(h: &mut Harness<'_, SpliceApp>, what: &str) {
    let depth = h.state().doc.editor.undo_depth();
    h.state_mut().run(Command::Action(Action::AddMarker)).unwrap();
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1);
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    h.step();
    let status = h.state().status.as_ref().expect("a message");
    assert!(status.error && status.text.contains(what), "{what}: {}", status.text);
}

/// What another program copied, and whether the application still holds on to the clipboard.
struct Copied(String, std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Backend for Copied {
    fn put(&mut self, text: String) {
        self.0 = text;
    }

    fn read(&mut self, reply: Reply) {
        reply.send(Contents::Text(self.0.clone()));
    }
}

impl Drop for Copied {
    fn drop(&mut self) {
        self.1.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

/// A system clipboard for `h`; whether it is still held.
fn system_clipboard(h: &mut Harness<'_, SpliceApp>) -> impl Fn() -> bool + use<> {
    let held = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let system = SystemClipboard::install(&h.ctx, Copied(String::new(), held.clone()));
    h.state_mut().system = Some(system);
    move || held.load(std::sync::atomic::Ordering::Relaxed)
}

/// Steps until the running export has rendered a frame.
fn rendering(h: &mut Harness<'_, SpliceApp>) {
    step_until(h, "the first frame", |a| a.export.as_ref().is_some_and(|j| j.progress().0 > 0));
}

fn open_export(h: &mut Harness<'_, SpliceApp>) {
    h.get_by_label("File").click();
    steps(h, 2);
    h.get_by_label("Export…").click();
    steps(h, 2);
}

fn dialog(h: &Harness<'_, SpliceApp>) -> ExportSettings {
    match &h.state().dialog {
        Some(Dialog::Export(s, _)) => (**s).clone(),
        _ => panic!("the export dialog is open"),
    }
}

fn states(a: &SpliceApp) -> Vec<State> {
    a.queue.jobs.iter().map(|j| j.state.clone()).collect()
}

fn all_done(a: &SpliceApp) -> bool {
    a.queue.unfinished() == 0
}

/// Steps frames until every export has ended. An export may be slow (Windows' software GPU
/// renders two or three frames a second), but not stand still: a minute without a new frame,
/// or a job starting or ending, fails.
fn exported(h: &mut Harness<'_, SpliceApp>, what: &str, mut seen: impl FnMut(&SpliceApp)) {
    let at = |a: &SpliceApp| (states(a), a.export.as_ref().map(|j| (j.progress(), j.stage())));
    let (mut last, mut moved) = (at(h.state()), Instant::now());
    while !all_done(h.state()) {
        h.step();
        seen(h.state());
        let now = at(h.state());
        if now != last {
            (last, moved) = (now, Instant::now());
        }
        assert!(moved.elapsed() < Duration::from_secs(60), "{what} stands still: {last:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn queued_exports_run_in_turn_and_keep_the_project_as_it_was() {
    let _serial = serial();
    let dir = common::scratch("queue-snapshot");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.record_opens = Some(Vec::new());
    cut(&mut app, &clip(), 4);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    // From the dialog: the first job starts, the second waits behind it.
    open_export(&mut h);
    let mut s = settings(&dir, "one");
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s.clone()), None));
    click(&mut h, "Add to queue");
    assert!(h.state().dialog.is_none(), "nothing covers the work");
    s.path = dir.join("one-again.mov");
    h.state_mut().queue_export(s).unwrap();
    // Editing goes on: a second clip, exported behind them, then another project altogether.
    h.state_mut().run(Command::Place(PlaceMode::Append)).unwrap();
    h.state_mut().queue_export(settings(&dir, "two")).unwrap();
    // One clip selected when its export is queued, all of them after.
    let ids = |a: &SpliceApp, end: usize| a.doc.project().clips.iter().take(end).map(|c| c.id.clone()).collect();
    let first = ids(h.state(), 1);
    h.state_mut().select(first, SelectMode::Replace);
    let mut s = settings(&dir, "selected");
    s.span = Span::Selection;
    h.state_mut().queue_export(s).unwrap();
    let all = ids(h.state(), usize::MAX);
    h.state_mut().select(all, SelectMode::Replace);
    steps(&mut h, 2);
    let now = states(h.state());
    assert_eq!(now.iter().filter(|s| **s == State::Running).count(), 1, "one at a time: {now:?}");
    assert_eq!(now[2], State::Waiting);
    shoot(&mut h, "queue-01-running");
    let rate = FrameRate::new(25, 1).unwrap();
    h.state_mut().run(Command::NewProject { name: "Another".into(), width: 320, height: 240, rate }).unwrap();
    let mut most = 0;
    exported(&mut h, "the queue", |a| {
        most = most.max(states(a).iter().filter(|s| **s == State::Running).count());
    });
    assert_eq!(most, 1, "never two at once");
    let now = states(h.state());
    assert!(now.iter().all(|s| matches!(s, State::Done(..))), "{now:?}");
    assert!(h.state().dialog.is_none(), "a finished job covers nothing");
    assert_eq!(frames(&dir.join("one.mov")), "48", "the sequence as it was when queued");
    assert_eq!(frames(&dir.join("one-again.mov")), "48");
    assert_eq!(frames(&dir.join("two.mov")), "60");
    assert_eq!(frames(&dir.join("selected.mov")), "12", "the selection it was queued with");
    steps(&mut h, 2);
    shoot(&mut h, "queue-02-done");
    // Reveal opens the folder; Clear finished empties the list.
    h.get_all_by_role_and_label(Role::Button, "Show in folder").next().unwrap().click();
    steps(&mut h, 2);
    let opened = h.state().record_opens.clone().unwrap();
    assert_eq!(opened.len(), 1);
    assert!(splice_app::guard::same_file(Path::new(&opened[0]).join("one.mov").as_path(), &dir.join("one.mov")));
    click(&mut h, "Clear finished");
    assert!(h.state().queue.jobs.is_empty());
}

#[test]
fn a_waiting_job_never_writes_over_what_appeared_or_is_read_since() {
    let _serial = serial();
    let dir = common::scratch("queue-guard");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &clip(), 1);
    app.queue_export(settings(&dir, "first")).unwrap();
    app.queue_export(settings(&dir, "second")).unwrap();
    // Two jobs never write one file, however it is named, nor one caption file.
    let e = app.queue_export(settings(&dir.join("..").join(dir.file_name().unwrap()), "second")).unwrap_err();
    assert!(e.contains("already writes"), "{e}");
    // The project's own media is refused when it is added.
    let mut own = settings(&dir, "x");
    own.path = clip();
    own.replace = Some(Leave::of(&clip()));
    assert!(app.queue_export(own).unwrap_err().contains("media file"));
    assert_eq!(app.queue.jobs.len(), 2);
    let out = dir.join("second.mov");
    std::fs::write(&out, b"someone else's file").unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    h.state_mut().show_tab(Tab::Queue);
    exported(&mut h, "the queue", |_| ());
    steps(&mut h, 2);
    let now = states(h.state());
    assert!(matches!(now[0], State::Done(..)), "{now:?}");
    stays_in_the_status_bar(&mut h, "already exists");
    assert!(
        matches!(&now[1], State::Failed(why, files) if why.contains("already exists") && files.len() == 1),
        "{now:?}"
    );
    assert_eq!(std::fs::read(&out).unwrap(), b"someone else's file", "nothing was replaced");
    shoot(&mut h, "queue-03-file-appeared");
    // Replacing it is the person's decision.
    click(&mut h, "Replace and retry");
    exported(&mut h, "the retry", |_| ());
    assert!(matches!(states(h.state())[1], State::Done(..)));
    assert_eq!(frames(&out), "12");
}

/// Whatever is read since a job was added: the open project's media, a waiting job's. Neither
/// is written over, nor offered for replacing.
#[test]
fn a_file_that_came_to_be_read_since_a_job_was_added_is_refused_when_it_starts() {
    let _serial = serial();
    let dir = common::scratch("queue-read-since");
    let Some((mut app, _rs)) = gpu_app(&dir) else { return };
    let footage = std::fs::read(clip()).unwrap();
    for by_the_open_project in [true, false] {
        cut(&mut app, &clip(), 1);
        let name = if by_the_open_project { "wanted" } else { "wanted-too" };
        let out = dir.join(name).with_extension("mov");
        app.queue_export(settings(&dir, name)).unwrap();
        // Now the file is there, and the project has it in its media.
        std::fs::write(&out, &footage).unwrap();
        app.run(Command::Import(vec![out.clone()])).unwrap();
        common::wait_probes(&mut app);
        if !by_the_open_project {
            // Only another job, waiting, still reads it.
            app.queue_export(settings(&dir, "behind")).unwrap();
            let rate = FrameRate::new(25, 1).unwrap();
            app.run(Command::NewProject { name: "Another".into(), width: 320, height: 240, rate }).unwrap();
        }
        app.take_export();
        let (why, offered) = failed(&app, 0);
        assert!(why.contains("media file"), "by the open project: {by_the_open_project}: {why}");
        assert!(offered.is_empty(), "replacing it is not offered: {offered:?}");
        while !all_done(&app) {
            app.take_export();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(std::fs::read(&out).unwrap() == footage, "untouched");
        app.queue.jobs.clear();
    }
}

/// A job finds its relative media beside its own project, whatever is open when it starts.
#[test]
fn a_job_keeps_the_folder_its_project_was_in() {
    let _serial = serial();
    let dir = common::scratch("queue-folder");
    let Some((mut app, _rs)) = gpu_app(&dir) else { return };
    let folder = dir.join("show");
    std::fs::create_dir_all(folder.join("media")).unwrap();
    std::fs::copy(clip(), folder.join("media/shot.mov")).unwrap();
    let project = serde_json::json!({"name": "R", "width": 640, "height": 360, "fps": 25,
        "media": [{"id": "m", "name": "shot", "src": "media/shot.mov", "type": "video", "duration": 2}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 0.4, "in": 0}]});
    let file = folder.join("r.splice.json");
    std::fs::write(&file, project.to_string()).unwrap();
    app.run(Command::Open(file)).unwrap();
    let mut s = settings(&dir, "relative");
    s.mixdown = Mixdown::None;
    app.queue_export(s).unwrap();
    // Another project, in another folder, is open when it starts.
    cut(&mut app, &clip(), 1);
    app.run(Command::SaveAs(dir.join("other.splice"))).unwrap();
    common::settle(&mut app);
    while !all_done(&app) {
        app.take_export();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(matches!(states(&app)[0], State::Done(..)), "{:?}", states(&app));
    assert_eq!(frames(&dir.join("relative.mov")), "10");
}

/// The sound of `project` (all of it) as every export delivers it, in 24-bit samples, and what
/// is said about it. (`splice export` is compared with the same in its own tests, the mix that
/// is played in those of `splice-audio`.)
fn sound_of(project: &splice_model::ValidProject, ceiling: Option<f64>) -> (Vec<i32>, Vec<String>) {
    use splice_audio::deliver::{Finishing, program};
    let finishing = Finishing { ceiling, ..Default::default() };
    let files = splice_audio::source::MediaProvider::new(|m| Some(PathBuf::from(&m.src)));
    let never = std::sync::atomic::AtomicBool::new(false);
    let span = (0, splice_testmedia::SOUND_TOOLS_FRAMES);
    let mut d = program(project, span, finishing, std::sync::Arc::new(files), &never, || ()).unwrap();
    let mut out = vec![0f32; span.1 as usize * 1920 * 2];
    d.source.read(0, &mut out).unwrap();
    let whole = out.iter().map(|x| (f64::from(x.clamp(-1.0, 1.0)) * 8_388_607.0).round() as i32);
    (whole.collect(), d.handed.warnings())
}

/// The dialog's export and queued ones write the same sound for the same project and settings,
/// with every sound tool in use; a job keeps the sound settings it was queued with, whatever is
/// changed after; and its row says when its file clips.
#[test]
fn a_job_sounds_as_its_project_did_when_it_was_queued() {
    let _serial = serial();
    let dir = common::scratch("queue-sound");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let file = dir.join("tools.splice.json");
    std::fs::write(&file, splice_testmedia::sound_tools(&dir)).unwrap();
    app.run(Command::Open(file)).unwrap();
    common::settle(&mut app);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let queued = h.state().doc.project().clone();
    // From the dialog, its true-peak ceiling on as always; two more wait behind it.
    open_export(&mut h);
    let mut s = settings(&dir, "dialog");
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s.clone()), None));
    click(&mut h, "Export");
    click(&mut h, "Keep editing");
    s.path = dir.join("limited.mov");
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s.clone()), None));
    click(&mut h, "Add to queue");
    s.path = dir.join("open.mov");
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s), None));
    steps(&mut h, 2);
    h.get_by_role_and_label(Role::CheckBox, "True-peak ceiling").click();
    click(&mut h, "Add to queue");
    assert_eq!(states(h.state()), [State::Running, State::Waiting, State::Waiting]);
    // Then the clip, a track, its mix and the master are all changed.
    let quiet = |json: serde_json::Value| Some(Box::new(serde_json::from_value(json).unwrap()));
    for edit in [
        Command::SoundFx(FxTarget::Clip("a-sound".into()), None),
        Command::SoundFx(FxTarget::Track(2), quiet(serde_json::json!({"boost": 3}))),
        Command::SoundFx(FxTarget::Master, None),
        Command::TrackMute(1, true),
    ] {
        h.state_mut().run(edit).unwrap();
    }
    let changed = h.state().doc.project().clone();
    assert_eq!(states(h.state())[1..], [State::Waiting, State::Waiting], "changed before they started");
    h.state_mut().queue_export(settings(&dir, "changed")).unwrap();
    exported(&mut h, "the queue", |_| ());
    let mut sounds = Vec::new();
    for (job, name, project, ceiling) in [
        (0, "dialog", &queued, Some(-1.0)),
        (1, "limited", &queued, Some(-1.0)),
        (2, "open", &queued, None),
        (3, "changed", &changed, Some(-1.0)),
    ] {
        let (want, said) = sound_of(project, ceiling);
        assert_eq!(warnings(h.state(), job), said, "{name}");
        assert_eq!(said.iter().any(|w| w.contains("The sound clips in the file")), ceiling.is_none(), "{said:?}");
        assert!(splice_testmedia::samples_24(&dir.join(name).with_extension("mov")) == want, "{name}: other samples");
        sounds.push(want);
    }
    assert!(sounds[0] != sounds[2] && sounds[0] != sounds[3], "the ceiling and the changes are heard");
    steps(&mut h, 2);
    h.get_by_label_contains("The sound clips in the file: it goes up to");
    shoot(&mut h, "queue-12-clips");
}

/// A file that appears at a new name while the job runs stays: the finished export and its
/// captions go beside it, and the queue says so.
#[test]
fn a_file_that_appears_while_a_job_runs_is_not_replaced() {
    let _serial = serial();
    let dir = common::scratch("queue-appears");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &clip(), 8);
    app.run(Command::AddCaption).unwrap();
    // The window first: building it is slow on a busy computer, and the jobs are short.
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h, 2);
    let mut s = settings(&dir, "cut");
    s.caption_files = vec![CaptionFile::Srt];
    h.state_mut().queue_export(s.clone()).unwrap();
    s.path = dir.join("later.mov");
    h.state_mut().queue_export(s).unwrap();
    let others: &[u8] = b"someone else's file";
    // First the movie's name is taken, then only the captions'.
    rendering(&mut h);
    std::fs::write(dir.join("cut.mov"), others).unwrap();
    step_until(&mut h, "the first export", |a| a.queue.unfinished() == 1);
    rendering(&mut h);
    std::fs::write(dir.join("later.srt"), others).unwrap();
    exported(&mut h, "the queue", |_| ());
    for (job, taken, beside) in [(0, "cut.mov", "cut 2.mov"), (1, "later.srt", "later 2.srt")] {
        assert!(std::fs::read(dir.join(taken)).unwrap() == others, "{taken} is untouched");
        let said = warnings(h.state(), job);
        assert!(said.iter().any(|w| w.contains(taken) && w.contains(beside)), "{said:?}");
    }
    assert_eq!(frames(&dir.join("cut 2.mov")), "96", "the finished export is kept");
    assert_eq!(frames(&dir.join("later.mov")), "96");
    for captions in ["cut 2.srt", "later 2.srt"] {
        assert!(std::fs::read_to_string(dir.join(captions)).unwrap().starts_with("1\n00:00:"), "{captions}");
    }
    assert!(!dir.join("cut.srt").exists(), "the captions carry the movie's name");
    assert_eq!(h.state().queue.jobs[0].settings.path, dir.join("cut 2.mov"), "the queue shows that file");
    steps(&mut h, 2);
    h.get_by_label_contains("cut.mov was already there when this export finished");
    shoot(&mut h, "queue-08-beside");
}

/// Replacing was agreed to, but the project comes to read that very file meanwhile: it stays.
#[test]
fn a_file_to_be_replaced_stays_once_the_open_project_reads_it() {
    let _serial = serial();
    let dir = common::scratch("queue-replace-read");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &clip(), 8);
    // The window first: building it is slow on a busy computer, and the jobs are short.
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h, 2);
    let footage = std::fs::read(clip()).unwrap();
    for name in ["old", "read", "early"] {
        let mut s = settings(&dir, name);
        std::fs::write(&s.path, &footage).unwrap();
        s.replace = Some(Leave::of(&s.path));
        h.state_mut().queue_export(s).unwrap();
    }
    step_until(&mut h, "the first export", |a| a.queue.unfinished() == 2);
    rendering(&mut h);
    h.state_mut().run(Command::Import(vec![dir.join("read.mov")])).unwrap();
    common::wait_probes(h.state_mut());
    common::media_id(h.state(), &dir.join("read.mov"));
    // The job looks the files up, not the interface thread (a share may take long to answer).
    let looked = splice_app::document::resolved_on_this_thread();
    h.state_mut().take_export();
    assert_eq!(splice_app::document::resolved_on_this_thread(), looked);
    // Taken out again: it still stays (the import can be redone, and a job waiting may read it).
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert!(h.state().export.is_some(), "all while it ran");
    // Read early in an export, by a project that is closed again for one that reads another.
    step_until(&mut h, "the second export", |a| a.queue.unfinished() == 1);
    rendering(&mut h);
    h.state_mut().run(Command::Import(vec![dir.join("early.mov")])).unwrap();
    common::wait_probes(h.state_mut());
    common::media_id(h.state(), &dir.join("early.mov"));
    h.state_mut().take_export();
    let rate = FrameRate::new(25, 1).unwrap();
    h.state_mut().run(Command::NewProject { name: "Another".into(), width: 320, height: 240, rate }).unwrap();
    h.state_mut().run(Command::Import(vec![dir.join("old.mov")])).unwrap();
    common::wait_probes(h.state_mut());
    common::media_id(h.state(), &dir.join("old.mov"));
    h.state_mut().take_export();
    assert!(h.state().export.is_some(), "all while it ran");
    exported(&mut h, "the queue", |_| ());
    assert_eq!(frames(&dir.join("old.mov")), "96", "replaced, as agreed");
    assert!(warnings(h.state(), 0).is_empty());
    for (name, beside) in [("read.mov", "read 2.mov"), ("early.mov", "early 2.mov")] {
        assert!(std::fs::read(dir.join(name)).unwrap() == footage, "a project read {name}");
        assert_eq!(frames(&dir.join(beside)), "96");
    }
}

/// Captions that cannot be written leave a finished movie finished: the dialog, the queue row and
/// the status bar say where the movie is, which caption files are missing and why.
#[cfg(unix)]
#[test]
fn a_finished_movie_whose_captions_fail_is_finished() {
    let _serial = serial();
    let dir = common::scratch("queue-no-captions");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &clip(), 1);
    app.run(Command::AddCaption).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    // A name with just room for the movie's temporary one, not for the captions' (longer by 4).
    let name = "n".repeat(222 - std::process::id().to_string().len());
    let mut s = settings(&dir, &name);
    s.caption_files = vec![CaptionFile::Srt, CaptionFile::Vtt];
    let files = |n: &str| ["mov", "srt", "vtt"].map(|e| dir.join(format!("{n}.{e}")));
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s.clone()), None));
    click(&mut h, "Export");
    exported(&mut h, "the export", |_| ());
    for from_the_dialog in [true, false] {
        let (job, name) = if from_the_dialog { (0, name.clone()) } else { (1, format!("m{}", &name[1..])) };
        if !from_the_dialog {
            click(&mut h, "Close");
            s.path = files(&name)[0].clone();
            // None asked for: SubRip is written all the same, and said to be, when it is.
            s.caption_files.clear();
            h.state_mut().queue_export(s.clone()).unwrap();
            exported(&mut h, "the queue", |_| ());
        }
        let [movie, srt, vtt] = files(&name);
        assert_eq!(frames(&movie), "12");
        assert!(!srt.exists() && !vtt.exists());
        let mut missing =
            [&srt, &vtt].map(|p| format!("The caption file could not be written: {}: File name", p.display())).to_vec();
        missing.truncate(if from_the_dialog { 2 } else { 1 });
        let said = warnings(h.state(), job);
        let alone = "The captions can be exported on their own: Export SRT… in the Captions panel.";
        assert!(
            said.len() == missing.len() + 1 && said.iter().zip(&missing).all(|(a, b)| a.starts_with(b)),
            "{said:?}"
        );
        assert_eq!(said.last().unwrap(), alone);
        steps(&mut h, 2);
        if from_the_dialog {
            h.get_by_label("Export finished");
            h.get_by_label_contains(&format!("Wrote {} (12 frames", movie.display()));
        } else {
            h.state_mut().show_tab(Tab::Queue);
            steps(&mut h, 2);
        }
        for what in missing.iter().map(String::as_str).chain([alone]) {
            assert!(h.get_all_by_label_contains(what).count() >= 1);
        }
        shoot(&mut h, if from_the_dialog { "queue-13-no-captions" } else { "queue-14-no-captions-row" });
        stays_in_the_status_bar(
            &mut h,
            &format!("Exported, without its captions: {}. {}", movie.display(), missing[0]),
        );
        assert!(missing.iter().all(|m| h.state().status.as_ref().unwrap().text.contains(m)));
    }
}

/// Leave to replace a file is for that file: another put in its place while the job waits, while
/// it runs, or between a cancel and Retry stays, and so does its caption file.
#[test]
fn leave_to_replace_a_file_is_not_leave_for_the_next_one_there() {
    let _serial = serial();
    let dir = common::scratch("queue-leave");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &clip(), 8);
    app.run(Command::AddCaption).unwrap();
    // The window first: building it is slow on a busy computer, and the jobs are short.
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h, 2);
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
    let read = |name: &str| std::fs::read(dir.join(name)).unwrap();
    // Another file, moved to the name.
    let swap = |name: &str| {
        write("incoming", "another file");
        std::fs::rename(dir.join("incoming"), dir.join(name)).unwrap();
    };
    for name in ["cancelled", "running", "titles", "waiting", "subtitles"] {
        write(&format!("{name}.mov"), "old");
        write(&format!("{name}.srt"), "old");
        let mut s = settings(&dir, name);
        s.caption_files = vec![CaptionFile::Srt];
        s.replace = Some(Leave::of(&s.path));
        s.caption_replace = vec![Leave::of(&dir.join(name).with_extension("srt"))];
        h.state_mut().queue_export(s).unwrap();
    }
    swap("waiting.mov");
    swap("subtitles.srt");
    let job = |a: &SpliceApp, i: usize| a.queue.jobs[i].state.clone();
    rendering(&mut h);
    h.state().export.as_ref().unwrap().cancel();
    for (i, taken) in [(1, "running.mov"), (2, "titles.srt")] {
        step_until(&mut h, "the next export", |a| job(a, i) == State::Running);
        rendering(&mut h);
        swap(taken);
    }
    exported(&mut h, "the queue", |_| ());
    // While running: the finished one goes beside it.
    assert!(read("running.mov") == b"another file" && read("running.srt") == b"old");
    assert_eq!(frames(&dir.join("running 2.mov")), "96");
    assert!(read("running 2.srt").starts_with(b"1\n00:00:"));
    assert_eq!(frames(&dir.join("titles.mov")), "96", "the movie was the one agreed on");
    assert!(read("titles.srt") == b"another file" && read("titles 2.srt").starts_with(b"1\n00:00:"));
    // While waiting: it stops and asks.
    for (i, taken) in [(3, "waiting.mov"), (4, "subtitles.srt")] {
        let (why, offered) = failed(h.state(), i);
        assert!(why.contains("already exists") && offered.len() == 1, "{taken}: {why}");
        assert_eq!(read(taken), b"another file");
    }
    // Between a cancel and Retry: asked again.
    assert_eq!(job(h.state(), 0), State::Cancelled);
    swap("cancelled.mov");
    while h.state().queue.jobs.len() > 1 {
        h.state_mut().queue.jobs.pop();
    }
    click(&mut h, "Retry");
    exported(&mut h, "the retry", |_| ());
    assert!(failed(h.state(), 0).0.contains("already exists"));
    assert_eq!(read("cancelled.mov"), b"another file", "Retry is not leave to replace it");
    // Changed once more since that question: asked once more, then replaced.
    swap("cancelled.mov");
    write("cancelled.mov", "written since");
    click(&mut h, "Replace and retry");
    exported(&mut h, "the retry", |_| ());
    assert_eq!(read("cancelled.mov"), b"written since");
    click(&mut h, "Replace and retry");
    exported(&mut h, "the retry", |_| ());
    assert!(matches!(job(h.state(), 0), State::Done(..)), "{:?}", states(h.state()));
    assert_eq!(frames(&dir.join("cancelled.mov")), "96");
    assert!(read("cancelled.srt").starts_with(b"1\n00:00:"), "its captions were agreed on from the start");
}

#[test]
fn a_job_is_cancelled_retried_and_removed_from_the_panel() {
    let _serial = serial();
    let dir = common::scratch("queue-cancel");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &clip(), 8);
    // The window first: building it is slow on a busy computer, and the jobs are short.
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h, 2);
    h.state_mut().queue_export(settings(&dir, "a")).unwrap();
    h.state_mut().queue_export(settings(&dir, "b")).unwrap();
    steps(&mut h, 2);
    // The waiting one goes; the running one stops and leaves nothing.
    click(&mut h, "Remove");
    assert_eq!(h.state().queue.jobs.len(), 1);
    click(&mut h, "Cancel export");
    exported(&mut h, "the cancelled job", |_| ());
    assert_eq!(states(h.state()), [State::Cancelled]);
    stays_in_the_status_bar(&mut h, "Export: ");
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("partial") || n == "a.mov")
        .collect();
    assert!(left.is_empty(), "{left:?}");
    click(&mut h, "Retry");
    exported(&mut h, "the retry", |_| ());
    assert!(matches!(states(h.state())[0], State::Done(..)));
    assert_eq!(frames(&dir.join("a.mov")), "96");
}

#[test]
fn quitting_says_which_exports_it_drops() {
    let _serial = serial();
    let dir = common::scratch("queue-quit");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &long(), 1);
    app.doc.save(Some(&dir.join("p.splice"))).unwrap();
    app.queue_export(settings(&dir, "a")).unwrap();
    app.queue_export(settings(&dir, "b")).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let holds_the_clipboard = system_clipboard(&mut h);
    steps(&mut h, 2);
    h.state_mut().request_quit();
    steps(&mut h, 3);
    assert!(!h.state().close_now && !h.state().allow_close, "it asks first");
    h.get_by_label_contains("one is running and one is waiting");
    shoot(&mut h, "queue-04-quit");
    click(&mut h, "Keep working");
    assert!(h.state().dialog.is_none() && h.state().queue.unfinished() == 2, "both go on");
    // Through the unsaved-changes question too, and "Don't save" is forgotten on staying.
    h.state_mut().run(Command::AddTrack(splice_model::schema::TrackKind::Video)).unwrap();
    h.state_mut().request_quit();
    click(&mut h, "Don't save");
    assert!(matches!(h.state().dialog, Some(Dialog::QueueQuit)));
    click(&mut h, "Keep working");
    assert!(!h.state().discard_on_exit, "the unsaved work is protected again");
    assert!(holds_the_clipboard(), "copy and paste go on");
    h.state_mut().request_quit();
    click(&mut h, "Don't save");
    drop_them(&mut h);
    assert!(h.state().allow_close, "it closes");
    assert!(!holds_the_clipboard(), "what was copied is handed to the desktop");
    assert!(h.state().export.is_none() && h.state().queue.waiting() == 0);
    assert!(!dir.join("a.mov").exists() && !dir.join("b.mov").exists());
}

/// "Quit and drop them" appears under the pointer that pressed "Don't save": it needs a click of
/// its own.
#[test]
fn a_double_click_on_dont_save_does_not_drop_the_exports() {
    let _serial = serial();
    let dir = common::scratch("queue-double-click");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &long(), 1);
    app.queue_export(settings(&dir, "a")).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h, 2);
    h.state_mut().request_quit();
    steps(&mut h, 3);
    let dont_save = h.get_by_role_and_label(Role::Button, "Don't save").rect().center();
    press_at(&mut h, dont_save);
    assert!(matches!(h.state().dialog, Some(Dialog::QueueQuit)), "the second question");
    // A new modal is laid out unseen on its first frame, then the second press can reach it.
    steps(&mut h, 2);
    let quit = h.get_by_role_and_label(Role::Button, "Quit and drop them").rect();
    // However many times it is pressed at once.
    for _ in 0..3 {
        press_at(&mut h, quit.center());
    }
    assert!(!h.state().allow_close && h.state().queue.unfinished() == 1, "nothing dropped");
    h.get_by_label("Quit and drop them");
    shoot(&mut h, "queue-09-second-question");
    drop_them(&mut h);
    assert!(h.state().allow_close, "a click of its own does");
}

/// The Export dialog's fields take what another program copied: the file's name and the numbers.
#[test]
fn the_export_dialogs_fields_take_a_paste() {
    let _serial = serial();
    let dir = common::scratch("queue-paste");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &clip(), 1);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let clips = h.state().doc.project().clips.len();
    let _held = system_clipboard(&mut h);
    let mut s = settings(&dir, "cut");
    s.preset = "h264".into();
    s.quality = VideoRate::Bits(16_000_000);
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s.clone()), None));
    steps(&mut h, 2);
    let pasted = dir.join("from elsewhere.mp4").display().to_string();
    for (role, shows, text) in
        [(Role::TextInput, s.path.display().to_string(), pasted.as_str()), (Role::SpinButton, "16".into(), "24")]
    {
        h.ctx.copy_text(text.into());
        h.get_all_by_role(role).find(|n| n.value().is_some_and(|v| v.starts_with(&shows))).expect("the field").click();
        steps(&mut h, 2);
        press(&mut h, Modifiers::COMMAND, egui::Key::A);
        press(&mut h, Modifiers::COMMAND, egui::Key::V);
        press(&mut h, Modifiers::NONE, egui::Key::Tab);
        steps(&mut h, 2);
    }
    let s = dialog(&h);
    assert_eq!(s.path.display().to_string(), pasted);
    assert_eq!(s.quality, VideoRate::Bits(24_000_000));
    assert_eq!(h.state().doc.project().clips.len(), clips, "nothing on the timeline");
    shoot(&mut h, "queue-15-pasted");
}

#[test]
fn the_dialog_offers_presets_quality_and_a_size_and_remembers_them() {
    let _serial = serial();
    let dir = common::scratch("queue-dialog");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.prefs.ffmpeg = users_ffmpeg();
    cut(&mut app, &clip(), 8);
    // Six frames of it are exported.
    app.focus = splice_app::app::Focus::Program;
    let rate = FrameRate::new(24000, 1001).unwrap();
    for (frame, mark) in [(24, Action::MarkIn), (29, Action::MarkOut)] {
        app.run(Command::Seek(rate.frames(frame))).unwrap();
        app.run(Command::Action(mark)).unwrap();
    }
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    open_export(&mut h);
    let preset = |h: &Harness<'_, SpliceApp>| h.get_by_role_and_label(Role::ComboBox, "Preset").value();
    steps(&mut h, 2);
    assert_eq!(preset(&h).as_deref(), Some("ProRes master"), "what was always the default");
    h.get_by_role_and_label(Role::ComboBox, "Preset").click();
    steps(&mut h, 2);
    h.get_by_label("YouTube and Vimeo, 1080p").click();
    steps(&mut h, 2);
    assert_eq!(preset(&h).as_deref(), Some("YouTube and Vimeo, 1080p"));
    // The list opens again (once with the encoder named beside it).
    let ctx = h.ctx.clone();
    step_until(&mut h, "the encoder check", |a| {
        splice_app::encoders::state("h264", a.prefs.ffmpeg.as_deref(), &ctx).is_some()
    });
    steps(&mut h, 2);
    h.get_by_role_and_label(Role::ComboBox, "Preset").click();
    steps(&mut h, 4);
    shoot(&mut h, "queue-06-presets-again");
    h.get_by_label("Review copy (small, up to 720p)");
    h.get_by_label("YouTube and Vimeo, 4K").click();
    steps(&mut h, 2);
    assert_eq!(dialog(&h).size, Some((3840, 2160)));
    h.get_by_role_and_label(Role::ComboBox, "Preset").click();
    steps(&mut h, 2);
    h.get_by_label("YouTube and Vimeo, 1080p").click();
    steps(&mut h, 2);
    let s = dialog(&h);
    assert_eq!((s.preset.as_str(), s.size), ("h264", Some((1920, 1080))));
    assert_eq!((s.quality, s.sound_rate), (VideoRate::Bits(16_000_000), 320_000));
    assert_eq!(s.path.extension().unwrap(), "mp4");
    // 4.004 s at 16.32 Mb/s.
    h.get_by_label("About 8 MB for 4 s");
    // The encoder is named, or how to get one is said, once it has been checked.
    let ctx = h.ctx.clone();
    step_until(&mut h, "the encoder check", |a| {
        splice_app::encoders::state("h264", a.prefs.ffmpeg.as_deref(), &ctx).is_some()
    });
    steps(&mut h, 2);
    let found = splice_app::encoders::find("h264", users_ffmpeg().as_deref());
    match &found {
        Ok(f) => {
            let tail = f.what[1..].to_string();
            h.get_by_label_contains(&tail);
        }
        Err(_) => {
            h.get_by_label_contains("install FFmpeg");
        }
    }
    shoot(&mut h, "queue-05-dialog");
    // A quality has no size beforehand, and the preset is no longer that one.
    h.get_by_role_and_label(Role::RadioButton, "Small file").click();
    steps(&mut h, 2);
    assert_eq!(dialog(&h).quality, VideoRate::Small);
    h.get_by_label_contains("Depends on the picture");
    assert_eq!(preset(&h).as_deref(), Some("Custom"));
    // Browse…: another folder and name, the format's extension added, the rest as it was.
    let folder = dir.join("deliveries");
    std::fs::create_dir_all(&folder).unwrap();
    click(&mut h, "Browse…");
    browse_to(&mut h, &folder);
    match &mut h.state_mut().dialog {
        Some(Dialog::File(b)) => {
            assert_eq!(b.name, "Delivery.mp4", "the file's own name is offered");
            b.name = "review v1.2".into();
        }
        _ => panic!("the file browser is open"),
    }
    click(&mut h, "Choose");
    let s = dialog(&h);
    assert_eq!(s.path.file_name().unwrap(), "review v1.2.mp4");
    assert_eq!((s.quality, s.size), (VideoRate::Small, Some((1920, 1080))), "nothing else changed");
    if found.is_err() {
        return;
    }
    h.get_by_role_and_label(Role::RadioButton, "In to Out").click();
    steps(&mut h, 2);
    click(&mut h, "Export");
    assert!(matches!(h.state().dialog, Some(Dialog::ExportRunning)));
    // Its progress need not cover the work.
    click(&mut h, "Keep editing");
    assert!(h.state().dialog.is_none());
    exported(&mut h, "the export", |_| ());
    let now = states(h.state());
    assert!(matches!(&now[0], State::Done(text, _) if text.contains("1920×1080")), "{now:?}");
    assert!(h.state().dialog.is_none(), "nothing pops up over the work");
    assert_eq!(frames(&folder.join("review v1.2.mp4")), "6", "from In to Out");
    // Next time, and after a restart, the folder and the format are the last ones used.
    open_export(&mut h);
    let s = dialog(&h);
    assert_eq!((s.preset.as_str(), s.quality, s.sound_rate), ("h264", VideoRate::Small, 320_000));
    assert!(splice_app::guard::same_file(s.path.parent().unwrap(), &folder), "{}", s.path.display());
    let again = common::app(&dir);
    assert_eq!(again.prefs.last_export, h.state().prefs.last_export);
}

/// The Export dialog's lists, top to bottom (the panels under it have lists of their own).
fn export_lists(h: &Harness<'_, SpliceApp>, count: usize) -> Vec<Pos2> {
    let all: Vec<Pos2> = h.get_all_by_role(Role::ComboBox).map(|c| c.rect().center()).collect();
    all[all.len() - count..].to_vec()
}

/// Every list of the Export dialog opens on top of it, each time the dialog is opened: a click
/// where an entry is drawn picks it (it goes to whatever is on top there).
#[test]
fn the_export_dialogs_lists_are_on_top_of_it_every_time() {
    let _serial = serial();
    let dir = common::scratch("queue-lists");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.prefs.ffmpeg = users_ffmpeg();
    cut(&mut app, &clip(), 1);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let ctx = h.ctx.clone();
    // Its line in the dialog, once known, moves what is under it.
    step_until(&mut h, "the encoder check", |a| {
        splice_app::encoders::state("h264", a.prefs.ffmpeg.as_deref(), &ctx).is_some()
    });
    // A press and its release in one frame, and a frame each: egui orders the two differently.
    let tap = |h: &mut Harness<'_, SpliceApp>, at: Pos2, within_a_frame: bool| {
        if within_a_frame {
            h.event(Event::PointerMoved(at));
            h.step();
            for pressed in [true, false] {
                let button = PointerButton::Primary;
                h.input_mut().events.push(Event::PointerButton {
                    pos: at,
                    button,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
            }
        } else {
            press_at(h, at);
        }
        steps(h, 3);
    };
    for (opened, within_a_frame) in [(1, false), (2, false), (3, true), (4, true)] {
        open_export(&mut h);
        let before = dialog(&h);
        assert_eq!((before.preset.as_str(), before.rate), ("prores_hq", None), "the dialog starts afresh");
        // The preset brings the sound's bit rate, a list more.
        for (list, of, entry) in [
            (0, 5, "YouTube and Vimeo, 1080p"),
            (2, 6, "192 kb/s"),
            (3, 6, "25"),
            (4, 6, "Rec. 709 (full range)"),
            (5, 6, "Mono"),
            (1, 6, "ProRes 422 LT (.mov)"),
        ] {
            let at = export_lists(&h, of)[list];
            tap(&mut h, at, within_a_frame);
            let entry_at = h.get_all_by_label(entry).last().unwrap().rect().center();
            if opened == 4 && (list == 0 || list == 4) {
                shoot(&mut h, &format!("queue-11-list-{list}"));
            }
            tap(&mut h, entry_at, within_a_frame);
            assert!(!egui::Popup::is_any_open(&h.ctx), "time {opened}: the click on {entry} closed its list");
        }
        let s = dialog(&h);
        assert_eq!(
            (s.preset.as_str(), s.size, s.sound_rate),
            ("prores_lt", Some((1920, 1080)), 192_000),
            "time {opened}"
        );
        assert_eq!(
            (s.rate, s.colour, s.mixdown),
            (FrameRate::new(25, 1), Colour::Rec709Full, Mixdown::Mono),
            "time {opened}"
        );
        click(&mut h, "Cancel");
        assert!(h.state().dialog.is_none());
    }
}

/// With no encoder, the dialog refuses and stays open; nothing starts only to fail.
#[test]
fn an_export_with_no_encoder_is_refused_in_the_dialog() {
    let _serial = serial();
    let dir = common::scratch("queue-no-encoder");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &clip(), 1);
    // Named, and not there: the one on PATH is not used instead.
    app.prefs.ffmpeg = Some(dir.join("no-such-ffmpeg"));
    if splice_app::encoders::find("h264", app.prefs.ffmpeg.as_deref()).is_ok() {
        println!("skipped: this computer has its own H.264 encoder");
        return;
    }
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    open_export(&mut h);
    let mut s = dialog(&h);
    s.preset = "h264".into();
    s.with_extension();
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s), None));
    let ctx = h.ctx.clone();
    step_until(&mut h, "the encoder check", |a| {
        splice_app::encoders::state("h264", a.prefs.ffmpeg.as_deref(), &ctx).is_some()
    });
    for button in ["Export", "Add to queue"] {
        click(&mut h, button);
        assert!(h.state().queue.jobs.is_empty(), "{button} started nothing");
        assert_eq!(dialog(&h).preset, "h264", "the dialog stays, as it was");
        h.get_by_label_contains("No encoder here can write this format");
    }
    shoot(&mut h, "queue-07-no-encoder");
}

/// The user's FFmpeg goes, comes back and changes while Splice is open: the next export, retry
/// and dialog know.
#[cfg(unix)]
#[test]
fn an_ffmpeg_that_went_or_changed_is_noticed() {
    use splice_app::encoders::{find, known_missing, state};
    let _serial = serial();
    let dir = common::scratch("queue-ffmpeg-gone");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let real = splice_testmedia::ffmpeg_program();
    let program = dir.join("ffmpeg");
    let works = format!("exec '{real}' \"$@\"");
    splice_testmedia::script(&program, &works);
    app.prefs.ffmpeg = Some(program.clone());
    if !find("h264", Some(&program)).is_ok_and(|f| f.external.is_some()) {
        println!("skipped: this computer has its own H.264 encoder, or its FFmpeg has none");
        return;
    }
    cut(&mut app, &clip(), 1);
    let mut s = settings(&dir, "a");
    s.preset = "h264".into();
    s.with_extension();
    app.queue_export(s).unwrap();
    // Gone when the export starts: said as such, before any picture is rendered.
    std::fs::remove_file(&program).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    h.state_mut().show_tab(Tab::Queue);
    exported(&mut h, "the export", |_| ());
    let (why, _) = failed(h.state(), 0);
    assert!(why.contains("No H.264 encoder was found"), "{why}");
    // Back: a retry finds it.
    splice_testmedia::script(&program, &works);
    click(&mut h, "Retry");
    exported(&mut h, "the retry", |_| ());
    assert!(matches!(states(h.state())[0], State::Done(..)), "{:?}", states(h.state()));
    // Another program under that name: the dialog, opened again, says it has no encoder.
    splice_testmedia::script(&program, "echo another program, with no encoder in it at all");
    open_export(&mut h);
    let ctx = h.ctx.clone();
    let mut now = None;
    step_until(&mut h, "the encoder check", |a| {
        now = state("h264", a.prefs.ffmpeg.as_deref(), &ctx);
        now.is_some()
    });
    assert!(matches!(now, Some(Err(_))) && known_missing("h264", Some(&program)), "{now:?}");
}

/// A program that stops reading: the queue says that nothing has moved, and cancelling works.
#[cfg(unix)]
#[test]
fn a_job_whose_encoder_stops_answering_says_so() {
    let _serial = serial();
    let dir = common::scratch("queue-stall");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let real = splice_testmedia::ffmpeg_program();
    let program = dir.join("ffmpeg");
    let body = format!("case \"$*\" in *encoder=*) exec '{real}' \"$@\";; esac; exec sleep 600");
    splice_testmedia::script(&program, &body);
    app.prefs.ffmpeg = Some(program.clone());
    if !splice_app::encoders::find("h264", Some(&program)).is_ok_and(|f| f.external.is_some()) {
        println!("skipped: this computer has its own H.264 encoder, or its FFmpeg has none");
        return;
    }
    cut(&mut app, &clip(), 1);
    let mut s = settings(&dir, "a");
    s.preset = "h264".into();
    // A picture larger than the pipe to it holds.
    s.size = Some((640, 360));
    s.with_extension();
    app.queue_export(s).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    h.state_mut().show_tab(Tab::Queue);
    step_until(&mut h, "a second without a frame", |a| {
        a.export.as_ref().is_some_and(|j| j.stalled(Duration::from_secs(1)).is_some())
    });
    steps(&mut h, 2);
    assert!(h.query_by_label_contains("No new frame for").is_none(), "not so long yet");
    h.state_mut().queue.stall = Duration::from_secs(1);
    steps(&mut h, 2);
    h.get_by_label_contains("No new frame for");
    shoot(&mut h, "queue-10-stalled");
    click(&mut h, "Cancel export");
    exported(&mut h, "the cancelled job", |_| ());
    assert_eq!(states(h.state()), [State::Cancelled]);
}

/// An export that goes on is never said to have stopped.
#[test]
fn a_job_that_moves_is_not_called_stalled() {
    let _serial = serial();
    let dir = common::scratch("queue-healthy");
    let Some((mut app, _rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &clip(), 16);
    app.queue_export(settings(&dir, "a")).unwrap();
    app.take_export();
    let (mut first, mut last, mut looked) = (None, 0, 0);
    while app.export.is_some() {
        let job = app.export.as_ref().unwrap();
        let done = job.progress().0;
        if done > last {
            last = done;
            // Just after a new frame, whatever the machine's speed: it cannot have stood still
            // since the first one.
            let since_first = first.get_or_insert_with(Instant::now).elapsed();
            if since_first > Duration::from_millis(200) {
                looked += 1;
                assert!(job.stalled(since_first).is_none(), "frame {done} is new");
            }
        }
        app.take_export();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(matches!(states(&app)[0], State::Done(..)) && looked > 0, "{looked} looks: {:?}", states(&app));
}

/// The bit rate and quality chosen reach the file, through whichever encoder is here.
#[test]
fn the_rates_chosen_reach_the_file() {
    let _serial = serial();
    let dir = common::scratch("queue-rates");
    let Some((mut app, _rs)) = gpu_app(&dir) else { return };
    app.prefs.ffmpeg = users_ffmpeg();
    if let Err(why) = splice_app::encoders::find("h264", app.prefs.ffmpeg.as_deref()) {
        println!("skipped: {why}");
        return;
    }
    cut(&mut app, &source(640, 360, 24), 1);
    let mut export = |name: &str, quality: VideoRate, mixdown: Mixdown, sound_rate: u32| -> PathBuf {
        let mut s = ExportSettings::new(name, &dir);
        s.preset = "h264".into();
        s.with_extension();
        s.size = Some((640, 360));
        (s.quality, s.mixdown, s.sound_rate) = (quality, mixdown, sound_rate);
        let out = s.path.clone();
        app.queue_export(s).unwrap();
        while !all_done(&app) {
            app.take_export();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(app.queue.jobs.last().unwrap().state, State::Done(..)), "{:?}", states(&app));
        out
    };
    let size = |p: &Path| std::fs::metadata(p).unwrap().len();
    let high = size(&export("high", VideoRate::High, Mixdown::None, 0));
    let small = size(&export("small", VideoRate::Small, Mixdown::None, 0));
    assert!(high * 10 > small * 13, "High is larger than Small file: {high} and {small} bytes");
    let slow = size(&export("slow", VideoRate::Bits(500_000), Mixdown::None, 0));
    let fast = size(&export("fast", VideoRate::Bits(3_000_000), Mixdown::None, 0));
    assert!(fast > slow * 2, "the bit rate is what was asked: {slow} and {fast} bytes");
    let rate = |p: &Path| -> f64 {
        let args = ["-v", "error", "-select_streams", "a", "-show_entries", "stream=bit_rate", "-of", "csv=p=0"];
        let args: Vec<&str> = args.into_iter().chain([p.to_str().unwrap()]).collect();
        splice_testmedia::ffprobe_json(&args).trim().trim_end_matches(',').parse().unwrap()
    };
    let (low, full) = (
        rate(&export("sound-low", VideoRate::Small, Mixdown::Stereo, 128_000)),
        rate(&export("sound-full", VideoRate::Small, Mixdown::Stereo, 320_000)),
    );
    assert!(low < 150_000.0 && full > low * 1.3, "the sound's bit rate is what was asked: {low} and {full}");
}

/// A layout saved before the queue had a panel keeps its arrangement and gains the panel.
#[test]
fn an_older_layout_gains_the_queue_panel() {
    let mut old = splice_app::app::default_layout();
    let at = old.find_tab(&Tab::Queue).unwrap();
    old.remove_tab(at);
    let mixer = old.find_tab(&Tab::Mixer).unwrap();
    old.set_active_tab(mixer).unwrap();
    let dir = common::scratch("queue-layout");
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::write(dir.join("config/layout.ron"), ron::to_string(&old).unwrap()).unwrap();
    let app = common::app(&dir);
    assert!(app.dock.find_tab(&Tab::Queue).is_some());
    let mixer = app.dock.find_tab(&Tab::Mixer).unwrap();
    let kept = format!("{:?}", app.dock[mixer.surface][mixer.node].get_leaf().unwrap().active);
    assert_eq!(kept, format!("{:?}", mixer.tab), "the arrangement is the saved one, not the default");
}

/// The same settings folder in a new run (the ones before it have ended).
fn next_run(dir: &Path) -> (SpliceApp, egui_wgpu::RenderState) {
    gpu_app_started(dir, false).unwrap()
}

fn kept_files(dir: &Path) -> Vec<PathBuf> {
    let all = std::fs::read_dir(dir.join("config").join("queue")).into_iter().flatten().flatten().map(|e| e.path());
    let mut files: Vec<PathBuf> = all.filter(|p| p.extension().is_some_and(|e| e == "job")).collect();
    files.sort();
    files
}

/// Exports that were not finished when Splice stopped are in the queue at the next start, with
/// their project as it was and their choices. They start when they are told to, not before.
#[test]
fn exports_not_finished_are_there_after_a_crash() {
    let _serial = serial();
    let dir = common::scratch("queue-crash");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &long(), 1);
    app.queue_export(settings(&dir, "first")).unwrap();
    cut(&mut app, &clip(), 2);
    let second = ExportSettings { burn_captions: true, sound_rate: 128_000, ..settings(&dir, "second") };
    app.queue_export(second.clone()).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "both are written down", |_| kept_files(&dir).len() == 2);
    // (A crash: nothing of what closing does is done.)
    if let Some(e) = &h.state().export {
        e.cancel();
    }
    std::mem::forget(h.state_mut().export.take());
    drop(h);
    let _ = std::fs::remove_file(dir.join("first.mov"));

    let (app, rs) = next_run(&dir);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    // (They are read beside the interface.)
    step_until(&mut h, "they are read", |a| !a.queue.jobs.is_empty());
    steps(&mut h, 3);
    assert_eq!(states(h.state()), [State::Kept, State::Kept]);
    assert!(h.state().export.is_none(), "nothing starts by itself");
    let was = |s: &ExportSettings| (s.path.clone(), s.preset.clone(), s.burn_captions, s.sound_rate, s.mixdown);
    assert_eq!(was(&h.state().queue.jobs[1].settings), was(&second));
    h.get_by_label("2 exports are left from last time.");
    shoot(&mut h, "queue-10-from-last-time");
    // One is taken off, the other is made: its two clips of twelve frames.
    let remove = h.get_all_by_label("Remove").next().unwrap().rect().center();
    press_at(&mut h, remove);
    steps(&mut h, 2);
    click(&mut h, "Start");
    exported(&mut h, "the kept export", |_| ());
    assert!(matches!(states(h.state())[..], [State::Done(..)]), "{:?}", states(h.state()));
    assert_eq!(frames(&dir.join("second.mov")), "24");
    step_until(&mut h, "nothing is left to keep", |_| kept_files(&dir).is_empty());
}

/// Quitting keeps what is not finished, or drops it, as the user says; a file that cannot be read
/// is put aside, and one of a copy of Splice that is running is left to it.
#[test]
fn quitting_keeps_the_exports_when_asked_to() {
    let _serial = serial();
    let dir = common::scratch("queue-keep");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &long(), 1);
    app.doc.save(Some(&dir.join("p.splice"))).unwrap();
    app.queue_export(settings(&dir, "a")).unwrap();
    app.queue_export(settings(&dir, "b")).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h, 2);
    h.state_mut().request_quit();
    steps(&mut h, 9);
    click(&mut h, "Quit and keep them");
    assert!(h.state().allow_close, "it closes");
    assert!(!dir.join("a.mov").exists());
    drop(h);
    assert_eq!(kept_files(&dir).len(), 2);
    // Nor is a damaged file in the way, nor one that names what Splice does not write.
    let queue = dir.join("config").join("queue");
    let good = std::fs::read_to_string(&kept_files(&dir)[0]).unwrap();
    std::fs::write(queue.join("export-1-9999zz1.job"), &good[..good.len() / 2]).unwrap();
    std::fs::write(queue.join("export-2-9999zz2.job"), good.replacen("prores", "cinepak", 1)).unwrap();
    // One of a copy that runs.
    std::fs::write(queue.join("export-3-9999zz3.job"), &good).unwrap();
    let running = std::fs::File::create(queue.join("live-9999zz3.lock")).unwrap();
    running.lock().unwrap();

    let (app, rs) = next_run(&dir);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "they are read", |a| !a.queue.jobs.is_empty());
    assert_eq!(states(h.state()), [State::Kept, State::Kept]);
    let aside = |n: &str| {
        std::fs::read_dir(&queue).unwrap().flatten().any(|e| {
            let name = e.file_name().into_string().unwrap();
            name.starts_with(n) && name.ends_with(".damaged")
        })
    };
    assert!(aside("export-1-") && aside("export-2-") && queue.join("export-3-9999zz3.job").exists());
    // Left alone, they hold no quit and are there again; started and dropped, they are gone.
    assert!(!h.state_mut().queue_holds_quit());
    click(&mut h, "Start them all");
    steps(&mut h, 2);
    assert_eq!(h.state().queue.unfinished(), 2);
    h.state_mut().request_quit();
    drop_them(&mut h);
    assert!(h.state().allow_close);
    assert_eq!(kept_files(&dir), [queue.join("export-3-9999zz3.job")]);
}

/// An export kept from last time that cannot be made (its drive is away) is not lost: it stays, with
/// the reason, over as many starts as it takes, and is made once it can be. So is one of this
/// session that failed. Quitting asks nothing about either.
#[test]
fn an_export_that_failed_is_kept_until_it_is_made_or_taken_off() {
    let _serial = serial();
    let dir = common::scratch("queue-kept-fails");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let (drive, unplugged) = (dir.join("drive"), dir.join("unplugged"));
    std::fs::create_dir_all(&drive).unwrap();
    // (The first is still being made when Splice quits.)
    cut(&mut app, &long(), 1);
    app.queue_export(settings(&drive, "a")).unwrap();
    cut(&mut app, &clip(), 1);
    app.queue_export(settings(&drive, "b")).unwrap();
    app.doc.save(Some(&dir.join("p.splice"))).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    h.state_mut().request_quit();
    steps(&mut h, 9);
    click(&mut h, "Quit and keep them");
    drop(h);
    assert_eq!(kept_files(&dir).len(), 2);
    std::fs::rename(&drive, &unplugged).unwrap();

    let start = || {
        let (app, rs) = next_run(&dir);
        let mut h = harness(app, Some(rs), [1600.0, 960.0]);
        step_until(&mut h, "they are read", |a| !a.queue.jobs.is_empty());
        steps(&mut h, 2);
        h
    };
    let mut h = start();
    click(&mut h, "Start them all");
    step_until(&mut h, "both are tried", |a| a.queue.unfinished() == 0);
    let why = failed(h.state(), 0).0;
    assert_eq!(
        why,
        format!("The folder {} is not there. If it is on another drive, connect that first.", drive.display())
    );
    // What is over can be cleared, and this is not; and there is nothing to ask when quitting.
    assert!(h.get_by_role_and_label(Role::Button, "Clear finished").accesskit_node().is_disabled());
    assert!(!h.state_mut().queue_holds_quit());
    shoot(&mut h, "queue-12-failed-and-kept");
    let quit = |mut h: Harness<'_, SpliceApp>| {
        h.state_mut().request_quit();
        steps(&mut h, 3);
        assert!(h.state().allow_close, "nothing is asked");
    };
    quit(h);
    assert_eq!(kept_files(&dir).len(), 2);

    // The next start says why; one is taken off, and with the drive back the other is made.
    let mut h = start();
    assert_eq!(states(h.state()), [State::Kept, State::Kept]);
    assert_eq!(h.get_all_by_label(&format!("From last time, not made: {why}")).count(), 2);
    shoot(&mut h, "queue-13-why-it-was-not-made");
    let remove = h.get_all_by_label("Remove").next().unwrap().rect().center();
    press_at(&mut h, remove);
    steps(&mut h, 2);
    std::fs::rename(&unplugged, &drive).unwrap();
    click(&mut h, "Start");
    exported(&mut h, "the export", |_| ());
    assert_eq!(frames(&drive.join("b.mov")), "12");
    step_until(&mut h, "nothing is left to keep", |_| kept_files(&dir).is_empty());

    // One that fails in this session: there is a file at its place by the time it starts.
    let late = settings(&dir, "late");
    std::fs::remove_file(&late.path).ok();
    h.state_mut().run(Command::Open(dir.join("p.splice"))).unwrap();
    h.state_mut().queue_export(late.clone()).unwrap();
    std::fs::write(&late.path, "somebody else's").unwrap();
    step_until(&mut h, "it is refused", |a| a.queue.unfinished() == 0);
    let why = failed(h.state(), 1).0;
    quit(h);
    let mut h = start();
    assert_eq!(states(h.state()), [State::Kept]);
    h.get_by_label(&format!("From last time, not made: {why}"));
    // (Leave to replace that file is asked for again.)
    click(&mut h, "Start");
    step_until(&mut h, "it is refused again", |a| a.queue.unfinished() == 0);
    assert_eq!(std::fs::read(&late.path).unwrap(), b"somebody else's");
    click(&mut h, "Remove failed");
    step_until(&mut h, "nothing is left to keep", |_| kept_files(&dir).is_empty());
    assert!(h.state().queue.jobs.is_empty());
}

/// An export failed, and another one has made its file since: there is nothing left to try again, now
/// or at the next start. One that failed to make another file stays.
#[test]
fn a_failed_export_whose_file_another_one_made_is_over() {
    let _serial = serial();
    let dir = common::scratch("queue-made-by-another");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &clip(), 1);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let (late, other) = (settings(&dir, "late"), settings(&dir, "other"));
    for s in [&late, &other] {
        h.state_mut().queue_export(s.clone()).unwrap();
        std::fs::write(&s.path, "somebody else's").unwrap();
    }
    step_until(&mut h, "both are refused", |a| a.queue.unfinished() == 0);
    step_until(&mut h, "both are kept", |_| kept_files(&dir).len() == 2);
    std::fs::remove_file(&late.path).unwrap();
    h.state_mut().queue_export(late.clone()).unwrap();
    exported(&mut h, "the second try", |_| ());
    assert_eq!(frames(&late.path), "12");
    let left: Vec<_> = h.state().queue.jobs.iter().map(|j| (j.settings.path.clone(), j.state.clone())).collect();
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(matches!(&left[0], (p, State::Failed(..)) if *p == other.path), "{left:?}");
    assert!(matches!(&left[1], (p, State::Done(..)) if *p == late.path), "{left:?}");
    step_until(&mut h, "one is kept", |_| kept_files(&dir).len() == 1);
    h.state_mut().request_quit();
    steps(&mut h, 3);
    drop(h);
    let (app, rs) = next_run(&dir);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "they are read", |a| !a.queue.jobs.is_empty());
    steps(&mut h, 2);
    let left: Vec<_> = h.state().queue.jobs.iter().map(|j| j.settings.path.clone()).collect();
    assert_eq!(left, std::slice::from_ref(&other.path));
    // The same of one left from last time: made by a new export, it is not offered again.
    cut(h.state_mut(), &clip(), 1);
    std::fs::remove_file(&other.path).unwrap();
    h.state_mut().queue_export(other.clone()).unwrap();
    exported(&mut h, "a new export of the other", |_| ());
    assert_eq!(h.state().queue.jobs.len(), 1);
    step_until(&mut h, "nothing is left to keep", |_| kept_files(&dir).is_empty());
}

/// Files that cannot be read are put aside and named, the last three of them; one that a newer
/// Splice wrote is not damaged: it stays as it is, and that is said.
#[test]
fn what_cannot_be_read_is_named_and_a_newer_splices_is_left_to_it() {
    let _serial = serial();
    let dir = common::scratch("queue-unread");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &long(), 1);
    app.doc.save(Some(&dir.join("p.splice"))).unwrap();
    app.queue_export(settings(&dir, "a")).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    h.state_mut().request_quit();
    steps(&mut h, 9);
    click(&mut h, "Quit and keep them");
    drop(h);
    let good = std::fs::read_to_string(&kept_files(&dir)[0]).unwrap();
    std::fs::remove_file(&kept_files(&dir)[0]).unwrap();
    let queue = dir.join("config").join("queue");
    for n in 1..=5 {
        std::fs::write(queue.join(format!("export-{n}-9999zz1.job")), &good[..good.len() / 2]).unwrap();
    }
    // By the version it names, whatever else it says; and by a project it could not read.
    let (head, project) = good.split_once('\n').unwrap();
    let edited = |text: &str, key: &str, v: serde_json::Value| {
        let mut all: serde_json::Value = serde_json::from_str(text).unwrap();
        all[key] = v;
        all.to_string()
    };
    let one = format!("{}\n{project}", edited(head, "version", "99.0.0".into()));
    let two = format!("{head}\n{}", edited(project, "schemaVersion", 99.into()));
    let newer = [queue.join("export-6-9999zz2.job"), queue.join("export-7-9999zz2.job")];
    std::fs::write(&newer[0], &one).unwrap();
    std::fs::write(&newer[1], &two).unwrap();

    let (app, rs) = next_run(&dir);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "it is said", |a| a.status.as_ref().is_some_and(|s| s.text.contains("put aside")));
    assert!(h.state().queue.jobs.is_empty());
    let mut aside: Vec<String> = std::fs::read_dir(&queue)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".damaged"))
        .collect();
    aside.sort();
    assert!(aside.len() == 3 && aside[0].starts_with("export-3-") && aside[2].starts_with("export-5-"), "{aside:?}");
    let said = h.state().status.as_ref().unwrap().text.clone();
    for part in
        ["2 exports from last time were added by a newer Splice: they are left for that one.", &aside[2], "4 more"]
    {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert_eq!([std::fs::read_to_string(&newer[0]).unwrap(), std::fs::read_to_string(&newer[1]).unwrap()], [one, two]);
}

/// A picture format makes a new folder with a file for each frame, says so before and after, and
/// asks nothing about what is there: that stays.
#[test]
fn an_image_sequence_gets_a_folder_of_its_own() {
    let _serial = serial();
    let dir = common::scratch("queue-pictures");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &clip(), 1);
    app.run(Command::AddCaption).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    std::fs::write(dir.join("shot v1.2.png"), "mine").unwrap();
    for (folder, preset) in [("shot v1.2", "png"), ("shot v1.2 2", "png_alpha")] {
        // (As when another format was chosen first. A square frame leaves bars beside the clip.)
        let mut s = ExportSettings { preset: preset.into(), size: Some((160, 160)), ..settings(&dir, "x") };
        s.path = dir.join("shot v1.2.mov");
        s.with_extension();
        assert_eq!(s.path, dir.join("shot v1.2.png"));
        h.state_mut().dialog = Some(Dialog::Export(Box::new(s), None));
        steps(&mut h, 2);
        h.get_by_label("A new folder shot v1.2, with a file for each frame. Rec. 709, no sound.");
        assert!(h.query_by_label("Loudness").is_none(), "pictures have no sound");
        shoot(&mut h, "queue-11-pictures");
        click(&mut h, "Export");
        exported(&mut h, "the pictures", |_| ());
        let made = dir.join(folder);
        let of = |ending: &str| {
            let all = std::fs::read_dir(&made).unwrap().flatten();
            all.filter(|e| e.file_name().to_string_lossy().ends_with(ending)).count()
        };
        assert_eq!((of(".png"), of("")), (12, 12));
        let last = made.join("shot v1.2_000012.png");
        let args = ["-i", last.to_str().unwrap(), "-f", "rawvideo", "-pix_fmt", "rgba", "-"];
        let pixels = splice_testmedia::ffmpeg_output(&args);
        let alpha = |y: usize| pixels[(y * 160 + 80) * 4 + 3];
        assert_eq!((alpha(4), alpha(80)), (if preset == "png" { 255 } else { 0 }, 255), "{preset}");
        // The captions beside it have its name, and it is said when it is not the one asked for.
        let captions = dir.join(format!("{folder}.srt"));
        assert!(captions.is_file(), "{folder}");
        // (Captions that are there would be asked about.)
        std::fs::remove_file(captions).unwrap();
        let job = h.state().queue.jobs.len() - 1;
        let renamed = warnings(h.state(), job).iter().any(|w| w.contains("not replaced: this one is shot v1.2 2."));
        assert_eq!(renamed, folder.ends_with(" 2"), "{:?}", warnings(h.state(), job));
        click(&mut h, "Close");
    }
    assert_eq!(std::fs::read(dir.join("shot v1.2.png")).unwrap(), b"mine");
}

/// Pictures are Rec. 709, whatever was chosen for a video before, and nobody is asked: the row for it
/// is not there. For a video the choice is as it was. What the pictures' report claims, they hold.
#[test]
fn pictures_are_made_after_an_hdr_choice_which_stays_for_video() {
    let _serial = serial();
    let dir = common::scratch("queue-pictures-hdr");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &clip(), 1);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let s = ExportSettings { preset: "prores_hq".into(), colour: Colour::Pq, ..settings(&dir, "shot") };
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s), None));
    steps(&mut h, 2);
    let choose = |h: &mut Harness<'_, SpliceApp>, from: &str, to: &str| {
        let list = h.get_all_by_role(Role::ComboBox).find(|n| n.value().as_deref() == Some(from));
        list.unwrap_or_else(|| panic!("a list that shows {from}")).click();
        steps(h, 3);
        let item = h.get_by_role_and_label(Role::Button, to);
        item.scroll_to_me();
        steps(h, 3);
        h.get_by_role_and_label(Role::Button, to).click();
        steps(h, 3);
    };
    let name = |preset: &str| splice_app::export::label(preset).to_string();
    choose(&mut h, &name("prores_hq"), &name("png"));
    // (The panel under the dialog has one of its own.)
    assert!(!h.get_all_by_role(Role::ComboBox).any(|n| n.value().as_deref() == Some("Rec. 2100 PQ (HDR)")));
    h.get_by_label("A new folder shot, with a file for each frame. Rec. 709, no sound.");
    let as_video = dialog(&h);
    click(&mut h, "Export");
    exported(&mut h, "the pictures", |_| ());
    let Some(State::Done(said, _)) = h.state().queue.jobs.last().map(|j| j.state.clone()) else {
        panic!("made, not {:?}", states(h.state()))
    };
    assert!(!said.contains("Starts at"), "a PNG has no timecode: {said}");
    assert_eq!(std::fs::read_dir(dir.join("shot")).unwrap().count(), 12);

    h.state_mut().dialog = Some(Dialog::Export(Box::new(as_video), None));
    steps(&mut h, 2);
    choose(&mut h, &name("png"), &name("prores_hq"));
    assert_eq!(dialog(&h).colour, Colour::Pq);
    assert!(h.get_all_by_role(Role::ComboBox).any(|n| n.value().as_deref() == Some("Rec. 2100 PQ (HDR)")));
    h.state_mut().dialog = None;

    let mut s = ExportSettings { preset: "dpx".into(), colour: Colour::Hlg, ..settings(&dir, "film") };
    s.with_extension();
    h.state_mut().queue_export(s).unwrap();
    exported(&mut h, "the DPX pictures", |_| ());
    let last = states(h.state()).pop();
    let Some(State::Done(said, _)) = &last else { panic!("made, not {last:?}") };
    assert!(said.contains("Starts at 01:00:00:00."), "{said}");
}
