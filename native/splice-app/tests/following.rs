//! Going along with a track of another clip, through scripted interface sessions on the software
//! GPU: a title joined, moved on the monitor, put on the thing and written as keyframes; what is
//! left when a mask goes; and what the exports get.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, shoot, step_until};
use egui::accesskit::Role;
use egui::{Event, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::json;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::effects::ClipFx;
use splice_app::following::{FollowEdit, left_behind, lost, without_tracks};
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_engine::fonts::{Fonts, fonts, use_fonts};
use splice_engine::track::Way;
use splice_model::edit::Edge;
use splice_model::edit::ops::PlaceMode;
use splice_model::edit::titles::TitlePatch;
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::schema::{Clip, ClipKind, Effects, Mask};
use splice_model::track::{Sample, Samples, Target};
use splice_model::{ClipId, FrameRate, Time, ValidProject};
use splice_testmedia::{Moving, moving};

type App = Harness<'static, SpliceApp>;

const MASK: Target = Target::Mask(0);

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn time(frame: i64) -> Time {
    FrameRate::new(24, 1).unwrap().frames(frame)
}

/// Where the thing is in the picture (its pixels), its size and its turn.
fn is(t: f64) -> [f64; 4] {
    [150.0 + 5.0 * t, 140.0 + 1.5 * t, 1.0 + 0.008 * t, 0.012 * t]
}

fn mask() -> Mask {
    let [x, y, ..] = is(0.0);
    Mask {
        x: Some((x + 0.5) / 6.4),
        y: Some((y + 0.5) / 3.6),
        width: Some(100.0 / 6.4),
        height: Some(100.0 / 3.6),
        ..splice_app::effects::new_mask("ellipse")
    }
}

/// The film on V1 with `masks`, the last of them tracked on it, and a title over it, selected.
fn opened(name: &str, masks: Vec<Mask>) -> Option<(App, PathBuf, [ClipId; 2])> {
    use_fonts(Fonts::under(vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../splice-engine/tests/fonts")]));
    let dir = common::scratch(name);
    let film = dir.join("film.mp4");
    moving(
        &film,
        &Moving { thing: &is, ..Default::default() },
        &["-c:v", "libx264", "-crf", "12", "-pix_fmt", "yuv420p"],
    );
    let (mut app, rs) = gpu_app(&dir)?;
    let rate = FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "Following".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::Import(vec![film.clone()])).unwrap();
    common::wait_probes(&mut app);
    app.run(Command::OpenSource(common::media_id(&app, &film))).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let camera = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).unwrap().id.clone();
    let last = Target::Mask(masks.len() - 1);
    let fx = Effects { masks: Some(masks), ..Default::default() };
    app.run(Command::SetFx(camera.clone(), Box::new(ClipFx { effects: Some(fx), ..Default::default() }))).unwrap();
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    let title = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Title).unwrap().id.clone();
    let patch = TitlePatch { text: Some("This one".into()), y: Some(30.0), size: Some(7.0), ..Default::default() };
    app.run(Command::SetTitle(title.clone(), Box::new(patch))).unwrap();
    // (As long as the film: past its end it would stand still.)
    let at = app.doc.project().clip(&camera).unwrap().end();
    app.run(Command::Trim { id: title.clone(), edge: Edge::End, at, ripple: false, linked: false }).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    app.show_tab(Tab::Inspector);
    let mut h = harness(app, Some(rs), [1600.0, 1300.0]);
    settle(&mut h);
    fonts().wait(Duration::from_secs(600)).expect("the test fonts are read");
    h.step();
    run(&mut h, Command::Select(vec![camera.clone()], SelectMode::Replace));
    h.state_mut()
        .run(Command::Track(splice_app::tracking::TrackEdit::Start(camera.clone(), last, Way::Forward)))
        .unwrap();
    step_until(&mut h, "the track", |a| !a.tracking_now());
    run(&mut h, Command::Select(vec![title.clone()], SelectMode::Replace));
    Some((h, dir, [camera, title]))
}

