//! Depth masks as a person and the assistant make them, on the software GPU: the monitor shows how far
//! away things are, a click sets the distance, and the assistant's tool does the same and says what
//! came of it. The depth is the test's own (the orange disc is near, and what is behind it goes from
//! 50 percent on the left to 100 on the right), so that no model is needed.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, shoot, step_until};
use common::stand::{Form, Says, Stand, asks, clips, did, talk_to, told, until_idle};
use egui::{Event, Key, Modifiers, PointerButton};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::effects::{ClipFx, new_mask};
use splice_app::keymap::Action;
use splice_app::maps_ui::{Asked, Maker, Work};
use splice_app::program::Drawn;
use splice_engine::maps::{About, Data, Frames, Kind, Made, Map, Of, depth_value};
use splice_engine::track::Go;
use splice_model::schema::{Effects, Mask};
use splice_model::track::Target;
use splice_model::{ClipId, FrameRate};
use splice_models::depth::PACK;
use splice_models::packs;
use splice_testmedia::{Moving, moving};

type App = Harness<'static, SpliceApp>;

const FRAMES: usize = 24;

/// The maker waits before its fourth frame.
static HOLD: AtomicBool = AtomicBool::new(false);

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let g = ONE.lock().unwrap_or_else(|e| e.into_inner());
    HOLD.store(false, Ordering::SeqCst);
    g
}

fn maker(_: Kind) -> Maker {
    |_: &mut SpliceApp, a: Asked| {
        let about = About::new(Of::Depth, "test", 1, &a.file);
        let of = about.clone();
        let work: Work = Box::new(move |c| {
            let mut frames = Frames::open(&a.path, 160)?;
            let (first, last) = frames.shown(&a.shows);
            let mut w = a.maps.write(&of)?;
            let mut stopped = false;
            for (i, n) in (first..=last).enumerate() {
                while HOLD.load(Ordering::SeqCst) && i == 3 && c.step(i, last - first + 1) == Go::On {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if c.step(i, last - first + 1) != Go::On {
                    stopped = true;
                    break;
                }
                let rgb = frames.read(n, 160, 90)?;
                let is = |p: &[u8]| f32::from(p[0]) > 1.3 * f32::from(p[2]);
                let behind = |i: usize| 50.0 + 50.0 * (i % 160) as f32 / 159.0;
                let of = |(i, p)| depth_value(if is(p) { 20.0 } else { behind(i) });
                let data = Data::Depth(rgb.data.chunks(3).enumerate().map(of).collect());
                w.put(n as u64, frames.span(n), &Map { width: 160, height: 90, data })?;
            }
            Ok(Made { id: of.id(), source: a.shows.range(), frames: w.written(), stopped })
        });
        Ok((about, work))
    }
}

/// A film with an orange disc in the middle, in a sequence of its own.
fn opened(name: &str) -> Option<(SpliceApp, egui_wgpu::RenderState, ClipId, PathBuf)> {
    let dir = common::scratch(name);
    let film = dir.join("walk.mov");
    let at = |_: f64| [320.0, 180.0, 1.0, 0.0];
    let scene = Moving { thing: &at, frames: FRAMES, contrast: 0.6, ..Default::default() };
    moving(&film, &scene, &["-c:v", "libx264", "-crf", "12", "-pix_fmt", "yuv420p"]);
    let (mut app, rs) = gpu_app(&dir)?;
    app.maps.maker = maker;
    let rate = FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "Depth".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::Import(vec![film.clone()])).unwrap();
    common::wait_probes(&mut app);
    let media = common::media_id(&app, &film);
    common::stand::call(&mut app, "add_clip", json!({ "media": media.as_str(), "mode": "append" }));
    let clip = ClipId::from(clips(&app, "V1")[0].as_str());
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    app.run(Command::Seek(splice_model::Time::ZERO)).unwrap();
    Some((app, rs, clip, dir))
}

