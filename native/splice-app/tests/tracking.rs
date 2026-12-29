//! Tracking through scripted interface sessions on the software GPU: the track rows of a mask and
//! of a correction's window, their handles on the monitor, what ends a job and what does not, and
//! what a track does when its clip's grade is copied, its mask dragged or its thing lost.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, step_until};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{Focus, SpliceApp, Tab};
use splice_app::commands::{Command, KeyEdit, SelectMode};
use splice_app::effects::{ClipFx, Handle};
use splice_app::grade;
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_app::tracking::TrackEdit;
use splice_engine::track::Way;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::{Clip, ClipKind, Effects, Mask};
use splice_model::secondary::{self, Correction, Secondary};
use splice_model::track::{Target, Track};
use splice_model::{ClipId, FrameRate, Time};
use splice_testmedia::{Moving, moving};

type App<'a> = Harness<'a, SpliceApp>;

const MASK: Target = Target::Mask(0);
const WINDOW: Target = Target::Window(1);
const FORWARD: &str = "Track mask 1 forward from the playhead";

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn rate() -> FrameRate {
    FrameRate::new(24, 1).unwrap()
}

fn time(frame: i64) -> Time {
    rate().frames(frame)
}

type At = [f64; 4];

fn along(t: f64) -> At {
    [120.0 + 7.0 * t, 150.0 + t, 1.0, 0.0]
}

fn film(dir: &Path, name: &str, scene: Moving) -> PathBuf {
    let path = dir.join(name);
    moving(&path, &scene, &["-c:v", "libx264", "-crf", "12", "-pix_fmt", "yuv420p"]);
    path
}

/// An ellipse on the thing where it is at `at`.
fn on(at: At) -> Mask {
    let percent = |v: f64, of: f64| Some((v + 0.5) / of * 100.0);
    Mask {
        x: percent(at[0], 640.0),
        y: percent(at[1], 360.0),
        width: Some(100.0 / 6.4),
        height: Some(100.0 / 3.6),
        feather: None,
        ..splice_app::effects::new_mask("ellipse")
    }
}

