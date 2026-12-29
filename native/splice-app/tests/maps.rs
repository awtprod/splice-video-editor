//! Masks made from the picture, in scripted interface sessions on the software GPU: the row that
//! works out what one reads, stops that, goes on with it and deletes it; what the monitor and the
//! export show; undo, copies and a correction's window. What makes the maps is the test's own (what
//! is orange in the picture), so that no model is needed.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, shoot, step_until};
use common::stand::try_call;
use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use serde_json::json;
use splice_app::app::{SpliceApp, Tab};
use splice_app::clipboard::ClipEdit;
use splice_app::commands::{Command, KeyEdit, SelectMode};
use splice_app::dialogs::Dialog;
use splice_app::effects::{ClipFx, new_mask};
use splice_app::export::{ExportSettings, Mixdown};
use splice_app::following::FollowEdit;
use splice_app::grade;
use splice_app::keymap::Action;
use splice_app::maps_ui::{Asked, Maker, MapEdit, Work};
use splice_app::program::Drawn;
use splice_app::queue::State;
use splice_engine::maps::{About, Data, Frames, Kind, Made, Map, Of, Span, depth_value};
use splice_engine::track::Go;
use splice_model::edit::attributes::Attributes;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::{ClipKind, Effects, Mask};
use splice_model::secondary::{self, Correction, Secondary};
use splice_model::separate::{Separate, SeparateInto};
use splice_model::track::Target;
use splice_model::{ClipId, FrameRate, Time};
use splice_testmedia::{self as tm, Moving, moving};

type App<'a> = Harness<'a, SpliceApp>;

const MASK: Target = Target::Mask(0);

/// The sessions share the test's maker.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let g = ONE.lock().unwrap_or_else(|e| e.into_inner());
    HOLD.store(false, Ordering::SeqCst);
    MADE.store(0, Ordering::SeqCst);
    LOSES.store(u64::MAX, Ordering::SeqCst);
    g
}

/// The maker waits before its next frame; frames it has made in this session.
static HOLD: AtomicBool = AtomicBool::new(false);
static MADE: AtomicU64 = AtomicU64::new(0);
/// From this frame on a subject is not found.
static LOSES: AtomicU64 = AtomicU64::new(u64::MAX);

/// Works out where the picture is orange: the subject, or what is at 20 percent of the depth.
fn maker(kind: Kind) -> Maker {
    fn make(kind: Kind, a: Asked) -> Result<(About, Work), String> {
        let about = About::now(Of::asked(&a.mask).expect("made from the picture"), &a.file);
        let of = about.clone();
        let work = move |c: &splice_engine::maps::Control| {
            let mut frames = Frames::open(&a.path, 160)?;
            let (first, last) = frames.shown(&a.shows);
            let have = a.maps.frames(&of.id(), first as u64..=last as u64);
            let left: Vec<usize> = (first..=last).filter(|n| !have.contains(&(*n as u64))).collect();
            let mut w = a.maps.write(&of)?;
            let done = |stopped, n| Made { id: of.id(), source: a.shows.range(), frames: n, stopped };
            for (i, n) in left.iter().enumerate() {
                while HOLD.load(Ordering::SeqCst) && i >= 6 && c.step(i, left.len()) == Go::On {
                    std::thread::sleep(Duration::from_millis(5));
                }
                match c.step(i, left.len()) {
                    Go::On => {}
                    Go::Stop => return Ok(done(true, i)),
                    Go::Cancel => {
                        w.forget()?;
                        return Err(splice_engine::maps::CANCELLED.into());
                    }
                }
                let rgb = frames.read(*n, 160, 90)?;
                let lost = kind == Kind::Subject && *n as u64 >= LOSES.load(Ordering::SeqCst);
                let is = |p: &[u8]| !lost && f32::from(p[0]) > 1.3 * f32::from(p[2]);
                let px = rgb.data.chunks(3);
                let data = match kind {
                    Kind::Subject => Data::Subject(px.map(|p| if is(p) { 255 } else { 0 }).collect()),
                    Kind::Depth => Data::Depth(px.map(|p| depth_value(if is(p) { 20.0 } else { 80.0 })).collect()),
                };
                let map = Map { width: rgb.width, height: rgb.height, data };
                w.put_found(*n as u64, frames.span(*n), &map, u8::from(lost))?;
                MADE.fetch_add(1, Ordering::SeqCst);
            }
            Ok(done(false, left.len()))
        };
        Ok((about, Box::new(work)))
    }
    match kind {
        Kind::Depth => |_, a| make(Kind::Depth, a),
        Kind::Subject => |_, a| make(Kind::Subject, a),
    }
}

fn rate() -> FrameRate {
    FrameRate::new(24, 1).unwrap()
}

fn time(frame: i64) -> Time {
    rate().frames(frame)
}

/// An orange disc that goes to the right before a blue background.
fn film(dir: &Path) -> PathBuf {
    let path = dir.join("walk.mov");
    let at = |t: f64| [160.0 + 6.0 * t, 180.0, 1.0, 0.0];
    let scene = Moving { thing: &at, frames: 48, contrast: 0.6, ..Default::default() };
    moving(&path, &scene, &["-c:v", "libx264", "-crf", "12", "-pix_fmt", "yuv420p"]);
    path
}