/// As much as the application looks at to say that a model is there: files of the right size.
fn with_model(app: &SpliceApp) {
    let pack = packs::named(PACK).unwrap();
    let folder = pack.folder(app.models.folder());
    std::fs::create_dir_all(&folder).unwrap();
    for f in pack.files {
        std::fs::File::create(folder.join(f.name)).unwrap().set_len(f.size).unwrap();
    }
    assert!(pack.is_in(app.models.folder()));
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

fn mask(h: &App, clip: &ClipId, target: Target) -> Mask {
    target.of(h.state().doc.project().clip(clip).unwrap()).unwrap().clone()
}

/// The colour of the window at a place of the clip's picture.
fn screen_at(h: &mut App, [u, v]: [f64; 2]) -> [u8; 3] {
    let at = h.state_mut().picture_point(u, v).expect("on the monitor");
    let picture = h.render().unwrap();
    let k = picture.width() as f32 / h.ctx.content_rect().width();
    let p = picture.get_pixel((at.x * k) as u32, (at.y * k) as u32);
    [p[0], p[1], p[2]]
}

#[test]
fn a_click_in_the_picture_sets_the_distance() {
    let _serial = serial();
    let Some((mut app, rs, clip, _)) = opened("depth-click") else { return };
    let fx = Effects { masks: Some(vec![new_mask("depth")]), ..Default::default() };
    app.run(Command::SetFx(clip.clone(), Box::new(ClipFx { effects: Some(fx), ..Default::default() }))).unwrap();
    app.effects.mask = Some(0);
    app.show_tab(Tab::Effects);
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    settle(&mut h);
    assert!(h.query_by_label("Show depth").is_none(), "there is none yet");
    h.get_by_label("Analyze for mask 1").click();
    (0..3).for_each(|_| h.step());
    step_until(&mut h, "the analysis", |a| a.map_progress().is_none());
    settle(&mut h);

    // The monitor shows it: the nearer the lighter, and tinted, for the mask takes everything yet.
    let plain = screen_at(&mut h, [0.1, 0.5]);
    h.get_by_label("Show depth").click();
    settle(&mut h);
    shoot(&mut h, "depth-01-shown");
    let [disc, left, right] = [[0.5, 0.5], [0.1, 0.2], [0.9, 0.2]].map(|at| screen_at(&mut h, at));
    assert!(
        disc[1] > left[1].saturating_add(20) && left[1] > right[1].saturating_add(20),
        "{disc:?} {left:?} {right:?}"
    );
    assert!(disc[0] > disc[2].saturating_add(40), "tinted: {disc:?}");
    assert_ne!(screen_at(&mut h, [0.1, 0.5]), plain);

    // A click on the disc takes what is as far away as it is.
    let steps = |h: &App| h.state().doc.editor.undo_depth();
    let before = steps(&h);
    h.get_by_label("Set distance").click();
    settle(&mut h);
    let pos = h.state_mut().picture_point(0.5, 0.5).unwrap();
    h.event(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    settle(&mut h);
    let m = mask(&h, &clip, Target::Mask(0));
    assert_eq!((m.near, m.far), (Some(10.0), Some(30.0)));
    assert_eq!(steps(&h), before + 1, "one step to undo");
    // Now it alone is tinted. (The pointer is drawn below and to the right of where it is.)
    let [disc, left] = [[0.47, 0.45], [0.1, 0.2]].map(|at| screen_at(&mut h, at));
    assert!(disc[0] > disc[2].saturating_add(40) && left[0].abs_diff(left[2]) < 12, "{disc:?} {left:?}");
    shoot(&mut h, "depth-02-set");
    h.get_by_label("Show depth").click();
    settle(&mut h);
    let [disc, left] = [[0.47, 0.45], [0.1, 0.2]].map(|at| screen_at(&mut h, at));
    assert!(disc[0] > 60 && disc[0] > disc[2] && left.iter().all(|v| *v < 12), "the disc alone: {disc:?} {left:?}");
    press(&mut h, Modifiers::COMMAND, Key::Z);
    settle(&mut h);
    let m = mask(&h, &clip, Target::Mask(0));
    assert_eq!((m.near, m.far), (None, Some(50.0)));
}

/// One call after another, each in a round of its own, and a last word.
fn script(calls: Vec<Value>) -> Vec<Says> {
    let mut all: Vec<Says> = calls.into_iter().map(|c| Says::Answer("", vec![("depth_mask", c)])).collect();
    all.push(Says::Answer("Done.", vec![]));
    all
}

#[test]
fn the_assistant_takes_a_thing_by_its_distance() {
    let _serial = serial();
    let Some((mut app, rs, clip, dir)) = opened("depth-tool") else { return };
    let c = clip.as_str();
    with_model(&app);
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            json!({ "clip": c, "x": 50, "y": 50 }),
            json!({ "clip": c, "near": 40, "softness": 5, "outside": true }),
            json!({ "clip": c, "correction": true, "far": 40 }),
            json!({ "clip": c, "window": 1, "x": 90, "y": 50, "outside": false }),
            json!({ "clip": c, "window": 4 }),
            json!({ "clip": c, "x": 50 }),
            json!({ "clip": c, "at": 9 }),
            json!({ "clip": c, "x": 50, "y": 50, "near": 3 }),
        ]),
    );
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    asks(&mut h, "darken the background");
    let first = did(&stand, 0, 0);
    let has = |said: &str, what: &[&str]| what.iter().for_each(|w| assert!(said.contains(w), "{w} is not in {said}"));
    has(&first, &["Mask 0 takes what is 10 to 30% away", "At that place it is 20% away", "/ 55 65 20 85 95 /"]);
    let taken = |said: &str| {
        let i = said.find("% of the picture").unwrap_or_else(|| panic!("{said}"));
        said[..i].rsplit(' ').next().unwrap().parse::<f64>().unwrap()
    };
    // (The disc is 60 pixels across its half: a twentieth of the picture.)
    assert!((2.0..8.0).contains(&taken(&first)), "{first}");
    let second = did(&stand, 1, 0);
    has(&second, &["Mask 0 takes everything but what is 40 to 100% away, softness 5."]);
    let third = did(&stand, 2, 0);
    has(&third, &["The window of correction 1 takes what is 0 to 40% away"]);
    assert!((2.0..8.0).contains(&taken(&third)), "{third}");
    let fourth = did(&stand, 3, 0);
    has(&fourth, &["correction 1 takes what is ", "At that place it is 95% away"]);
    for (round, want) in [(4, "no depth mask"), (5, "both x and y"), (6, "give at within that"), (7, "not both")] {
        let (why, failed) = told(&stand, round, 0);
        assert!(failed && why.contains(want), "{why}");
    }
    let m = mask(&h, &clip, Target::Mask(0));
    assert_eq!((m.shape.as_str(), m.invert, m.near), ("depth", Some(true), Some(40.0)));
    let w = mask(&h, &clip, Target::Window(1));
    assert_eq!((w.invert, w.near, w.far, w.map.is_some()), (None, Some(85.3), None, true));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stopped in the middle, it says so and keeps what is there; asked again it goes on, and only then