/// `media` on V1, its clip selected, with a mask and a correction's window on the thing where it
/// is at the first frame, and the page `tab` open.
fn opened<'a>(dir: &Path, media: &Path, at: At, tab: Tab) -> Option<(App<'a>, ClipId)> {
    let (mut app, rs) = gpu_app(dir)?;
    app.run(Command::NewProject { name: "Tracking".into(), width: 640, height: 360, rate: rate() }).unwrap();
    let clip = placed(&mut app, media);
    let fx = Effects { masks: Some(vec![on(at)]), ..Default::default() };
    app.run(Command::SetFx(clip.clone(), Box::new(ClipFx { effects: Some(fx), ..Default::default() }))).unwrap();
    let mut c = (**app.doc.project().clip(&clip).unwrap()).clone();
    let correction = Some(Correction { exposure: Some(1.0), ..Default::default() });
    let s = Secondary { window: Some(on(at)), correction, ..Default::default() };
    app.secondaries.open = Some(secondary::add(&mut c, s).unwrap());
    app.run(Command::SetGrade(clip.clone(), Box::new(grade::copy_grade(&c)))).unwrap();
    if tab == Tab::Effects {
        app.effects.mask = Some(0);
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
    Some((h, clip))
}

/// Appends a file to V1 and selects its clip, the playhead on its first frame.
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

fn click(h: &mut App<'_>, label: &str) {
    h.get_by_label(label).click();
    settle(h);
}

/// Clicks a button, the frames that takes and no more.
fn press_on(h: &mut App<'_>, label: &str) {
    h.get_by_label(label).click();
    (0..3).for_each(|_| h.step());
}

/// Clicks a button that starts tracking, and waits for the end.
fn track(h: &mut App<'_>, label: &str) {
    press_on(h, label);
    step_until(h, "the track", |a| !a.tracking_now());
    settle(h);
}

fn run(h: &mut App<'_>, c: Command) {
    h.state_mut().run(c).unwrap();
    settle(h);
}

fn go(h: &mut App<'_>, frame: i64) {
    run(h, Command::Seek(time(frame)));
}

fn point(h: &mut App<'_>, pos: Pos2, pressed: bool) {
    h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    h.step();
}

/// Presses on `from` and moves to `to`, the button still down.
fn hold(h: &mut App<'_>, from: Pos2, to: Pos2) {
    h.event(Event::PointerMoved(from));
    h.step();
    point(h, from, true);
    for i in 1..=8 {
        h.event(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
}

fn drag(h: &mut App<'_>, from: Pos2, to: Pos2) {
    hold(h, from, to);
    point(h, to, false);
    settle(h);
}

fn clip_of(h: &App<'_>, id: &ClipId) -> Clip {
    (**h.state().doc.project().clip(id).unwrap()).clone()
}

fn mask_of(h: &App<'_>, id: &ClipId, target: Target) -> Mask {
    target.of(&clip_of(h, id)).unwrap().clone()
}

fn track_of(h: &App<'_>, id: &ClipId, target: Target) -> Option<Track> {
    mask_of(h, id, target).track
}

fn depth(h: &App<'_>) -> usize {
    h.state().doc.editor.undo_depth()
}

fn says(h: &App<'_>, text: &str) -> bool {
    h.query_all_by_label_contains(text).next().is_some()
}

fn status(h: &App<'_>) -> String {
    h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
}

/// Where the handle in the middle of the open mask or window is, pixels of the picture.
fn middle(h: &mut App<'_>, target: Target) -> [f64; 2] {
    let at = handle(h, target, Handle::Move);
    let (a, b) = (h.state_mut().picture_point(0.0, 0.0).unwrap(), h.state_mut().picture_point(1.0, 1.0).unwrap());
    [f64::from((at.x - a.x) / (b.x - a.x)) * 640.0 - 0.5, f64::from((at.y - a.y) / (b.y - a.y)) * 360.0 - 0.5]
}

fn handle(h: &mut App<'_>, target: Target, which: Handle) -> Pos2 {
    let all = match target {
        Target::Mask(_) => h.state_mut().mask_handles(),
        Target::Window(_) => h.state().window_handles(),
    };
    all.expect("handles on the monitor").iter().find(|(k, _)| *k == which).unwrap().1
}

/// The handle is on the thing, `by` pixels off it.
fn is_on(h: &mut App<'_>, target: Target, at: At, by: [f64; 2]) {
    let m = middle(h, target);
    let off = (m[0] - at[0] - by[0]).hypot(m[1] - at[1] - by[1]);
    assert!(off < 1.0, "{m:?} is not on {at:?} + {by:?}");
}

#[test]
fn a_correction_s_window_follows_and_stays_the_user_s() {
    let _one = serial();
    let dir = common::scratch("track-window");
    let media = film(&dir, "a.mp4", Moving { thing: &along, ..Default::default() });
    let Some((mut h, clip)) = opened(&dir, &media, along(10.0), Tab::Colour) else { return };
    go(&mut h, 10);
    // Chosen before there is a track: no edit, and the track has it. (Both are on to begin with.)
    let none = depth(&h);
    click(&mut h, "Correction 1 window follows size");
    let (steps, was) = (depth(&h), mask_of(&h, &clip, WINDOW));
    assert_eq!(steps, none);
    track(&mut h, "Track Correction 1 window both ways from the playhead");
    // One step; the window's own values as they were; only this window.
    assert_eq!(depth(&h), steps + 1);
    let now = mask_of(&h, &clip, WINDOW);
    assert_eq!(Mask { track: None, ..now.clone() }, was);
    let flags = now.track.as_ref().map(|t| (t.scale, t.rotation));
    assert_eq!(flags, Some((None, Some(true))));
    assert_eq!(track_of(&h, &clip, MASK), None);
    assert!(says(&h, "Tracked Correction 1 window over 48 frames"));
    assert!(says(&h, "Tracked 01:00:00:00 – 01:00:01:23"));
    // (Both ways it comes back to where it began.)
    assert_eq!(h.state().doc.editor.time, time(10));
    for i in [0, 24, 47] {
        go(&mut h, i);
        is_on(&mut h, WINDOW, along(i as f64), [0.0; 2]);
    }
    // Dragged elsewhere, it goes on following from there, by the same track.
    go(&mut h, 20);
    let from = handle(&mut h, WINDOW, Handle::Move);
    let point = h.state_mut().picture_point(0.0, 0.0).unwrap();
    let per = (h.state_mut().picture_point(1.0, 1.0).unwrap().x - point.x) / 640.0;
    drag(&mut h, from, from + vec2(24.0, -16.0) * per);
    is_on(&mut h, WINDOW, along(20.0), [24.0, -16.0]);
    let moved = mask_of(&h, &clip, WINDOW);
    assert!(moved.track.as_ref().unwrap().same(now.track.as_ref().unwrap()));
    let by = (moved.x.unwrap() - was.x.unwrap()) * 6.4;
    assert!((by - 24.0).abs() < 0.5, "{by}");
    go(&mut h, 44);
    is_on(&mut h, WINDOW, along(44.0), [24.0, -16.0]);
    // Deleted: it stands where the user has put it.
    let steps = depth(&h);
    click(&mut h, "Delete Correction 1 window's track");
    assert_eq!((depth(&h), track_of(&h, &clip, WINDOW)), (steps + 1, None));
    is_on(&mut h, WINDOW, along(10.0), [24.0, -16.0]);
    run(&mut h, Command::Action(Action::Undo));
    assert!(track_of(&h, &clip, WINDOW).unwrap().same(now.track.as_ref().unwrap()));
}

#[test]
fn a_mask_is_stepped_and_grows_and_turns_when_asked() {
    let _one = serial();
    let dir = common::scratch("track-mask");
    let thing = |t: f64| [200.0 + 4.0 * t, 180.0, 1.0 + 0.012 * t, 0.012 * t];
    let media = film(&dir, "a.mp4", Moving { thing: &thing, ..Default::default() });
    let Some((mut h, clip)) = opened(&dir, &media, thing(5.0), Tab::Effects) else { return };
    go(&mut h, 5);
    // By the keyboard alone, one frame at a time: the playhead goes along.
    let next = "Track mask 1 one frame forward";
    for i in 6..=8 {
        h.get_by_label(next).focus();
        h.step();
        press(&mut h, Modifiers::NONE, Key::Enter);
        step_until(&mut h, "the step", |a| !a.tracking_now());
        settle(&mut h);
        assert_eq!(h.state().doc.editor.time, time(i));
        is_on(&mut h, MASK, thing(i as f64), [0.0; 2]);
    }
    let list = track_of(&h, &clip, MASK).unwrap();
    assert_eq!(list.spans().len(), 1);
    assert_eq!(list.runs.iter().map(|r| r.path.list().len()).sum::<usize>(), 4);
    go(&mut h, 5);
    track(&mut h, "Track mask 1 one frame back");
    assert_eq!(h.state().doc.editor.time, time(4));
    track(&mut h, FORWARD);
    assert_eq!(h.state().doc.editor.time, time(47), "it is where the tracking ended");
    // Its size and rotation are followed, until one is not wanted.
    go(&mut h, 40);
    let width = |h: &mut App<'_>| {
        let (a, b) = (handle(h, MASK, Handle::Size(-1.0, -1.0)), handle(h, MASK, Handle::Size(1.0, 1.0)));
        a.distance(b)
    };
    let tilt = |h: &mut App<'_>| {
        let (a, b) = (handle(h, MASK, Handle::Size(-1.0, -1.0)), handle(h, MASK, Handle::Size(1.0, -1.0)));
        (b - a).angle()
    };
    let (large, steps) = (width(&mut h), depth(&h));
    let (turned, is) = (f64::from(tilt(&mut h)), thing(40.0)[3] - thing(5.0)[3]);
    assert!((turned - is).abs() < 0.02, "{turned}, not {is}");
    click(&mut h, "mask 1 follows size");
    assert_eq!(depth(&h), steps + 1);
    let grown = f64::from(large / width(&mut h));
    let is = thing(40.0)[2] / thing(5.0)[2];
    assert!((grown - is).abs() < 0.02, "{grown}, not {is}");
    assert!((f64::from(tilt(&mut h)) - turned).abs() < 1e-3);
    click(&mut h, "mask 1 follows rotation");
    assert!(tilt(&mut h).abs() < 1e-3);
    click(&mut h, "mask 1 follows size");
    click(&mut h, "mask 1 follows rotation");
    // Its size dragged on the grown mask: the corner stays under the pointer.
    let from = handle(&mut h, MASK, Handle::Size(1.0, 1.0));
    let to = from + vec2(20.0, 14.0);
    drag(&mut h, from, to);
    let at = handle(&mut h, MASK, Handle::Size(1.0, 1.0));
    assert!(at.distance(to) < 1.5, "{at:?}, not {to:?}");
}

/// What ends a job, and what it goes on through. (Each change is made before the next frame of
/// the interface, whichever is done first.)
#[test]
fn a_job_ends_when_its_clip_shows_something_else() {
    let _one = serial();
    let dir = common::scratch("track-cancel");
    let media = film(&dir, "a.mp4", Moving { thing: &along, ..Default::default() });
    let other = film(&dir, "b.mp4", Moving { thing: &|_| [300.0, 100.0, 1.0, 0.0], ..Default::default() });
    let Some((mut h, clip)) = opened(&dir, &media, along(0.0), Tab::Effects) else { return };
    let start = |h: &mut App<'_>| {
        go(h, 0);
        h.state_mut().run(Command::Track(TrackEdit::Start(clip.clone(), MASK, Way::Forward))).unwrap();
        assert!(h.state().tracking_now());
    };
    let fx = |h: &App<'_>, f: &dyn Fn(&mut Vec<Mask>)| {
        let mut fx = ClipFx::of(&clip_of(h, &clip));
        f(fx.effects.as_mut().unwrap().masks.as_mut().unwrap());
        Command::SetFx(clip.clone(), Box::new(fx))
    };
    let id = common::media_id(h.state(), &media);
    let ends: Vec<(&str, Vec<Command>)> = vec![
        ("another part", vec![Command::Seek(time(20)), Command::Action(Action::AddEdit)]),
        ("another part", vec![Command::SetSpeed(clip.clone(), 0.5)]),
        ("another file", vec![Command::Relink(id, other)]),
        ("the mask is gone", vec![fx(&h, &|m| m.clear())]),
        ("the mask was changed", vec![fx(&h, &|m| m.push(m[0].clone()))]),
        ("the mask was changed", vec![fx(&h, &|m| m[0].shape = "rectangle".into())]),
        ("its clip is gone", vec![Command::Action(Action::Delete)]),
    ];
    for (why, changes) in ends {
        start(&mut h);
        let undo = depth(&h);
        for c in changes {
            h.state_mut().run(c).unwrap();
        }
        h.step();
        assert!(!h.state().tracking_now(), "{why}");
        assert!(status(&h).contains(why), "{:?}, not {why}", status(&h));
        std::thread::sleep(Duration::from_millis(50));
        h.step();
        let c = h.state().doc.project().clip(&clip).cloned();
        assert!(c.is_none_or(|c| MASK.of(&c).is_none_or(|m| m.track.is_none())), "{why}");
        while depth(&h) > undo {
            h.state_mut().run(Command::Action(Action::Undo)).unwrap();
        }
        run(&mut h, Command::Select(vec![clip.clone()], SelectMode::Replace));
        h.state_mut().effects.mask = Some(0);
    }
    // Elsewhere on the timeline, another grade, the mask nudged: it goes on, and keeps those.
    start(&mut h);
    let nudged = fx(&h, &|m| m[0].x = m[0].x.map(|x| x + 1.0));
    h.state_mut().run(nudged).unwrap();
    h.state_mut().run(Command::SetColour(clip.clone(), None)).unwrap();
    h.state_mut().run(Command::Action(Action::Nudge1Forward)).unwrap();
    step_until(&mut h, "the track", |a| !a.tracking_now());
    let c = clip_of(&h, &clip);
    assert!(c.color.is_none() && c.start > Time::ZERO, "{c:?}");
    let m = MASK.of(&c).unwrap();
    assert_eq!(m.x, on(along(0.0)).x.map(|x| x + 1.0));
    assert!(m.track.is_some());
    // Another document, even one that has the same clip of the same file: nothing of it.
    let saved = dir.join("same.splice");
    h.state_mut().run(Command::SaveAs(saved.clone())).unwrap();
    common::settle(h.state_mut());
    let track = MASK.of(&clip_of(&h, &clip)).unwrap().track.clone();
    h.state_mut().run(Command::Action(Action::Nudge1Back)).unwrap();
    start(&mut h);
    h.state_mut().run(Command::Open(saved)).unwrap();
    assert!(!h.state().tracking_now());
    for _ in 0..20 {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(MASK.of(&clip_of(&h, &clip)).unwrap().track, track);
}