/// Appends the file to V1 and selects its clip, the playhead on its first frame.
fn placed(app: &mut SpliceApp, media: &Path) -> ClipId {
    app.run(Command::Import(vec![media.to_path_buf()])).unwrap();
    common::wait_probes(app);
    app.run(Command::OpenSource(common::media_id(app, media))).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let clips = app.doc.project().clips.iter().filter(|c| c.kind == ClipKind::Video);
    let clip = clips.max_by_key(|c| c.start).unwrap().clone();
    app.run(Command::Seek(clip.start)).unwrap();
    app.run(Command::Select(vec![clip.id.clone()], SelectMode::Replace)).unwrap();
    clip.id.clone()
}

/// A mask of that kind; a subject's has a click, or there would be nothing to follow.
fn made(kind: &str) -> Mask {
    let click = splice_model::maps::Click { x: 25.0, y: 50.0, keep: true, ..Default::default() };
    Mask { clicks: (kind == "subject").then(|| vec![click]), ..new_mask(kind) }
}

fn opened<'a>(name: &str, kind: &str, tab: Tab) -> Option<(App<'a>, ClipId, PathBuf)> {
    let dir = common::scratch(name);
    let path = film(&dir);
    let (mut app, rs) = gpu_app(&dir)?;
    app.maps.maker = maker;
    app.subject.find = |_| panic!("nothing is clicked on here");
    app.run(Command::NewProject { name: "Maps".into(), width: 640, height: 360, rate: rate() }).unwrap();
    let clip = placed(&mut app, &path);
    if tab == Tab::Effects {
        let fx = Effects { masks: Some(vec![made(kind)]), ..Default::default() };
        app.run(Command::SetFx(clip.clone(), Box::new(ClipFx { effects: Some(fx), ..Default::default() }))).unwrap();
        app.effects.mask = Some(0);
    } else {
        let mut c = (**app.doc.project().clip(&clip).unwrap()).clone();
        let correction = Some(Correction { exposure: Some(-3.0), ..Default::default() });
        let s = Secondary { window: Some(made(kind)), correction, ..Default::default() };
        app.secondaries.open = Some(secondary::add(&mut c, s).unwrap());
        app.run(Command::SetGrade(clip.clone(), Box::new(grade::copy_grade(&c)))).unwrap();
    }
    app.show_tab(tab);
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    settle(&mut h);
    if tab == Tab::Colour {
        for group in ["Basic", "Wheels", "Curves", "Look LUT"] {
            h.get_by_label(group).click();
            settle(&mut h);
        }
    }
    Some((h, clip, dir))
}

