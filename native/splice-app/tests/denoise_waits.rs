//! Clips whose noise is still to be measured, through scripted sessions with a measurement of the
//! tests' own (it waits for a gate, or comes to grief): what fails, files that come back or are
//! replaced, nested sequences, exports that wait, and controls held meanwhile.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, step_until};
use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, KeyEdit, SelectMode};
use splice_app::denoise_ui::Found;
use splice_app::document::Document;
use splice_app::effects::Handle;
use splice_app::export::{ExportSettings, Mixdown, Span};
use splice_app::keymap::Action;
use splice_app::queue::State;
use splice_engine::EngineError;
use splice_model::denoise::{Denoise, Noise};
use splice_model::edit::Edge;
use splice_model::{FrameRate, MediaId, Project, Time, ValidProject};
use splice_testmedia as tm;

type App<'a> = Harness<'a, SpliceApp>;

/// The measurement waits until this is open.
static OPEN: AtomicBool = AtomicBool::new(true);
/// What was measured: the files' names and the parts, in order.
static TRIED: Mutex<Vec<(String, f64, f64)>> = Mutex::new(Vec::new());
static ONE: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    TRIED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    OPEN.store(true, SeqCst);
    one
}

fn tried() -> Vec<(String, f64, f64)> {
    TRIED.lock().unwrap().clone()
}

fn try_it(path: &Path, (from, to): (Time, Time)) -> usize {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let mut all = TRIED.lock().unwrap();
    all.push((name, from.as_secs_f64(), to.as_secs_f64()));
    all.len()
}

/// The part's length as the brightness' noise, and which try it was; a file called
/// dark has nothing to measure.
fn gated(path: &Path, part: (Time, Time), cancel: &AtomicBool) -> Found {
    let n = try_it(path, part);
    while !OPEN.load(SeqCst) {
        if cancel.load(SeqCst) {
            return Err(EngineError::Cancelled);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let own = json!({"luma": (part.1 - part.0).as_secs_f64(), "lumaGrain": 45.0, "color": 1.0, "try": n, "colorGrain": 40.0, "levels": [1.0, 1.0, 1.0, 1.0, 1.0], "width": 64.0});
    let dark = path.file_name().unwrap().to_string_lossy().starts_with("dark");
    Ok((!dark).then(|| serde_json::from_value::<Noise>(own).unwrap()))
}

/// As [`gated`], but it does not look whether it was stopped.
fn deaf(path: &Path, part: (Time, Time), _: &AtomicBool) -> Found {
    gated(path, part, &AtomicBool::new(false))
}

fn grief(path: &Path, part: (Time, Time), _: &AtomicBool) -> Found {
    try_it(path, part);
    panic!("a planted one: the measuring thread comes to grief");
}

fn film(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    let picture = "testsrc2=s=64x36:r=24:d=4,noise=alls=20:allf=t";
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        picture,
        "-c:v",
        "libx264",
        "-qp",
        "8",
        "-pix_fmt",
        "yuv420p",
        path.to_str().unwrap(),
    ]);
    path
}

fn file(id: &str, path: &Path) -> Value {
    json!({"id": id, "name": path.file_name().unwrap_or_default().to_str(), "src": path, "type": "video", "duration": 4})
}

fn clip(id: &str, media: &str, (start, at, long): (f64, f64, f64), denoise: Value) -> Value {
    json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": start, "duration": long, "in": at, "denoise": denoise})
}

fn sequence(media: Value, clips: Value) -> Value {
    json!({"name": "s", "width": 64, "height": 36, "fps": 24, "media": media, "clips": clips})
}

fn document(v: &Value) -> Document {
    let p: Project = splice_model::migrate::open_any(&v.to_string()).unwrap().project;
    Document::from_valid(ValidProject::check(p).unwrap())
}