#[test]
fn a_result_waits_for_a_drag_and_stop_keeps_what_there_is() {
    let _one = serial();
    let dir = common::scratch("track-drag");
    let media = film(&dir, "a.mp4", Moving { thing: &along, ..Default::default() });
    let Some((mut h, clip)) = opened(&dir, &media, along(0.0), Tab::Effects) else { return };
    let from = handle(&mut h, MASK, Handle::Move);
    press_on(&mut h, FORWARD);
    hold(&mut h, from, from + vec2(30.0, 0.0));
    step_until(&mut h, "the end of the work", |a| a.tracking_progress() == Some(1.0));
    std::thread::sleep(Duration::from_millis(100));
    h.step();
    assert!(h.state().tracking_now() && track_of(&h, &clip, MASK).is_none());
    let steps = depth(&h);
    point(&mut h, from + vec2(30.0, 0.0), false);
    step_until(&mut h, "the track", |a| !a.tracking_now());
    let m = mask_of(&h, &clip, MASK);
    assert!(m.track.is_some() && m.x.unwrap() > on(along(0.0)).x.unwrap() + 2.0, "{m:?}");
    assert_eq!(depth(&h), steps + 2);
    // Stopped by hand: a shorter track, and no error.
    let long = film(&dir, "long.mp4", Moving { frames: 240, thing: &|t| along(t / 6.0), ..Default::default() });
    let second = placed(h.state_mut(), &long);
    let effects = Some(Effects { masks: Some(vec![on(along(0.0))]), ..Default::default() });
    let fx = ClipFx { effects, ..Default::default() };
    run(&mut h, Command::SetFx(second.clone(), Box::new(fx)));
    press_on(&mut h, FORWARD);
    step_until(&mut h, "a few frames", |a| a.tracking_progress().is_some_and(|p| p > 0.03));
    h.step();
    assert!(says(&h, "Tracking mask 1…"));
    press_on(&mut h, "Stop tracking");
    let stop = Instant::now();
    step_until(&mut h, "the stop", |a| !a.tracking_now());
    h.step();
    // The second click of a double click on Stop hits nothing that has come to its place.
    let steps = depth(&h);
    h.get_by_label("mask 1 follows size").click();
    h.step();
    if stop.elapsed() < Duration::from_millis(400) {
        assert_eq!(depth(&h), steps);
    }
    std::thread::sleep(Duration::from_millis(500));
    settle(&mut h);
    let list = track_of(&h, &second, MASK).expect("what was followed is kept");
    let frames = list.runs[0].path.list().len();
    assert!((3..240).contains(&frames), "{frames}");
    assert!(says(&h, &format!("Tracked mask 1 over {frames} frames. You stopped it at")));
    assert!(says(&h, "from there it stands still"));
    // Again: what there was goes on from where the second one is stopped.
    let (size, steps) = (track_of(&h, &second, MASK).unwrap().scale, depth(&h));
    let start = clip_of(&h, &second).start;
    run(&mut h, Command::Seek(start));
    track(&mut h, FORWARD);
    run(&mut h, Command::Seek(start));
    press_on(&mut h, FORWARD);
    step_until(&mut h, "a few frames", |a| a.tracking_progress().is_some_and(|p| p > 0.03));
    press_on(&mut h, "Stop tracking");
    step_until(&mut h, "the stop", |a| !a.tracking_now());
    settle(&mut h);
    assert!(says(&h, "from there the old track goes on"), "{}", status(&h));
    let all = track_of(&h, &second, MASK).unwrap();
    assert_eq!((all.spans().len(), all.runs[0].path.list().len(), all.scale), (1, 240, size));
    while depth(&h) > steps {
        run(&mut h, Command::Action(Action::Undo));
    }
    assert_eq!(track_of(&h, &second, MASK).unwrap().runs[0].path.list().len(), frames);
    // Past its end it stands still, and the panel says so.
    run(&mut h, Command::Seek(start + time(239)));
    assert!(says(&h, "Not tracked at this frame"));
    run(&mut h, Command::Seek(start + time(1)));
    assert!(!says(&h, "Not tracked at this frame"));
}