fn settle(h: &mut App) {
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

fn run(h: &mut App, c: Command) {
    h.state_mut().run(c).unwrap();
    settle(h);
}

fn undo(h: &mut App) {
    run(h, Command::Action(Action::Undo));
}

/// Brings what the row's label or a button of it names into view.
fn reveal(h: &mut App, label: &str) {
    h.get_all_by_label(label).last().unwrap().scroll_to_me();
    (0..4).for_each(|_| h.step());
}

fn click(h: &mut App, label: &str) {
    reveal(h, label);
    h.get_by_label(label).click();
    settle(h);
}

/// Chooses `name` in the row's list.
fn follow(h: &mut App, name: &str) {
    reveal(h, "Follow");
    h.get_by_role_and_label(Role::ComboBox, "Follow").click();
    (0..3).for_each(|_| h.step());
    click(h, name);
}

fn clip(h: &App, id: &ClipId) -> Clip {
    (**h.state().doc.project().clip(id).unwrap()).clone()
}

fn depth(h: &App) -> usize {
    h.state().doc.editor.undo_depth()
}

/// The middle of the title on the monitor at a frame, pixels of the picture.
fn at(h: &mut App, title: &ClipId, frame: i64) -> [f64; 2] {
    run(h, Command::Seek(time(frame)));
    let m = middle(h, title);
    let r = h.state().program_rect.unwrap();
    [f64::from((m.x - r.min.x) / r.width()) * 640.0, f64::from((m.y - r.min.y) / r.height()) * 360.0]
}

fn middle(h: &App, title: &ClipId) -> Pos2 {
    let q = h.state().title_corners(title).expect("the title is on the monitor");
    q[0] + (q[2] - q[0]) / 2.0
}

fn off(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// `p`, a place in the picture at the first frame, gone along to `frame`.
fn gone(p: [f64; 2], frame: f64, grown: bool) -> [f64; 2] {
    let ([x0, y0, s0, r0], [x1, y1, s1, r1]) = (is(0.0), is(frame));
    let ((sin, cos), s) = if grown { ((r1 - r0).sin_cos(), s1 / s0) } else { ((0.0, 1.0), 1.0) };
    let (dx, dy) = ((p[0] - x0 - 0.5) * s, (p[1] - y0 - 0.5) * s);
    [x1 + 0.5 + cos * dx - sin * dy, y1 + 0.5 + sin * dx + cos * dy]
}

#[test]
fn a_title_goes_along_and_is_moved_on_the_monitor() {
    let _one = serial();
    let Some((mut h, _, [_, title])) = opened("follow-title", vec![mask()]) else { return };
    let (before, stood) = (depth(&h), at(&mut h, &title, 0));
    follow(&mut h, "film.mp4, mask 1");
    assert_eq!(depth(&h), before + 1, "one step");
    assert!(off(at(&mut h, &title, 0), stood) < 0.3, "it stays where it was at the playhead");
    let there = at(&mut h, &title, 40);
    assert!(off(there, gone(stood, 40.0, false)) < 1.5, "{there:?} for {:?}", gone(stood, 40.0, false));
    shoot(&mut h, "follow-title-40");
    click(&mut h, "Grow with it");
    click(&mut h, "Turn with it");
    let there = at(&mut h, &title, 40);
    assert!(off(there, gone(stood, 40.0, true)) < 2.0, "{there:?} for {:?}", gone(stood, 40.0, true));
    assert!(off(there, gone(stood, 40.0, false)) > 6.0, "that is not the same place");

    // Dragged where it has turned and grown: it is under the pointer, and has gone along from there.
    let (from, by, was) = (middle(&h, &title), vec2(70.0, 45.0), depth(&h));
    let point = |h: &mut App, pos: Pos2, pressed: Option<bool>| {
        h.event(Event::PointerMoved(pos));
        if let Some(pressed) = pressed {
            h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        }
        h.step();
    };
    point(&mut h, from, None);
    point(&mut h, from, Some(true));
    (1..=4).for_each(|i| point(&mut h, from + by * (i as f32 / 4.0), None));
    settle(&mut h);
    point(&mut h, from + by, Some(false));
    settle(&mut h);
    let to = middle(&h, &title);
    assert!((to - from - by).length() < 1.5, "{:?} for {by:?}", to - from);
    assert_eq!(depth(&h), was + 1, "one step");
    undo(&mut h);

    click(&mut h, "Put on the thing");
    for frame in [0, 20, 40] {
        let (now, [x, y, ..]) = (at(&mut h, &title, frame), is(frame as f64));
        assert!(off(now, [x + 0.5, y + 0.5]) < 1.5, "frame {frame}: {now:?} is not on {x} {y}");
    }
    shoot(&mut h, "follow-title-on-it");

    // As keyframes it is in the same places and follows nothing; one step back it follows again.
    // (By the picture's middle: the letters are drawn finer when their size is animated.)
    let whole = |h: &mut App, frame: i64| {
        run(h, Command::Seek(time(frame)));
        let pl = h.state().program.renderer.placement(&title).unwrap();
        let (x, y) = pl.to_output.apply(f64::from(pl.picture.0) / 2.0, f64::from(pl.picture.1) / 2.0);
        [x, y]
    };
    let was: Vec<_> = [0, 13, 40, 47].map(|f| (f, whole(&mut h, f))).to_vec();
    click(&mut h, "Make keyframes");
    let c = clip(&h, &title);
    let keys = c.keyframes.as_ref().unwrap();
    assert!(c.follow.is_none() && ["x", "y", "scale", "rotation"].iter().all(|k| keys[*k].len() > 1));
    for (f, there) in was {
        let now = whole(&mut h, f);
        assert!(off(now, there) < 0.1, "frame {f}: {now:?}, was {there:?}");
    }
    undo(&mut h);
    let c = clip(&h, &title);
    assert!(c.follow.is_some() && c.keyframes.is_none());

    let transform = c.transform.clone();
    follow(&mut h, "Nothing");
    let c = clip(&h, &title);
    assert!(c.follow.is_none() && c.transform == transform, "back to its own place");
}

/// The assistant does the same with its tool.
#[test]
fn the_assistant_lets_a_title_follow() {
    use serde_json::json;
    use splice_app::agent::tools::{checked, named, run as call};
    let _one = serial();
    let Some((mut h, _, [camera, title])) = opened("follow-tool", vec![mask()]) else { return };
    let tool = |h: &mut App, a: serde_json::Value| {
        let t = named("follow_track").unwrap();
        let done = checked(t, &a).and_then(|a| {
            assert!(!(t.says)(h.state().doc.project(), &a).is_empty());
            call(h.state_mut(), t, &a).map(|_| ())
        });
        settle(h);
        done
    };
    let e = tool(&mut h, json!({ "clip": title })).unwrap_err();
    assert!(e.contains(camera.as_str()) && e.contains("mask 1"), "the tracks there are: {e}");
    tool(&mut h, json!({ "clip": title, "to": camera, "size": true, "center": true })).unwrap();
    let c = clip(&h, &title);
    let f = c.follow.as_ref().unwrap();
    assert_eq!((f.scale, f.rotation), (Some(true), None));
    let [x, y, ..] = is(30.0);
    assert!(off(at(&mut h, &title, 30), [x + 0.5, y + 0.5]) < 1.5, "on the thing");
    tool(&mut h, json!({ "clip": title, "turn": true })).unwrap();
    let f = clip(&h, &title).follow.unwrap();
    assert_eq!((f.scale, f.rotation), (Some(true), Some(true)), "what is not said stays");
    tool(&mut h, json!({ "clip": title, "end": "keyframes" })).unwrap();
    let c = clip(&h, &title);
    assert!(c.follow.is_none() && c.keyframes.is_some());
    assert!(tool(&mut h, json!({ "clip": title, "end": "stop" })).is_err());

    // A mask's number is a whole one (0.0 is 0), and never "the whole clip" when it is not; what is
    // asked names the mask.
    let before = h.state().doc.project().clone();
    let t = named("follow_track").unwrap();
    for (n, right) in
        [(json!(0), true), (json!(0.0), true), (json!(0.5), false), (json!(-1), false), (json!("0"), false)]
    {
        for key in ["mask", "to_mask"] {
            let mut a = json!({ "clip": title, "to": camera });
            a[key] = n.clone();
            match checked(t, &a) {
                Ok(a) => {
                    assert!(right, "{key} {n}");
                    let asked = (t.says)(h.state().doc.project(), &a);
                    assert!(asked.contains("mask 1 of "), "{key} {n}: {asked}");
                }
                Err(e) => assert!(!right && e.contains(key), "{key} {n}: {e}"),
            }
        }
        // (The title has no mask: there is nothing there to let follow.)
        assert!(tool(&mut h, json!({ "clip": title, "mask": n, "to": camera })).is_err(), "{n}");
        assert_eq!(*h.state().doc.project(), before, "{n}");
    }
}

/// What is followed is a mask in a list: another one taken out of it changes nothing, that one
/// taken out leaves the title where the user set it. Its track deleted or its clip gone, the row
/// says so, and a track there again is followed again.
#[test]
fn a_mask_taken_out_is_no_other_one() {
    let _one = serial();
    let other = Mask { x: Some(80.0), y: Some(80.0), ..mask() };
    let Some((mut h, _, [camera, title])) = opened("follow-masks", vec![other, mask()]) else { return };
    let stood = at(&mut h, &title, 0);
    follow(&mut h, "film.mp4, mask 2");
    let there = at(&mut h, &title, 40);
    // (What the timeline marks the clip with.)
    let said = |h: &App| {
        let (a, c) = (h.state(), clip(h, &title));
        a.timeline.notices.get(&title).cloned().into_iter().flatten().chain(lost(a.doc.project(), &c)).count()
    };
    assert_eq!(said(&h), 0, "nothing is wrong with it");
    let without = |h: &mut App, n: usize| {
        let mut fx = ClipFx::of(&clip(h, &camera));
        splice_app::effects::remove_mask(&mut fx, n);
        run(h, Command::SetFx(camera.clone(), Box::new(fx)));
    };
    without(&mut h, 0);
    assert_eq!(clip(&h, &title).follow.unwrap().target(), MASK);
    assert!(off(at(&mut h, &title, 40), there) < 0.3);
    without(&mut h, 0);
    assert!(clip(&h, &title).follow.is_none(), "it follows nothing, and not another mask");
    assert!(off(at(&mut h, &title, 40), stood) < 0.3, "where the user set it");
    undo(&mut h);
    assert!(off(at(&mut h, &title, 40), there) < 0.3);
    run(&mut h, Command::Track(splice_app::tracking::TrackEdit::Delete(camera.clone(), MASK)));
    assert!(off(at(&mut h, &title, 40), stood) < 0.3, "where the user set it");
    assert!(h.query_by_label_contains("It stands where you set it").is_some());
    assert_eq!(said(&h), 1);
    undo(&mut h);
    assert!(off(at(&mut h, &title, 40), there) < 0.3);
    let own =
        FollowEdit::Join { clip: camera.clone(), what: None, to: camera, target: MASK, scale: false, rotation: false };
    let e = h.state_mut().run(Command::Follow(own)).unwrap_err();
    assert!(e.contains("track of its own"), "{e}");
}

/// Other programs know no tracks: they get keyframes, and the report says so.
#[test]
fn an_export_gets_keyframes_and_says_so() {
    let _one = serial();
    let Some((mut h, dir, [camera, title])) = opened("follow-export", vec![mask()]) else { return };
    follow(&mut h, "film.mp4, mask 1");
    // A picture too: the title's animation is one of the things FCPXML does not take.
    let film = h.state().doc.project().media[0].id.clone();
    use splice_app::agent::tools::{checked, named, run as call};
    let t = named("add_clip").unwrap();
    let a = checked(t, &serde_json::json!({ "media": film, "mode": "overwrite", "at": 0.0, "track": "V2" })).unwrap();
    call(h.state_mut(), t, &a).unwrap();
    let over = |c: &&std::sync::Arc<Clip>| c.kind == ClipKind::Video && c.id != camera;
    let over = h.state().doc.project().clips.iter().find(over).unwrap().id.clone();
    run(&mut h, Command::Seek(Time::ZERO));
    let join =
        FollowEdit::Join { clip: over, what: None, to: camera.clone(), target: MASK, scale: true, rotation: true };
    run(&mut h, Command::Follow(join));
    let project = h.state().doc.project().clone();
    let s = splice_app::timeline_io::TimelineExport::new("Followed", &dir);
    run(&mut h, Command::ExportTimeline(Box::new(s)));
    step_until(&mut h, "the export", |a| a.interchange.is_none());
    let text = |ext: &str| {
        let mut file = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path());
        let file = file.find(|p| p.extension().is_some_and(|e| e == ext)).unwrap();
        std::fs::read_to_string(file).unwrap()
    };
    assert!(
        ["position", "scale", "rotation"].iter().all(|k| text("fcpxml").contains(&format!("<param name=\"{k}\""))),
        "no keyframes: {}",
        text("fcpxml")
    );
    let report = text("txt");
    assert!(report.contains("“This one” at 01:00:00:00 follows a track: that is written as keyframes"), "{report}");
    assert_eq!(*h.state().doc.project(), project, "the project itself still follows");

    // With the film gone there is nothing to work it out from: it stands still, and that is said.
    let store = splice_engine::stabilize::Store::new(dir.join("store"));
    std::fs::remove_file(dir.join("film.mp4")).unwrap();
    let (flat, notes) = without_tracks(&project, None, store);
    assert!(flat.clip(&title).unwrap().follow.is_none() && flat.clip(&camera).unwrap().follow.is_none());
    assert!(notes.len() == 2 && notes[0].contains("stands still there") && notes[0].contains("offline"), "{notes:?}");
    assert!(!notes.iter().any(|n| n.contains("written as keyframes")), "nothing was: {notes:?}");

    // Those in a nest are said too, and where they are.
    let ids: Vec<ClipId> = project.clips.iter().map(|c| c.id.clone()).collect();
    run(&mut h, Command::Select(ids, SelectMode::Replace));
    run(&mut h, Command::Nest("Inner".into()));
    let project = h.state().doc.project().clone();
    let name = project.media.iter().find(|m| m.nested_project.is_some()).unwrap().name.clone();
    let store = splice_engine::stabilize::Store::new(dir.join("store"));
    let notes = without_tracks(&project, None, store).1;
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes.iter().all(|n| n.contains(&format!(" in {name} ")) && n.contains("stands still there")), "{notes:?}");
}

