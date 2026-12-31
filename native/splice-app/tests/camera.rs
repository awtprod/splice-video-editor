//! 3D camera tracking through scripted interface sessions on the software GPU: a camera tracked
//! from the effect controls, a floor picked on the monitor, a title put in the scene by a click,
//! moved and sized there; the assistant's tools; and what the exports get.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, shoot, step_until};
use egui::accesskit::Role;
use egui::{Event, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};
use splice_app::agent::tools::{Did, checked, named, run as call};
use splice_app::app::{SpliceApp, Tab};
use splice_app::camera::{CameraEdit, choices, without_scenes};
use splice_app::commands::{Command, KeyEdit, SelectMode};
use splice_app::following::left_behind;
use splice_app::keymap::Action;
use splice_app::pin_ui::PinEdit;
use splice_app::program::Drawn;
use splice_engine::fonts::{Fonts, fonts, use_fonts};
use splice_engine::scene::{ABOVE, AWAY, BENT, GONE};
use splice_engine::subject::LIKE_THIS;
use splice_model::camera::{Camera, Lens, Path as Way, Placed, Point, Points, Shot, Stands};
use splice_model::edit::Edge;
use splice_model::edit::ops::PlaceMode;
use splice_model::edit::titles::TitlePatch;
use splice_model::schema::{Clip, ClipKind};
use splice_model::space::{V3, turn};
use splice_model::{ClipId, FrameRate, Time};
use splice_testmedia::ffmpeg;

type App = Harness<'static, SpliceApp>;

const SIZE: (f64, f64) = (640.0, 360.0);

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn time(frame: i64) -> Time {
    FrameRate::new(24, 1).unwrap().frames(frame)
}

/// The camera at a frame: it looks down a little, goes ahead and to the right, and turns left.
fn shot(i: usize) -> Shot {
    let t = i as f64 / 24.0;
    let time = splice_model::track::micros(time(i as i64));
    Shot { time, turn: turn([0.2, -0.08 * t, 0.0]), at: [0.8 * t, 0.0, 1.2 * t], focal: 0.9 }
}

/// Points on a floor that leans (as the first frame's camera has it), 2 below it, and a few above.
fn camera(file: &Path) -> Camera {
    let mut points = Vec::new();
    let seen = (0, 3_000_000);
    for i in 0..5 {
        for j in 0..4 {
            let (x, z) = (f64::from(i) * 1.2 - 2.4, 5.0 + 2.0 * f64::from(j));
            points.push(Point { at: [x, 2.0 + 0.1 * x, z], seen });
        }
    }
    points.extend([[-2.0, 0.2, 9.0], [0.5, -0.4, 10.0], [2.5, 0.0, 9.5]].map(|at| Point { at, seen }));
    Camera {
        id: "beef".into(),
        file: splice_engine::track::print(file).unwrap(),
        turns: None,
        zooms: None,
        tripod: None,
        lens: None,
        aspect: 16.0 / 9.0,
        bend: 0.0,
        error: 0.3,
        fits: 91.0,
        floor: None,
        path: Way::new(&(0..48).map(shot).collect::<Vec<_>>()).unwrap(),
        points: Points::new(&points).unwrap(),
        extra: Default::default(),
    }
}

/// The film on V1 (tracked, if `tracked`) and a title over it.
fn opened(name: &str, film: impl FnOnce(&Path), tracked: bool) -> Option<(App, PathBuf, [ClipId; 2])> {
    use_fonts(Fonts::under(vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../splice-engine/tests/fonts")]));
    let dir = common::scratch(name);
    let file = dir.join("film.mp4");
    film(&file);
    let (mut app, rs) = gpu_app(&dir)?;
    let rate = FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "Scene".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::Import(vec![file.clone()])).unwrap();
    common::wait_probes(&mut app);
    app.run(Command::OpenSource(common::media_id(&app, &file))).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let film = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).unwrap().id.clone();
    if tracked {
        let c = Arc::new(camera(&file));
        app.edit(|p, ctx, _| splice_app::grade::edit_clip(p, &film, ctx, |k| k.camera = Some(c))).unwrap();
    }
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    let title = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Title).unwrap().id.clone();
    let patch = TitlePatch { text: Some("Here".into()), y: Some(30.0), size: Some(16.0), ..Default::default() };
    app.run(Command::SetTitle(title.clone(), Box::new(patch))).unwrap();
    let at = app.doc.project().clip(&film).unwrap().end();
    app.run(Command::Trim { id: title.clone(), edge: Edge::End, at, ripple: false, linked: false }).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 1300.0]);
    settle(&mut h);
    fonts().wait(Duration::from_secs(600)).expect("the test fonts are read");
    h.step();
    Some((h, dir, [film, title]))
}

fn dark(file: &Path) {
    let grey = "color=0x303840:s=640x360:r=24:d=2";
    ffmpeg(&["-f", "lavfi", "-i", grey, "-c:v", "libx264", "-pix_fmt", "yuv420p", file.to_str().unwrap()]);
}