#[test]
fn a_thing_that_is_lost_is_said_and_mended() {
    let _one = serial();
    let dir = common::scratch("track-lost");
    let thing = |t: f64| [300.0 + 12.0 * t, 180.0, 1.0, 0.0];
    let media = film(&dir, "a.mp4", Moving { thing: &thing, ..Default::default() });
    let Some((mut h, clip)) = opened(&dir, &media, thing(0.0), Tab::Effects) else { return };
    track(&mut h, FORWARD);
    assert!(says(&h, "it leaves the picture there"));
    let t = track_of(&h, &clip, MASK).unwrap();
    let last = t.runs[0].path.list().len() as i64 - 1;
    assert!((24..32).contains(&last), "{last}");
    click(&mut h, &format!("Go to 01:00:01:{:02}", last - 24));
    assert_eq!(h.state().doc.editor.time, time(last));
    is_on(&mut h, MASK, thing(last as f64), [0.0; 2]);
    // Said to have drifted: a keyframe where it was right, moved at a later frame, tracked on.
    go(&mut h, 8);
    for field in ["x", "y"] {
        let prop = grade::mask_prop(0, field).unwrap().name;
        run(&mut h, Command::Key { clip: clip.clone(), prop, edit: KeyEdit::Animate(true) });
    }
    go(&mut h, 16);
    let from = handle(&mut h, MASK, Handle::Move);
    drag(&mut h, from, from + vec2(0.0, 18.0));
    let by = middle(&mut h, MASK)[1] - thing(16.0)[1];
    assert!(by > 5.0, "{by}");
    track(&mut h, FORWARD);
    for (i, by) in [(0, 0.0), (8, 0.0), (12, by / 2.0), (16, by), (22, by)] {
        go(&mut h, i);
        is_on(&mut h, MASK, thing(i as f64), [0.0, by]);
    }
}