fn status(h: &App) -> String {
    h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
}

/// The film cut in two under a title and its first part deleted: the title goes on with what is
/// left, in the same step. With that gone too it stands still, and that is said.
#[test]
fn a_title_stays_with_what_is_left_of_the_film() {
    let _one = serial();
    let Some((mut h, _, [camera, title])) = opened("follow-razor", vec![mask()]) else { return };
    let stood = at(&mut h, &title, 40);
    follow(&mut h, "film.mp4, mask 1");
    let there = at(&mut h, &title, 40);
    run(&mut h, Command::Select(vec![camera.clone()], SelectMode::Replace));
    run(&mut h, Command::Seek(time(10)));
    run(&mut h, Command::Action(Action::AddEdit));
    assert!(off(at(&mut h, &title, 40), there) < 0.3, "cut only");
    run(&mut h, Command::Select(vec![camera.clone()], SelectMode::Replace));
    let steps = depth(&h);
    run(&mut h, Command::Action(Action::Delete));
    assert_eq!(depth(&h), steps + 1, "one step");
    assert!(off(at(&mut h, &title, 40), there) < 0.3, "the head deleted");
    let says = "It stands still from 01:00:00:00 to 01:00:00:10: what it follows is not on the timeline then";
    assert_eq!(lost(h.state().doc.project(), &clip(&h, &title)).as_deref(), Some(says));
    assert!(!status(&h).contains("no longer follows"), "{}", status(&h));

    let film = |c: &&std::sync::Arc<Clip>| c.kind == ClipKind::Video;
    let rest = h.state().doc.project().clips.iter().find(film).unwrap().id.clone();
    run(&mut h, Command::Select(vec![rest], SelectMode::Replace));
    h.state_mut().run(Command::Action(Action::Delete)).unwrap();
    assert!(status(&h).contains("“This one” no longer follows a track"), "{}", status(&h));
    settle(&mut h);
    assert!(off(at(&mut h, &title, 40), stood) < 0.3, "where the user set it");
    undo(&mut h);
    assert!(off(at(&mut h, &title, 40), there) < 0.3);
}