/// Waits until the paused monitor shows the playhead's frame of the current project.
fn settle(h: &mut App<'_>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut still = 0;
    while still < 3 {
        h.step();
        let a = h.state();
        let there = a.program.last != Drawn::Waiting && a.program.renderer.shown() == Some((a.doc.editor.time, false));
        still = if there { still + 1 } else { 0 };
        assert!(Instant::now() < deadline, "the program monitor did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn run(h: &mut App<'_>, c: Command) {
    h.state_mut().run(c).unwrap();
    settle(h);
}

/// Clicks a button that starts an analysis, and waits for the end.
fn analyze(h: &mut App<'_>, label: &str) {
    h.get_by_label(label).click();
    (0..3).for_each(|_| h.step());
    step_until(h, "the analysis", |a| a.map_progress().is_none());
    settle(h);
}

/// How many pixels of the monitor are the disc's and the background's.
fn seen(h: &App<'_>) -> (usize, usize) {
    let (_, _, px) = h.state().program.view.read_display(&h.state().gpu.clone().unwrap()).unwrap();
    count(&px, 4)
}

fn count(px: &[u8], stride: usize) -> (usize, usize) {
    let codes = |p: &[u8]| [0, 1, 2].map(|c| f32::from(p[c]));
    let many = |of: &dyn Fn([f32; 3]) -> bool| px.chunks(stride).filter(|p| of(codes(p))).count();
    (many(&|[r, _, b]| r > 1.3 * b && r > 40.0), many(&|[r, _, b]| b > 1.3 * r && b > 40.0))
}

fn mask(h: &App<'_>, clip: &ClipId) -> Mask {
    MASK.of(h.state().doc.project().clip(clip).unwrap()).unwrap().clone()
}

/// The first frame of the sequence, exported and decoded; or why not.
fn exported(h: &mut App<'_>, dir: &Path) -> Result<(usize, usize), String> {
    let mut s = ExportSettings::new("out", dir);
    let out = dir.join("out.mov");
    let _ = std::fs::remove_file(&out);
    (s.path, s.mixdown) = (out.clone(), Mixdown::None);
    if let Err(e) = h.state_mut().run(Command::Export(Box::new(s))) {
        assert!(!out.exists(), "refused, and yet written");
        return Err(e);
    }
    step_until(h, "the export", |a| a.queue.unfinished() == 0);
    let failed = match h.state().queue.jobs.last().map(|j| &j.state) {
        Some(State::Failed(why, _)) => Err(why.clone()),
        _ => Ok(()),
    };
    h.step();
    if let Some(close) = h.query_by_label("Close") {
        close.click();
    }
    settle(h);
    failed?;
    let args =
        ["-v", "error", "-i", out.to_str().unwrap(), "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"];
    Ok(count(&tm::ffmpeg_output(&args), 3))
}

#[test]
fn a_depth_mask_is_analyzed_drawn_undone_and_exported() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("maps-depth", "depth", Tab::Effects) else { return };
    let steps = |h: &App<'_>| h.state().doc.editor.undo_depth();
    assert_eq!(seen(&h), (0, 0), "nothing is worked out: it selects nothing");
    h.get_by_label_contains("The depth is not worked out yet on this computer");
    assert!(h.state_mut().mask_handles().is_none(), "it has no place to drag");
    for gone in ["Centre X", "Width", "Track mask 1 forward from the playhead"] {
        assert!(h.query_by_label(gone).is_none(), "{gone}");
    }
    let to = clip.clone();
    let follow =
        FollowEdit::Join { clip: clip.clone(), what: Some(MASK), to, target: MASK, scale: true, rotation: true };
    let why = h.state_mut().run(Command::Follow(follow)).unwrap_err();
    assert!(why.contains("no place of its own that could follow"), "{why}");
    let refused = exported(&mut h, &dir).unwrap_err();
    assert!(refused.contains("walk.mov at 0:00.0") && refused.contains("press Analyze"), "{refused}");
    shoot(&mut h, "maps-01-missing");

    let before = steps(&h);
    analyze(&mut h, "Analyze for mask 1");
    assert_eq!((MADE.load(Ordering::SeqCst), steps(&h)), (48, before + 1));
    let map = mask(&h, &clip).map.expect("the mask names its map");
    assert!(map.source[0] == 0.0 && (map.source[1] - 47.0 / 24.0).abs() < 1e-6, "{map:?}");
    h.get_by_label("48 frames worked out.");
    assert!(h.query_by_label("Analyze for mask 1").is_none());
    let (disc, behind) = seen(&h);
    assert!(disc > 3000 && behind < disc / 20, "the disc alone: {disc} and {behind}");
    shoot(&mut h, "maps-02-depth");
    let file = exported(&mut h, &dir).unwrap();
    assert!(file.0 > 3000 && file.1 < file.0 / 20, "and so in the file: {file:?}");

    // The other end of the depth, by its keyframe; the disc is gone.
    let near = grade::prop_named("mask.0.near").unwrap();
    let far = grade::prop_named("mask.0.far").unwrap();
    for (prop, value) in [(near, 60.0), (far, 100.0)] {
        run(&mut h, Command::Key { clip: clip.clone(), prop: prop.name, edit: KeyEdit::Value(value) });
    }
    let (disc, behind) = seen(&h);
    assert!(behind > 20_000 && disc < behind / 50, "the background alone: {disc} and {behind}");
    assert_eq!(mask(&h, &clip).far, None, "100 changes nothing and is not written");
    for _ in 0..2 {
        press(&mut h, Modifiers::COMMAND, Key::Z);
    }
    settle(&mut h);
    // Undone, the analysis is there still: nothing is worked out twice.
    press(&mut h, Modifiers::COMMAND, Key::Z);
    settle(&mut h);
    assert_eq!((mask(&h, &clip).map, seen(&h)), (None, (0, 0)));
    analyze(&mut h, "Analyze for mask 1");
    assert_eq!(MADE.load(Ordering::SeqCst), 48);
    assert_eq!(mask(&h, &clip).map, Some(map));
    assert!(seen(&h).0 > 3000);
}

/// While the depth of one clip is worked out, the magic mask of another one says so by name, and its buttons
/// say what they end; they end that.
#[test]
fn the_row_of_another_mask_says_what_runs_and_ends_that() {
    let _serial = serial();
    let Some((mut h, first, dir)) = opened("maps-another", "depth", Tab::Effects) else { return };
    let app = h.state_mut();
    let second = placed(app, &dir.join("walk.mov"));
    let fx = Effects { masks: Some(vec![made("subject"), made("depth")]), ..Default::default() };
    app.run(Command::SetFx(second.clone(), Box::new(ClipFx { effects: Some(fx), ..Default::default() }))).unwrap();
    app.effects.mask = Some(0);
    settle(&mut h);
    let begin = |h: &mut App<'_>, clip: &ClipId, n: usize| {
        HOLD.store(true, Ordering::SeqCst);
        h.state_mut().run(Command::Map(MapEdit::Make(clip.clone(), Target::Mask(n)))).unwrap();
        step_until(h, "some frames", |a| a.map_progress().is_some_and(|p| p.0 == 6));
        (0..3).for_each(|_| h.step());
    };
    begin(&mut h, &first, 0);
    h.get_by_label("Working out the depth in walk.mov at 0:00.0 (mask 1). This one can be worked out after that.");
    h.get_by_label_contains("6 of 48 frames");
    assert!(h.query_by_label_contains("Following").is_none(), "nothing is followed");
    assert!(h.query_by_label("Stop").is_none() && h.query_by_label("Cancel").is_none());
    h.get_by_label("Cancel working out the depth in walk.mov at 0:00.0 (mask 1)");
    shoot(&mut h, "maps-09-another");
    h.get_by_label("Stop working out the depth in walk.mov at 0:00.0 (mask 1)").click();
    step_until(&mut h, "the end", |a| a.map_progress().is_none());
    settle(&mut h);
    h.get_by_label("Follow through the clip for mask 1");
    assert!(MASK.of(h.state().doc.project().clip(&first).unwrap()).unwrap().map.is_some(), "that one was stopped");
    // One of the same clip is called that, and its own row has the plain words.
    begin(&mut h, &second, 0);
    h.get_by_label("Following… 6 of 48 frames");
    h.get_by_label("Stop");
    h.state_mut().effects.mask = Some(1);
    (0..3).for_each(|_| h.step());
    h.get_by_label("Following the subject in this clip (mask 1). This one can be worked out after that.");
    h.get_by_label("Cancel following the subject in this clip (mask 1)").click();
    step_until(&mut h, "the end", |a| a.map_progress().is_none());
}

