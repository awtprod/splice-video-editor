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
use splice_app::maps_ui::{Asked, Maker, MapEdit, Work};
use splice_app::program::Drawn;
use splice_engine::maps::{About, Data, Frames, Kind, Made, Map, Maps, Of, Span, depth_value};
use splice_engine::track::Go;
use splice_model::schema::{Effects, Mask};
use splice_model::secondary::{self, Secondary};
use splice_model::track::Target;
use splice_model::{ClipId, FrameRate, Time};
use splice_models::depth::PACK;
use splice_models::packs;
use splice_testmedia::{Moving, moving};

type App = Harness<'static, SpliceApp>;

const FRAMES: usize = 24;

/// What a worker says that has put the later of two parts on the scale of the earlier.
const FITTED: &str = "The distances of the later part were fitted to the earlier one.";

/// And the row of every clip that is of it.
const HERE: &str = "The distances here were put on another scale after Near and Far were set";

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
        let about = About::now(Of::Depth, &a.file);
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
            let part = |a: usize, b: usize| Span { from: frames.span(a).from, to: frames.span(b).to };
            // (7: one gap was filled. 8: two were. 9: one was, and there is more to do. 10: only the end was.)
            match a.mask.softness.unwrap_or(0.0) as u32 {
                7 => c.fitted(part(first, last)),
                8 => [part(first, first + 9), part(first + 12, last)].into_iter().for_each(|s| c.fitted(s)),
                9 => {
                    c.fitted(part(first, last));
                    while c.step(1, 2) == Go::On {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    w.forget()?;
                    return Err(splice_engine::maps::CANCELLED.into());
                }
                10 => c.fitted(part(last - 5, last)),
                _ => {}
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
        still = if there && !a.depth.busy() { still + 1 } else { 0 };
        assert!(Instant::now() < deadline, "the program monitor did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn status(h: &App) -> String {
    h.state().status.as_ref().map_or_else(String::new, |s| s.text.clone())
}

fn run(h: &mut App, c: Command) {
    h.state_mut().run(c).unwrap();
    settle(h);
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
    h.get_by_label_contains("until then the mask selects nothing. To work it out takes ");
    h.get_by_label("Analyze for mask 1").click();
    (0..3).for_each(|_| h.step());
    step_until(&mut h, "the analysis", |a| a.map_progress().is_none());
    settle(&mut h);

    // (Drawn again it does not look through the map again, unless a second has gone by.)
    let (looked, began) = (h.state().depth.looked, Instant::now());
    (0..20).for_each(|_| h.step());
    let again = h.state().depth.looked - looked;
    assert!(again as u64 <= 1 + began.elapsed().as_secs(), "{again} times");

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

/// The clip's own fields changed.
fn change(h: &mut App, clip: &ClipId, fields: Value) {
    let app = h.state_mut();
    let mut p = app.doc.project().to_project();
    let i = p.clip_index(clip).unwrap();
    let mut v = serde_json::to_value(&**p.clips.get(i).unwrap()).unwrap();
    for (k, more) in fields.as_object().unwrap() {
        // (Its masks stay.)
        let mut all = v[k].as_object().cloned().unwrap_or_default();
        all.extend(more.as_object().unwrap().clone());
        v[k] = all.into();
    }
    p.clips.set(i, std::sync::Arc::new(serde_json::from_value(v).unwrap()));
    app.doc.editor.replace_current(splice_model::ValidProject::check(p).unwrap());
    app.program.renderer.redraw();
    settle(h);
}

/// The clip held still after a camera that shook a good deal, 20 percent larger: its picture is far from
/// where the file has it.
fn shaken(app: &SpliceApp, clip: &ClipId) -> Value {
    use splice_engine::stabilize::{FileIdentity, Motion, Store, VERSION};
    let film = app.doc.project().media_of(app.doc.project().clip(clip).unwrap()).unwrap().src.clone();
    let step = |i: usize| if i.is_multiple_of(5) { [70.0, -40.0, 0.05] } else { [-17.0, 10.0, -0.012] };
    let motion = Motion {
        version: VERSION,
        file: FileIdentity::of(std::path::Path::new(&film)).unwrap(),
        width: 640,
        height: 360,
        turned: false,
        first: 0,
        source: [0.0, 1.0],
        offset: 0.0,
        steps: (0..FRAMES).map(step).collect(),
        tripod: vec![[0.0; 3]; FRAMES],
        shake: 5.0,
    };
    let id = "0123456789abcdef0123456789abcdef";
    Store::new(app.stabilize_store()).save(id, &motion).unwrap();
    let still = json!({ "analysis": id, "source": [0.0, 1.0], "smoothing": 12, "maxShift": -1, "zoom": 20 });
    json!({ "effects": { "stabilize": still } })
}

/// The middle and the size of what `is` in a picture, shares of its width and height.
fn middle(w: u32, px: &[[u8; 4]], is: impl Fn([u8; 4]) -> bool) -> [f32; 4] {
    let w = w as usize;
    let on: Vec<usize> = (0..px.len()).filter(|i| is(px[*i])).collect();
    assert!(!on.is_empty(), "there is none");
    let ends = |of: &dyn Fn(usize) -> usize, size: usize| {
        let mut all: Vec<usize> = on.iter().map(|i| of(*i)).collect();
        all.sort_unstable();
        // (Without the odd one.)
        let (a, b) = (all[all.len() / 100], all[all.len() - 1 - all.len() / 100]);
        [(a + b + 1) as f32 / 2.0 / size as f32, (b + 1 - a) as f32 / size as f32]
    };
    let ([x, wide], [y, high]) = (ends(&|i| i % w, w), ends(&|i| i / w, px.len() / w));
    [x, y, wide, high]
}

fn orange(p: [u8; 4]) -> bool {
    f32::from(p[0]) > 1.3 * f32::from(p[2]) && p[0] > 40
}

/// Where the disc is in the program picture.
fn disc(h: &App) -> [f32; 4] {
    let (w, _, px) = h.state().program.view.read_display(&h.state().gpu.clone().unwrap()).unwrap();
    middle(w, px.as_chunks().0, orange)
}

/// Places on the disc near its edge, on each side, shares of the frame: beside it is the background.
fn on_the_edge([x, y, wide, high]: [f32; 4]) -> [[f32; 2]; 4] {
    let (a, b) = (0.4 * wide, 0.4 * high);
    [[x - a, y], [x + a, y], [x, y - b], [x, y + b]]
}

/// However the clip is shown, a click reads the distance of what is under the pointer, and the depth lies on
/// the picture it is of.
#[test]
fn a_click_and_the_depth_are_on_the_picture_that_is_shown() {
    let _serial = serial();
    let Some((mut app, rs, clip, dir)) = opened("depth-lying") else { return };
    let fx = Effects { masks: Some(vec![new_mask("depth")]), ..Default::default() };
    app.run(Command::SetFx(clip.clone(), Box::new(ClipFx { effects: Some(fx), ..Default::default() }))).unwrap();
    app.effects.mask = Some(0);
    app.show_tab(Tab::Effects);
    app.run(Command::Seek(FrameRate::new(24, 1).unwrap().frames(10))).unwrap();
    let still = shaken(&app, &clip);
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    settle(&mut h);
    h.get_by_label("Analyze for mask 1").click();
    (0..3).for_each(|_| h.step());
    step_until(&mut h, "the analysis", |a| a.map_progress().is_none());
    settle(&mut h);
    let mut turned = still.clone();
    turned["finish"] = json!({ "flip": { "horizontal": true }, "lens": { "amount": 40 } });
    turned["transform"] = json!({ "scale": 70, "x": 9, "y": -6, "rotation": 14 });
    let plain = disc(&h);
    for (name, how) in [("still", still), ("all", turned)] {
        // (The whole picture: the mask is set by the click.)
        let all = json!([{ "shape": "depth", "map": mask(&h, &clip, Target::Mask(0)).map }]);
        change(&mut h, &clip, json!({ "effects": { "masks": all } }));
        change(&mut h, &clip, how);
        let at = disc(&h);
        assert!((at[0] - plain[0]).abs().max((at[1] - plain[1]).abs()) > 0.03, "{name}: it lies as it did: {at:?}");
        let rect = h.state().program_rect.unwrap();
        for [x, y] in on_the_edge(at) {
            h.state_mut().depth.picking = true;
            h.step();
            let pos = egui::pos2(rect.min.x + x * rect.width(), rect.min.y + y * rect.height());
            h.event(Event::PointerMoved(pos));
            h.step();
            for pressed in [true, false] {
                let button = PointerButton::Primary;
                h.event(Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE });
                h.step();
            }
            let m = mask(&h, &clip, Target::Mask(0));
            assert_eq!((m.near, m.far), (Some(10.0), Some(30.0)), "{name}: at {x}, {y} of {at:?}");
            press(&mut h, Modifiers::COMMAND, Key::Z);
            settle(&mut h);
        }
        // What is tinted when it takes the disc lies where the disc was.
        let taken = json!([{ "shape": "depth", "map": mask(&h, &clip, Target::Mask(0)).map, "far": 30 }]);
        change(&mut h, &clip, json!({ "effects": { "masks": taken } }));
        h.event(Event::PointerMoved(egui::pos2(5.0, 5.0)));
        h.state_mut().depth.show = true;
        settle(&mut h);
        shoot(&mut h, &format!("depth-03-{name}"));
        let image = h.render().unwrap();
        let by = image.width() as f32 / h.ctx.content_rect().width();
        let of = |v: f32| (v * by).round() as u32;
        let part =
            image::imageops::crop_imm(&image, of(rect.min.x), of(rect.min.y), of(rect.width()), of(rect.height()));
        let part = part.to_image();
        let tinted = middle(part.width(), &part.pixels().map(|p| p.0).collect::<Vec<_>>(), |p| {
            p[0] > p[1].max(p[2].saturating_add(50))
        });
        let off = (0..2).map(|i| (tinted[i] - at[i]).abs()).fold(0.0, f32::max);
        assert!(off < 0.012 && (0.85..1.2).contains(&(tinted[2] / at[2])), "{name}: {tinted:?}, the disc at {at:?}");
        h.state_mut().depth.show = false;
        settle(&mut h);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The first look at how a mask stands is not waited for (of an hour of film it takes a while): the row comes
/// when it is done, and it is taken once.
#[test]
fn a_row_comes_when_its_first_look_is_done() {
    let _serial = serial();
    let Some((mut app, rs, clip, dir)) = opened("depth-first-look") else { return };
    let fx = Effects { masks: Some(vec![new_mask("depth")]), ..Default::default() };
    app.run(Command::SetFx(clip.clone(), Box::new(ClipFx { effects: Some(fx), ..Default::default() }))).unwrap();
    app.effects.mask = Some(0);
    app.show_tab(Tab::Effects);
    app.maps.patience = Duration::ZERO;
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    let looked = |h: &App| (h.state().maps.looked, h.query_by_label("Analyze for mask 1").is_some());
    let deadline = Instant::now() + Duration::from_secs(120);
    while !looked(&h).1 {
        assert!(Instant::now() < deadline, "there is no row");
        h.step();
    }
    assert_eq!(looked(&h).0, 1, "one look was enough");
    let _ = std::fs::remove_dir_all(&dir);
}

/// One call after another, each in a round of its own, and a last word. First it looks at frames.
fn script(calls: Vec<Value>) -> Vec<Says> {
    let look = ("look", json!({ "times": [0, 0.8] }));
    let calls = calls.into_iter().map(|c| ("depth_mask", c));
    let mut all: Vec<Says> = [look].into_iter().chain(calls).map(|c| Says::Answer("", vec![c])).collect();
    all.push(Says::Answer("Done.", vec![]));
    all
}

/// What the assistant is told: its places are those of the frame it saw, and so are the distances.
#[test]
fn the_assistants_places_are_those_of_the_frame_it_saw() {
    let _serial = serial();
    let Some((app, rs, clip, dir)) = opened("depth-tool-lying") else { return };
    with_model(&app);
    let mut how = shaken(&app, &clip);
    how["finish"] = json!({ "flip": { "horizontal": true } });
    how["transform"] = json!({ "scale": 50, "x": 20, "y": -6, "rotation": 14 });
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    change(&mut h, &clip, how);
    let at = disc(&h);
    let c = clip.as_str();
    let place = |[x, y]: [f32; 2]| json!({ "clip": c, "x": x * 100.0, "y": y * 100.0, "at": 0 });
    let mut calls =
        vec![json!({ "clip": c, "x": 1, "y": 99, "at": 0 }), json!({ "clip": c, "x": 50, "y": 50, "at": 0.5 })];
    calls.extend(on_the_edge(at).map(place));
    let stand = Stand::start(Form::Claude, script(calls));
    let mut app = h.into_state();
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    app.prefs.assistant.let_see(true);
    let mut h = harness(app, None, [1600.0, 960.0]);
    asks(&mut h, "darken the background");
    for (round, want) in [(1, "picture is not at x 1, y 99 of that frame"), (2, "Look at 0.500 s first")] {
        let (why, failed) = told(&stand, round, 0);
        assert!(failed && why.contains(want), "{why}");
    }
    for round in 3..7 {
        let said = did(&stand, round, 0);
        assert!(said.contains("At that place it is 20% away"), "{said}");
        // Of the frame: the picture is half as wide and high, and at the right.
        assert!(said.contains("from the top: - ") && said.contains("% of the frame at 0.00 s"), "{said}");
        let share = said.split("That is ").nth(1).and_then(|s| s.split('%').next()?.parse::<f32>().ok()).unwrap();
        let want = 100.0 * at[2] * at[3] * std::f32::consts::FRAC_PI_4;
        assert!((share - want).abs() < 1.0, "{share}% of {want}%");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Another part of the film was worked out apart, or was fitted to an earlier one: Near and Far mean something
/// else there than they did, and both the user and the assistant are told.
#[test]
fn a_scale_that_is_another_one_is_said() {
    let _serial = serial();
    let Some((mut app, rs, clip, dir)) = opened("depth-apart") else { return };
    with_model(&app);
    let own = Mask { softness: Some(7.0), ..new_mask("depth") };
    let fx = Effects { masks: Some(vec![own]), ..Default::default() };
    app.run(Command::SetFx(clip.clone(), Box::new(ClipFx { effects: Some(fx), ..Default::default() }))).unwrap();
    app.effects.mask = Some(0);
    app.show_tab(Tab::Effects);
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    settle(&mut h);
    h.get_by_label("Analyze for mask 1").click();
    (0..3).for_each(|_| h.step());
    step_until(&mut h, "the analysis", |a| a.map_progress().is_none());
    settle(&mut h);
    h.get_by_label("24 frames worked out.");
    let said = format!("{FITTED} Look at Near and Far of walk.mov at 0:00.0.");
    assert!(status(&h).ends_with(&said), "{}", status(&h));
    h.get_by_label_contains(HERE);
    let apart = "Another part of this film was worked out apart, on a scale of its own";
    assert!(h.query_by_label_contains(apart).is_none());
    // (Of a clip that shows what comes later in the file.)
    let maps = h.state_mut().shared_maps();
    let id = mask(&h, &clip, Target::Mask(0)).map.unwrap().id;
    let (about, one) = (maps.about(&id).unwrap(), maps.frame(&id, 0).unwrap());
    let rate = FrameRate::new(24, 1).unwrap();
    let span = Span { from: rate.frames(40), to: rate.frames(41) };
    maps.write(&about).unwrap().put(40, span, &one).unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    while h.query_by_label_contains(apart).is_none() {
        assert!(Instant::now() < deadline, "it is not said");
        std::thread::sleep(Duration::from_millis(50));
        h.step();
    }
    let stand = Stand::start(Form::Claude, script(vec![json!({ "clip": clip.as_str(), "near": 5 })]));
    talk_to(h.state_mut(), &stand, Form::Claude);
    h.state_mut().prefs.assistant.at_once = true;
    asks(&mut h, "darken the background");
    let said = did(&stand, 1, 0);
    assert!(said.contains(apart) && said.contains(FITTED), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every clip whose Near and Far were set before the distances were fitted says so itself, until one of them is
/// touched or the user says that they are right.
#[test]
fn every_clip_whose_distances_were_fitted_says_so() {
    let _serial = serial();
    let Some((mut app, rs, one, dir)) = opened("depth-fitted") else { return };
    with_model(&app);
    let media = app.doc.project().clip(&one).unwrap().media_id.clone().unwrap();
    common::stand::call(&mut app, "add_clip", json!({ "media": media.as_str(), "mode": "append" }));
    let two = ClipId::from(clips(&app, "V1")[1].as_str());
    let set = |app: &mut SpliceApp, clip: &ClipId, change: &dyn Fn(&mut Mask)| {
        let has = Target::Mask(0).of(app.doc.project().clip(clip).unwrap()).cloned();
        let mut m = has.unwrap_or_else(|| new_mask("depth"));
        change(&mut m);
        let fx = Effects { masks: Some(vec![m]), ..Default::default() };
        app.run(Command::SetFx(clip.clone(), Box::new(ClipFx { effects: Some(fx), ..Default::default() }))).unwrap();
    };
    set(&mut app, &one, &|m| m.near = Some(10.0));
    app.effects.mask = Some(0);
    app.show_tab(Tab::Effects);
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    settle(&mut h);
    let make = |h: &mut App| {
        h.state_mut().run(Command::Map(MapEdit::Make(one.clone(), Target::Mask(0)))).unwrap();
        step_until(h, "the analysis", |a| a.map_progress().is_none());
        settle(h);
    };
    make(&mut h);
    assert!(status(&h).ends_with("24 frames worked out."), "{}", status(&h));
    let map = mask(&h, &one, Target::Mask(0)).map;
    set(h.state_mut(), &two, &|m| (m.far, m.map) = (Some(40.0), map.clone()));
    // (That one is fitted: the maker of these tests takes it from the softness.)
    set(h.state_mut(), &one, &|m| m.softness = Some(7.0));
    make(&mut h);
    let said = status(&h);
    assert!(
        said.contains(FITTED) && said.contains("walk.mov at 0:00.0") && said.contains("walk.mov at 0:01.0"),
        "{said}"
    );
    let says = |h: &mut App, clip: &ClipId| {
        run(h, Command::Seek(h.state().doc.project().clip(clip).unwrap().start));
        run(h, Command::Select(vec![clip.clone()], SelectMode::Replace));
        h.state_mut().effects.mask = Some(0);
        settle(h);
        h.query_by_label_contains(HERE).is_some()
    };
    assert!(says(&mut h, &one) && says(&mut h, &two));
    shoot(&mut h, "depth-fitted-second-clip");
    // Touched, and undone.
    set(h.state_mut(), &two, &|m| m.far = Some(45.0));
    assert!(!says(&mut h, &two) && says(&mut h, &one));
    run(&mut h, Command::Action(Action::Undo));
    assert!(says(&mut h, &two));
    // Both halves of a clip that was cut have it.
    let cut = h.state().doc.project().clip(&two).unwrap().start + h.state().doc.project().frame_rate.frames(8);
    run(&mut h, Command::Razor { id: two.clone(), at: cut, linked: false });
    let half = ClipId::from(clips(h.state(), "V1")[2].as_str());
    assert!(says(&mut h, &half) && says(&mut h, &two));
    h.get_by_label("They are right").click();
    settle(&mut h);
    assert!(!says(&mut h, &two) && says(&mut h, &half) && says(&mut h, &one));
    // A clip whose mask takes everything has nothing to look at.
    set(h.state_mut(), &half, &|m| m.far = None);
    assert!(!says(&mut h, &half));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Who is told of it, and who is not: by the end of the run, and in the rows.
#[test]
fn only_clips_whose_distances_were_fitted_say_so() {
    let _serial = serial();
    let Some((mut app, rs, one, dir)) = opened("depth-fitted-whom") else { return };
    with_model(&app);
    let media = app.doc.project().clip(&one).unwrap().media_id.clone().unwrap();
    (0..2).for_each(|_| {
        _ = common::stand::call(&mut app, "add_clip", json!({ "media": media.as_str(), "mode": "append" }))
    });
    let [begin, bare] = [1, 2].map(|i| ClipId::from(clips(&app, "V1")[i].as_str()));
    let set = |h: &mut App, clip: &ClipId, change: &dyn Fn(&mut Mask)| {
        let mut m = Target::Mask(0).of(h.state().doc.project().clip(clip).unwrap()).cloned();
        change(m.get_or_insert_with(|| new_mask("depth")));
        let fx = Effects { masks: Some(m.into_iter().collect()), ..Default::default() };
        let fx = ClipFx { effects: Some(fx), ..Default::default() };
        h.state_mut().run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
    };
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    settle(&mut h);
    let start = |h: &mut App, clip: &ClipId| {
        h.state_mut().run(Command::Map(MapEdit::Make(clip.clone(), Target::Mask(0)))).unwrap();
    };
    let end = |h: &mut App| {
        step_until(h, "the analysis", |a| a.map_progress().is_none());
        settle(h);
    };
    let says = |h: &App, clip: &ClipId| {
        let p = h.state().doc.project();
        h.state().map_is_fitted(p, p.clip(clip).unwrap(), Target::Mask(0))
    };
    set(&mut h, &one, &|_| ());
    start(&mut h, &one);
    end(&mut h);
    // The second clip shows the first quarter second of the film.
    let rate = h.state().doc.project().frame_rate;
    let start_of = h.state().doc.project().clip(&begin).unwrap().start;
    run(&mut h, Command::Razor { id: begin.clone(), at: start_of + rate.frames(6), linked: false });
    let map = mask(&h, &one, Target::Mask(0)).map;
    set(&mut h, &begin, &|m| m.map = map.clone());

    // Cancelled: what was fitted is taken back, and nobody has to look.
    set(&mut h, &one, &|m| m.softness = Some(9.0));
    start(&mut h, &one);
    step_until(&mut h, "the fitting", |a| {
        let p = a.doc.project();
        a.map_is_fitted(p, p.clip(&one).unwrap(), Target::Mask(0))
    });
    h.state_mut().run(Command::Map(MapEdit::Cancel)).unwrap();
    end(&mut h);
    assert!(!says(&h, &one) && !says(&h, &begin) && !status(&h).contains(FITTED), "{}", status(&h));

    // Only the last frames of the film: a clip that shows the first ones has nothing to look at.
    set(&mut h, &one, &|m| m.softness = Some(10.0));
    start(&mut h, &one);
    end(&mut h);
    assert!(says(&h, &one) && !says(&h, &begin));
    let said = status(&h);
    assert!(said.contains("walk.mov at 0:00.0") && !said.contains("0:01.0"), "{said}");

    // Two parts at once, and each clip is named once.
    set(&mut h, &one, &|m| m.softness = Some(8.0));
    start(&mut h, &one);
    end(&mut h);
    assert!(says(&h, &one) && says(&h, &begin));
    let said = status(&h);
    assert_eq!([said.matches("at 0:00.0").count(), said.matches("at 0:01.0").count()], [1, 1], "{said}");

    // Masked after it, with the distances that the first has: they were set on the scale of now.
    set(&mut h, &bare, &|m| m.map = map.clone());
    assert!(!says(&h, &bare), "it was there, without a mask");
    common::stand::call(h.state_mut(), "add_clip", json!({ "media": media.as_str(), "mode": "append" }));
    let new = ClipId::from(clips(h.state(), "V1").last().unwrap().as_str());
    set(&mut h, &new, &|_| ());
    start(&mut h, &new);
    end(&mut h);
    assert!(mask(&h, &new, Target::Mask(0)).map.is_some() && !says(&h, &new) && says(&h, &one));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A frame is worked out again (fitted, damaged and made anew, by another window): what stands in the monitor
/// is made from the new one, as an export is, and so is the picture of the depth.
#[test]
fn a_frame_that_was_made_again_is_drawn_again() {
    let _serial = serial();
    let Some((mut app, rs, clip, dir)) = opened("depth-again") else { return };
    with_model(&app);
    let fx = Effects { masks: Some(vec![new_mask("depth")]), ..Default::default() };
    app.run(Command::SetFx(clip.clone(), Box::new(ClipFx { effects: Some(fx), ..Default::default() }))).unwrap();
    app.effects.mask = Some(0);
    app.show_tab(Tab::Effects);
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    settle(&mut h);
    h.get_by_label("Analyze for mask 1").click();
    (0..3).for_each(|_| h.step());
    step_until(&mut h, "the analysis", |a| a.map_progress().is_none());
    settle(&mut h);
    let look = |h: &mut App| [[0.47, 0.45], [0.1, 0.2]].map(|at| screen_at(h, at)).map(|p| p.iter().any(|v| *v > 40));
    assert_eq!(look(&mut h), [true, false], "the disc alone is nearer than half");
    let m = mask(&h, &clip, Target::Mask(0));
    // Now the disc is far away and the rest near.
    let id = m.map.unwrap().id;
    let again = |h: &mut App, disc: f32, rest: f32| {
        // (As another window does it: with a store of its own.)
        let maps = Maps::new(h.state_mut().shared_maps().root());
        let (about, old) = (maps.about(&id).unwrap(), maps.frame(&id, 0).unwrap());
        let round = |i: usize| ((i % 160) as f32 - 79.5).hypot((i / 160) as f32 - 44.5) < 22.0;
        let of = |i| depth_value(if round(i) { disc } else { rest });
        let new = Map { data: Data::Depth((0..160 * 90).map(of).collect()), ..old };
        let span = Span { from: Time::MIN, to: h.state().doc.project().frame_rate.frames(1) };
        maps.write(&about).unwrap().put(0, span, &new).unwrap();
    };
    let shows = |h: &mut App, what: &dyn Fn(&mut App) -> bool, why: &str| {
        let deadline = Instant::now() + Duration::from_secs(120);
        while !what(h) {
            assert!(Instant::now() < deadline, "{why}");
            std::thread::sleep(Duration::from_millis(50));
            settle(h);
        }
    };
    again(&mut h, 80.0, 20.0);
    shows(&mut h, &|h| look(h) == [false, true], "all but the disc");
    h.get_by_label("Show depth").click();
    settle(&mut h);
    let lighter = |h: &mut App| {
        let [a, b] = [[0.47, 0.45], [0.1, 0.2]].map(|at| screen_at(h, at)[2]);
        b > a
    };
    assert!(lighter(&mut h), "near is light");
    again(&mut h, 20.0, 80.0);
    shows(&mut h, &|h| !lighter(h), "the depth itself");
    let _ = std::fs::remove_dir_all(&dir);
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
            json!({ "clip": c, "window": 2, "x": 90, "y": 50, "outside": false }),
            json!({ "clip": c, "window": 4 }),
            json!({ "clip": c, "x": 50 }),
            json!({ "clip": c, "at": 9 }),
            json!({ "clip": c, "x": 50, "y": 50, "near": 3 }),
            json!({ "clip": c, "window": 1, "far": 40 }),
        ]),
    );
    // (One that is there already, on the whole picture.)
    let mut own = (**app.doc.project().clip(&clip).unwrap()).clone();
    let whole = Secondary { name: Some("whole".into()), ..Default::default() };
    secondary::add(&mut own, whole).unwrap();
    app.run(Command::SetGrade(clip.clone(), Box::new(splice_app::grade::copy_grade(&own)))).unwrap();
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    app.prefs.assistant.let_see(true);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    asks(&mut h, "darken the background");
    let first = did(&stand, 1, 0);
    let has = |said: &str, what: &[&str]| what.iter().for_each(|w| assert!(said.contains(w), "{w} is not in {said}"));
    has(&first, &["Mask 0 takes what is 10 to 30% away", "At that place it is 20% away", "/ 55 65 20 85 95 /"]);
    let taken = |said: &str| {
        let i = said.find("% of the frame").unwrap_or_else(|| panic!("{said}"));
        said[..i].rsplit(' ').next().unwrap().parse::<f64>().unwrap()
    };
    // (The disc is 60 pixels across its half: a twentieth of the picture.)
    assert!((2.0..8.0).contains(&taken(&first)), "{first}");
    let second = did(&stand, 2, 0);
    has(&second, &["Mask 0 takes everything but what is 40 to 100% away, softness 5."]);
    let third = did(&stand, 3, 0);
    has(&third, &["The window of correction 2 takes what is 0 to 40% away"]);
    assert!((2.0..8.0).contains(&taken(&third)), "{third}");
    let fourth = did(&stand, 4, 0);
    has(&fourth, &["correction 2 takes what is ", "At that place it is 95% away"]);
    for (round, want) in [(5, "no depth mask"), (6, "both x and y"), (7, "give at within that"), (8, "not both")] {
        let (why, failed) = told(&stand, round, 0);
        assert!(failed && why.contains(want), "{why}");
    }
    let m = mask(&h, &clip, Target::Mask(0));
    assert_eq!((m.shape.as_str(), m.invert, m.near), ("depth", Some(true), Some(40.0)));
    let ninth = did(&stand, 9, 0);
    has(&ninth, &["The window of correction 1 takes what is 0 to 40% away"]);
    let own = h.state().doc.project().clip(&clip).unwrap().clone();
    assert_eq!(secondary::find(&own, 1).unwrap().name.as_deref(), Some("whole"), "the one that was there got it");
    let w = mask(&h, &clip, Target::Window(2));
    assert_eq!((w.invert, w.near, w.far, w.map.is_some()), (None, Some(85.3), None, true));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Asked to blur somebody who is far away, the assistant's click takes all that is behind something: a
/// background, blurred for its look. It is told that this hides nobody, by whichever step comes to it, and
/// the correction's row says so too; not of what is hidden.
#[test]
fn a_blur_that_hides_nobody_is_said_to_be_one() {
    let _serial = serial();
    let Some((mut app, rs, clip, dir)) = opened("depth-look") else { return };
    with_model(&app);
    let c = clip.as_str();
    let depth = |a: Value| {
        let mut all = json!({ "clip": c });
        all.as_object_mut().unwrap().extend(a.as_object().unwrap().clone());
        ("depth_mask", all)
    };
    let colour = |l: Value| ("set_color", json!({ "clips": [c], "changes": { "secondaries": l } }));
    let one = |own: Value| json!({ "id": 1, "window": { "shape": "depth" }, "correction": own });
    let calls = [
        ("look", json!({ "times": [0, 0.8] })),
        depth(json!({ "correction": true, "x": 90, "y": 50 })),
        colour(json!([one(json!({ "blur": 8 }))])),
        // (Another change of that clip: it was said.)
        ("set_color", json!({ "clips": [c], "changes": { "exposure": 1 } })),
        depth(json!({ "window": 1, "x": 50, "y": 50 })),
        depth(json!({ "window": 1, "outside": true })),
        depth(json!({ "window": 1, "near": 0, "far": 40 })),
        colour(json!([one(json!({ "mosaic": 8 }))])),
        colour(json!([one(json!({ "blur": 8 }))])),
    ];
    let mut says: Vec<Says> = calls.into_iter().map(|c| Says::Answer("", vec![c])).collect();
    says.push(Says::Answer("Done.", vec![]));
    let stand = Stand::start(Form::Claude, says);
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    app.prefs.assistant.let_see(true);
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    asks(&mut h, "blur that woman's face");
    for (round, want, what) in [
        (1, false, "nothing is blurred yet"),
        (2, true, "the far end is open"),
        (3, false, "it was said"),
        (4, false, "between two distances"),
        (5, false, "all but that: what is in front is there too"),
        (6, true, "all but what is near"),
        (7, false, "a mosaic hides"),
        (8, true, "blurred again"),
    ] {
        let said = did(&stand, round, 0);
        let is = said.contains("That hides nobody") && said.contains("correction 1");
        assert_eq!(is, want, "{what}: {said}");
    }
    // The same in the panel, as the correction is and as it becomes.
    const ROW: &str = "Blurred as a background, for its look. To hide something, use Mosaic or draw a window over it.";
    h.state_mut().selection = [clip.clone()].into();
    h.state_mut().secondaries.open = Some(1);
    h.state_mut().show_tab(Tab::Colour);
    settle(&mut h);
    for group in ["Basic", "Wheels", "Curves", "Look LUT"] {
        h.get_by_label(group).click();
        settle(&mut h);
    }
    for (near, far, invert, want) in
        [(None, Some(40.0), true, true), (Some(65.0), Some(98.0), true, false), (Some(85.0), None, false, true)]
    {
        let mut now = (**h.state().doc.project().clip(&clip).unwrap()).clone();
        let w = secondary::find_mut(&mut now, 1).unwrap().window.as_mut().unwrap();
        (w.near, w.far, w.invert) = (near, far, invert.then_some(true));
        run(&mut h, Command::SetGrade(clip.clone(), Box::new(splice_app::grade::copy_grade(&now))));
        settle(&mut h);
        assert_eq!(h.query_by_label(ROW).is_some(), want, "{near:?} to {far:?}, {invert}");
        if want {
            h.get_by_label(ROW).scroll_to_me();
            settle(&mut h);
        }
        shoot(&mut h, &format!("depth-row-{}", far.unwrap_or(100.0)));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the assistant changes beside a depth mask leaves that as it was: it is told of the mask, and
/// can write no more of it than its shape. Without its window a correction would be on everything.
#[test]
fn the_assistants_other_changes_keep_a_depth_mask() {
    let _serial = serial();
    let Some((mut app, _rs, clip, dir)) = opened("depth-kept") else { return };
    let map =
        |n: u8| splice_model::maps::MapRef { id: format!("{n:032}"), source: [0.0, 1.0], extra: Default::default() };
    let depth = |n: u8| Mask { map: Some(map(n)), near: Some(f64::from(n)), far: Some(60.0), ..new_mask("depth") };
    let oval = || Mask { x: Some(20.0), ..new_mask("ellipse") };
    let fx = Effects { masks: Some(vec![oval(), depth(1), depth(2)]), ..Default::default() };
    app.run(Command::SetFx(clip.clone(), Box::new(ClipFx { effects: Some(fx), ..Default::default() }))).unwrap();
    let mut c = (**app.doc.project().clip(&clip).unwrap()).clone();
    let blur = splice_model::secondary::Correction { blur: Some(2.0), ..Default::default() };
    let part = |w: Option<Mask>| Secondary { window: w, correction: Some(blur.clone()), ..Default::default() };
    for w in [Some(depth(3)), None, Some(oval())] {
        secondary::add(&mut c, part(w)).unwrap();
    }
    app.run(Command::SetGrade(clip.clone(), Box::new(splice_app::grade::copy_grade(&c)))).unwrap();
    use splice_app::agent::tools::{checked, named, run as call};
    let mut asked = |name: &str, a: Value| {
        let t = named(name).unwrap();
        checked(t, &a).and_then(|a| call(&mut app, t, &a)).map(|_| app.doc.project().clip(&clip).unwrap().clone())
    };
    let id = clip.as_str();
    let list = |l: Value| json!({ "clips": [id], "changes": { "secondaries": l } });
    let grey = json!({ "saturation": 0, "blur": 2 });
    let now =
        asked("set_color", list(json!([{ "id": 1, "correction": grey }, { "id": 3, "correction": grey }]))).unwrap();
    assert_eq!(Target::Window(1).of(&now), Some(&depth(3)));
    assert_eq!((secondary::list(&now).len(), secondary::list(&now)[1].window.is_none()), (2, true));
    let again = json!([{ "id": 1, "window": { "shape": "depth", "invert": true }, "correction": grey }]);
    let now = asked("set_color", list(again)).unwrap();
    assert_eq!(Target::Window(1).of(&now), Some(&Mask { invert: Some(true), softness: depth(3).softness, ..depth(3) }));
    let new = json!([{ "id": 1, "window": null, "correction": grey }, { "id": 5, "window": { "shape": "depth" } }]);
    assert!(asked("set_color", list(new)).unwrap_err().contains("depth_mask makes one"));
    let open = json!([{ "id": 1, "window": null, "correction": grey }]);
    assert!(secondary::list(&asked("set_color", list(open)).unwrap())[0].window.is_none(), "taken away when told to");

    let masks = |l: Value| json!({ "clips": [id], "changes": { "effects": { "masks": l } } });
    let more = json!([{ "shape": "depth" }, { "shape": "rectangle" }, { "shape": "depth", "opacity": 40 }]);
    let now = asked("set_effects", masks(more)).unwrap();
    let of = |n: usize| Target::Mask(n).of(&now).unwrap();
    assert_eq!((of(0), of(2)), (&depth(1), &Mask { opacity: Some(40.0), ..depth(2) }));
    // Every field that is not sent stays, and which of them is meant is never guessed.
    let whole = |n: u8| Mask {
        invert: Some(true),
        enabled: Some(false),
        feather: Some(3.0),
        expansion: Some(-2.0),
        opacity: Some(70.0),
        softness: Some(9.0),
        ..depth(n)
    };
    let mut c = (**app.doc.project().clip(&clip).unwrap()).clone();
    let mut e = c.effects.take().unwrap();
    e.masks = Some(vec![whole(1), oval(), whole(2)]);
    app.run(Command::SetFx(clip.clone(), Box::new(ClipFx { effects: Some(e), ..Default::default() }))).unwrap();
    secondary::find_mut(&mut c, 1).unwrap().window = Some(whole(3));
    app.run(Command::SetGrade(clip.clone(), Box::new(splice_app::grade::copy_grade(&c)))).unwrap();
    let mut asked = |name: &str, a: Value| {
        let t = named(name).unwrap();
        checked(t, &a).and_then(|a| call(&mut app, t, &a)).map(|_| app.doc.project().clip(&clip).unwrap().clone())
    };
    let now =
        asked("set_color", list(json!([{ "id": 1, "window": { "shape": "depth" }, "correction": grey }]))).unwrap();
    assert_eq!(Target::Window(1).of(&now), Some(&whole(3)));
    for few in [json!([{ "shape": "depth" }]), json!([{ "shape": "ellipse" }, { "shape": "depth", "invert": false }])] {
        let e = asked("set_effects", masks(few)).unwrap_err();
        assert!(e.contains("has 2 depth masks") && e.contains("all of them in their order, or none"), "{e}");
    }
    let e = asked("set_effects", masks(json!([{ "shape": "depth" }, { "shape": "depth" }, { "shape": "depth" }])));
    assert!(e.unwrap_err().contains("has 2 depth masks"));
    let more = json!([{ "shape": "depth" }, { "shape": "depth", "invert": false, "feather": 8 }]);
    let now = asked("set_effects", masks(more)).unwrap();
    assert_eq!(Target::Mask(0).of(&now), Some(&whole(1)));
    let other = Target::Mask(1).of(&now).unwrap();
    assert_eq!(other, &Mask { invert: other.invert, feather: Some(8.0), ..whole(2) });
    assert_ne!(other.invert, Some(true));
    let now = asked("set_effects", masks(json!([{ "shape": "rectangle" }]))).unwrap();
    assert_eq!(Target::Mask(0).of(&now).unwrap().shape, "rectangle", "none of them: taken away when told to");
    let e = asked("set_effects", masks(json!([{ "shape": "depth" }])));
    assert!(e.unwrap_err().contains("depth_mask makes one"));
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
    app.prefs.assistant.let_see(true);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    HOLD.store(true, Ordering::SeqCst);
    h.state_mut().tell_assistant("cut the disc out", false).unwrap();
    step_until(&mut h, "the third frame", |a| a.map_progress().is_some_and(|p| p.0 == 3));
    // (In one place, once.)
    assert_eq!(h.state().agent.doing(), Some("Working out the depth…"));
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
    let said = did(&stand, 1, 0);
    let m = mask(&h, &clip, Target::Mask(0));
    assert_eq!((m.near, m.far), (Some(10.0), Some(30.0)), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_adjustment_clip_and_a_title_are_offered_no_depth() {
    let _serial = serial();
    for new in [Action::NewAdjustmentClip, Action::NewTitle] {
        let dir = common::scratch("depth-adjustment");
        let Some((mut app, rs)) = gpu_app(&dir) else { return };
        let rate = FrameRate::new(24, 1).unwrap();
        app.run(Command::NewProject { name: "Depth".into(), width: 640, height: 360, rate }).unwrap();
        app.run(Command::Action(new)).unwrap();
        app.show_tab(Tab::Effects);
        let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
        (0..5).for_each(|_| h.step());
        h.get_by_label("Masks").click();
        (0..5).for_each(|_| h.step());
        h.get_by_label("+ Ellipse");
        assert!(h.query_by_label("+ Depth").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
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
        told(&stand, 1, 0)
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