/// The film cut under its title and one piece tracked again with the tracker: the title goes along
/// over both. Where neither is on the timeline it stands still, and is said to, with the times.
#[test]
fn a_piece_tracked_again_does_not_stop_the_title_over_the_other() {
    let _one = serial();
    let Some((mut h, _, [camera, title])) = opened("follow-again", vec![mask()]) else { return };
    follow(&mut h, "film.mp4, mask 1");
    let there = [15, 40].map(|f| at(&mut h, &title, f));
    run(&mut h, Command::Select(vec![camera.clone()], SelectMode::Replace));
    run(&mut h, Command::Seek(time(24)));
    run(&mut h, Command::Action(Action::AddEdit));
    let film = |c: &&std::sync::Arc<Clip>| c.kind == ClipKind::Video && c.start == time(24);
    let second = h.state().doc.project().clips.iter().find(film).unwrap().id.clone();
    for (piece, from) in [(&camera, 5), (&second, 30)] {
        run(&mut h, Command::Select(vec![piece.clone()], SelectMode::Replace));
        run(&mut h, Command::Seek(time(from)));
        let track = |h: &App| MASK.of(&clip(h, piece)).unwrap().track.clone().unwrap();
        let before = track(&h);
        h.state_mut()
            .run(Command::Track(splice_app::tracking::TrackEdit::Start(piece.clone(), MASK, Way::Both)))
            .unwrap();
        step_until(&mut h, "the track", |a| !a.tracking_now());
        assert!(track(&h).runs != before.runs && track(&h).id == before.id && before.id.is_some());
        for (frame, there) in [15, 40].into_iter().zip(there) {
            let off = off(at(&mut h, &title, frame), there);
            assert!(off < 1.5, "tracked again from {from}: {off} px off at {frame}");
        }
        assert_eq!(lost(h.state().doc.project(), &clip(&h, &title)), None);
    }
    // The second piece taken away: the title goes on alone from there, and stands still.
    run(&mut h, Command::Select(vec![second.clone()], SelectMode::Replace));
    run(&mut h, Command::Action(Action::Delete));
    let p = h.state().doc.project().clone();
    let (from, to) = (p.timecode().label(time(24)), p.timecode().label(clip(&h, &title).end()));
    let says = format!("It stands still from {from} to {to}: what it follows is not on the timeline then");
    assert_eq!(lost(&p, &clip(&h, &title)).as_deref(), Some(says.as_str()));
    run(&mut h, Command::Select(vec![title.clone()], SelectMode::Replace));
    reveal(&mut h, &format!("{says}."));
    shoot(&mut h, "follow-stands-still");
    assert!(off(at(&mut h, &title, 40), at(&mut h, &title, 23)) < 0.3);
}