fn settle(h: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(60);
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

fn click(h: &mut App, label: &str) {
    h.get_all_by_label(label).last().unwrap().scroll_to_me();
    (0..4).for_each(|_| h.step());
    h.get_by_label(label).click();
    settle(h);
}

fn choose(h: &mut App, list: &str, name: &str) {
    h.get_all_by_label(list).last().unwrap().scroll_to_me();
    (0..4).for_each(|_| h.step());
    h.get_by_role_and_label(Role::ComboBox, list).click();
    (0..3).for_each(|_| h.step());
    click(h, name);
}

fn show(h: &mut App, id: &ClipId, tab: Tab) {
    run(h, Command::Select(vec![id.clone()], SelectMode::Replace));
    h.state_mut().show_tab(tab);
    settle(h);
}

fn point(h: &mut App, pos: Pos2, pressed: Option<bool>) {
    h.event(Event::PointerMoved(pos));
    if let Some(pressed) = pressed {
        h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    }
    h.step();
}

fn press(h: &mut App, pos: Pos2) {
    point(h, pos, None);
    point(h, pos, Some(true));
    point(h, pos, Some(false));
    settle(h);
}

fn drag(h: &mut App, from: Pos2, to: Pos2) {
    point(h, from, None);
    point(h, from, Some(true));
    (1..=4).for_each(|i| point(h, from + (to - from) * (i as f32 / 4.0), None));
    settle(h);
    point(h, to, Some(false));
    settle(h);
}

fn clip(h: &App, id: &ClipId) -> Clip {
    (**h.state().doc.project().clip(id).unwrap()).clone()
}

fn placed(h: &App, id: &ClipId) -> Placed {
    clip(h, id).placed.expect("it stands in the scene")
}

/// What the timeline's mark on a clip says.
fn marks(h: &App, id: &ClipId) -> Vec<String> {
    let a = h.state();
    let own = a.timeline.notices.get(id).cloned().into_iter().flatten();
    let found = splice_app::standing::Marks::default().get(a.doc.project(), &Arc::new(clip(h, id)));
    own.chain(found.iter().cloned()).collect()
}

fn depth(h: &App) -> usize {
    h.state().doc.editor.undo_depth()
}

/// A place of the scene on the monitor at a frame, by the clip's camera.
fn seen(h: &App, film: &ClipId, x: V3, frame: i64) -> Pos2 {
    let camera = clip(h, film).camera.unwrap();
    let ([u, v], _) = camera.shot(time(frame), false).sees(x, camera.bend, camera.aspect).unwrap();
    let r = h.state().program_rect.unwrap();
    r.min + vec2(u as f32 * r.width(), v as f32 * r.height())
}

/// The title's lower edge's middle on the monitor. (That is where one that stands is held.)
fn foot(h: &App, title: &ClipId) -> Pos2 {
    let (a, r) = (h.state(), h.state().program_rect.unwrap());
    let pl = a.program.renderer.placement(title).expect("the title is on the monitor");
    let (x, y) = pl.to_output.apply((pl.ink[0] + pl.ink[2]) / 2.0, pl.ink[3]);
    let (x, y) = pl.through.map_or(Some((x, y)), |t| t.apply(x, y)).expect("before the camera");
    r.min + vec2(x as f32 / pl.output.0 as f32 * r.width(), y as f32 / pl.output.1 as f32 * r.height())
}

/// Opens the group, picks the points of the floor on the monitor and makes it.
fn floor(h: &mut App, film: &ClipId) {
    show(h, film, Tab::Effects);
    h.get_by_label_contains("3D camera").click();
    settle(h);
    let points = h.state().camera_points();
    assert_eq!(points.len(), 23, "all are seen at the first frame");
    let low: Vec<_> = points.iter().filter(|p| p.0 < 20).collect();
    // One by a click (and off again, and on), the rest by a box.
    press(h, low[0].1);
    press(h, low[0].1);
    press(h, low[0].1);
    assert!(h.query_by_label("1 points picked").is_some(), "a click picks, another lets go");
    let (mut a, mut b) = (low[0].1, low[0].1);
    low.iter().for_each(|p| (a, b) = (a.min(p.1), b.max(p.1)));
    drag(h, a - vec2(6.0, 6.0), b + vec2(6.0, 6.0));
    assert!(h.query_by_label("20 points picked").is_some());
    shoot(h, "camera-floor-picks");
    click(h, "Make floor");
}

/// The title's scene is chosen in the inspector: the next click says where it stands.
fn choose_scene(h: &mut App, title: &ClipId) {
    show(h, title, Tab::Inspector);
    h.get_all_by_label("Scene").last().unwrap().scroll_to_me();
    (0..4).for_each(|_| h.step());
    h.get_by_role_and_label(Role::ComboBox, "Scene").click();
    (0..3).for_each(|_| h.step());
    // (The bins have the file's name too.)
    h.get_all_by_label("film.mp4").find(|n| n.rect().min.x > 1290.0).expect("in the list").click();
    settle(h);
}

#[test]
fn a_title_is_put_on_the_floor_and_stays_there() {
    let _one = serial();
    let Some((mut h, _, [film, title])) = opened("camera-floor", dark, true) else { return };
    let before = depth(&h);
    floor(&mut h, &film);
    assert_eq!(depth(&h), before + 1, "one step");
    let camera = clip(&h, &film).camera.unwrap();
    assert_eq!(camera.floor, Some(true));
    let low = &camera.points.list()[..20];
    assert!(low.iter().all(|p| p.at[1].abs() < 1e-3), "the floor is where the points are: {low:?}");
    assert!(camera.points.list()[20..].iter().all(|p| p.at[1] < -1.0), "and up is up");

    // A point that is not on it, among the picks: that is said.
    let says = |h: &App| h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    run(&mut h, Command::Camera(CameraEdit::Floor { clip: film.clone(), picks: (0..20).collect(), origin: None }));
    assert_eq!(says(&h), "The floor goes through 20 points.");
    // Where the shot does not show its lens, no floor is told as good.
    let lens = |h: &mut App, lens: Option<Lens>| {
        let set = |c: &mut splice_model::schema::Clip| Arc::make_mut(c.camera.as_mut().unwrap()).lens = lens;
        h.state_mut().edit(|p, ctx, _| splice_app::grade::edit_clip(p, &film, ctx, set)).unwrap();
        run(h, Command::Camera(CameraEdit::Floor { clip: film.clone(), picks: (0..20).collect(), origin: None }));
    };
    lens(&mut h, Some(Lens::Unseen));
    assert!(says(&h).contains("does not show how long the lens is"), "{}", says(&h));
    lens(&mut h, None);
    assert_eq!(says(&h), "The floor goes through 20 points.");
    run(&mut h, Command::Camera(CameraEdit::Floor { clip: film.clone(), picks: vec![0, 3, 16, 19, 21], origin: None }));
    assert!(says(&h).contains("above or below it"), "{}", says(&h));
    let row = vec![0, 9, 19];
    run(&mut h, Command::Camera(CameraEdit::Floor { clip: film.clone(), picks: row, origin: None }));
    assert!(says(&h).contains("nearly in a line"), "{}", says(&h));
    (0..3).for_each(|_| run(&mut h, Command::Action(Action::Undo)));

    // The title: its scene, then a click where it is to stand.
    choose_scene(&mut h, &title);
    let r = h.state().program_rect.unwrap();
    let to = r.min + vec2(0.4 * r.width(), 0.72 * r.height());
    point(&mut h, to, None);
    h.step();
    shoot(&mut h, "camera-placing");
    let before = depth(&h);
    press(&mut h, to);
    assert_eq!(depth(&h), before + 1, "one step: {:?}", h.state().status.as_ref().map(|s| &s.text));
    let s = placed(&h, &title);
    assert!(s.position[1].abs() < 1e-6 && s.rotation[0].abs() < 1e-6, "upright on the floor: {s:?}");
    for frame in [0i64, 21, 47] {
        run(&mut h, Command::Seek(time(frame)));
        let (is, want) = (foot(&h, &title), seen(&h, &film, s.position, frame));
        assert!((is - want).length() < 1.0, "frame {frame}: {is:?}, not {want:?}");
        if frame == 0 {
            assert!((is - to).length() < 1.5, "{is:?} is not where the click was, {to:?}");
        }
    }
    run(&mut h, Command::Seek(time(12)));
    shoot(&mut h, "camera-title-12");

    // Dragged on the monitor at another frame: under the pointer, on its plane, one step.
    let (from, before) = (foot(&h, &title) - vec2(0.0, 12.0), depth(&h));
    drag(&mut h, from, from + vec2(40.0, -25.0));
    let there = foot(&h, &title) - vec2(0.0, 12.0);
    let moved = placed(&h, &title);
    assert_eq!(depth(&h), before + 1, "one step");
    assert!((there - from - vec2(40.0, -25.0)).length() < 4.0, "{:?}", there - from);
    assert!(moved.position != s.position && moved.rotation == s.rotation && moved.size == s.size);
    // A corner: larger, held where it stands.
    let q = h.state().title_corners(&title).unwrap();
    let before = depth(&h);
    drag(&mut h, q[1], q[1] + (q[1] - q[3]) * 0.5);
    let large = placed(&h, &title);
    assert_eq!(depth(&h), before + 1, "one step");
    assert!(large.size > 1.2 * s.size && large.position == moved.position, "{large:?}");
    shoot(&mut h, "camera-title-moved");

    // Lying, by the row's list: about where it was.
    choose(&mut h, "Stands", "Flat on the floor");
    let flat = placed(&h, &title);
    assert!((flat.rotation[0] + 90.0).abs() < 1e-6 && flat.size == large.size, "{flat:?}");
    // A number typed: one step, and no other changes.
    let before = depth(&h);
    h.get_by_label("Width of its frame there").scroll_to_me();
    (0..3).for_each(|_| h.step());
    h.get_by_label("Width of its frame there").click();
    (0..3).for_each(|_| h.step());
    h.key_press_modifiers(Modifiers::COMMAND, egui::Key::A);
    h.step();
    h.event(Event::Text("4.5".into()));
    h.step();
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    assert_eq!((placed(&h, &title).size, depth(&h)), (4.5, before + 1));

    // Out of the scene and back; and a floor chosen anew takes it along.
    choose(&mut h, "Scene", "Not in a scene");
    assert!(clip(&h, &title).placed.is_none());
    run(&mut h, Command::Action(Action::Undo));
    let (at, s) = (seen(&h, &film, placed(&h, &title).position, 12), placed(&h, &title));
    run(&mut h, Command::Camera(CameraEdit::Floor { clip: film.clone(), picks: vec![], origin: Some(6) }));
    let now = placed(&h, &title);
    assert!(now.position != s.position && now.camera != s.camera);
    assert!((seen(&h, &film, now.position, 12) - at).length() < 0.1, "it is seen where it was");
}

/// A camera that turns, drawn as a homography of one far picture.
fn turning(file: &Path) {
    let noise = |w: u32, h: u32, seed: u32| {
        format!("nullsrc=s={w}x{h}:d=1,geq=lum='random({seed})*255':cb=128:cr=128,scale=1280:720:flags=bicubic")
    };
    let picture = file.with_extension("png");
    let two = format!("{}[a];{}[b];[a][b]blend=all_mode=average", noise(64, 36, 1), noise(200, 112, 2));
    ffmpeg(&["-f", "lavfi", "-i", &two, "-frames:v", "1", picture.to_str().unwrap()]);
    // Where each corner of the picture looks, turned by 0.006 a frame, on the far one.
    let corner = |x: f64, y: f64| {
        let a = "(0.006*on-0.07)";
        let z = format!("(1.2*cos({a})-({x})*sin({a}))");
        (format!("640+1000*(({x})*cos({a})+1.2*sin({a}))/{z}"), format!("360+1000*({y})/{z}"))
    };
    let y = 0.5 * 9.0 / 16.0;
    let at = [corner(-0.5, -y), corner(0.5, -y), corner(-0.5, y), corner(0.5, y)];
    let of: Vec<String> = at.iter().enumerate().map(|(i, (x, y))| format!("x{i}='{x}':y{i}='{y}'")).collect();
    let filter = format!("perspective={}:sense=source:eval=frame:interpolation=cubic,scale=640:360", of.join(":"));
    let film = ["-loop", "1", "-r", "24", "-i", picture.to_str().unwrap(), "-frames:v", "24", "-vf", &filter];
    let write = ["-c:v", "libx264", "-crf", "12", "-pix_fmt", "yuv420p", file.to_str().unwrap()];
    ffmpeg(&[&film[..], &write[..]].concat());
}

#[test]
fn a_clips_camera_is_tracked_and_stopped() {
    let _one = serial();
    let Some((mut h, dir, [film, title])) = opened("camera-turn", turning, false) else { return };
    assert!(choices(h.state().doc.project(), &title).is_empty());
    show(&mut h, &film, Tab::Effects);
    click(&mut h, "3D camera");
    // Stopped: nothing is changed.
    let before = depth(&h);
    h.get_by_label("Track camera").click();
    step_until(&mut h, "it begins", |a| a.camera_progress().is_some());
    h.step();
    h.get_by_label("Stop").click();
    step_until(&mut h, "it ends", |a| a.camera_progress().is_none());
    assert!(clip(&h, &film).camera.is_none() && depth(&h) == before);
    // Tracked: one step, and the camera is the one that drew it.
    // (Where Stop was, a second click of the same double click does not begin again.)
    std::thread::sleep(Duration::from_millis(600));
    settle(&mut h);
    click(&mut h, "Track camera");
    step_until(&mut h, "the camera", |a| a.camera_progress().is_none());
    settle(&mut h);
    let c = clip(&h, &film).camera.unwrap_or_else(|| panic!("{:?}", h.state().status.as_ref().map(|s| &s.text)));
    assert_eq!((depth(&h), c.turns, c.path.list().len()), (before + 1, Some(true), 24));
    let (first, last) = (c.path.list()[0], c.path.list()[23]);
    let turned = splice_model::space::dot(first.ahead(), last.ahead()).acos();
    assert!((turned - 0.006 * 23.0).abs() < 0.002, "{turned}");
    assert!((first.focal / 1.2 - 1.0).abs() < 0.03, "{}", first.focal);
    shoot(&mut h, "camera-tracked");
    // A title faces it and stays on the picture.
    let edit = CameraEdit::Place { clip: title.clone(), camera: c.id.clone(), at: None, stands: Stands::Faces };
    let was = foot(&h, &title);
    run(&mut h, Command::Camera(edit));
    assert!((foot(&h, &title) - was).length() < 1.0, "it stays where it was at the playhead");
    let s = placed(&h, &title);
    run(&mut h, Command::Seek(time(20)));
    // (It faces: its middle is where it is held, and it is hardly turned.)
    let q = h.state().title_corners(&title).unwrap();
    let (middle, want) = (q[0] + (q[2] - q[0]) / 2.0, seen(&h, &film, s.position, 20));
    assert!((middle - want).length() < 2.0, "{middle:?}, not {want:?}");
    assert!(foot(&h, &title).x < was.x - 30.0, "it goes with the picture");
    // The clip shows something else now: a tracking that goes on is given up.
    h.state_mut()
        .run(Command::Camera(CameraEdit::Track { clip: film.clone(), options: Default::default(), marked: false }))
        .unwrap();
    let trim = Command::Trim { id: film.clone(), edge: Edge::End, at: time(18), ripple: false, linked: false };
    h.state_mut().run(trim).unwrap();
    step_until(&mut h, "it is given up", |a| a.camera_progress().is_none());
    assert_eq!(clip(&h, &film).camera.unwrap().id, c.id);
    // What a subject mask says is left out, by the maps that the program keeps.
    use splice_engine::maps::{About, Content, Data, Map, Of, Span};
    let clicks: Vec<splice_model::maps::Click> =
        serde_json::from_value(json!([{"time": 0, "x": 10, "y": 10, "keep": true, "object": 0}])).unwrap();
    let about = About::now(Of::Subject(&clicks), &Content::of(&dir.join("film.mp4")).unwrap());
    let mask = json!({"masks": [{"shape": "subject", "map": {"id": about.id(), "source": [0, 1]}, "clicks": clicks,
        "enabled": false}]});
    let mask = serde_json::from_value(mask).unwrap();
    h.state_mut().edit(|p, ctx, _| splice_app::grade::edit_clip(p, &film, ctx, |k| k.effects = Some(mask))).unwrap();
    let track = |h: &mut App| {
        let options = splice_engine::camera::Options { outside_masks: true, ..Default::default() };
        run(h, Command::Camera(CameraEdit::Track { clip: film.clone(), options, marked: false }));
        step_until(h, "it ends", |a| a.camera_progress().is_none());
        (clip(h, &film).camera.unwrap().id.clone(), h.state().status.as_ref().unwrap().text.clone())
    };
    let (id, said) = track(&mut h);
    assert!(id == c.id && said.contains("is not worked out for all of it"), "{said}");
    let mut write = h.state_mut().shared_maps().write(&about).unwrap();
    for n in 0..18 {
        let part = Data::Subject((0..64 * 36).map(|i| if i % 64 < 12 && i / 64 < 12 { 255 } else { 0 }).collect());
        let map = Map { width: 64, height: 36, data: part };
        write.put(n as u64, Span { from: time(n), to: time(n + 1) }, &map).unwrap();
    }
    drop(write);
    let (id, said) = track(&mut h);
    assert!(id != c.id, "{said}");
}

/// Where a place of the turning film's picture has gone from one frame to another, fractions.
fn turned(at: [f64; 2], from: i64, to: i64) -> [f64; 2] {
    let (x, y) = (at[0] - 0.5, (at[1] - 0.5) * 9.0 / 16.0);
    // (The camera has a focal length of 1.2 and turns by 0.006 a frame.)
    let (sin, cos) = (0.006 * (from - to) as f64).sin_cos();
    let (a, c) = (x * cos + 1.2 * sin, 1.2 * cos - x * sin);
    [0.5 + 1.2 * a / c, 0.5 + 1.2 * y / c * 16.0 / 9.0]
}

/// The title's corners are pinned with the hand and go along with the picture below.
#[test]
fn corners_are_dragged_onto_a_surface_and_follow_it() {
    let _one = serial();
    let Some((mut h, _, [film, title])) = opened("camera-pin", turning, false) else { return };
    run(&mut h, Command::Seek(time(8)));
    show(&mut h, &title, Tab::Effects);
    assert!(h.state().pin_corners().is_none(), "only while its group is open");
    click(&mut h, "Corner pin");
    let r = h.state().program_rect.unwrap();
    let on = |[x, y]: [f64; 2]| r.min + vec2(x as f32 * r.width(), y as f32 * r.height());
    let far = |h: &App, want: [[f64; 2]; 4]| {
        let q = h.state().pin_corners().expect("the corners are on the monitor");
        q.iter().zip(want).map(|(q, w)| q.distance(on(w))).fold(0.0, f32::max)
    };
    assert!(h.query_by_label("Stop").is_none());
    let surface = [[0.3, 0.25], [0.7, 0.3], [0.65, 0.75], [0.25, 0.7]];
    for (i, to) in surface.into_iter().enumerate() {
        let (from, before) = (h.state().pin_corners().unwrap()[i], depth(&h));
        // (Taken a little beside the corner, inside the picture: that much beside it stays.)
        let by = [vec2(3.0, 3.0), vec2(-3.0, 3.0), vec2(-3.0, -3.0), vec2(3.0, -3.0)][i];
        drag(&mut h, from + by, on(to) + by);
        assert_eq!(depth(&h), before + 1, "one step a corner");
    }
    assert!(far(&h, surface) < 0.6, "{}", far(&h, surface));
    let own = clip(&h, &title).corner_pin.unwrap();
    // The letters are where the map of the corners has them.
    let q = h.state().title_corners(&title).unwrap();
    assert!(q.iter().all(|p| p.x > on(surface[3]).x && p.x < on(surface[1]).x), "{q:?}");
    shoot(&mut h, "pin-dragged");
    // Across the others, on the way to a small sign: nothing is shown, and that is said, until the
    // others are there too.
    let sign = [[0.8, 0.8], [0.95, 0.8], [0.95, 0.95], [0.8, 0.95]];
    let crossed = |h: &App| h.query_by_label_contains("These corners cross").is_some();
    for (i, to) in sign.into_iter().enumerate() {
        let from = h.state().pin_corners().unwrap()[i];
        drag(&mut h, from, on(to));
        assert!(crossed(&h) == (i == 0) || i == 1 || i == 2, "corner {i}");
    }
    assert!(far(&h, sign) < 0.6, "{}", far(&h, sign));
    assert!(h.state().title_corners(&title).unwrap().iter().all(|p| p.x > on(sign[0]).x && p.y > on(sign[0]).y));
    (0..3).for_each(|_| run(&mut h, Command::Action(Action::Undo)));
    run(&mut h, Command::Action(Action::Undo));
    assert_eq!(clip(&h, &title).corner_pin.unwrap(), own);

    // Stopped: nothing is changed. Then along with the picture: one step.
    let before = depth(&h);
    h.get_by_label("Follow the surface").scroll_to_me();
    (0..4).for_each(|_| h.step());
    h.get_by_label("Follow the surface").click();
    step_until(&mut h, "it begins", |a| a.pin_progress().is_some());
    h.step();
    h.get_by_label("Stop").click();
    (0..2).for_each(|_| h.step());
    assert!(h.state().pin_progress().is_none() && depth(&h) == before && clip(&h, &title).keyframes.is_none());
    std::thread::sleep(Duration::from_millis(600));
    settle(&mut h);
    h.get_by_label("Follow the surface").click();
    step_until(&mut h, "it begins", |a| a.pin_progress().is_some());
    step_until(&mut h, "it is followed", |a| a.pin_progress().is_none());
    settle(&mut h);
    assert_eq!(depth(&h), before + 1, "one step");
    for frame in [0, 8, 23] {
        run(&mut h, Command::Seek(time(frame)));
        let off = far(&h, surface.map(|p| turned(p, 8, frame)));
        println!("frame {frame}: {off:.2} points off, the monitor {:.0} wide", r.width());
        assert!(off < 1.0, "frame {frame}: {off}");
    }
    shoot(&mut h, "pin-followed");
    // A corner moved by hand now is a keyframe; the stopwatch takes them all off.
    let (keys, q) = (clip(&h, &title).keyframes.unwrap(), h.state().pin_corners().unwrap());
    assert_eq!(keys.len(), 9, "the corners', and where the surface was found");
    drag(&mut h, q[1], q[1] + vec2(20.0, 0.0));
    assert!((h.state().pin_corners().unwrap()[1] - q[1] - vec2(20.0, 0.0)).length() < 1.0);
    run(&mut h, Command::Seek(time(0)));
    assert!(far(&h, surface.map(|p| turned(p, 8, 0))) < 1.0, "there it is as it was");
    // One of the clips changed: a following that goes on is given up.
    let follow = PinEdit::Follow { clip: title.clone(), under: film.clone() };
    h.state_mut().run(Command::Pin(follow)).unwrap();
    let trim = Command::Trim { id: film.clone(), edge: Edge::End, at: time(18), ripple: false, linked: false };
    h.state_mut().run(trim).unwrap();
    step_until(&mut h, "it is given up", |a| a.pin_progress().is_none());
    // Off, and all of it taken away.
    click(&mut h, "Pin the corners");
    assert!(h.state().pin_corners().is_none());
    assert_eq!(clip(&h, &title).keyframes.unwrap().len(), 9, "they are kept");
    click(&mut h, "Reset corners");
    assert!(clip(&h, &title).corner_pin.is_none() && clip(&h, &title).keyframes.is_none());
}

/// The assistant pins corners, also of what stands in a scene; and what an export is told.
#[test]
fn the_assistant_pins_corners() {
    let _one = serial();
    let Some((mut h, _, [film, title])) = opened("camera-pin-tool", dark, true) else { return };
    let tool = |h: &mut App, a: Value| -> Result<(), String> {
        let t = named("corner_pin").unwrap();
        let done = checked(t, &a).and_then(|a| {
            assert!(!(t.says)(h.state().doc.project(), &a).is_empty());
            call(h.state_mut(), t, &a)
        });
        settle(h);
        done.map(|_| ())
    };
    let places = json!([[30, 20], [80, 30], [75, 80], [20, 70]]);
    let edit = CameraEdit::Place { clip: title.clone(), camera: "beef".into(), at: None, stands: Stands::Faces };
    run(&mut h, Command::Camera(edit));
    tool(&mut h, json!({ "clip": title, "corners": places, "at": 0.5 })).unwrap();
    // By the scene and the pin, they are seen there then. (The playhead is where the user left it.)
    run(&mut h, Command::Seek(time(12)));
    show(&mut h, &title, Tab::Effects);
    h.get_by_label_contains("Corner pin").click();
    settle(&mut h);
    let r = h.state().program_rect.unwrap();
    let q = h.state().pin_corners().unwrap();
    for (q, p) in q.iter().zip(places.as_array().unwrap()) {
        let of = |i: usize| p[i].as_f64().unwrap() as f32 / 100.0;
        let want = r.min + vec2(of(0) * r.width(), of(1) * r.height());
        assert!((*q - want).length() < 0.6, "{q:?}, not {want:?}");
    }
    shoot(&mut h, "pin-in-scene");
    let wrong = json!([[30, 20], [75, 80], [80, 30], [20, 70]]);
    let e = tool(&mut h, json!({ "clip": title, "corners": wrong })).unwrap_err();
    assert!(e.contains("clockwise"), "{e}");
    let e = tool(&mut h, json!({ "clip": title, "follow": title })).unwrap_err();
    assert!(e.contains("another clip"), "{e}");
    // Two keyframes, by hand.
    tool(&mut h, json!({ "clip": title, "corners": places, "at": 0.5, "keyframe": true })).unwrap();
    let there = json!([[35, 25], [80, 30], [75, 80], [20, 70]]);
    tool(&mut h, json!({ "clip": title, "corners": there, "at": 1 })).unwrap();
    let keys = clip(&h, &title).keyframes.unwrap();
    assert!(keys.len() == 8 && keys["pin.x1"].len() == 2, "{keys:?}");
    let (flat, notes) = without_scenes((h.state().doc.project().clone(), Vec::new()));
    assert!(flat.clips.iter().all(|c| c.corner_pin.is_none() && c.keyframes.is_none()));
    assert!(notes.iter().any(|n| n.contains("corners of “Here”") && n.contains("not carried")), "{notes:?}");
    tool(&mut h, json!({ "clip": title, "off": true })).unwrap();
    assert_eq!(clip(&h, &title).corner_pin.unwrap().enabled, Some(false));
    tool(&mut h, json!({ "clip": title, "remove": true })).unwrap();
    assert!(clip(&h, &title).corner_pin.is_none() && clip(&h, &title).keyframes.is_none());
    assert!(tool(&mut h, json!({ "clip": film, "follow": title })).is_err());
}

/// The assistant does the same with its tools; and what an export is told.
#[test]
fn the_assistant_puts_a_title_in_the_scene() {
    let _one = serial();
    let Some((mut h, _, [film, title])) = opened("camera-tool", dark, true) else { return };
    let tool = |h: &mut App, name: &str, a: Value| -> Result<String, String> {
        let t = named(name).unwrap();
        let done = checked(t, &a).and_then(|a| {
            assert!(!(t.says)(h.state().doc.project(), &a).is_empty());
            call(h.state_mut(), t, &a)
        });
        settle(h);
        match done? {
            Did::Said(s) => Ok(s),
            _ => panic!("{name} answers at once"),
        }
    };
    let e = tool(&mut h, "place_in_scene", json!({ "clip": title })).unwrap_err();
    assert!(e.contains("track_camera"), "{e}");
    let on = json!({ "clip": title, "scene": film, "x": 50, "y": 80, "stands": "flat" });
    let e = tool(&mut h, "place_in_scene", on.clone()).unwrap_err();
    assert!(e.contains("floor"), "{e}");
    let listed = tool(&mut h, "scene_points", json!({ "clip": film, "at": 0 })).unwrap();
    let listed: Value = serde_json::from_str(&listed).unwrap();
    assert_eq!(listed["seenHere"], 23);
    let low: Vec<Value> = [0, 3, 16, 19].map(|i| json!([listed["points"][i]["x"], listed["points"][i]["y"]])).into();
    tool(&mut h, "track_camera", json!({ "clip": film, "floor": low, "at": 0 })).unwrap();
    assert_eq!(clip(&h, &film).camera.unwrap().floor, Some(true));
    tool(&mut h, "place_in_scene", on).unwrap();
    let s = placed(&h, &title);
    let r = h.state().program_rect.unwrap();
    let at = seen(&h, &film, s.position, 0);
    assert!((at - (r.min + vec2(0.5 * r.width(), 0.8 * r.height()))).length() < 1.0, "{at:?}");
    tool(&mut h, "place_in_scene", json!({ "clip": title, "width": 3, "position": [1, 0, 6] })).unwrap();
    let now = placed(&h, &title);
    assert_eq!((now.size, now.position, now.rotation), (3.0, [1.0, 0.0, 6.0], s.rotation));
    // What the chat reads of it is short: never the path.
    let read = tool(&mut h, "get_clips", json!({ "clips": [film, title] })).unwrap();
    assert!(read.len() < 4000 && read.contains("floorChosen") && read.contains("inScene"), "{read}");
    // It cannot stand in its own scene.
    assert!(tool(&mut h, "place_in_scene", json!({ "clip": film, "scene": film })).is_err());

    let (flat, notes) = without_scenes((h.state().doc.project().clone(), Vec::new()));
    assert!(flat.clips.iter().all(|c| c.camera.is_none() && c.placed.is_none()));
    assert!(notes.len() == 1 && notes[0].contains("Here") && notes[0].contains("not carried"), "{notes:?}");

    // The timeline has nothing to say of it, until its scene does not last as long as it does, or
    // goes; and an edit that does that says so.
    assert_eq!(marks(&h, &title), Vec::<String>::new());
    let there = h.state().doc.project().clone();
    let end = time(24);
    run(&mut h, Command::Trim { id: film.clone(), edge: Edge::End, at: end, ripple: false, linked: false });
    assert_eq!(marks(&h, &title), [AWAY]);
    let left = left_behind(&there, h.state().doc.project());
    assert!(left.len() == 1 && left[0].contains("Here") && left[0].contains(AWAY), "{left:?}");
    run(&mut h, Command::Action(Action::Undo));
    let left = tool(&mut h, "delete_clips", json!({ "clips": [film], "ripple": false })).unwrap();
    assert!(left.contains("leftBehind") && left.contains(GONE), "{left}");
    run(&mut h, Command::Action(Action::Undo));

    // Its camera taken away: it lies flat, and that is said.
    tool(&mut h, "track_camera", json!({ "clip": film, "remove": true })).unwrap();
    settle(&mut h);
    assert_eq!(marks(&h, &title), [GONE]);
    tool(&mut h, "place_in_scene", json!({ "clip": title, "out": true })).unwrap();
    assert!(clip(&h, &title).placed.is_none());
}

/// On footage that is stabilised the points are where the steadied picture shows them, and what is put in the
/// scene stands where the click was.
#[test]
fn on_steadied_footage_a_click_is_where_it_is_seen() {
    use splice_engine::stabilize::{FileIdentity, Motion, Store, VERSION};
    let _one = serial();
    let Some((mut h, dir, [film, title])) = opened("camera-steadied", dark, true) else { return };
    let step = |i: usize| if i.is_multiple_of(5) { [60.0, -30.0, 0.06] } else { [-15.0, 7.5, -0.015] };
    let motion = Motion {
        version: VERSION,
        file: FileIdentity::of(&dir.join("film.mp4")).unwrap(),
        width: 640,
        height: 360,
        turned: false,
        first: 0,
        source: [0.0, 2.0],
        offset: 0.0,
        steps: (0..48).map(step).collect(),
        tripod: vec![[0.0; 3]; 48],
        shake: 5.0,
    };
    let id = "0123456789abcdef0123456789abcdef";
    Store::new(h.state().stabilize_store()).save(id, &motion).unwrap();
    show(&mut h, &film, Tab::Effects);
    h.get_by_label_contains("3D camera").click();
    run(&mut h, Command::Seek(time(6)));
    let as_taken = h.state().camera_points()[0].1;
    let how = json!({ "stabilize": { "analysis": id, "source": [0.0, 2.0], "smoothing": 12, "maxShift": -1 } });
    change(&mut h, |p| of(p, &film).effects = serde_json::from_value(how.clone()).unwrap());
    let steadied = h.state().camera_points()[0].1;
    assert!((as_taken - steadied).length() > 10.0, "{as_taken:?} {steadied:?}");
    choose_scene(&mut h, &title);
    let r = h.state().program_rect.unwrap();
    let to = r.min + vec2(0.4 * r.width(), 0.6 * r.height());
    press(&mut h, to);
    let is = middle(&h, &title);
    assert!((is - to).length() < 1.0, "{is:?}, not {to:?}");
}

/// The handles of a mask are where the mask is, on a clip that stands in a scene.
#[test]
fn a_masks_handles_are_on_what_stands_in_a_scene() {
    let _one = serial();
    let Some((mut h, _, [film, title])) = opened("camera-mask", dark, true) else { return };
    let camera = "beef".to_string();
    let edit = CameraEdit::Place { clip: title.clone(), camera, at: Some([0.6, 0.5]), stands: Stands::Faces };
    run(&mut h, Command::Camera(edit));
    let turned = Placed { rotation: [20.0, 40.0, 10.0], ..placed(&h, &title) };
    run(&mut h, Command::Camera(CameraEdit::Set(title.clone(), Box::new(turned.clone()))));
    let map = h.state().picture_map(&title, h.state().program_rect.unwrap()).unwrap();
    let camera = clip(&h, &film).camera.unwrap();
    // Each place of its sheet, by the scene, is where the handles' map says; and back.
    let rows = turned.sheet(camera.shot(Time::ZERO, false), SIZE.0 / SIZE.1).unwrap();
    let r = h.state().program_rect.unwrap();
    for (u, v) in [(0.1, 0.2), (0.5, 0.5), (0.9, 0.3), (0.4, 0.95)] {
        let [x, y, z] = splice_model::space::apply(&rows, [u, v, 1.0]);
        let want = r.min + vec2((0.5 + x / z) as f32 * r.width(), (0.5 + y / z * 16.0 / 9.0) as f32 * r.height());
        let is = map.screen(u, v);
        assert!((is - want).length() < 0.3, "{is:?}, not {want:?}");
        let (a, b) = map.picture(is);
        assert!((a - u).hypot(b - v) < 1e-3, "{a} {b}, not {u} {v}");
    }
}

/// Runs a tool; what it says.
fn tool(h: &mut App, name: &str, a: Value) -> Result<String, String> {
    let t = named(name).unwrap();
    let done = checked(t, &a).and_then(|a| {
        assert!(!(t.says)(h.state().doc.project(), &a).is_empty());
        call(h.state_mut(), t, &a)
    });
    settle(h);
    match done? {
        Did::Said(s) => Ok(s),
        _ => Ok(String::new()),
    }
}

fn says(h: &App) -> String {
    h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
}

/// Changes clips in one step, as an edit of the interface does.
fn change(h: &mut App, f: impl Fn(&mut splice_model::Project)) {
    let done = h.state_mut().edit(|p, ctx, _| {
        let mut next = p.to_project();
        f(&mut next);
        splice_model::edit::commit(p, next, ctx)
    });
    done.unwrap();
    settle(h);
}

fn of<'a>(p: &'a mut splice_model::Project, id: &ClipId) -> impl std::ops::DerefMut<Target = Clip> + use<'a> {
    let i = p.clips.position(id).unwrap();
    p.clips.make_mut(i)
}