#[test]
fn it_is_stopped_goes_on_and_is_cancelled() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("maps-stop", "depth", Tab::Effects) else { return };
    HOLD.store(true, Ordering::SeqCst);
    let begin = |h: &mut App<'_>, label: &str, n: u64| {
        h.get_by_label(label).click();
        (0..3).for_each(|_| h.step());
        step_until(h, "some frames", |_| MADE.load(Ordering::SeqCst) >= n);
        (0..3).for_each(|_| h.step());
    };
    let end = |h: &mut App<'_>, label: &str| {
        h.get_by_label(label).click();
        step_until(h, "the end", |a| a.map_progress().is_none());
        settle(h);
    };
    begin(&mut h, "Analyze for mask 1", 6);
    h.get_by_label_contains("of 48 frames");
    // (What is there is on the monitor while the rest is made.)
    let deadline = Instant::now() + Duration::from_secs(120);
    while seen(&h).0 < 3000 {
        assert!(Instant::now() < deadline, "the first frame is not drawn while the rest is made");
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    shoot(&mut h, "maps-03-running");
    end(&mut h, "Cancel");
    assert_eq!(seen(&h), (0, 0), "nothing of it is kept");
    begin(&mut h, "Analyze for mask 1", 12);
    end(&mut h, "Stop");
    h.get_by_label_contains("not worked out for 42 frames");
    assert!(seen(&h).0 > 3000, "what was done is kept");
    run(&mut h, Command::Seek(time(40)));
    assert_eq!(seen(&h), (0, 0), "this frame is not there");
    // The clip is not what it was: the work ends, and says so.
    begin(&mut h, "Analyze for mask 1", 18);
    run(&mut h, Command::SetFx(clip.clone(), Box::default()));
    step_until(&mut h, "the end", |a| a.map_progress().is_none());
    assert!(h.state().status.as_ref().unwrap().text.contains("the mask is gone"));
    press(&mut h, Modifiers::COMMAND, Key::Z);
    h.state_mut().effects.mask = Some(0);
    settle(&mut h);
    HOLD.store(false, Ordering::SeqCst);
    analyze(&mut h, "Analyze for mask 1");
    assert_eq!(MADE.load(Ordering::SeqCst), 6 + 48, "none twice, but for the cancelled ones");
    assert!(seen(&h).0 > 3000);

    // All of it deleted, asked once more.
    assert!(h.state_mut().shared_maps().kept().maps == 1);
    h.get_by_label("Delete analyses…").click();
    settle(&mut h);
    shoot(&mut h, "maps-04-delete");
    h.get_by_label("Delete them all").click();
    settle(&mut h);
    assert_eq!((seen(&h), h.state_mut().shared_maps().kept().maps), ((0, 0), 0));
    h.get_by_label("Analyze for mask 1");
}

#[test]
fn a_window_and_copies_of_the_clip_read_the_same_map() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("maps-window", "depth", Tab::Colour) else { return };
    let plain = seen(&h);
    assert!(plain.0 > 3000 && plain.1 > 20_000, "it corrects nothing yet: {plain:?}");
    let name = "Analyze for Correction 1 window";
    analyze(&mut h, name);
    let (disc, behind) = seen(&h);
    assert!(disc < plain.0 / 10 && behind > plain.1 * 9 / 10, "the disc is dark: {disc} and {behind} of {plain:?}");
    shoot(&mut h, "maps-05-window");
    // Copied to a second clip of the same file; and the grade alone on a third.
    run(&mut h, Command::Action(Action::Copy));
    run(&mut h, Command::Seek(time(48)));
    run(&mut h, Command::Action(Action::Paste));
    run(&mut h, Command::Seek(time(48 + 10)));
    assert!(seen(&h).0 < plain.0 / 10, "the copy");
    let path = dir.join("walk.mov");
    let third = placed(h.state_mut(), &path);
    settle(&mut h);
    assert!(seen(&h).0 > 3000);
    let what = Attributes { colour: true, ..Default::default() };
    run(&mut h, Command::Clip(ClipEdit::Attributes(vec![third.clone()], what)));
    assert!(seen(&h).0 < plain.0 / 10, "pasted attributes");
    assert_ne!(third, clip);
    assert_eq!(MADE.load(Ordering::SeqCst), 48, "worked out once");
}

#[test]
fn a_second_analysis_waits_for_its_turn_and_another_project_ends_it() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("maps-one", "subject", Tab::Effects) else { return };
    HOLD.store(true, Ordering::SeqCst);
    let make = Command::Map(MapEdit::Make(clip.clone(), MASK));
    h.state_mut().run(make.clone()).unwrap();
    assert!(h.state_mut().run(make).unwrap_err().contains("stop it first"));
    assert!(h.state_mut().run(Command::Map(MapEdit::DeleteAll)).unwrap_err().contains("stop it first"));
    h.state_mut().run(Command::NewProject { name: "Other".into(), width: 640, height: 360, rate: rate() }).ok();
    h.step();
    if let Some(b) = h.query_by_label("Don't save") {
        b.click();
        h.step();
    }
    step_until(&mut h, "the other project", |a| a.map_progress().is_none());
}