/// Copied together the copy follows the copy; alone it follows the same film in the same sequence,
/// and in another project nothing, which is said.
#[test]
fn a_copy_follows_its_own_film_or_says_that_it_follows_none() {
    let _one = serial();
    let Some((mut h, dir, [camera, title])) = opened("follow-copy", vec![mask()]) else { return };
    follow(&mut h, "film.mp4, mask 1");
    run(&mut h, Command::SaveAs(dir.join("p.splice")));
    let titles = |h: &App, but: &ClipId| {
        let p = h.state().doc.project();
        p.clips.iter().filter(|c| c.kind == ClipKind::Title && c.id != *but).cloned().collect::<Vec<_>>()
    };
    let end = h.state().doc.project().timeline_end();
    run(&mut h, Command::Select(vec![camera.clone(), title.clone()], SelectMode::Replace));
    run(&mut h, Command::Action(Action::Copy));
    run(&mut h, Command::Seek(end));
    run(&mut h, Command::Action(Action::Paste));
    let followed = titles(&h, &title)[0].follow.clone().unwrap().clip;
    assert!(followed != camera && h.state().doc.project().clip(&followed).unwrap().start >= end, "{followed}");
    undo(&mut h);

    run(&mut h, Command::Select(vec![title.clone()], SelectMode::Replace));
    run(&mut h, Command::Action(Action::Copy));
    run(&mut h, Command::Seek(end));
    run(&mut h, Command::Action(Action::Paste));
    assert_eq!(titles(&h, &title)[0].follow.clone().unwrap().clip, camera);
    undo(&mut h);

    let rate = FrameRate::new(24, 1).unwrap();
    h.state_mut().run(Command::NewProject { name: "Other".into(), width: 640, height: 360, rate }).unwrap();
    h.state_mut().run(Command::Action(Action::Paste)).unwrap();
    assert!(titles(&h, &"none".into())[0].follow.is_none());
    assert!(status(&h).contains("“This one” no longer follows a track"), "{}", status(&h));
}