/// A tool names a moment, and the monitor shows another: the footage is where it is at that moment.
#[test]
fn the_assistant_places_by_the_moment_it_names() {
    let _one = serial();
    let Some((mut h, _, [film, title])) = opened("camera-moment", dark, true) else { return };
    let key = |a: f64, b: f64| json!([{"time": time(0), "value": a}, {"time": time(40), "value": b}]);
    let cases = [
        json!({"scale": key(100.0, 40.0), "x": key(0.0, 20.0)}),
        json!({"scale": key(50.0, 50.0), "y": key(-10.0, 10.0), "rotation": key(0.0, 30.0)}),
    ];
    for (n, keys) in cases.into_iter().enumerate() {
        let keys: splice_model::schema::Clip = {
            let mut c = clip(&h, &film);
            c.keyframes = Some(serde_json::from_value(keys).unwrap());
            c.finish = (n == 1).then(|| serde_json::from_value(json!({"flip": {"horizontal": true}})).unwrap());
            c
        };
        change(&mut h, |p| *of(p, &film) = keys.clone());
        run(&mut h, Command::Seek(time(40)));
        assert_eq!(h.state().program.renderer.shown(), Some((time(40), false)));
        let listed = tool(&mut h, "scene_points", json!({ "clip": film, "at": 0.25 })).unwrap();
        let listed: Value = serde_json::from_str(&listed).unwrap();
        let wanted = json!({ "clip": title, "scene": film, "at": 0.25, "x": 45, "y": 40, "stands": "facing" });
        tool(&mut h, "place_in_scene", wanted).unwrap();
        let s = placed(&h, &title);
        // One that is told no place stays where it is seen; it moves by itself.
        tool(&mut h, "place_in_scene", json!({ "clip": title, "out": true })).unwrap();
        change(&mut h, |p| {
            of(p, &title).keyframes = Some(serde_json::from_value(json!({"x": key(-12.0, 25.0)})).unwrap())
        });
        run(&mut h, Command::Seek(time(6)));
        let lay = middle(&h, &title);
        run(&mut h, Command::Seek(time(40)));
        tool(&mut h, "place_in_scene", json!({ "clip": title, "scene": film, "at": 0.25, "stands": "facing" }))
            .unwrap();
        run(&mut h, Command::Seek(time(6)));
        let stands = middle(&h, &title);
        assert!((lay - stands).length() < 1.5, "case {n}: it was at {lay:?} and stands at {stands:?}");

        // The monitor there.
        let r = h.state().program_rect.unwrap();
        let map = h.state().picture_map(&film, r).unwrap();
        let camera = clip(&h, &film).camera.unwrap();
        let on = |x: V3| {
            let ([u, v], _) = camera.shot(time(6), false).sees(x, 0.0, camera.aspect).unwrap();
            map.screen(u, v)
        };
        let want = r.min + vec2(0.45 * r.width(), 0.4 * r.height());
        assert!((on(s.position) - want).length() < 0.6, "case {n}: {:?}, not {want:?}", on(s.position));
        for q in listed["points"].as_array().unwrap() {
            let at = |k: &str| q[k].as_f64().unwrap() as f32 / 100.0;
            let x: V3 = serde_json::from_value(q["scene"].clone()).unwrap();
            let is = r.min + vec2(at("x") * r.width(), at("y") * r.height());
            assert!((is - on(x)).length() < 1.5, "case {n}: a point at {is:?}, not {:?}", on(x));
        }
        (0..2).for_each(|_| run(&mut h, Command::Action(Action::Undo)));
        tool(&mut h, "place_in_scene", json!({ "clip": title, "out": true })).unwrap_or_default();
    }
    // The points asked for of one copy of the shot are that one's, not those of the copy above it.
    let points = |h: &mut App, id: &str| {
        let v: Value = serde_json::from_str(&tool(h, "scene_points", json!({ "clip": id, "at": 0 })).unwrap()).unwrap();
        v["points"][0].clone()
    };
    let alone = points(&mut h, &film);
    let copy = {
        let mut c = clip(&h, &film);
        (c.id, c.track) =
            ("copy".into(), "5".parse::<i64>().map(|n| serde_json::from_value(json!(n)).unwrap()).unwrap());
        c.keyframes = None;
        c.transform = Some(serde_json::from_value(json!({"scale": 30})).unwrap());
        Arc::new(c)
    };
    change(&mut h, |p| p.clips.push(copy.clone()));
    assert_eq!(points(&mut h, &film), alone);
    assert!(points(&mut h, "copy") != alone);
}