#[test]
fn only_what_is_between_in_and_out_is_tracked_again() {
    let _one = serial();
    let dir = common::scratch("track-marks");
    let media = film(&dir, "a.mp4", Moving { thing: &along, ..Default::default() });
    let Some((mut h, clip)) = opened(&dir, &media, along(0.0), Tab::Effects) else { return };
    let between = "Only between In and Out";
    assert!(h.query_by_label(between).is_none());
    track(&mut h, FORWARD);
    let was = track_of(&h, &clip, MASK).unwrap();
    h.state_mut().focus = Focus::Program;
    for (i, a) in [(20, Action::MarkIn), (29, Action::MarkOut)] {
        go(&mut h, i);
        run(&mut h, Command::Action(a));
    }
    click(&mut h, between);
    go(&mut h, 10);
    press_on(&mut h, FORWARD);
    assert!(!h.state().tracking_now() && status(&h).contains("between the In and Out points"), "{}", status(&h));
    go(&mut h, 24);
    track(&mut h, "Track mask 1 both ways from the playhead");
    assert!(says(&h, "Tracked mask 1 over 10 frames."));
    let now = track_of(&h, &clip, MASK).unwrap();
    let count = |t: &Track| t.runs.iter().map(|r| r.path.list().len()).sum::<usize>();
    assert_eq!((count(&now), now.spans()), (count(&was), was.spans()));
    for i in [5, 19, 20, 29, 30, 47] {
        go(&mut h, i);
        is_on(&mut h, MASK, along(i as f64), [0.0; 2]);
    }
}

#[test]
fn what_cannot_be_tracked_is_refused_with_a_reason() {
    let _one = serial();
    let dir = common::scratch("track-refused");
    let media =
        film(&dir, "flat.mp4", Moving { thing: &|_| [320.0, 180.0, 1.0, 0.0], contrast: 0.0, ..Default::default() });
    let Some((mut h, clip)) = opened(&dir, &media, [100.0, 100.0, 1.0, 0.0], Tab::Effects) else { return };
    let steps = depth(&h);
    track(&mut h, FORWARD);
    assert!(says(&h, "There is nothing to hold on to under this mask"));
    assert_eq!((depth(&h), track_of(&h, &clip, MASK)), (steps, None));
    let refused = |h: &mut App<'_>, text: &str| {
        let e = h.state_mut().run(Command::Track(TrackEdit::Start(clip.clone(), MASK, Way::Forward))).unwrap_err();
        assert!(e.contains(text), "{e}");
        assert!(!h.state().tracking_now());
    };
    // A second one at the same time.
    h.state_mut().run(Command::Track(TrackEdit::Start(clip.clone(), MASK, Way::Forward))).unwrap();
    let e = h.state_mut().run(Command::Track(TrackEdit::Start(clip.clone(), MASK, Way::Forward))).unwrap_err();
    assert!(e.contains("already"), "{e}");
    step_until(&mut h, "the first", |a| !a.tracking_now());
    // A locked track, before the work and not after it.
    let lane = clip_of(&h, &clip).track;
    let lock = |on| Command::TrackLock(lane, on);
    h.state_mut().run(lock(true)).unwrap();
    refused(&mut h, "Unlock video track 1");
    h.state_mut().run(lock(false)).unwrap();
    // Only a proxy is left of it.
    let mut next = h.state().doc.project().to_project();
    let mut m = (*next.media[0]).clone();
    m.original_src = Some(dir.join("gone.mov").to_string_lossy().into());
    m.path = None;
    next.media[0] = std::sync::Arc::new(m);
    let ctx = splice_model::edit::ops::Ctx { time: Time::ZERO, selected: None, linking: false, block: None };
    h.state_mut().edit(|p, _, _| splice_model::edit::commit(p, next, ctx)).unwrap();
    refused(&mut h, "only its proxy");
    // An adjustment clip has no picture of its own: its row says so.
    h.state_mut().run(Command::NewAdjustment { lane: None, at: Time::ZERO }).unwrap();
    let own = h.state().doc.editor.selected.clone().unwrap();
    let fx = Effects { masks: Some(vec![on(along(0.0))]), ..Default::default() };
    run(&mut h, Command::SetFx(own, Box::new(ClipFx { effects: Some(fx), ..Default::default() })));
    assert!(says(&h, "Tracking: Only a clip of a video file has something to follow."));
    assert!(h.query_by_label(FORWARD).is_none());
}