/// Keyframes have limits: where a clip went past them, the notice, the assistant's answer and the
/// notes of a file for another program say how many keyframes that is and from when.
#[test]
fn keyframes_that_cannot_go_as_far_say_so() {
    let _one = serial();
    let Some((mut h, _, [camera, title])) = opened("follow-large", vec![mask()]) else { return };
    use splice_app::commands::KeyEdit;
    run(&mut h, Command::Seek(Time::ZERO));
    for (prop, value) in [("scale", 350.0), ("x", 80.0)] {
        run(&mut h, Command::Key { clip: title.clone(), prop, edit: KeyEdit::Value(value) });
    }
    let join =
        FollowEdit::Join { clip: title.clone(), what: None, to: camera, target: MASK, scale: true, rotation: false };
    run(&mut h, Command::Follow(join));
    let project = h.state().doc.project().clone();
    h.state_mut().run(Command::Follow(FollowEdit::Bake(title.clone(), None))).unwrap();
    let said = status(&h);
    let limits = said.split_once("it no longer follows the track. ").expect(&said).1.to_string();
    // "7 of the 60 are at the limit of what keyframes can say, from 01:00:00:05 on: …"
    let (n, rest) = limits.split_once(" of the ").expect(&said);
    assert!(n.parse::<usize>().unwrap() > 0 && rest.contains(" from 01:00:0"), "{said}");
    // It is so: from there on a value is at its limit, and not before.
    let from = rest.split_once(" from ").unwrap().1.split_once(" on").unwrap().0.to_string();
    let first = (0..48).find(|f| h.state().doc.project().timecode().label(time(*f)) == from).expect(&from);
    let keys = clip(&h, &title).keyframes.unwrap();
    let at_limit = |k: &splice_model::schema::Keyframe, top: f64| k.value >= top - 0.001;
    let found =
        keys["x"].iter().filter(|k| at_limit(k, 100.0)).chain(keys["scale"].iter().filter(|k| at_limit(k, 400.0)));
    let found = found.map(|k| k.time).min().unwrap();
    assert!(found >= time(first) && found <= time(first + 1), "{found:?}, said from {first}");
    let store = splice_engine::stabilize::Store::new(std::env::temp_dir().join("follow-large-store"));
    let notes = without_tracks(&project, None, store).1;
    assert!(notes.len() == 1 && notes[0].contains(&limits), "{notes:?} without {limits}");
}