/// A long analysis that nobody has looked at yet: an export is put in the queue without waiting for the
/// look through it, says what it does meanwhile, and is cancelled in the middle of it.
#[test]
fn the_look_before_an_export_shows_and_can_be_cancelled() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("maps-long", "depth", Tab::Effects) else { return };
    analyze(&mut h, "Analyze for mask 1");
    let id = mask(&h, &clip).map.unwrap().id;
    let maps = h.state_mut().shared_maps();
    // One small frame more, a million and a half times.
    let mut w = maps.write(&maps.about(&id).unwrap()).unwrap();
    let span = Span { from: time(10_000), to: time(10_001) };
    w.put(10_000, span, &Map { width: 1, height: 1, data: Data::Depth(vec![7]) }).unwrap();
    let runs = std::fs::read_dir(maps.root().join(&id)).unwrap().flatten().map(|f| f.path());
    let run = runs.filter(|p| p.extension().is_some_and(|e| e == "frames")).max().unwrap();
    let many = std::fs::read(&run).unwrap().repeat(1_500_000);
    std::fs::write(&run, many).unwrap();
    let began = Instant::now();
    assert!(splice_engine::maps::Maps::new(maps.root()).state(&id).is_some());
    let whole = began.elapsed();
    let mut s = ExportSettings::new("out", &dir);
    (s.path, s.mixdown) = (dir.join("out.mov"), Mixdown::None);
    // (Not the interface's own look at the row, which goes through it too.)
    h.state_mut().effects.mask = None;
    let began = Instant::now();
    h.state_mut().run(Command::Export(Box::new(s.clone()))).unwrap();
    let asked = began.elapsed();
    assert!(asked < whole / 2, "the interface waited for {asked:?} of {whole:?}");
    step_until(&mut h, "the look", |a| a.export.as_ref().is_some_and(|e| e.stage().starts_with("Checking")));
    h.state().export.as_ref().unwrap().cancel();
    let began = Instant::now();
    step_until(&mut h, "the cancel", |a| a.queue.unfinished() == 0);
    assert!(began.elapsed() < whole / 2, "it went on for {:?} of {whole:?}", began.elapsed());
    assert!(matches!(h.state().queue.jobs.last().unwrap().state, State::Cancelled));
    assert!(!s.path.exists());
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Attributes pasted on an adjustment clip and a title: what fits is there, and what does not is said.
#[test]
fn pasted_attributes_say_what_they_left_out() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("maps-pasted", "depth", Tab::Effects) else { return };
    let mut fx = ClipFx::of(h.state().doc.project().clip(&clip).unwrap());
    fx.effects.as_mut().unwrap().masks.as_mut().unwrap().push(new_mask("ellipse"));
    run(&mut h, Command::SetFx(clip.clone(), Box::new(fx)));
    for (new, kind) in [(Action::NewAdjustmentClip, ClipKind::Video), (Action::NewTitle, ClipKind::Title)] {
        let had: Vec<ClipId> = h.state().doc.project().clips.iter().map(|c| c.id.clone()).collect();
        run(&mut h, Command::Action(new));
        let made = h.state().doc.project().clips.iter().find(|c| !had.contains(&c.id)).unwrap().id.clone();
        assert_eq!(h.state().doc.project().clip(&made).unwrap().kind, kind);
        let what = Attributes { effects: true, ..Default::default() };
        run(&mut h, Command::Clip(ClipEdit::AttributesOf(clip.clone(), vec![made.clone()], what)));
        let said = h.state().status.as_ref().unwrap().text.clone();
        assert!(said.contains("Pasted attributes on 1 clip. A depth or subject mask was left out"), "{said}");
        let c = h.state().doc.project().clip(&made).unwrap().clone();
        let shapes = c.effects.iter().filter_map(|e| e.masks.as_ref()).flatten().map(|m| m.shape.as_str());
        assert_eq!(shapes.collect::<Vec<_>>(), ["ellipse"]);
        // The same with a grade.
        let mut g = (*c).clone();
        for shape in ["depth", "ellipse"] {
            let correction = Some(Correction { exposure: Some(-3.0), ..Default::default() });
            let s = Secondary { window: Some(new_mask(shape)), correction, ..Default::default() };
            secondary::add(&mut g, s).unwrap();
        }
        h.state_mut().colour.clipboard = Some((grade::copy_grade(&g), None));
        run(&mut h, Command::PasteGrade(vec![made.clone()]));
        assert!(h.state().status.as_ref().unwrap().text.starts_with("A depth or subject mask was left out"));
        assert_eq!(secondary::list(h.state().doc.project().clip(&made).unwrap()).len(), 1);
    }
}

/// While an export runs or waits, what it may be drawing with is not deleted.
#[test]
fn nothing_is_deleted_that_an_export_may_need() {
    let _serial = serial();
    let Some((mut h, _, dir)) = opened("maps-exporting", "depth", Tab::Effects) else { return };
    analyze(&mut h, "Analyze for mask 1");
    let mut s = ExportSettings::new("out", &dir);
    (s.path, s.mixdown) = (dir.join("out.mov"), Mixdown::None);
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    assert!(h.state().queue.unfinished() > 0, "it was over before it could be asked");
    for e in [MapEdit::DeleteAll, MapEdit::Cancel] {
        let why = h.state_mut().run(Command::Map(e)).unwrap_err();
        assert!(why.contains("An export is running or waiting"), "{why}");
    }
    step_until(&mut h, "the export", |a| a.queue.unfinished() == 0);
    assert!(matches!(h.state().queue.jobs.last().unwrap().state, State::Done(..)), "it was drawn to its end");
    assert_eq!(h.state_mut().shared_maps().kept().maps, 1);
    h.state_mut().run(Command::Map(MapEdit::DeleteAll)).unwrap();
    assert_eq!(h.state_mut().shared_maps().kept().maps, 0);
}