#[test]
fn a_pasted_grade_brings_its_track_only_to_the_same_file() {
    let _one = serial();
    let dir = common::scratch("track-paste");
    let media = film(&dir, "a.mp4", Moving { thing: &along, frames: 24, ..Default::default() });
    let other = film(&dir, "b.mp4", Moving { frames: 24, ..Default::default() });
    let Some((mut h, clip)) = opened(&dir, &media, along(0.0), Tab::Colour) else { return };
    track(&mut h, "Track Correction 1 window forward from the playhead");
    let of = track_of(&h, &clip, WINDOW);
    assert!(of.is_some());
    let same = placed(h.state_mut(), &media);
    let foreign = placed(h.state_mut(), &other);
    run(&mut h, Command::CopyGrade(clip.clone()));
    run(&mut h, Command::PasteGrade(vec![same.clone(), foreign.clone()]));
    // (The same places; but it is a copy, on a thing of its own.)
    let (made, had) = (track_of(&h, &same, WINDOW).unwrap(), of.clone().unwrap());
    assert!(made.measured_as(&had) && !made.same_thing(&had), "{made:?}");
    let window = mask_of(&h, &foreign, WINDOW);
    assert_eq!(window, Mask { track: None, ..mask_of(&h, &clip, WINDOW) });
    // The same clip under another file: nothing follows, the panel says why.
    run(&mut h, Command::Select(vec![clip.clone()], SelectMode::Replace));
    go(&mut h, 12);
    is_on(&mut h, WINDOW, along(12.0), [0.0; 2]);
    let id = common::media_id(h.state(), &media);
    run(&mut h, Command::Relink(id, other));
    assert_eq!(track_of(&h, &clip, WINDOW), of);
    assert!(says(&h, "another file than the one it was tracked in"));
    is_on(&mut h, WINDOW, along(0.0), [0.0; 2]);
}

/// The mask dragged back onto the thing at one frame, and tracked on from there: what was tracked
/// before that frame is drawn where it was. No keyframe is needed.
#[test]
fn put_right_by_hand_at_a_frame_the_part_before_it_stays() {
    let _one = serial();
    let dir = common::scratch("track-put-right");
    let media = film(&dir, "a.mp4", Moving { thing: &along, ..Default::default() });
    let Some((mut h, clip)) = opened(&dir, &media, along(0.0), Tab::Effects) else { return };
    track(&mut h, FORWARD);
    let move_by = |h: &mut App<'_>, by: [f32; 2]| {
        let from = handle(h, MASK, Handle::Move);
        drag(h, from, from + vec2(by[0], by[1]));
    };
    let off = |h: &mut App<'_>, frame: i64| {
        go(h, frame);
        let (m, is) = (middle(h, MASK), along(frame as f64));
        [m[0] - is[0], m[1] - is[1]]
    };
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]) < 1.0;
    // Twice at frame 16, and tracked on.
    go(&mut h, 16);
    move_by(&mut h, [6.0, 0.0]);
    move_by(&mut h, [0.0, 18.0]);
    let by = off(&mut h, 16);
    assert!(by[0] > 1.0 && by[1] > 5.0, "{by:?}");
    // (Until then all of it has moved.)
    assert!(near(off(&mut h, 8), by));
    go(&mut h, 16);
    track(&mut h, FORWARD);
    for (frame, by) in [(0, [0.0; 2]), (8, [0.0; 2]), (15, [0.0; 2]), (16, by), (30, by), (47, by)] {
        let is = off(&mut h, frame);
        assert!(near(is, by), "frame {frame}: {is:?}, not {by:?}");
    }
    // Undone, and tracked again: the drag is what it was. Undone and done again by Redo, too.
    let right = [(0, [0.0; 2]), (8, [0.0; 2]), (15, [0.0; 2]), (16, by), (47, by)];
    let holds = |h: &mut App<'_>, what: &str| {
        for (frame, by) in right {
            let is = off(h, frame);
            assert!(near(is, by), "{what}, frame {frame}: {is:?}, not {by:?}");
        }
    };
    run(&mut h, Command::Action(Action::Undo));
    assert!(near(off(&mut h, 8), by));
    go(&mut h, 16);
    track(&mut h, FORWARD);
    holds(&mut h, "undone and tracked again");
    for a in [Action::Undo, Action::Undo, Action::Redo] {
        run(&mut h, Command::Action(a));
    }
    go(&mut h, 16);
    track(&mut h, FORWARD);
    holds(&mut h, "the drag done again");
    // The other way: at frame 30, and what is after it stays.
    go(&mut h, 30);
    move_by(&mut h, [0.0, -18.0]);
    let back = off(&mut h, 30);
    track(&mut h, "Track mask 1 backward from the playhead");
    for (frame, by) in [(0, back), (20, back), (30, back), (31, by), (47, by)] {
        let is = off(&mut h, frame);
        assert!(near(is, by), "frame {frame}: {is:?}, not {by:?}");
    }
    // Moved, and tracked on from another frame: moved everywhere, as it was shown. And one that
    // was undone counts for nothing.
    go(&mut h, 10);
    move_by(&mut h, [0.0, -18.0]);
    go(&mut h, 40);
    move_by(&mut h, [0.0, 18.0]);
    run(&mut h, Command::Action(Action::Undo));
    run(&mut h, Command::Action(Action::Undo));
    go(&mut h, 40);
    track(&mut h, FORWARD);
    assert!(near(off(&mut h, 35), by));
    go(&mut h, 40);
    move_by(&mut h, [0.0, 18.0]);
    let more = off(&mut h, 35);
    go(&mut h, 42);
    track(&mut h, FORWARD);
    assert!(more[1] > by[1] + 5.0 && near(off(&mut h, 35), more) && near(off(&mut h, 46), more));
    assert!(track_of(&h, &clip, MASK).is_some());
}