/// Where the middle of a title's letters is on the monitor.
fn middle(h: &App, title: &ClipId) -> Pos2 {
    let (a, r) = (h.state(), h.state().program_rect.unwrap());
    let pl = a.program.renderer.placement(title).expect("the title is on the monitor");
    let (x, y) = pl.to_output.apply((pl.ink[0] + pl.ink[2]) / 2.0, (pl.ink[1] + pl.ink[3]) / 2.0);
    let (x, y) = pl.through.map_or(Some((x, y)), |t| t.apply(x, y)).expect("before the camera");
    r.min + vec2(x as f32 / pl.output.0 as f32 * r.width(), y as f32 / pl.output.1 as f32 * r.height())
}

#[test]
fn pinned_footage_and_things_in_its_scene_do_not_go_together() {
    let _one = serial();
    let Some((mut h, _, [film, title])) = opened("camera-tangled", dark, true) else { return };
    let corners = json!([[30, 20], [80, 30], [75, 80], [20, 70]]);
    let place = json!({ "clip": title, "scene": film, "at": 0, "x": 50, "y": 50, "stands": "facing" });
    tool(&mut h, "place_in_scene", place.clone()).unwrap();
    let e = tool(&mut h, "corner_pin", json!({ "clip": film, "corners": corners, "at": 0 })).unwrap_err();
    assert!(e.contains("would not go along"), "{e}");
    assert!(clip(&h, &film).corner_pin.is_none());
    tool(&mut h, "place_in_scene", json!({ "clip": title, "out": true })).unwrap();
    tool(&mut h, "corner_pin", json!({ "clip": film, "corners": corners, "at": 0 })).unwrap();
    let e = tool(&mut h, "place_in_scene", place).unwrap_err();
    assert!(e.contains("corner pin off it first"), "{e}");
}