fn opened<'a>(dir: &Path, v: &Value, measure: splice_app::denoise_ui::Measure) -> Option<App<'a>> {
    let (mut app, rs) = gpu_app(dir)?;
    app.effects.denoise.measure = measure;
    app.replace_document(document(v));
    app.show_tab(Tab::Effects);
    Some(harness(app, Some(rs), [1600.0, 1200.0]))
}

fn run(h: &mut App<'_>, c: Command) {
    h.state_mut().run(c).unwrap();
}

fn steps(h: &mut App<'_>, n: usize) {
    for _ in 0..n {
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn denoise(h: &App<'_>, id: &str) -> Option<Denoise> {
    h.state().doc.project().clip(id).unwrap().denoise.clone()
}

/// The clip's measured noise: the length of the part it was measured on, and which try that was.
fn own(h: &App<'_>, id: &str) -> Option<(f64, f64)> {
    denoise(h, id)?.noise.map(|n| (n.luma, n.extra["try"].as_f64().unwrap()))
}

fn history(h: &App<'_>) -> (usize, usize) {
    (h.state().doc.editor.undo_depth(), h.state().doc.editor.redo_depth())
}

fn failure(h: &App<'_>) -> bool {
    h.state().status.as_ref().is_some_and(|s| s.text.contains("could not be measured"))
}

fn all_measured(h: &mut App<'_>) {
    step_until(h, "all to be measured", |a| !a.doc.project().clips.iter().any(|c| a.measuring_noise(&c.id)));
}

fn opacity(id: &str, value: f64) -> Command {
    Command::Key { clip: id.into(), prop: "opacity", edit: KeyEdit::Value(value) }
}

/// A thread that comes to grief has failed: that is said, and it is not started again and again. What was
/// only stopped has not.
#[test]
fn a_measurement_that_comes_to_grief_has_failed_once() {
    let _serial = serial();
    let dir = common::scratch("waits-grief");
    let a = film(&dir, "a.mov");
    let v = sequence(json!([file("m", &a)]), json!([clip("c", "m", (0.0, 0.0, 2.0), json!({}))]));
    let Some(mut h) = opened(&dir, &v, grief) else { return };
    all_measured(&mut h);
    assert!(failure(&h));
    steps(&mut h, 60);
    assert!(tried().len() == 1 && own(&h, "c").is_none(), "{:?}", tried());
    // Stopped by hand, it is measured when it is switched on again.
    (h.state_mut().effects.denoise.measure, h.state_mut().status) = (gated, None);
    OPEN.store(false, SeqCst);
    run(&mut h, Command::MeasureNoise("c".into()));
    steps(&mut h, 3);
    run(&mut h, Command::SwitchDenoise("c".into(), false));
    steps(&mut h, 20);
    OPEN.store(true, SeqCst);
    run(&mut h, Command::SwitchDenoise("c".into(), true));
    all_measured(&mut h);
    assert!(own(&h, "c").is_some() && !failure(&h));
}

/// Looking into a nested sequence while a clip in it is measured is no edit of the one around it, which has
/// the number too, in every state.
#[test]
fn looking_into_a_nested_sequence_is_no_edit() {
    let _serial = serial();
    let dir = common::scratch("waits-nest");
    let a = film(&dir, "a.mov");
    let mut nest = file("n", Path::new(""));
    nest["nestedSequence"] = json!("seq-n");
    nest["nestedProject"] = sequence(json!([file("m", &a)]), json!([clip("in", "m", (0.0, 0.0, 2.0), json!({}))]));
    let v = sequence(json!([nest]), json!([clip("out", "n", (0.0, 0.0, 2.0), Value::Null)]));
    OPEN.store(false, SeqCst);
    let Some(mut h) = opened(&dir, &v, gated) else { return };
    run(&mut h, opacity("out", 80.0));
    run(&mut h, opacity("out", 60.0));
    run(&mut h, Command::Action(Action::Undo));
    assert_eq!(history(&h), (1, 1));
    run(&mut h, Command::EnterNest(MediaId::from("n")));
    steps(&mut h, 3);
    OPEN.store(true, SeqCst);
    all_measured(&mut h);
    assert!(own(&h, "in").is_some() && history(&h) == (0, 0));
    let inner = |p: &ValidProject| {
        let n = p.media_by_id("n").unwrap().nested_project.clone().unwrap();
        n.clip("in").unwrap().denoise.clone().unwrap().noise
    };
    assert!(inner(h.state().doc.nests[0].parent.project()).is_some(), "told while the other is open");
    run(&mut h, Command::ExitNest(0));
    steps(&mut h, 3);
    assert_eq!(history(&h), (1, 1), "nobody edited anything");
    for action in [Action::Redo, Action::Undo, Action::Undo] {
        run(&mut h, Command::Action(action));
        assert!(inner(h.state().doc.project()).is_some());
    }
    steps(&mut h, 3);
    assert_eq!(tried().len(), 1);
}

/// A clip whose file is away is measured when the file is there again, without an edit.
#[test]
fn a_file_that_comes_back_is_measured() {
    let _serial = serial();
    let dir = common::scratch("waits-away");
    let (a, away) = (film(&dir, "a.mov"), dir.join("elsewhere.mov"));
    std::fs::rename(&a, &away).unwrap();
    let v = sequence(json!([file("m", &a)]), json!([clip("c", "m", (0.0, 0.0, 2.0), json!({}))]));
    let Some(mut h) = opened(&dir, &v, gated) else { return };
    let known = |h: &App<'_>| {
        let a = h.state();
        a.media_files.peek(a.doc.project().media_by_id("m").unwrap(), a.doc.base_dir()).is_some()
    };
    while !known(&h) {
        steps(&mut h, 1);
    }
    steps(&mut h, 10);
    assert!(tried().is_empty() && !h.state().measuring_noise(&"c".into()));
    std::fs::rename(&away, &a).unwrap();
    let end = Instant::now() + 4 * splice_app::media_files::RECHECK;
    while own(&h, "c").is_none() && Instant::now() < end {
        steps(&mut h, 2);
    }
    assert!(own(&h, "c").is_some() && history(&h) == (0, 0));
}

/// A file that is another one under the same name is measured anew: one that could not be measured, and one
/// being measured, whose answer is of the old file.
#[test]
fn a_file_changed_in_place_is_measured_again() {
    let _serial = serial();
    let dir = common::scratch("waits-changed");
    let (dark, a) = (film(&dir, "dark.mov"), film(&dir, "a.mov"));
    let clips = json!([clip("k", "k", (0.0, 0.0, 2.0), json!({})), clip("c", "m", (2.0, 0.0, 2.0), Value::Null)]);
    let v = sequence(json!([file("k", &dark), file("m", &a)]), clips);
    let Some(mut h) = opened(&dir, &v, deaf) else { return };
    all_measured(&mut h);
    assert!(failure(&h) && tried().len() == 1);
    h.state_mut().status = None;
    run(&mut h, Command::Relink("k".into(), dark));
    all_measured(&mut h);
    assert!(tried().len() == 2 && failure(&h), "the new one is tried, and has its say");
    OPEN.store(false, SeqCst);
    run(&mut h, Command::SwitchDenoise("c".into(), true));
    steps(&mut h, 3);
    assert_eq!(tried().len(), 3);
    run(&mut h, Command::Relink("m".into(), a));
    OPEN.store(true, SeqCst);
    step_until(&mut h, "the new file's", |_| tried().len() == 4);
    all_measured(&mut h);
    assert_eq!(own(&h, "c").unwrap().1, 4.0, "not what the old file gave");
}

/// A clip asked for by name keeps its own number, also where it is a piece of what another was measured on.
#[test]
fn a_clip_asked_for_by_name_has_its_own_number() {
    let _serial = serial();
    let dir = common::scratch("waits-named");
    let a = film(&dir, "a.mov");
    let clips = [("whole", 0.0, 0.0, 4.0), ("piece", 4.0, 1.0, 1.0), ("other", 5.0, 2.0, 1.0)];
    let clips: Vec<Value> = clips.iter().map(|(id, s, i, l)| clip(id, "m", (*s, *i, *l), Value::Null)).collect();
    OPEN.store(false, SeqCst);
    let Some(mut h) = opened(&dir, &sequence(json!([file("m", &a)]), json!(clips)), gated) else { return };
    run(&mut h, Command::SwitchDenoise("whole".into(), true));
    steps(&mut h, 3);
    run(&mut h, Command::SwitchDenoise("piece".into(), true));
    // (On, but not asked for by name.)
    let p = h.state().doc.project().clone();
    let mut fx = splice_app::effects::ClipFx::of(p.clip("other").unwrap());
    fx.denoise = Some(Denoise::default());
    run(&mut h, Command::SetFx("other".into(), Box::new(fx)));
    steps(&mut h, 3);
    OPEN.store(true, SeqCst);
    all_measured(&mut h);
    let long = |id: &str| own(&h, id).unwrap().0;
    assert_eq!([long("whole"), long("piece"), long("other")], [4.0, 1.0, 4.0]);
}

/// What cannot be measured is said once, however it is trimmed; its other parts are tried.
#[test]
fn what_cannot_be_measured_is_said_once() {
    let _serial = serial();
    let dir = common::scratch("waits-dark");
    let dark = film(&dir, "dark.mov");
    let v = sequence(json!([file("m", &dark)]), json!([clip("c", "m", (0.0, 0.0, 4.0), json!({}))]));
    let Some(mut h) = opened(&dir, &v, gated) else { return };
    all_measured(&mut h);
    assert!(failure(&h));
    h.state_mut().status = None;
    for n in 1..4 {
        let at = FrameRate::new(24, 1).unwrap().frames(96 - 24 * n);
        run(&mut h, Command::Trim { id: "c".into(), edge: Edge::End, at, ripple: false, linked: false });
        steps(&mut h, 2);
        all_measured(&mut h);
    }
    assert!(!failure(&h) && tried().len() == 4, "{:?}", tried());
    run(&mut h, Command::MeasureNoise("c".into()));
    steps(&mut h, 2);
    all_measured(&mut h);
    assert!(failure(&h), "asked for by name, it is said again");
}

fn settings(dir: &Path, name: &str, span: Span) -> ExportSettings {
    let mut s = ExportSettings::new(name, dir);
    (s.mixdown, s.span) = (Mixdown::None, span);
    s
}

fn pictures(path: &Path) -> Vec<u8> {
    tm::ffmpeg_output(&["-v", "error", "-i", path.to_str().unwrap(), "-f", "framemd5", "-"])
}

fn done(h: &mut App<'_>) -> Vec<String> {
    step_until(h, "the export", |a| a.queue.unfinished() == 0);
    let State::Done(_, notes) = &h.state().queue.jobs.last().unwrap().state else { panic!("not exported") };
    notes.clone()
}

/// An export waits for the noise of the clips it draws, whatever becomes of the project meanwhile, and goes
/// on by itself; what cannot be measured does not hold it up and is named.
#[test]
fn an_export_waits_for_the_noise_of_its_clips() {
    let _serial = serial();
    let dir = common::scratch("waits-export");
    let files = ["a.mov", "b.mov", "dark.mov", "c.mov"].map(|n| film(&dir, n));
    let media: Vec<Value> = files.iter().enumerate().map(|(i, f)| file(&i.to_string(), f)).collect();
    let clips: Vec<Value> =
        (0..4).map(|i| clip(&format!("c{i}"), &i.to_string(), (i as f64 * 0.5, 0.0, 0.5), json!({}))).collect();
    let mut v = sequence(json!(media), json!(clips));
    v["markIn"] = json!(0);
    OPEN.store(false, SeqCst);
    let Some(mut h) = opened(&dir, &v, gated) else { return };
    run(&mut h, Command::Seek(Time::from_secs_f64(1.45).unwrap()));
    h.state_mut().focus = splice_app::app::Focus::Program;
    run(&mut h, Command::Action(Action::MarkOut));
    run(&mut h, Command::Export(Box::new(settings(&dir, "first", Span::InOut))));
    steps(&mut h, 5);
    let waits = "Measuring the noise of 3 clips first…";
    assert!(h.state().export.is_none() && h.query_by_label(waits).is_some());
    // Cancelled while it waits: nothing is written, and the rest goes on.
    h.get_by_label("Cancel").click();
    steps(&mut h, 3);
    assert!(h.state().queue.jobs[0].state == State::Cancelled && h.state().dialog.is_none());
    // Again, looked at in the queue. The project's own clips are switched off meanwhile.
    run(&mut h, Command::Export(Box::new(settings(&dir, "first", Span::InOut))));
    steps(&mut h, 2);
    h.get_by_label("Keep editing").click();
    steps(&mut h, 3);
    assert!(h.query_by_label(waits).is_some() && h.query_by_label("Cancel export").is_some());
    let twice = h.state_mut().run(Command::Export(Box::new(settings(&dir, "other", Span::InOut))));
    assert!(twice.unwrap_err().contains("already running"));
    for i in 0..4 {
        run(&mut h, Command::SwitchDenoise(format!("c{i}").into(), false));
    }
    steps(&mut h, 3);
    OPEN.store(true, SeqCst);
    let notes = done(&mut h);
    let named: Vec<_> = notes.iter().filter(|n| n.contains("not measured")).collect();
    assert!(named.len() == 1 && named[0].contains("The noise of dark.mov is not measured"), "{notes:?}");
    assert!((0..4).all(|i| own(&h, &format!("c{i}")).is_none()), "the open project's are off");
    assert!(!tried().iter().any(|(n, ..)| n == "c.mov"), "outside its range");
    // The same as one made when all was measured, and not as one with a usual camera's noise.
    let first = pictures(&dir.join("first.mov"));
    for i in 0..4 {
        run(&mut h, Command::SwitchDenoise(format!("c{i}").into(), true));
    }
    all_measured(&mut h);
    h.state_mut().queue_export(settings(&dir, "second", Span::InOut)).unwrap();
    done(&mut h);
    assert!(first == pictures(&dir.join("second.mov")));
}

/// The window is minimised: nothing is drawn, and the export goes on.
#[test]
fn an_export_goes_on_while_nothing_is_drawn() {
    let _serial = serial();
    let dir = common::scratch("waits-unseen");
    let a = film(&dir, "a.mov");
    let v = sequence(json!([file("m", &a)]), json!([clip("in", "m", (0.0, 0.0, 0.5), json!({}))]));
    OPEN.store(false, SeqCst);
    let Some(mut h) = opened(&dir, &v, gated) else { return };
    h.state_mut().queue_export(settings(&dir, "queued", Span::Whole)).unwrap();
    steps(&mut h, 3);
    OPEN.store(true, SeqCst);
    let until = std::time::Instant::now() + Duration::from_secs(60);
    while h.state().queue.unfinished() > 0 {
        assert!(std::time::Instant::now() < until, "it does not go on");
        h.state_mut().unseen_frame(&egui::Context::default(), false);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(matches!(h.state().queue.jobs[0].state, State::Done(..)));
}

/// One in the queue has the numbers in its own copy: another project is opened while it waits.
#[test]
fn a_queued_export_is_told_what_was_measured() {
    let _serial = serial();
    let dir = common::scratch("waits-queued");
    let (a, b) = (film(&dir, "a.mov"), film(&dir, "b.mov"));
    let mut nest = file("n", Path::new(""));
    nest["nestedSequence"] = json!("seq-n");
    nest["nestedProject"] = sequence(json!([file("m", &a)]), json!([clip("in", "m", (0.0, 0.0, 0.5), json!({}))]));
    let v = sequence(json!([nest]), json!([clip("out", "n", (0.0, 0.0, 0.5), Value::Null)]));
    OPEN.store(false, SeqCst);
    let Some(mut h) = opened(&dir, &v, gated) else { return };
    h.state_mut().queue_export(settings(&dir, "queued", Span::Whole)).unwrap();
    steps(&mut h, 3);
    assert!(h.query_by_label("Measuring the noise of 1 clip first…").is_some());
    let other = sequence(json!([file("m", &b)]), json!([clip("in", "m", (0.0, 0.0, 0.5), json!({}))]));
    h.state_mut().replace_document(document(&other));
    steps(&mut h, 3);
    OPEN.store(true, SeqCst);
    let notes = done(&mut h);
    assert!(!notes.iter().any(|n| n.contains("not measured")), "{notes:?}");
    all_measured(&mut h);
    let last = tried().iter().rposition(|(n, ..)| n == "b.mov").unwrap() as f64 + 1.0;
    assert_eq!(own(&h, "in").unwrap().1, last, "each its own file's");
}

fn button(h: &mut App<'_>, pos: Pos2, pressed: bool) {
    h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    h.step();
}

fn moved(h: &mut App<'_>, pos: Pos2) {
    h.event(Event::PointerMoved(pos));
    h.step();
}

fn group(h: &mut App<'_>, title: &str) {
    h.get_all_by_label_contains(title).next().expect("the group").click();
    steps(h, 4);
}

/// A clip with a mask that is on, its handles on the monitor.
fn masked<'a>(dir: &Path, denoise: Value) -> Option<App<'a>> {
    let a = film(dir, "a.mov");
    let v = sequence(json!([file("m", &a)]), json!([clip("c", "m", (0.0, 0.0, 2.0), denoise)]));
    let mut h = opened(dir, &v, gated)?;
    run(&mut h, Command::Select(vec!["c".into()], SelectMode::Replace));
    steps(&mut h, 3);
    let mut fx = splice_app::effects::ClipFx::of(h.state().doc.project().clip("c").unwrap());
    fx.effects = serde_json::from_value(
        json!({"masks": [{"shape": "rectangle", "x": 50.0, "y": 50.0, "width": 40.0, "height": 40.0}]}),
    )
    .unwrap();
    run(&mut h, Command::SetFx("c".into(), Box::new(fx)));
    h.state_mut().effects.mask = Some(0);
    group(&mut h, "Masks");
    // (They are where the picture is: there are none before the first one is drawn.)
    let mut left = 2000;
    while h.state_mut().mask_handles().is_none() {
        assert!(left > 0, "the mask's handles");
        left -= 1;
        steps(&mut h, 1);
    }
    Some(h)
}

fn mask_x(h: &App<'_>) -> Option<f64> {
    h.state().doc.project().clip("c").unwrap().effects.as_ref()?.masks.as_ref()?.first()?.x
}

fn centre(h: &mut App<'_>) -> Pos2 {
    let all = h.state_mut().mask_handles().expect("the mask's handles");
    all.into_iter().find(|(k, _)| *k == Handle::Move).unwrap().1
}

/// A mask's handle dragged while a measurement ends moves the mask alone, and what came in is looked at once.
#[test]
fn a_held_handle_keeps_what_was_measured() {
    let _serial = serial();
    let dir = common::scratch("waits-handle");
    OPEN.store(false, SeqCst);
    let Some(mut h) = masked(&dir, json!({})) else { return };
    let at = centre(&mut h);
    moved(&mut h, at);
    button(&mut h, at, true);
    for i in 1..4 {
        moved(&mut h, at + vec2(10.0 * i as f32, 0.0));
    }
    assert!(h.state().effects.preview.is_some(), "it is held");
    OPEN.store(true, SeqCst);
    all_measured(&mut h);
    moved(&mut h, at + vec2(35.0, 0.0));
    let merges = splice_app::held::merges_on_this_thread();
    for i in 4..12 {
        moved(&mut h, at + vec2(10.0 * i as f32, 0.0));
    }
    assert_eq!(splice_app::held::merges_on_this_thread(), merges, "nothing came in since");
    let to = at + vec2(110.0, 0.0);
    button(&mut h, to, false);
    steps(&mut h, 2);
    // (Lost, it would be measured again.)
    assert!(own(&h, "c") == Some((2.0, 1.0)) && tried().len() == 1, "{:?} {:?}", own(&h, "c"), tried());
    assert!(mask_x(&h).unwrap() > 55.0, "{:?}", mask_x(&h));
    let off = centre(&mut h).distance(to);
    assert!(off < 1.0, "the handle is where it was let go: {off}");
    assert!(h.state().effects.preview.is_none());
}

/// What the keyboard undoes while it is held is not put back on letting go, and can be done again.
#[test]
fn what_is_undone_while_it_is_held_stays_undone() {
    let _serial = serial();
    let dir = common::scratch("waits-undone");
    let Some(mut h) = masked(&dir, Value::Null) else { return };
    let before = history(&h);
    let at = centre(&mut h);
    moved(&mut h, at);
    button(&mut h, at, true);
    moved(&mut h, at + vec2(20.0, 0.0));
    moved(&mut h, at + vec2(30.0, 0.0));
    assert!(h.state().effects.preview.is_some(), "it is held");
    press(&mut h, Modifiers::COMMAND, Key::Z);
    moved(&mut h, at + vec2(40.0, 0.0));
    button(&mut h, at + vec2(40.0, 0.0), false);
    steps(&mut h, 2);
    assert!(mask_x(&h).is_none() && history(&h) == (before.0 - 1, before.1 + 1), "{:?}", history(&h));
    assert!(h.state().effects.preview.is_none());
    // A slider whose whole group it is, and one that stays in the panel.
    for (title, label) in [("Noise reduction", "Brightness"), ("Blur", "Blur")] {
        group(&mut h, title);
        let mut fx = splice_app::effects::ClipFx::of(h.state().doc.project().clip("c").unwrap());
        fx.denoise = Some(Denoise::default());
        fx.finish = serde_json::from_value(json!({"blur": {"amount": 5.0}})).unwrap();
        run(&mut h, Command::SetFx("c".into(), Box::new(fx)));
        steps(&mut h, 3);
        let before = history(&h);
        h.get_all_by_label(label).last().expect("the slider's row").scroll_to_me();
        steps(&mut h, 3);
        let row = h.get_all_by_label(label).last().expect("the slider's row").rect();
        let beside = |n: &egui_kittest::Node<'_>| (n.rect().center().y - row.center().y).abs();
        let slider = h.get_all_by_role(Role::Slider).min_by(|a, b| beside(a).total_cmp(&beside(b)));
        let at = slider.unwrap().rect().center();
        moved(&mut h, at);
        button(&mut h, at, true);
        moved(&mut h, at + vec2(-8.0, 0.0));
        assert!(h.state().effects.preview.is_some(), "{title}: it is held");
        press(&mut h, Modifiers::COMMAND, Key::Z);
        moved(&mut h, at + vec2(-12.0, 0.0));
        button(&mut h, at + vec2(-12.0, 0.0), false);
        steps(&mut h, 2);
        let c = h.state().doc.project().clip("c").unwrap().clone();
        assert!(c.denoise.is_none() && c.finish.is_none(), "{title}: {:?} {:?}", c.denoise, c.finish);
        assert_eq!(history(&h), (before.0 - 1, before.1 + 1), "{title}");
        assert!(h.state().effects.preview.is_none());
        group(&mut h, title);
    }
}