/// Where the new track loses the thing the old one is taken away, and that is said; where it
/// cannot begin, the old one is as it was, and that is said too.
#[test]
fn an_old_track_is_not_left_behind_unsaid() {
    let _one = serial();
    let dir = common::scratch("track-left");
    let thing = |t: f64| [300.0 + 12.0 * t, 180.0, 1.0, 0.0];
    let media = film(&dir, "a.mp4", Moving { thing: &thing, ..Default::default() });
    let Some((mut h, clip)) = opened(&dir, &media, thing(0.0), Tab::Effects) else { return };
    track(&mut h, FORWARD);
    assert!(!says(&h, "removed"));
    let right = track_of(&h, &clip, MASK).unwrap();
    // As a track that did not notice: it stays in the picture to the end.
    let mut list = right.runs[0].path.list().to_vec();
    let last = *list.last().unwrap();
    let step = list[1].time - list[0].time;
    let lost = 48 - list.len() as i64;
    (1..=lost).for_each(|i| list.push(splice_model::track::Sample { time: last.time + i * step, ..last }));
    let mut wrong = right.clone();
    wrong.runs[0].path = splice_model::track::Samples::new(&list).unwrap();
    let mut fx = ClipFx::of(&clip_of(&h, &clip));
    fx.effects.as_mut().unwrap().masks.as_mut().unwrap()[0].track = Some(wrong.clone());
    run(&mut h, Command::SetFx(clip.clone(), Box::new(fx)));
    assert!(says(&h, "Tracked 01:00:00:00 – 01:00:01:23"));
    go(&mut h, 5);
    track(&mut h, FORWARD);
    assert!(says(&h, "it leaves the picture there"));
    assert!(
        says(&h, &format!("What the old track had beyond that is removed ({lost} frames). Undo brings them back.")),
        "{}",
        status(&h)
    );
    assert_eq!(track_of(&h, &clip, MASK).unwrap().spans(), right.spans());
    run(&mut h, Command::Seek(time(47)));
    assert!(says(&h, "Not tracked at this frame"));
    // Begun where there is nothing: refused, nothing is changed.
    run(&mut h, Command::Action(Action::Undo));
    go(&mut h, 46);
    let mut fx = ClipFx::of(&clip_of(&h, &clip));
    fx.effects.as_mut().unwrap().masks.as_mut().unwrap()[0].x = Some(-100.0);
    run(&mut h, Command::SetFx(clip.clone(), Box::new(fx)));
    let steps = depth(&h);
    track(&mut h, FORWARD);
    assert!(says(&h, "What was tracked before is as it was."), "{}", status(&h));
    assert!(depth(&h) == steps && track_of(&h, &clip, MASK).unwrap().same(&wrong));
    assert_eq!(h.state().doc.editor.time, time(46));
}