/// Followed for a part of the clip: the user's keyframes outside of that stay, and what is said is so.
#[test]
fn following_takes_only_the_keyframes_it_replaces() {
    let _one = serial();
    let Some((mut h, _, [film, title])) = opened("camera-pin-part", turning, false) else { return };
    // The footage begins six frames after the title.
    run(&mut h, Command::Trim { id: film.clone(), edge: Edge::Start, at: time(6), ripple: false, linked: false });
    let surface = [[30.0, 25.0], [70.0, 30.0], [65.0, 75.0], [25.0, 70.0]];
    let put = |h: &mut App, frame: i64, right: f64, key: bool| {
        let q = surface.map(|[x, y]| [x + right, y]);
        tool(h, "corner_pin", json!({"clip": title, "corners": q, "at": time(frame).as_secs_f64(), "keyframe": key}))
            .unwrap();
    };
    let follow = |h: &mut App| {
        run(h, Command::Seek(time(12)));
        h.state_mut().run(Command::Pin(PinEdit::Follow { clip: title.clone(), under: film.clone() })).unwrap();
        step_until(h, "it is followed", |a| a.pin_progress().is_none());
        settle(h);
    };
    let bare = h.state().doc.project().clone();
    for (frame, right) in [(0, -10.0), (2, -5.0), (12, 0.0), (18, 9.0)] {
        put(&mut h, frame, right, true);
    }
    let was = clip(&h, &title);
    follow(&mut h);
    let said = says(&h);
    assert!(said.contains("from 01:00:00:06 to 01:00:00:23") && !said.contains("all the time"), "{said}");
    assert!(
        said.contains("not under it before that") && said.contains("1 other time in there were replaced"),
        "{said}"
    );
    let now = clip(&h, &title);
    let early = |c: &Clip| {
        let all = c.keyframes.clone().unwrap()["pin.x1"].clone();
        all.into_iter().filter(|k| k.time < time(6)).collect::<Vec<_>>()
    };
    assert_eq!((early(&was).len(), early(&now)), (2, early(&was)));
    assert_eq!(marks(&h, &title), Vec::<String>::new(), "before that they are as the user put them");

    // Nothing by hand: the time before is marked, on the timeline and to the assistant.
    change(&mut h, |p| *p = bare.to_project());
    put(&mut h, 12, 0.0, false);
    follow(&mut h);
    let said = says(&h);
    assert!(!said.contains("all the time") && !said.contains("replaced"), "{said}");
    let mark = marks(&h, &title);
    assert!(mark.len() == 1 && mark[0].contains("do not go along from 01:00:00:00 to 01:00:00:06"), "{mark:?}");
    // Moved to another time that is nothing new.
    let was = h.state().doc.project().clone();
    change(&mut h, |p| of(p, &title).start = time(9));
    assert_eq!(marks(&h, &title).len(), 1);
    assert_eq!(left_behind(&was, h.state().doc.project()), Vec::<String>::new());
    run(&mut h, Command::Action(Action::Undo));
    // A keyframe there, however it is set, is a place by hand; taken away again, it is not.
    let still = h.state().doc.project().clone();
    let key = |h: &mut App, edit: KeyEdit| {
        run(h, Command::Seek(time(2)));
        h.state_mut().run(Command::Key { clip: title.clone(), prop: "pin.x1", edit }).unwrap();
        settle(h);
        marks(h, &title).len()
    };
    assert_eq!((key(&mut h, KeyEdit::Add), key(&mut h, KeyEdit::Remove)), (0, 1));
    change(&mut h, |p| *p = still.to_project());
    assert_eq!(key(&mut h, KeyEdit::Value(3.0)), 0);
    change(&mut h, |p| *p = still.to_project());
    tool(&mut h, "set_keyframes", json!({"clip": title, "value": "pin.x1", "keys": [{"time": 0.1, "value": 4}]}))
        .unwrap();
    assert_eq!(marks(&h, &title), Vec::<String>::new());
    change(&mut h, |p| *p = still.to_project());
    // The stopwatch off: they go along with nothing any more, and nothing is left of it.
    assert_eq!(key(&mut h, KeyEdit::Animate(false)), 0);
    assert_eq!(clip(&h, &title).keyframes, None);
    change(&mut h, |p| *p = still.to_project());
    assert_eq!(marks(&h, &title).len(), 1);
    // Put there by hand, it is as wanted.
    put(&mut h, 0, -10.0, false);
    assert_eq!(marks(&h, &title), Vec::<String>::new());

    // All of it: that is said, until the clip is made longer.
    change(&mut h, |p| *p = bare.to_project());
    run(&mut h, Command::Trim { id: title.clone(), edge: Edge::Start, at: time(6), ripple: false, linked: false });
    put(&mut h, 12, 0.0, false);
    follow(&mut h);
    assert!(says(&h).contains("all the time."), "{}", says(&h));
    assert_eq!(marks(&h, &title), Vec::<String>::new());
    run(&mut h, Command::Trim { id: title.clone(), edge: Edge::End, at: time(36), ripple: false, linked: false });
    assert!(says(&h).contains("do not go along from 01:00:01:00 to 01:00:01:12"), "{}", says(&h));
    assert_eq!(marks(&h, &title).len(), 1);
    // Shorter and longer again: the corners' keyframes were cut there.
    run(&mut h, Command::Trim { id: title.clone(), edge: Edge::End, at: time(18), ripple: false, linked: false });
    assert_eq!(marks(&h, &title), Vec::<String>::new());
    run(&mut h, Command::Trim { id: title.clone(), edge: Edge::Start, at: time(3), ripple: false, linked: false });
    assert!(says(&h).contains("do not go along from 01:00:00:03 to 01:00:00:06"), "{}", says(&h));
    put(&mut h, 4, 0.0, false);
    assert_eq!(marks(&h, &title), Vec::<String>::new());
}