/// Pictures are refused like a video, before there is a folder for them. An export kept from last time
/// looks again when it is started: refused by name while its map is gone, made once that is there.
#[test]
fn pictures_and_an_export_kept_from_last_time_need_the_map_too() {
    let _serial = serial();
    let Some((mut h, _, dir)) = opened("maps-kept", "depth", Tab::Effects) else { return };
    let settings = |name: &str, preset: &str| {
        let mut s = ExportSettings { preset: preset.into(), ..ExportSettings::new(name, &dir) };
        (s.path, s.mixdown) = (dir.join(format!("{name}.mov")), Mixdown::None);
        s.with_extension();
        s
    };
    let refused = h.state_mut().run(Command::Export(Box::new(settings("shots", "png")))).unwrap_err();
    assert!(refused.contains("walk.mov at 0:00.0") && refused.contains("press Analyze"), "{refused}");
    assert!(!dir.join("shots").exists() && h.state().queue.jobs.is_empty());

    analyze(&mut h, "Analyze for mask 1");
    for (name, preset) in [("shots", "png"), ("film", "prores")] {
        // (Large enough that the first is not over before the second is written down.)
        let s = ExportSettings { size: Some((1920, 1080)), ..settings(name, preset) };
        h.state_mut().queue_export(s).unwrap();
    }
    let kept = || {
        let all = std::fs::read_dir(dir.join("config").join("queue")).into_iter().flatten().flatten();
        all.filter(|e| e.path().extension().is_some_and(|e| e == "job")).count()
    };
    step_until(&mut h, "both are written down", |_| kept() == 2);
    // (A crash: nothing of what closing does is done, and the one that had begun is not finished.)
    if let Some(e) = h.state_mut().export.take() {
        e.cancel();
        assert!(e.wait(Duration::from_secs(60)).expect("it ends").is_err(), "it was over before the crash");
        std::mem::forget(e);
    }
    drop(h);
    assert!(kept() == 2 && !dir.join("shots").exists());

    let (mut app, rs) = common::gui::gpu_app_started(&dir, false).unwrap();
    app.maps.maker = maker;
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    step_until(&mut h, "they are read", |a| a.queue.jobs.len() == 2);
    assert!(h.state().queue.jobs.iter().all(|j| matches!(j.state, State::Kept)));
    let start = |h: &mut App<'_>, label: &str| {
        h.get_all_by_label(label).for_each(|b| b.click());
        (0..3).for_each(|_| h.step());
        step_until(h, "both are tried", |a| a.queue.unfinished() == 0 && a.export.is_none());
    };
    let (maps, aside) = (h.state_mut().shared_maps().root().to_path_buf(), dir.join("aside"));
    std::fs::rename(&maps, &aside).unwrap();
    start(&mut h, "Start them all");
    for j in &h.state().queue.jobs {
        let State::Failed(why, _) = &j.state else { panic!("made without its map: {:?}", j.state) };
        assert!(why.contains("walk.mov at 0:00.0") && why.contains("press Analyze"), "{why}");
    }
    assert!(!dir.join("shots").exists() && !dir.join("film.mov").exists(), "nothing was begun");
    shoot(&mut h, "maps-07-kept");
    let _ = std::fs::remove_dir_all(&maps);
    std::fs::rename(&aside, &maps).unwrap();
    start(&mut h, "Retry");
    assert!(h.state().queue.jobs.iter().all(|j| matches!(j.state, State::Done(..))));
    for first in [dir.join("shots").join("shots_000001.png"), dir.join("film.mov")] {
        let args = [
            "-v",
            "error",
            "-i",
            first.to_str().unwrap(),
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ];
        let (disc, behind) = count(&tm::ffmpeg_output(&args), 3);
        assert!(disc > 3000 && behind < disc / 20, "{}: {disc} and {behind}", first.display());
    }
}