/// sets what it was asked for.
#[test]
fn the_assistants_analysis_is_stopped_with_it() {
    let _serial = serial();
    let Some((mut app, rs, clip, dir)) = opened("depth-tool-stop") else { return };
    with_model(&app);
    let c = clip.as_str();
    let stand = Stand::start(Form::Claude, script(vec![json!({ "clip": c, "x": 50, "y": 50, "at": 0.8 })]));
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    HOLD.store(true, Ordering::SeqCst);
    h.state_mut().tell_assistant("cut the disc out", false).unwrap();
    step_until(&mut h, "the third frame", |a| a.map_progress().is_some_and(|(done, _)| done == 3));
    let says = |h: &App| h.state().agent.doing().map(str::to_string);
    assert_eq!(says(&h).as_deref(), Some("Working out the depth: 3 of 24 frames…"));
    h.state_mut().stop_assistant();
    until_idle(&mut h);
    step_until(&mut h, "the end", |a| a.map_progress().is_none());
    let m = mask(&h, &clip, Target::Mask(0));
    assert_eq!((m.near, m.far, m.map.is_some()), (None, Some(50.0), true), "nothing comes after it was stopped");
    HOLD.store(false, Ordering::SeqCst);
    drop(stand);
    h.state_mut().agent.new_chat();
    let stand = Stand::start(Form::Claude, script(vec![json!({ "clip": c, "x": 50, "y": 50, "at": 0.8 })]));
    talk_to(h.state_mut(), &stand, Form::Claude);
    asks(&mut h, "cut the disc out");
    let said = did(&stand, 0, 0);
    let m = mask(&h, &clip, Target::Mask(0));
    assert_eq!((m.near, m.far), (Some(10.0), Some(30.0)), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_adjustment_clip_is_offered_no_depth() {
    let _serial = serial();
    let dir = common::scratch("depth-adjustment");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let rate = FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "Depth".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::Action(Action::NewAdjustmentClip)).unwrap();
    app.show_tab(Tab::Effects);
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    (0..5).for_each(|_| h.step());
    h.get_by_label("Masks").click();
    (0..5).for_each(|_| h.step());
    h.get_by_label("+ Ellipse");
    assert!(h.query_by_label("+ Depth").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_assistant_is_told_what_to_fetch_first() {
    let _serial = serial();
    let Some((mut app, rs, clip, dir)) = opened("depth-tool-model") else { return };
    let c = clip.as_str();
    let stand = Stand::start(Form::Claude, script(vec![json!({ "clip": c })]));
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let (why, failed) = {
        asks(&mut h, "darken the background");
        told(&stand, 0, 0)
    };
    assert!(failed && why.contains("get_model"), "no model, no mask: {why}");
    assert!(h.state().doc.project().clip(&clip).unwrap().effects.is_none(), "and none is left behind");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where the effects are drawn before the monitor, as at the first start, a new mask is open too:
/// what a depth needs next is its button.
#[test]
fn a_new_mask_is_open_in_every_layout() {
    let _serial = serial();
    for classic in [false, true] {
        let Some((mut app, rs, _, dir)) = opened("depth-open") else { return };
        app.dock = splice_app::workspace::layout(classic);
        app.show_tab(Tab::Effects);
        let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
        settle(&mut h);
        h.get_by_label("Masks").click();
        settle(&mut h);
        for (n, add) in ["+ Depth", "+ Ellipse"].into_iter().enumerate() {
            h.get_by_label(add).click();
            settle(&mut h);
            assert_eq!(h.state().effects.mask, Some(n), "{add}, classic: {classic}");
            assert_eq!(h.query_by_label("Analyze for mask 1").is_some(), n == 0);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