/// What lies flat, stands still or shows nothing is said at the edit, marked, and asked about once
/// before an export.
#[test]
fn an_export_asks_once_about_what_lost_its_place() {
    use splice_app::dialogs::Dialog;
    use splice_app::export::{ExportSettings, Span};
    use splice_app::standing::in_frames;
    use splice_model::pin::Pin;
    let _one = serial();
    let Some((mut h, dir, [film, title])) = opened("camera-export", dark, true) else { return };
    let place = json!({ "clip": title, "scene": film, "at": 0, "x": 50, "y": 50, "stands": "facing" });
    tool(&mut h, "place_in_scene", place).unwrap();
    let asks = |h: &App| in_frames(h.state().doc.project(), (0, 48));
    assert_eq!(asks(&h), Vec::<String>::new());

    // The footage is deleted by hand.
    run(&mut h, Command::Select(vec![film.clone()], SelectMode::Replace));
    run(&mut h, Command::Action(Action::Delete));
    assert!(h.state().doc.project().clip(&film).is_none());
    assert!(says(&h).contains("“Here” on V4: the scene this stands in is gone"), "{}", says(&h));
    assert_eq!(marks(&h, &title), [GONE]);
    assert_eq!(asks(&h).len(), 1);
    // The marks are made once for a state of the project.
    let made = h.state().timeline.marks.made;
    (0..5).for_each(|_| h.step());
    assert_eq!(h.state().timeline.marks.made, made);
    // In a sequence in the sequence; hidden, switched off or outside the range it is not seen.
    let whole = h.state().doc.project().clone();
    run(&mut h, Command::Select(vec![title.clone()], SelectMode::Replace));
    run(&mut h, Command::Nest("Inner".into()));
    assert_eq!(asks(&h).len(), 1);
    // A part of that sequence, from half a second on; what stands in it begins after three quarters.
    let nest = h.state().doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    let part = |p: &mut splice_model::Project| {
        let i = p.media.iter().position(|m| m.id == nest).unwrap();
        let mut whole = (*p.media[i]).clone();
        let mut part = whole.clone();
        let inner = whole.nested_project.as_mut().unwrap();
        let t = inner.clips.iter().position(|c| c.placed.is_some()).unwrap();
        inner.clips.make_mut(t).start = time(18);
        p.media[i] = Arc::new(whole);
        (part.id, part.nested_project, part.nested_sequence) = ("part".into(), None, None);
        (part.parent_media_id, part.subclip_in, part.subclip_out) =
            (Some(nest.clone()), Some(time(12)), Some(time(48)));
        p.media.push(Arc::new(part));
        let c = p.clips.iter().position(|c| c.media_id.as_ref() == Some(&nest)).unwrap();
        let mut c = p.clips.make_mut(c);
        (c.media_id, c.source_in, c.duration) = (Some("part".into()), Time::ZERO, time(24));
    };
    change(&mut h, part);
    let within = |h: &App, frames| in_frames(h.state().doc.project(), frames).len();
    assert_eq!((within(&h, (0, 5)), within(&h, (0, 24)), within(&h, (8, 12))), (0, 1, 1));
    change(&mut h, |p| *p = whole.to_project());
    change(&mut h, |p| of(p, &title).enabled = Some(false));
    assert_eq!(asks(&h).len(), 0);
    run(&mut h, Command::Action(Action::Undo));
    change(&mut h, |p| p.track_state = serde_json::from_value(json!({"video:4": {"hidden": true}})).unwrap());
    assert_eq!(asks(&h).len(), 0);
    run(&mut h, Command::Action(Action::Undo));
    run(&mut h, Command::Trim { id: title.clone(), edge: Edge::Start, at: time(24), ripple: false, linked: false });
    assert_eq!((in_frames(h.state().doc.project(), (0, 24)).len(), asks(&h).len()), (0, 1));
    run(&mut h, Command::Action(Action::Undo));

    // Corners that cross: with when.
    change(&mut h, |p| {
        let mut c = of(p, &title);
        (c.placed, c.corner_pin) = (None, Some(Pin { x1: Some(150.0), y1: Some(150.0), ..Default::default() }));
    });
    let mark = marks(&h, &title);
    assert!(mark.len() == 1 && mark[0].contains("cross") && mark[0].contains("from 01:00:00:00"), "{mark:?}");

    // The dialog's question; Export asks again, Export like this does not.
    let click = |h: &mut App, label: &str| {
        h.get_by_role_and_label(Role::Button, label).click();
        (0..3).for_each(|_| h.step());
    };
    let mut s = ExportSettings::new("asked", &dir);
    (s.preset, s.path) = ("prores_proxy".into(), dir.join("asked.mov"));
    let made = s.path.clone();
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s.clone()), None));
    (0..2).for_each(|_| h.step());
    let asked = |h: &App| match &h.state().dialog {
        Some(Dialog::Export(_, Some(e))) => e.contains("“Here” on V4") && e.ends_with(LIKE_THIS),
        _ => false,
    };
    assert!(h.query_by_role_and_label(Role::Button, "Export like this").is_none());
    click(&mut h, "Export");
    assert!(asked(&h) && h.state().export.is_none());
    shoot(&mut h, "camera-export-asks");
    click(&mut h, "Export");
    assert!(asked(&h) && h.state().export.is_none());
    // A yes is to what was said: another part shows more, and is asked about again.
    run(&mut h, Command::Seek(time(0)));
    let marks =
        |p: &mut splice_model::Project| p.marks = serde_json::from_value(json!({"in": time(0), "out": time(9)})).ok();
    change(&mut h, marks);
    let set = |h: &mut App, f: &dyn Fn(&mut ExportSettings)| match &mut h.state_mut().dialog {
        Some(Dialog::Export(s, _)) => f(s),
        _ => panic!("no dialog"),
    };
    set(&mut h, &|s| s.span = Span::InOut);
    click(&mut h, "Export");
    assert!(asked(&h));
    set(&mut h, &|s| s.span = Span::Whole);
    click(&mut h, "Export like this");
    assert!(asked(&h) && h.state().export.is_none() && !made.exists());
    // Export takes the yes back.
    click(&mut h, "Export");
    assert!(asked(&h) && h.state().export.is_none() && !made.exists());
    click(&mut h, "Export like this");
    step_until(&mut h, "the export", |a| a.export.is_none());
    assert!(made.exists());
    h.state_mut().dialog = None;
    // A range without it is not asked about; the assistant is told, and can say that the user agreed.
    s.path = dir.join("more.mov");
    assert!(h.state_mut().start_export(s.clone()).unwrap_err().ends_with(LIKE_THIS));
    let e = tool(&mut h, "export_video", json!({ "format": "prores_proxy", "path": s.path })).unwrap_err();
    assert!(e.ends_with(LIKE_THIS), "{e}");
    // (Of pictures, too.)
    let e = tool(&mut h, "export_video", json!({ "format": "png", "path": dir.join("stills") })).unwrap_err();
    assert!(e.ends_with(LIKE_THIS) && !dir.join("stills").exists(), "{e}");
    tool(&mut h, "export_video", json!({ "format": "prores_proxy", "path": s.path, "lost_agreed": true })).unwrap();
    let made = s.path.clone();
    step_until(&mut h, "the export", move |_| made.exists());
    step_until(&mut h, "its end", |a| a.export.is_none());
    h.state_mut().dialog = None;
    run(&mut h, Command::Trim { id: title.clone(), edge: Edge::Start, at: time(24), ripple: false, linked: false });
    h.state_mut().focus = splice_app::app::Focus::Program;
    run(&mut h, Command::Seek(time(0)));
    run(&mut h, Command::Action(Action::MarkIn));
    run(&mut h, Command::Seek(time(10)));
    run(&mut h, Command::Action(Action::MarkOut));
    (s.path, s.span) = (dir.join("part.mov"), Span::InOut);
    h.state_mut().start_export(s).unwrap();
    step_until(&mut h, "the export", |a| a.export.is_none());
}

/// A camera that was taken for one that moves, though it may have stood on a tripod while something large went
/// past: asked where it is seen, answered by a click or by the assistant, and no reason to stop an export.
#[test]
fn a_camera_that_may_have_stood_is_asked_about() {
    let _one = serial();
    let Some((mut h, _, [film, _])) = opened("camera-tripod", turning, true) else { return };
    let perhaps = |h: &mut App| {
        let set = |c: &mut Clip| Arc::make_mut(c.camera.as_mut().unwrap()).tripod = Some(true);
        h.state_mut().edit(|p, ctx, _| splice_app::grade::edit_clip(p, &film, ctx, set)).unwrap();
        settle(h);
    };
    let asked = |h: &App| clip(h, &film).camera.unwrap().tripod == Some(true);
    assert_eq!(marks(&h, &film), Vec::<String>::new());
    show(&mut h, &film, Tab::Effects);
    h.get_by_label_contains("3D camera").click();
    settle(&mut h);
    assert!(h.query_by_label("It moved").is_none() && h.query_by_label("It only turned").is_none());

    perhaps(&mut h);
    let mark = marks(&h, &film);
    assert!(mark.len() == 1 && mark[0].contains("stood on a tripod"), "{mark:?}");
    assert_eq!(splice_app::standing::in_frames(h.state().doc.project(), (0, 48)), Vec::<String>::new());
    assert!(h.query_by_label_contains("a floor would lean").is_some());
    h.get_by_label("It moved").scroll_to_me();
    (0..4).for_each(|_| h.step());
    shoot(&mut h, "camera-tripod");
    let floor = CameraEdit::Floor { clip: film.clone(), picks: (0..20).collect(), origin: None };
    run(&mut h, Command::Camera(floor));
    let said = h.state().status.as_ref().unwrap().text.clone();
    assert!(said.starts_with("The floor goes through 20 points.") && said.contains("tripod"), "{said}");
    let read = tool(&mut h, "get_clips", json!({ "clips": [film] })).unwrap();
    assert!(read.contains("may also have stood on a tripod"), "{read}");

    // It moved: the same camera, and it is not asked again. (One step; and so for the assistant.)
    let (before, was) = (depth(&h), clip(&h, &film).camera.unwrap());
    click(&mut h, "It moved");
    let now = clip(&h, &film).camera.unwrap();
    assert!(!asked(&h) && now.path == was.path && now.id == was.id && depth(&h) == before + 1);
    assert_eq!(marks(&h, &film), Vec::<String>::new());
    run(&mut h, Command::Action(Action::Undo));
    assert!(asked(&h));
    tool(&mut h, "track_camera", json!({ "clip": film, "movement": "moves" })).unwrap();
    assert!(!asked(&h) && h.state().camera_progress().is_none());

    // It only turned: tracked again as that.
    perhaps(&mut h);
    let before = depth(&h);
    click(&mut h, "It only turned");
    step_until(&mut h, "the camera", |a| a.camera_progress().is_none());
    settle(&mut h);
    let now = clip(&h, &film).camera.unwrap();
    assert!(!now.moves() && now.tripod.is_none() && now.id != was.id && depth(&h) == before + 1);
}

#[test]
fn what_is_rough_is_said_to_be() {
    let dir = common::scratch("camera-said");
    let file = dir.join("film.mp4");
    std::fs::write(&file, [7; 100]).unwrap();
    let good = camera(&file);
    let of = |f: &dyn Fn(&mut Camera)| {
        let mut c = good.clone();
        f(&mut c);
        splice_app::camera::quality(&c)
    };
    let (text, warn) = of(&|_| ());
    assert!(!warn && text.contains("32 mm") && text.contains("91 %") && !text.contains("how long the lens"), "{text}");
    // Where a third moves by itself that is a warning, and where some does it is asked calmly.
    for (fits, turns, warns, asks) in [
        (69.0, None, true, false),
        (70.0, None, false, true),
        (91.9, None, false, true),
        (92.0, None, false, false),
        (80.0, Some(true), false, false),
        (68.0, Some(true), false, false),
        (45.0, Some(true), true, false),
    ] {
        let (text, warn) = of(&|c| (c.fits, c.turns) = (fits, turns));
        assert_eq!((warn, text.contains("look whether things stay")), (warns, warns || asks), "{text}");
        assert_eq!(text.contains("If something large goes past"), asks, "{text}");
    }
    // One that moves and zooms at once fits well where it was mistaken for a bus: the user knows whether it zoomed.
    for (turns, asks) in [(None, true), (Some(true), false)] {
        let (text, warn) = of(&|c| (c.fits, c.zooms, c.turns) = (95.0, Some(true), turns));
        assert_eq!((warn, text.contains("If it did not")), (false, asks), "{text}");
    }
    let (text, warn) = of(&|c| c.error = 2.5);
    assert!(warn && text.contains("only roughly right"), "{text}");
    let (text, warn) = of(&|c| c.lens = Some(Lens::Unseen));
    assert!(warn && text.contains("does not show how long the lens is"), "{text}");
    let (text, warn) = of(&|c| c.lens = Some(Lens::File));
    assert!(!warn && text.contains("the file says so"), "{text}");
}

/// The dialog's question, line by line, after its button `label` is pressed.
fn exports(h: &mut App, label: &str) -> Vec<String> {
    use splice_app::dialogs::Dialog;
    h.get_by_role_and_label(Role::Button, label).click();
    (0..3).for_each(|_| h.step());
    match &h.state().dialog {
        Some(Dialog::Export(_, Some(e))) => e.lines().map(String::from).collect(),
        _ => Vec::new(),
    }
}