/// A clip of which three things are true: what one mask reads is not worked out, another has lost what it
/// hides, and its separated sound lacks its parts. The Export dialog, the assistant and the row of an export
/// kept from last time say all three at once. The first refuses; the second asks, once, and each answer is
/// to its own question; the third alone holds nothing up and is among the finished export's warnings.
#[test]
fn a_clip_without_its_map_and_its_parts_that_has_lost_a_thing_is_said_to_be_all_three() {
    let _serial = serial();
    let dir = common::scratch("maps-and-parts");
    let (silent, path) = (film(&dir), dir.join("talk.mov"));
    let sound = ["-f", "lavfi", "-i", "sine=r=48000:f=440:d=2", "-c:v", "copy", "-c:a", "pcm_s16le"];
    let names = [silent.to_str().unwrap(), path.to_str().unwrap()];
    tm::ffmpeg(&[&["-i", names[0]], &sound[..], &[names[1]]].concat());
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.maps.maker = maker;
    app.subject.find = |_| panic!("nothing is clicked on here");
    app.run(Command::NewProject { name: "Both".into(), width: 640, height: 360, rate: rate() }).unwrap();
    let clip = placed(&mut app, &path);
    let hides = Mask { invert: Some(true), ..made("subject") };
    let fx = Effects { masks: Some(vec![new_mask("depth"), hides]), ..Default::default() };
    app.run(Command::SetFx(clip.clone(), Box::new(ClipFx { effects: Some(fx), ..Default::default() }))).unwrap();
    app.effects.mask = Some(1);
    let heard = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Audio).unwrap().id.clone();
    let mut voice = Separate::new(SeparateInto::Voice);
    voice.set_level("rest", -60.0);
    app.run(Command::Separate(splice_app::separate::Do::Set(vec![(heard, Some(voice))]))).unwrap();
    app.show_tab(Tab::Effects);
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    settle(&mut h);
    LOSES.store(30, Ordering::SeqCst);
    analyze(&mut h, "Follow through the clip for mask 2");
    let hides = h.state().doc.project().clip(&clip).unwrap().effects.clone().unwrap().masks.unwrap()[1].clone();
    let hides = h.state_mut().shared_maps().root().join(hides.map.unwrap().id);
    // (As if that map had been deleted and made again.)
    let unsay = || {
        let all = std::fs::read_dir(&hides).unwrap().map(|e| e.unwrap().path());
        let said = all.filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("agreed-"));
        said.map(|p| std::fs::remove_file(p).unwrap()).count()
    };
    const LOST: &str = "what the magic mask is on was not found in 18 frames";
    const PARTS: &str = "The separated sound of “talk.mov” is not all worked out";
    let map = |why: &str| why.contains("talk.mov at 0:00.0") && why.contains("press Analyze");
    let film = ExportSettings {
        preset: "prores".into(),
        // (Large enough that it is not over before it is written down.)
        size: Some((1920, 1080)),
        ..ExportSettings::new("film", &dir)
    };
    let film = ExportSettings { path: dir.join("film.mov"), ..film };

    // The dialog.
    h.state_mut().dialog = Some(Dialog::Export(Box::new(film.clone()), None));
    let click = |h: &mut App<'_>, label: &str| {
        for _ in 0..500 {
            let button = h.query_by_role_and_label(Role::Button, label);
            if button.is_some_and(|b| !b.accesskit_node().is_disabled()) {
                break;
            }
            h.step();
            std::thread::sleep(Duration::from_millis(10));
        }
        // (What was said a moment ago moves the button.)
        (0..3).for_each(|_| h.step());
        h.get_by_role_and_label(Role::Button, label).click();
        (0..3).for_each(|_| h.step());
    };
    for button in ["Export", "Add to queue"] {
        click(&mut h, button);
        assert!(h.state().dialog.is_some() && h.state().queue.jobs.is_empty());
        h.get_by_label_contains(PARTS);
        h.get_by_label_contains("talk.mov at 0:00.0: the depth its mask uses is not worked out");
        h.get_by_label_contains(LOST);
        assert!(h.query_by_label("Export like this").is_none(), "a yes would not be enough");
    }
    shoot(&mut h, "maps-08-and-parts");
    h.state_mut().dialog = None;
    h.step();

    // The assistant; the clips as they were recorded lack the map all the same.
    let mut args = json!({ "format": "prores", "path": dir.join("chat.mov") });
    let why = try_call(h.state_mut(), "export_video", &args).unwrap_err();
    const SOUND: &str = "separated sound is not worked out yet, of “talk.mov”";
    assert!(why.contains(SOUND) && map(&why) && why.contains(LOST), "{why}");
    args["as_recorded"] = json!(true);
    let why = try_call(h.state_mut(), "export_video", &args).unwrap_err();
    assert!(!why.contains("separated sound") && map(&why) && why.contains(LOST), "{why}");
    args = json!({ "format": "prores", "path": dir.join("chat.mov"), "lost_agreed": true });
    let why = try_call(h.state_mut(), "export_video", &args).unwrap_err();
    assert!(why.contains(SOUND) && map(&why) && !why.contains(LOST), "{why}");
    assert_eq!(unsay(), 1);
    assert!(h.state().queue.jobs.is_empty());

    // With the map only the question is left, which the dialog has the answer to. One left from last time.
    h.state_mut().effects.mask = Some(0);
    settle(&mut h);
    analyze(&mut h, "Analyze for mask 1");
    h.state_mut().dialog = Some(Dialog::Export(Box::new(film.clone()), None));
    click(&mut h, "Add to queue");
    h.get_by_label_contains(PARTS);
    h.get_by_label_contains(LOST);
    assert!(h.state().queue.jobs.is_empty());
    shoot(&mut h, "maps-10-asks-and-parts");
    click(&mut h, "Export like this");
    assert!(h.state().dialog.is_none() && h.state().queue.jobs.len() == 1);
    let kept = || std::fs::read_dir(dir.join("config/queue")).map_or(0, Iterator::count);
    step_until(&mut h, "it is written down", |_| kept() > 0);
    if let Some(e) = h.state_mut().export.take() {
        e.cancel();
        let _ = e.wait(Duration::from_secs(60));
        std::mem::forget(e);
    }
    drop(h);
    let (mut app, rs) = common::gui::gpu_app_started(&dir, false).unwrap();
    app.maps.maker = maker;
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    step_until(&mut h, "it is read", |a| a.queue.jobs.len() == 1);
    assert_eq!(unsay(), 1);
    let depth = |p: &PathBuf| p.is_dir() && *p != hides;
    let maps = std::fs::read_dir(hides.parent().unwrap()).unwrap().map(|e| e.unwrap().path()).find(depth).unwrap();
    let aside = dir.join("aside");
    std::fs::rename(&maps, &aside).unwrap();
    let mut start = json!({ "action": "start", "export": h.state().queue.jobs[0].id });
    let why = try_call(h.state_mut(), "render_queue", &start).unwrap_err();
    assert!(why.contains("render_queue with separate") && map(&why) && why.contains(LOST), "{why}");
    start["as_recorded"] = json!(true);
    let why = try_call(h.state_mut(), "render_queue", &start).unwrap_err();
    let only = why.starts_with("Not started: ") && !why.contains("separated");
    assert!(only && map(&why) && why.contains(LOST), "{why}");
    assert!(matches!(h.state().queue.jobs[0].state, State::Kept), "nothing was begun");
    click(&mut h, "Start");
    step_until(&mut h, "it is tried", |a| a.queue.unfinished() == 0 && a.export.is_none());
    let State::Failed(why, _) = &h.state().queue.jobs[0].state else { panic!("made without its map") };
    assert!(map(why) && why.contains(LOST) && !dir.join("film.mov").exists(), "{why}");
    (0..3).for_each(|_| h.step());
    h.get_by_label_contains("Not exported: talk.mov at 0:00.0");
    h.get_by_label_contains(PARTS);
    shoot(&mut h, "maps-09-kept-and-parts");

    let _ = std::fs::remove_dir_all(&maps);
    std::fs::rename(&aside, &maps).unwrap();
    // The question alone: to the assistant, whose user has said that the sound may be as it is, and in the row.
    let why = try_call(h.state_mut(), "render_queue", &start).unwrap_err();
    assert!(why.contains(LOST) && why.ends_with("Export it like this?") && !map(&why), "{why}");
    let sound = json!({ "action": "start", "export": start["export"], "lost_agreed": true });
    let why = try_call(h.state_mut(), "render_queue", &sound).unwrap_err();
    assert!(why.contains("render_queue with separate") && !why.contains(LOST) && !map(&why), "{why}");
    assert_eq!(unsay(), 1);
    click(&mut h, "Retry");
    step_until(&mut h, "it is tried", |a| a.queue.unfinished() == 0 && a.export.is_none());
    (0..3).for_each(|_| h.step());
    h.get_by_label_contains("Not exported: talk.mov at 0:00.0: what the magic mask is on was not found in 18 frames");
    h.get_by_label_contains(PARTS);
    assert!(h.query_by_label("Retry").is_none() && !dir.join("film.mov").exists());
    shoot(&mut h, "maps-11-kept-asks");
    click(&mut h, "Export like this");
    step_until(&mut h, "the film", |a| a.queue.unfinished() == 0 && a.export.is_none());
    let State::Done(_, warnings) = &h.state().queue.jobs[0].state else { panic!("it was agreed to") };
    assert_eq!(warnings.iter().filter(|w| w.contains(PARTS)).count(), 1, "{warnings:?}");
}