/// While it tracks the monitor goes along with the mask on the thing, until the user goes
/// elsewhere.
#[test]
fn the_monitor_goes_along() {
    let _one = serial();
    let dir = common::scratch("track-along");
    let slow = |t: f64| along(t / 6.0);
    let media = film(&dir, "long.mp4", Moving { frames: 240, thing: &slow, ..Default::default() });
    let Some((mut h, clip)) = opened(&dir, &media, slow(0.0), Tab::Effects) else { return };
    let on = |h: &mut App<'_>, elsewhere: Option<i64>| {
        go(h, 0);
        press_on(h, FORWARD);
        let mut seen = Vec::new();
        while h.state().tracking_now() {
            h.step();
            let a = h.state();
            let at = a.doc.editor.time;
            if a.program.renderer.shown() == Some((at, false)) && at > Time::ZERO && seen.last() != Some(&at) {
                seen.push(at);
                let frame = rate().frame_floor(at);
                let m = middle(h, MASK);
                let is = slow(frame as f64);
                // (The step that ends it writes the track into the project as well.)
                if h.state().tracking_now() {
                    // Nothing of it is in the project yet.
                    assert!(track_of(h, &clip, MASK).is_none());
                    assert!((m[0] - is[0]).hypot(m[1] - is[1]) < 1.5, "frame {frame}: {m:?}, not {is:?}");
                }
                if let Some(to) = elsewhere {
                    h.state_mut().run(Command::Seek(time(to))).unwrap();
                    step_until(h, "the track", |a| !a.tracking_now());
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        seen.len()
    };
    let seen = on(&mut h, None);
    assert!(seen >= 2, "{seen}");
    assert_eq!(h.state().doc.editor.time, time(239));
    run(&mut h, Command::Action(Action::Undo));
    on(&mut h, Some(7));
    assert_eq!(h.state().doc.editor.time, time(7));
}

/// A mask and another, and a window, each put right at the same frame before any is tracked on; and
/// the project closed and opened in between: each has its own part that stays.
#[test]
fn each_is_put_right_for_itself_and_the_project_remembers_it() {
    let _one = serial();
    let dir = common::scratch("track-each");
    let media = film(&dir, "a.mp4", Moving { thing: &along, ..Default::default() });
    let Some((mut h, clip)) = opened(&dir, &media, along(0.0), Tab::Effects) else { return };
    let mut fx = ClipFx::of(&clip_of(&h, &clip));
    fx.effects.as_mut().unwrap().masks.as_mut().unwrap().push(on(along(0.0)));
    run(&mut h, Command::SetFx(clip.clone(), Box::new(fx)));
    let all = [MASK, Target::Mask(1), WINDOW];
    let forward = |h: &mut App<'_>, target: Target, frame: i64| {
        go(h, frame);
        h.state_mut().run(Command::Track(TrackEdit::Start(clip.clone(), target, Way::Forward))).unwrap();
        step_until(h, "the track", |a| !a.tracking_now());
        settle(h);
    };
    for target in all {
        forward(&mut h, target, 0);
    }
    // Moved while it is tracked again: that goes on, and what it finds is for the mask as it is now.
    let steps = depth(&h);
    go(&mut h, 0);
    h.state_mut().run(Command::Track(TrackEdit::Start(clip.clone(), MASK, Way::Forward))).unwrap();
    let mut fx = ClipFx::of(&clip_of(&h, &clip));
    fx.effects.as_mut().unwrap().masks.as_mut().unwrap()[0].x = Some(30.0);
    h.state_mut().run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
    step_until(&mut h, "the track", |a| !a.tracking_now());
    settle(&mut h);
    assert_eq!(depth(&h), steps + 2, "{}", status(&h));
    for _ in 0..2 {
        run(&mut h, Command::Action(Action::Undo));
    }
    // Each its own way, by a grade or by effects as the panels set them.
    let by = [[0.0, 5.0], [0.0, -5.0], [4.0, 0.0]];
    let shift = |m: &mut Mask, by: [f64; 2]| (m.x, m.y) = (m.x.map(|x| x + by[0]), m.y.map(|y| y + by[1]));
    go(&mut h, 16);
    for (n, by) in by.iter().take(2).enumerate() {
        let mut fx = ClipFx::of(&clip_of(&h, &clip));
        shift(&mut fx.effects.as_mut().unwrap().masks.as_mut().unwrap()[n], *by);
        run(&mut h, Command::SetFx(clip.clone(), Box::new(fx)));
    }
    let mut c = clip_of(&h, &clip);
    shift(WINDOW.of_mut(&mut c).unwrap(), by[2]);
    run(&mut h, Command::SetGrade(clip.clone(), Box::new(grade::copy_grade(&c))));
    let saved = dir.join("each.splice");
    h.state_mut().run(Command::SaveAs(saved.clone())).unwrap();
    common::settle(h.state_mut());
    h.state_mut().run(Command::Open(saved)).unwrap();
    common::settle(h.state_mut());
    settle(&mut h);
    for target in all {
        forward(&mut h, target, 16);
    }
    // Where each is drawn, off the thing, percent.
    for (frame, moved) in [(0, false), (8, false), (15, false), (16, true), (40, true)] {
        go(&mut h, frame);
        let placed = h.state().program.renderer.placement(&clip).unwrap();
        for (target, by) in all.into_iter().zip(by) {
            let m = mask_of(&h, &clip, target);
            let pose = &placed.tracks.iter().find(|t| t.0 == target).unwrap().1;
            let at = pose.apply(m.x.unwrap() / 100.0, m.y.unwrap() / 100.0);
            let is = along(frame as f64);
            let off = [at.0 * 100.0 - (is[0] + 0.5) / 6.4, at.1 * 100.0 - (is[1] + 0.5) / 3.6];
            let to = if moved { by } else { [0.0; 2] };
            let far = (off[0] - to[0]).hypot(off[1] - to[1]);
            assert!(far < 0.2, "{target:?}, frame {frame}: {off:.2?}, not {to:?}");
        }
    }
}