/// The export's dialog for the frames from In to Out, or for all.
fn dialog(h: &mut App, file: &Path, marks: Option<(i64, i64)>) {
    use splice_app::dialogs::Dialog;
    use splice_app::export::{ExportSettings, Span};
    if let Some((from, to)) = marks {
        change(h, |p| p.marks = serde_json::from_value(json!({"in": time(from), "out": time(to)})).ok());
    }
    let (mut s, said) = match h.state_mut().dialog.take() {
        Some(Dialog::Export(s, said)) => (s, said),
        _ => (Box::new(ExportSettings::new("asked", file.parent().unwrap())), None),
    };
    (s.preset, s.path) = ("prores_proxy".into(), file.into());
    s.span = if marks.is_some() { Span::InOut } else { Span::Whole };
    h.state_mut().dialog = Some(Dialog::Export(s, said));
    (0..2).for_each(|_| h.step());
}

/// Where the shot below has ended and a small copy of it lies above, that covers what stands in the scene: it
/// is said at the edit, marked, and asked about before an export, with when.
#[test]
fn a_copy_of_the_shot_above_is_said_to_cover_what_stands_in_it() {
    let _one = serial();
    let Some((mut h, dir, [film, title])) = opened("camera-above", dark, true) else { return };
    let place = json!({ "clip": title, "scene": film, "at": 0, "x": 50, "y": 50, "stands": "facing" });
    tool(&mut h, "place_in_scene", place).unwrap();
    change(&mut h, |p| {
        let mut b = (**p.clip(&film).unwrap()).clone();
        (b.id, b.start, b.duration, b.link_group) = ("copy".into(), time(24), time(24), None);
        b.source_in += time(24);
        b.transform = Some(serde_json::from_value(json!({"scale": 25, "x": 30, "y": -30})).unwrap());
        b.track = serde_json::from_value(json!(7)).unwrap();
        p.clips.push(Arc::new(b));
    });
    assert_eq!(marks(&h, &title), Vec::<String>::new());
    run(&mut h, Command::Trim { id: film, edge: Edge::End, at: time(24), ripple: false, linked: false });
    assert!(says(&h).contains(ABOVE), "{}", says(&h));
    assert_eq!(marks(&h, &title), [ABOVE]);
    dialog(&mut h, &dir.join("above.mov"), None);
    let asked = exports(&mut h, "Export");
    assert_eq!(asked, [format!("“Here” on V4: {ABOVE} (from 01:00:01:00 to 01:00:02:00)."), LIKE_THIS.into()]);
    assert!(h.state().export.is_none());
}

/// Every line says when, and a yes is to that: where a wider range shows the same for longer, another thing of
/// the same name, or another reason, it is asked again, and what is new comes first.
#[test]
fn a_wider_range_is_asked_about_again() {
    let _one = serial();
    let Some((mut h, dir, [film, title])) = opened("camera-wider", dark, true) else { return };
    let place = json!({ "clip": title, "scene": film, "at": 0, "x": 50, "y": 50, "stands": "facing" });
    tool(&mut h, "place_in_scene", place).unwrap();
    let whole = h.state().doc.project().to_project();
    let file = dir.join("wider.mov");
    // The shot is there from frame 12 to 30 only.
    change(&mut h, |p| {
        let mut c = of(p, &film);
        c.source_in += time(12);
        (c.start, c.duration) = (time(12), time(18));
    });
    dialog(&mut h, &file, Some((0, 9)));
    let asked = exports(&mut h, "Export");
    assert_eq!(asked, [format!("“Here” on V4: {AWAY} (from 01:00:00:00 to 01:00:00:09)."), LIKE_THIS.into()]);
    dialog(&mut h, &file, None);
    let asked = exports(&mut h, "Export like this");
    assert!(h.state().export.is_none(), "it is so for longer now");
    let when = "(from 01:00:00:00 to 01:00:00:12 and from 01:00:01:06 to 01:00:02:00)";
    assert_eq!(asked, [format!("“Here” on V4: {AWAY} {when}."), LIKE_THIS.into()]);

    // Two of one name, whose scene is gone; and nine more, of which the new ones are named first.
    let twice = |p: &mut splice_model::Project| {
        *p = whole.clone();
        of(p, &film).camera = None;
        of(p, &title).duration = time(9);
        for i in 0..8i64 {
            let mut b = (**p.clip(&title).unwrap()).clone();
            (b.id, b.start, b.duration) = (format!("t{i}").into(), time(12 + 4 * i), time(4));
            p.clips.push(Arc::new(b));
        }
    };
    change(&mut h, twice);
    dialog(&mut h, &file, Some((0, 9)));
    assert_eq!(exports(&mut h, "Export").len(), 2);
    dialog(&mut h, &file, None);
    let asked = exports(&mut h, "Export like this");
    assert!(h.state().export.is_none() && asked.len() == 8, "{asked:?}");
    assert!(asked[0].contains("(from 01:00:00:12 to 01:00:00:16)") && asked[6] == "And 3 more.", "{asked:?}");

    // Two reasons at once, each with its time: the footage is pinned, and ends.
    let pin = splice_model::pin::Pin { x1: Some(20.0), y1: Some(10.0), ..Default::default() };
    // (As an older file may have it.)
    let mut p = whole.clone();
    {
        let mut c = of(&mut p, &film);
        (c.duration, c.corner_pin) = (time(24), Some(pin));
    }
    h.state_mut().doc.editor.replace_current(splice_model::ValidProject::check(p).unwrap());
    settle(&mut h);
    let asked = splice_app::standing::in_frames(h.state().doc.project(), (6, 48));
    assert!(asked.len() == 2, "{asked:?}");
    assert!(asked[0].contains(BENT) && asked[0].ends_with("(from 01:00:00:06 to 01:00:01:00)."), "{asked:?}");
    assert!(asked[1].contains(AWAY) && asked[1].ends_with("(from 01:00:01:00 to 01:00:02:00)."), "{asked:?}");
}

/// The list looks into everything the export draws: a sequence that is an angle of a multicam clip, and what a
/// dissolve shows of one from beyond the cut.
#[test]
fn the_list_looks_into_angles_and_dissolves() {
    use splice_app::standing::in_frames;
    let _one = serial();
    let Some((mut h, _dir, [film, title])) = opened("camera-angles", dark, true) else { return };
    let media = clip(&h, &film).media_id.unwrap();
    let pin = splice_model::pin::Pin { x1: Some(150.0), y1: Some(150.0), ..Default::default() };
    // The title's corners cross from frame 24 of the sequence on.
    change(&mut h, |p| {
        let mut c = of(p, &title);
        (c.start, c.duration, c.corner_pin) = (time(24), time(24), Some(pin.clone()));
    });
    run(&mut h, Command::Select(vec![film.clone(), title.clone()], SelectMode::Replace));
    run(&mut h, Command::Nest("Inner".into()));
    let nested = h.state().doc.project().to_project();
    let nest = nested.media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    let asks = |h: &App, frames| in_frames(h.state().doc.project(), frames);
    assert_eq!((asks(&h, (0, 24)).len(), asks(&h, (0, 25)).len(), asks(&h, (0, 48)).len()), (0, 1, 1));

    let (by, sound) = (splice_app::multicam::SyncBy::InPoints, splice_model::schema::AudioMode::Camera1);
    let cam = h.state_mut().create_multicam(&[nest, media], by, sound, None).unwrap();
    for (angle, lines) in [(0u8, 1), (1, 0)] {
        change(&mut h, |p| {
            let at = p.clips.iter().position(|c| c.kind == ClipKind::Video).unwrap();
            let mut c = p.clips.make_mut(at);
            (c.media_id, c.multicam_angle) = (Some(cam.clone()), Some(angle));
        });
        let asked = asks(&h, (0, 48));
        assert!(asked.len() == lines && asked.iter().all(|l| l.contains("cross")), "angle {angle}: {asked:?}");
    }

    // The sequence is cut at its frame 20 and dissolves into another part of it until its frame 32.
    let mut two = nested;
    let at = two.clips.iter().position(|c| c.kind == ClipKind::Video).unwrap();
    let mut a = (*two.clips[at]).clone();
    (a.duration, a.link_group) = (time(20), None);
    let mut b = Clip { id: "b".into(), start: time(20), duration: time(12), source_in: Time::ZERO, ..a.clone() };
    two.clips = splice_model::clips::Clips::from_vec(vec![Arc::new(a.clone()), Arc::new(b.clone())]);
    change(&mut h, |p| *p = two.clone());
    assert_eq!(asks(&h, (0, 32)), Vec::<String>::new());
    (b.transition, b.transition_duration) = (Some(splice_model::schema::Transition::Dissolve), Some(time(12)));
    two.clips = splice_model::clips::Clips::from_vec(vec![Arc::new(a), Arc::new(b)]);
    change(&mut h, |p| *p = two.clone());
    let asked = asks(&h, (0, 32));
    // (In the sequence's own time.)
    assert!(asked.len() == 1 && asked[0].contains("from 01:00:01:00 to 01:00:01:08"), "{asked:?}");
    assert_eq!(asks(&h, (0, 24)), Vec::<String>::new());
}

/// A nest is marked for what lost its place in what it shows of the sequence, and for nothing else.
#[test]
fn a_nest_is_marked_for_what_is_lost_in_it() {
    let _one = serial();
    let Some((mut h, _dir, [film, title])) = opened("camera-nest-mark", dark, true) else { return };
    let place = json!({ "clip": title, "scene": film, "at": 0, "x": 50, "y": 50, "stands": "facing" });
    tool(&mut h, "place_in_scene", place).unwrap();
    run(&mut h, Command::Select(vec![film.clone(), title.clone()], SelectMode::Replace));
    run(&mut h, Command::Nest("Inner".into()));
    (0..3).for_each(|_| h.step());
    let p = h.state().doc.project().clone();
    let nest = p.clips.iter().find(|c| c.kind == ClipKind::Video).unwrap().id.clone();
    assert_eq!(marks(&h, &nest), Vec::<String>::new(), "all is well in it");
    // What is done to the sequence inside.
    let inside = |h: &mut App, f: &dyn Fn(&mut splice_model::Project)| {
        change(h, |p| {
            let i = p.media.iter().position(|m| m.nested_project.is_some()).unwrap();
            let mut m = (*p.media[i]).clone();
            f(m.nested_project.as_mut().unwrap());
            p.media[i] = Arc::new(m);
        });
        (0..3).for_each(|_| h.step());
    };
    // Its footage ends half way.
    inside(&mut h, &|p| of(p, &film).duration = time(24));
    let said = marks(&h, &nest);
    let want = format!("In “Inner”: “Here” on V4: {AWAY} (from 01:00:01:00 to 01:00:02:00).");
    assert_eq!(said, [want]);
    // (As the timeline has it, which keeps it.)
    let kept = |h: &mut App| {
        let p = h.state().doc.project().clone();
        let c = p.clip(&nest).unwrap().clone();
        h.state_mut().timeline.marks.get(&p, &c).to_vec()
    };
    assert_eq!(kept(&mut h), said);
    // Moved it is the same; a part that does not show it is not marked; nor is a nest that is well again.
    change(&mut h, |p| of(p, &nest).start = time(10));
    assert_eq!((marks(&h, &nest), kept(&mut h)), (said.clone(), said.clone()));
    change(&mut h, |p| of(p, &nest).duration = time(20));
    assert_eq!((marks(&h, &nest), kept(&mut h)), (vec![], vec![]));
    run(&mut h, Command::Action(Action::Undo));
    assert_eq!(kept(&mut h), said);
    inside(&mut h, &|p| of(p, &film).duration = time(48));
    assert_eq!((marks(&h, &nest), kept(&mut h)), (vec![], vec![]));
}