/// What the row says and what an export says are the same, and the button both name is there: after a
/// change of the mask, and when a frame is damaged. Two open rows look each once.
#[test]
fn the_row_has_the_button_that_is_named() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("maps-named", "subject", Tab::Effects) else { return };
    let button = "Follow through the clip for mask 1";
    let named = |why: &str| assert!(why.contains("press Follow through the clip in the mask's settings"), "{why}");
    analyze(&mut h, button);
    assert!(h.query_by_label(button).is_none());
    exported(&mut h, &dir).unwrap();

    // Another click.
    let before = mask(&h, &clip);
    let mut fx = ClipFx::of(h.state().doc.project().clip(&clip).unwrap());
    let m = &mut fx.effects.as_mut().unwrap().masks.as_mut().unwrap()[0];
    m.clicks = Some(vec![splice_model::maps::Click { x: 20.0, y: 20.0, keep: true, ..Default::default() }]);
    run(&mut h, Command::SetFx(clip.clone(), Box::new(fx)));
    h.get_by_label_contains("before the mask was changed: the monitor shows the old one");
    assert!(seen(&h).0 > 3000, "the old one is shown");
    named(&exported(&mut h, &dir).unwrap_err());
    analyze(&mut h, button);
    assert_eq!(MADE.load(Ordering::SeqCst), 96, "it is another map");
    assert_ne!(mask(&h, &clip).map, before.map);
    exported(&mut h, &dir).unwrap();

    // A frame is damaged on the disk; the export meets it, and then the row knows it too.
    let id = mask(&h, &clip).map.unwrap().id;
    let folder = h.state_mut().shared_maps().root().join(&id);
    let run = std::fs::read_dir(folder)
        .unwrap()
        .flatten()
        .map(|f| f.path())
        .find(|p| p.extension().is_some_and(|e| e == "frames"));
    let run = run.unwrap();
    let mut bytes = std::fs::read(&run).unwrap();
    // (In the first frame's picture, behind its head.)
    bytes[100] ^= 0x20;
    std::fs::write(&run, bytes).unwrap();
    std::fs::File::options()
        .append(true)
        .open(&run)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    named(&exported(&mut h, &dir).unwrap_err());
    std::thread::sleep(Duration::from_millis(1100));
    settle(&mut h);
    h.get_by_label_contains("Not followed through 1 frame yet");
    analyze(&mut h, button);
    assert_eq!(MADE.load(Ordering::SeqCst), 97, "that one only");
    exported(&mut h, &dir).unwrap();
}

/// Two rows open at once (a mask's and a window's) do not throw each other's answer away: the file is
/// not read again for each frame of the interface.
#[test]
fn two_open_rows_look_once_each() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("maps-two", "depth", Tab::Effects) else { return };
    let mut c = (**h.state().doc.project().clip(&clip).unwrap()).clone();
    let correction = Some(Correction { exposure: Some(-3.0), ..Default::default() });
    let s = Secondary { window: Some(new_mask("depth")), correction, ..Default::default() };
    let id = secondary::add(&mut c, s).unwrap();
    run(&mut h, Command::SetGrade(clip.clone(), Box::new(grade::copy_grade(&c))));
    let looked = |h: &mut App<'_>, targets: &[Target]| {
        let before = h.state().maps.looked;
        for _ in 0..10 {
            targets.iter().for_each(|t| h.state_mut().map_stands(&clip, *t).map(drop).unwrap());
        }
        h.state().maps.looked - before
    };
    let mut fx = ClipFx::of(h.state().doc.project().clip(&clip).unwrap());
    fx.effects.as_mut().unwrap().masks.as_mut().unwrap()[0].far = Some(30.0);
    h.state_mut().run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
    assert_eq!(looked(&mut h, &[MASK, Target::Window(id)]), 2);
}