/// A title that stood still already is told of when an edit makes that longer, also where the first
/// times stay as they were; and not when it only moves along the timeline.
#[test]
fn what_stands_still_for_longer_is_said_and_what_only_moves_is_not() {
    use splice_model::edit::Ids;
    use splice_model::edit::ops::{Ctx, remove_ranges};
    let track = Samples::new(&[Sample { time: 0, at: [0.1, 0.5], scale: 1.0, rotation: 0.0 }]).unwrap();
    let mask =
        json!({ "shape": "ellipse", "track": { "file": "x", "runs": [{ "anchor": [0.5, 0.5], "path": track }] } });
    let p = json!({ "name": "P", "width": 1920, "height": 1080, "fps": 25, "bins": [],
        "trackState": { "video:2": { "locked": true } },
        "media": [{ "id": "m", "name": "Film", "src": "/f.mov", "type": "video", "duration": 600, "fps": 25 }],
        "clips": [
            { "id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 10, "duration": 40, "in": 0, "effects": { "masks": [mask] } },
            { "id": "t", "type": "title", "title": "One", "track": 2, "start": 10, "duration": 40, "in": 0,
              "follow": { "clip": "c", "mask": 0, "home": [0.4, 0.5, 0.2, 0.0] } },
        ] });
    let start = import_reference(&p, ImportOptions::default()).and_then(|i| i.valid()).expect("valid");
    let mut ids = Ids::counter("n-");
    let secs = Time::from_secs;
    let mut cut = |p: &ValidProject, ranges: &[(i64, i64)], ripple: bool| {
        let ranges: Vec<_> = ranges.iter().map(|(a, b)| (secs(*a), secs(*b))).collect();
        let ctx = Ctx { time: secs(0), selected: None, linking: true, block: None };
        remove_ranges(p, &ranges, ripple, &[], ctx, &mut ids).unwrap().expect("a change")
    };
    let holes = cut(&start, &[(15, 20), (25, 30), (35, 40)], false);
    let said = left_behind(&start, &holes);
    assert!(said.len() == 1 && said[0].contains(" and once more: "), "{said:?}");
    // The third hole grows: the first two, which are named, are as they were.
    let longer = cut(&holes, &[(40, 43)], false);
    let more = left_behind(&holes, &longer);
    let grown = format!("from {} to {}", holes.timecode().label(secs(35)), holes.timecode().label(secs(43)));
    assert!(more.len() == 1 && more[0].contains(&grown) && !more[0].contains("once more"), "{more:?}");
    // All of it five seconds earlier.
    let mut open = holes.to_project();
    open.track_state = Default::default();
    let open = ValidProject::check(open).unwrap();
    let earlier = cut(&open, &[(2, 7)], true);
    assert_eq!(earlier.clip("t").unwrap().start, secs(5));
    assert_eq!(left_behind(&open, &earlier), Vec::<String>::new());
    // Moved off the film at one end by less than it hung over at the other.
    let hangs = cut(&start, &[(40, 50)], false);
    let mut moved = hangs.to_project();
    let title = moved.clips.position("t").unwrap();
    moved.clips.make_mut(title).start = secs(5);
    let moved = ValidProject::check(moved).unwrap();
    let said = left_behind(&hangs, &moved);
    let head = format!("from {} to {}", start.timecode().label(secs(5)), start.timecode().label(secs(10)));
    assert!(said.len() == 1 && said[0].contains(&head), "{said:?}");
    // Nothing left to follow.
    let gone = cut(&holes, &[(10, 50)], false);
    let said = left_behind(&holes, &gone);
    assert!(said.len() == 1 && said[0].contains(splice_engine::follow::GONE), "{said:?}");
}