/// A nest is seen for longer than it lasts when the next clip begins with a dissolve: its mark says what is lost
/// then too, as the question before an export does.
#[test]
fn a_nest_is_marked_for_what_is_lost_while_it_dissolves() {
    use splice_app::standing::in_frames;
    let _one = serial();
    let Some((mut h, _dir, [film, title])) = opened("camera-nest-dissolve", dark, true) else { return };
    let place = json!({ "clip": title, "scene": film, "at": 0, "x": 50, "y": 50, "stands": "facing" });
    tool(&mut h, "place_in_scene", place).unwrap();
    // The footage ends after a second, and so does the first part of the sequence that it is in.
    change(&mut h, |p| of(p, &film).duration = time(24));
    run(&mut h, Command::Select(vec![film.clone(), title.clone()], SelectMode::Replace));
    run(&mut h, Command::Nest("Inner".into()));
    let nested = h.state().doc.project().to_project();
    let mut a = (**nested.clips.iter().find(|c| c.kind == ClipKind::Video).unwrap()).clone();
    (a.duration, a.link_group) = (time(24), None);
    let set = |h: &mut App, start: i64, dissolve: Option<i64>| {
        let a = Clip { start: time(start), ..a.clone() };
        let b = Clip {
            id: "b".into(),
            start: time(start + 24),
            duration: time(20),
            transition: dissolve.map(|_| splice_model::schema::Transition::Dissolve),
            transition_duration: dissolve.map(time),
            ..a.clone()
        };
        let clips = splice_model::clips::Clips::from_vec(vec![Arc::new(a), Arc::new(b)]);
        change(h, |p| p.clips = clips.clone());
        let p = h.state().doc.project().clone();
        // (As the timeline has it, which keeps what it found.)
        let found: Vec<String> =
            p.clips.iter().flat_map(|c| h.state_mut().timeline.marks.get(&p, c).to_vec()).collect();
        let asked: Vec<String> = in_frames(&p, (0, 100)).iter().map(|l| format!("In “Inner”: {l}")).collect();
        assert_eq!(found, asked, "the export asks about the same");
        assert!(marks(h, &"b".into()).is_empty());
        found
    };
    let want = |to: &str| [format!("In “Inner”: “Here” on V4: {AWAY} (from 01:00:01:00 to {to}).")];
    assert_eq!(set(&mut h, 0, None), Vec::<String>::new());
    assert_eq!(set(&mut h, 0, Some(12)), want("01:00:01:12"));
    assert_eq!(set(&mut h, 7, Some(12)), want("01:00:01:12"));
    assert_eq!(set(&mut h, 7, Some(6)), want("01:00:01:06"));
    assert_eq!(set(&mut h, 7, None), Vec::<String>::new());
}

/// The corners of a whole picture, and those of a sign in it.
const WHOLE: [[f64; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
const SIGN: [[f64; 2]; 4] = [[0.8, 0.8], [0.95, 0.8], [0.95, 0.95], [0.8, 0.95]];
/// They cross.
const CROSSED: [[f64; 2]; 4] = [[1.2, 1.2], WHOLE[1], WHOLE[2], WHOLE[3]];

fn put_corners(h: &mut App, title: &ClipId, corners: [[f64; 2]; 4]) {
    let mut fx = splice_app::effects::ClipFx::of(&clip(h, title));
    let of = |i: usize| {
        let [u, v] = splice_model::pin::CORNERS[i];
        [Some((corners[i][0] - u) * 100.0), Some((corners[i][1] - v) * 100.0)]
    };
    let [[x1, y1], [x2, y2], [x3, y3], [x4, y4]] = std::array::from_fn(of);
    fx.pin = Some(splice_model::pin::Pin { x1, y1, x2, y2, x3, y3, x4, y4, ..Default::default() });
    run(h, Command::SetFx(title.clone(), Box::new(fx)));
}

/// Two clips that lose their places one right after the other: the status line says each while it is so.
#[test]
fn what_is_said_of_two_clips_goes_with_each() {
    let _one = serial();
    let Some((mut h, _dir, [_, title])) = opened("camera-two-on-the-way", dark, false) else { return };
    let two: ClipId = "two".into();
    change(&mut h, |p| {
        let second =
            Clip { id: two.clone(), track: serde_json::from_value(json!(7)).unwrap(), ..of(p, &title).clone() };
        p.clips.push(Arc::new(second));
    });
    let (first, second) = (format!("on {}: ", clip(&h, &title).track), format!("on {}: ", clip(&h, &two).track));
    let crossed = |h: &App| {
        let s = says(h);
        assert_eq!(s.matches("cross each other").count(), [&first, &second].iter().filter(|c| s.contains(**c)).count());
        assert!(!s.contains("more."), "{s}");
        (s.contains(&first), s.contains(&second))
    };
    // (Within a second, as an assistant is: a slow machine is not taken for a slow user.)
    let now = |h: &mut App| {
        if let Some(s) = h.state_mut().status.as_mut() {
            s.at = std::time::Instant::now();
        }
    };
    let both = |h: &mut App| {
        h.state_mut().status = None;
        put_corners(h, &title, CROSSED);
        assert_eq!(crossed(h), (true, false), "{}", says(h));
        let own = says(h);
        h.state_mut().status.as_mut().unwrap().text = format!("Something else. {own}");
        now(h);
        put_corners(h, &two, CROSSED);
        assert_eq!(crossed(h), (true, true), "{}", says(h));
    };
    both(&mut h);
    put_corners(&mut h, &title, SIGN);
    assert_eq!(crossed(&h), (false, true), "{}", says(&h));
    // The one that is well is lost again, and then all is put right.
    now(&mut h);
    put_corners(&mut h, &title, CROSSED);
    assert_eq!(crossed(&h), (true, true), "{}", says(&h));
    put_corners(&mut h, &two, SIGN);
    assert_eq!(crossed(&h), (true, false), "{}", says(&h));
    put_corners(&mut h, &title, SIGN);
    assert_eq!(says(&h), "Something else.");
    // One that crosses in two places, one edit after the other, is named once, with both.
    let key = |h: &mut App, at: &[(i64, f64)]| {
        let mut fx = splice_app::effects::ClipFx::of(&clip(h, &title));
        let keys: Vec<Value> = at.iter().map(|(f, value)| json!({ "time": time(*f), "value": value })).collect();
        fx.keyframes = Some(serde_json::from_value(json!({ "pin.x1": keys, "pin.y1": keys })).unwrap());
        now(h);
        run(h, Command::SetFx(title.clone(), Box::new(fx)));
        says(h)
    };
    let (once, well) = ([(0, 120.0), (6, 120.0), (10, 0.0)], [(0, 0.0)]);
    let s = key(&mut h, &once);
    assert!(crossed(&h).0 && s.matches("from 01").count() == 1, "{s}");
    let s = key(&mut h, &[once[0], once[1], once[2], (30, 0.0), (34, 120.0)]);
    assert!(crossed(&h).0 && s.matches("from 01").count() == 2, "{s}");
    assert_eq!(key(&mut h, &well), "Something else.");
    let mut fx = splice_app::effects::ClipFx::of(&clip(&h, &title));
    fx.keyframes = None;
    run(&mut h, Command::SetFx(title.clone(), Box::new(fx)));
    // Undone, the same.
    both(&mut h);
    run(&mut h, Command::Action(Action::Undo));
    assert_eq!(crossed(&h), (true, false), "{}", says(&h));
    run(&mut h, Command::Action(Action::Undo));
    assert_eq!(crossed(&h), (false, false), "{}", says(&h));
}

/// Corners that cross on the way to their places: the status line says so while they do.
#[test]
fn what_was_so_on_the_way_is_not_said_at_the_end() {
    let _one = serial();
    let Some((mut h, _dir, [_, title])) = opened("camera-on-the-way", dark, false) else { return };
    let put = |h: &mut App, corners| put_corners(h, &title, corners);
    let (whole, sign) = (WHOLE, SIGN);
    let on_the_way = |n: usize| std::array::from_fn(|i| if i < n { sign[i] } else { whole[i] });
    put(&mut h, CROSSED);
    assert!(says(&h).contains("cross each other"), "{}", says(&h));
    put(&mut h, on_the_way(4));
    assert!(!says(&h).contains("cross"), "{}", says(&h));
    // Undone: neither. And what else the line says stays.
    put(&mut h, CROSSED);
    assert!(says(&h).contains("cross each other"), "{}", says(&h));
    let own = says(&h);
    h.state_mut().status.as_mut().unwrap().text = format!("Something else. {own}");
    change(&mut h, |p| of(p, &title).start = time(6));
    run(&mut h, Command::Select(vec![title.clone()], SelectMode::Replace));
    let moved = says(&h);
    assert!(moved.starts_with("Something else.") && moved.contains("from 01:00:00:06") && moved != own, "{moved}");
    run(&mut h, Command::Action(Action::Undo));
    run(&mut h, Command::Action(Action::Undo));
    assert!(!says(&h).contains("cross"), "{}", says(&h));
}

/// The same when the assistant does it: what the line said before its call is said again, but not
/// what the call has put right.
#[test]
fn what_the_assistant_put_right_is_not_said_any_more() {
    let _one = serial();
    let Some((mut h, _dir, [_, title])) = opened("camera-assistant-rights", dark, false) else { return };
    let tool = |h: &mut App, name: &str, args: Value| {
        let t = named(name).unwrap();
        let args = checked(t, &args).unwrap();
        call(h.state_mut(), t, &args).unwrap_or_else(|e| panic!("{name}: {e}"));
        h.step();
    };
    h.state_mut().status = None;
    put_corners(&mut h, &title, CROSSED);
    let own = says(&h);
    assert!(own.contains("cross each other"), "{own}");
    h.state_mut().status.as_mut().unwrap().text = format!("Something else. {own}");
    // What changes nothing about it, and what only looks, leaves the line as it is.
    tool(&mut h, "list_clips", json!({}));
    tool(&mut h, "add_marker", json!({ "at": 0.2, "name": "One" }));
    assert_eq!(says(&h), format!("Something else. {own}"));
    // Moved, it is so at another time; without the pin it is not so at all.
    tool(&mut h, "move_clips", json!({ "moves": [{ "clip": title.as_str(), "start": 0.24 }] }));
    let moved = says(&h);
    assert!(
        moved.starts_with("Something else.") && moved.contains("cross each other") && !moved.contains(&own),
        "{moved}"
    );
    tool(&mut h, "corner_pin", json!({ "clip": title.as_str(), "off": true }));
    assert_eq!(says(&h), "Something else.");
}
