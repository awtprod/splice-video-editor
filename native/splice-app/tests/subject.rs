//! The magic mask in scripted interface sessions on the software GPU: from the clip's menu to a click in
//! the monitor, its outline there at once, following, taking back, the background blurred, a window in
//! the Color panel, and a title behind the thing. What finds is the test's own (it knows orange from the
//! rest), so that no model is needed.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, shoot, step_until};
use common::stand::{Form, Says, Stand, did, talk_to, told, until_idle};
use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};
use splice_app::app::SpliceApp;
use splice_app::clipboard::ClipEdit;
use splice_app::commands::{Command, SelectMode};
use splice_app::export::{ExportSettings, Span};
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_app::subject::{SubjectEdit, Use};
use splice_engine::maps::{Data, Made, Map, Maps, click_time};
use splice_engine::subject::{Asked, Finder, Outlined, about};
use splice_model::edit::clipboard::PasteMode;
use splice_model::edit::ops::PlaceMode;
use splice_model::maps::Click;
use splice_model::schema::{Clip, ClipKind, Mask};
use splice_model::track::Target;
use splice_model::{ClipId, FrameRate, Time};
use splice_testmedia::{Moving, moving};

type App<'a> = Harness<'a, SpliceApp>;

const MASK: Target = Target::Mask(0);
const FRAMES: usize = 48;
/// So long the playhead rests before the picture under it is looked at (the application's).
const RESTS: Duration = Duration::from_millis(250);

/// The following waits after ten frames.
static HOLD: AtomicBool = AtomicBool::new(false);
/// From this frame on what is followed is not found.
static LOSES: AtomicUsize = AtomicUsize::new(usize::MAX);
/// How often a picture was looked at, and frames followed, in this session.
static LOOKS: AtomicUsize = AtomicUsize::new(0);
static MADE: AtomicUsize = AtomicUsize::new(0);

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let g = ONE.lock().unwrap_or_else(|e| e.into_inner());
    LOOKS.store(0, Ordering::SeqCst);
    MADE.store(0, Ordering::SeqCst);
    HOLD.store(false, Ordering::SeqCst);
    LOSES.store(usize::MAX, Ordering::SeqCst);
    g
}

/// Takes everything that is as orange, or not, as where the last thing to keep was clicked on; a click
/// that leaves out takes the left half of the picture away.
struct ByColour;

impl ByColour {
    fn map(&self, a: &Asked, frames: &mut splice_engine::maps::Frames, n: usize) -> Result<Map, String> {
        let rgb = frames.read(n, 160, 90)?;
        let orange: Vec<bool> = rgb.data.chunks(3).map(|p| f32::from(p[0]) > 1.3 * f32::from(p[2])).collect();
        let kept = a.clicks.iter().rfind(|c| c.keep).expect("checked");
        let first = frames.at(kept.time);
        let there = frames.read(first, 160, 90)?;
        let at = 3 * ((kept.y * 0.9) as usize * 160 + (kept.x * 1.6) as usize);
        let wanted = f32::from(there.data[at]) > 1.3 * f32::from(there.data[at + 2]);
        let half = a.clicks.iter().any(|c| !c.keep);
        let of = |(i, o): (usize, &bool)| if *o == wanted && !(half && i % 160 < 80) { 255 } else { 0 };
        let data = splice_engine::maps::Data::Subject(orange.iter().enumerate().map(of).collect());
        Ok(Map { width: 160, height: 90, data })
    }
}

impl Finder for ByColour {
    fn look(&self, _: &Asked, _: i64) -> Result<(), String> {
        LOOKS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn outline(&self, a: &Asked, time: i64) -> Result<Outlined, String> {
        let mut frames = splice_engine::maps::Frames::open(&a.path, 160)?;
        let n = frames.at(time);
        let map = self.map(a, &mut frames, n)?;
        a.maps.write(&about(&a.clicks, &a.file))?.put(n as u64, frames.span(n), &map)?;
        Ok(Outlined { frame: n as u64, map, kept: true, lost: 0 })
    }

    fn follow(&self, a: &Asked, control: &splice_engine::maps::Control) -> Result<Made, String> {
        let mut frames = splice_engine::maps::Frames::open(&a.path, 160)?;
        let about = about(&a.clicks, &a.file);
        let (first, last) = frames.shown(&a.shows);
        let have = a.maps.frames(&about.id(), ..);
        let mut w = a.maps.write(&about)?;
        let left: Vec<usize> = (first..=last).filter(|n| !have.contains(&(*n as u64))).collect();
        for n in left.iter().copied() {
            control.step(w.written(), left.len());
            while HOLD.load(Ordering::SeqCst) && w.written() >= 10 {
                std::thread::sleep(Duration::from_millis(5));
            }
            let mut map = self.map(a, &mut frames, n)?;
            let lost = n >= LOSES.load(Ordering::SeqCst);
            if lost {
                map.data = splice_engine::maps::Data::Subject(vec![0; 160 * 90]);
            }
            w.put_found(n as u64, frames.span(n), &map, u8::from(lost))?;
            MADE.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Made { id: about.id(), source: a.shows.range(), frames: w.written(), stopped: false })
    }
}

fn rate() -> FrameRate {
    FrameRate::new(24, 1).unwrap()
}

/// An orange disc that goes to the right before a blue background.
fn film(dir: &Path) -> PathBuf {
    let path = dir.join("walk.mov");
    let at = |t: f64| [160.0 + 6.0 * t, 180.0, 1.0, 0.0];
    let scene = Moving { thing: &at, frames: FRAMES, contrast: 0.6, ..Default::default() };
    moving(&path, &scene, &["-c:v", "libx264", "-crf", "12", "-pix_fmt", "yuv420p"]);
    path
}

fn opened<'a>(name: &str, stand_in: bool) -> Option<(App<'a>, ClipId)> {
    let dir = common::scratch(name);
    let path = film(&dir);
    let (mut app, rs) = gpu_app(&dir)?;
    if stand_in {
        app.subject.find = |_| Arc::new(ByColour);
    }
    app.run(Command::NewProject { name: "Magic".into(), width: 640, height: 360, rate: rate() }).unwrap();
    app.run(Command::Import(vec![path.clone()])).unwrap();
    common::wait_probes(&mut app);
    app.run(Command::OpenSource(common::media_id(&app, &path))).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let clip = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).unwrap().id.clone();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    settle(&mut h);
    Some((h, clip))
}

/// Waits until the paused monitor shows the playhead's frame of the current project, and no outline is
/// looked for.
fn settle(h: &mut App<'_>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut still = 0;
    while still < 3 {
        h.step();
        let a = h.state();
        let there = a.program.last != Drawn::Waiting && a.program.renderer.shown() == Some((a.doc.editor.time, false));
        still = if there && !a.subject.busy() { still + 1 } else { 0 };
        assert!(Instant::now() < deadline, "the program monitor did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn run(h: &mut App<'_>, c: SubjectEdit) {
    h.state_mut().run(Command::Subject(c)).unwrap();
    settle(h);
}

/// Clicks in the monitor, at a share of the picture.
fn click_in(h: &mut App<'_>, (x, y): (f32, f32), modifiers: Modifiers) {
    let rect = h.state().program_rect.unwrap();
    let pos = Pos2::new(rect.min.x + x * rect.width(), rect.min.y + y * rect.height());
    h.event(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event_modifiers(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers }, modifiers);
        h.step();
    }
    settle(h);
}

/// Long enough for the picture under the playhead to be looked at ahead, if it is to be.
fn rested(h: &mut App<'_>) {
    let until = Instant::now() + 2 * RESTS;
    step_until(h, "the playhead to rest", |_| Instant::now() > until);
    settle(h);
}

fn follow(h: &mut App<'_>, label: &str) {
    h.get_by_label(label).click();
    (0..3).for_each(|_| h.step());
    step_until(h, "the thing to be followed", |a| a.map_progress().is_none());
    settle(h);
}

/// How many pixels of the program picture are the disc's and the background's.
fn seen(h: &App<'_>) -> (usize, usize) {
    let (_, _, px) = h.state().program.view.read_display(&h.state().gpu.clone().unwrap()).unwrap();
    let codes = |p: &[u8]| [0, 1, 2].map(|c| f32::from(p[c]));
    let many = |of: &dyn Fn([f32; 3]) -> bool| px.chunks(4).filter(|p| of(codes(p))).count();
    (many(&|[r, _, b]| r > 1.3 * b && r > 40.0), many(&|[r, _, b]| b > 1.3 * r && b > 40.0))
}

/// The middle of what `is` in a picture, shares of its width and height, and how much of it that is.
fn middle(w: u32, px: &[[u8; 4]], is: impl Fn(usize, [u8; 4]) -> bool) -> (f32, f32, f32) {
    let (w, h) = (w as usize, px.len() / w as usize);
    let on: Vec<usize> = (0..px.len()).filter(|i| is(*i, px[*i])).collect();
    let mean = |of: &dyn Fn(usize) -> usize, size: usize| {
        on.iter().map(|i| of(*i) as f32 + 0.5).sum::<f32>() / on.len() as f32 / size as f32
    };
    (mean(&|i| i % w, w), mean(&|i| i / w, h), on.len() as f32 / px.len() as f32)
}

/// Where the disc is in the program picture.
fn disc(h: &App<'_>) -> (f32, f32, f32) {
    let (w, _, px) = h.state().program.view.read_display(&h.state().gpu.clone().unwrap()).unwrap();
    middle(w, px.as_chunks().0, |_, p| f32::from(p[0]) > 1.3 * f32::from(p[2]) && p[0] > 40)
}

/// The clip's own fields changed.
fn change(h: &mut App<'_>, clip: &ClipId, fields: Value) {
    let app = h.state_mut();
    let mut p = app.doc.project().to_project();
    let i = p.clip_index(clip).unwrap();
    let mut v = serde_json::to_value(&**p.clips.get(i).unwrap()).unwrap();
    v.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    p.clips.set(i, Arc::new(serde_json::from_value(v).unwrap()));
    app.doc.editor.replace_current(splice_model::ValidProject::check(p).unwrap());
    app.program.renderer.redraw();
    settle(h);
}

/// An analysis of a camera that shook a good deal, in the application's store.
fn shaken(h: &App<'_>, clip: &ClipId) -> Value {
    use splice_engine::stabilize::{FileIdentity, Motion, Store, VERSION};
    let app = h.state();
    let film = app.doc.project().media_of(app.doc.project().clip(clip).unwrap()).unwrap().src.clone();
    let step = |i: usize| if i.is_multiple_of(5) { [90.0, -40.0, 0.06] } else { [-22.0, 10.0, -0.015] };
    let motion = Motion {
        version: VERSION,
        file: FileIdentity::of(Path::new(&film)).unwrap(),
        width: 640,
        height: 360,
        turned: false,
        first: 0,
        source: [0.0, 2.0],
        offset: 0.0,
        steps: (0..FRAMES).map(step).collect(),
        tripod: vec![[0.0; 3]; FRAMES],
        shake: 5.0,
    };
    let id = "0123456789abcdef0123456789abcdef";
    Store::new(app.stabilize_store()).save(id, &motion).unwrap();
    json!({ "stabilize": { "analysis": id, "source": [0.0, 2.0], "smoothing": 12, "maxShift": -1 } })
}

/// The ways a clip may lie on the monitor, and all of them at once.
fn lying(stabilise: &Value) -> [(&'static str, Value); 5] {
    let lens = |amount: f64| json!({ "lens": { "amount": amount } });
    let flip = json!({ "flip": { "horizontal": true, "vertical": true } });
    let place = json!({ "scale": 70, "x": 9, "y": -6, "rotation": 14 });
    let mut both = flip.clone();
    both["lens"] = lens(55.0)["lens"].clone();
    let how = |effects: &Value, finish: &Value, transform: &Value| json!({ "effects": effects, "finish": finish, "transform": transform });
    let none = &json!({});
    [
        ("stabilised", how(stabilise, none, none)),
        ("lens", how(none, &lens(-70.0), none)),
        ("flip", how(none, &flip, none)),
        ("placed", how(none, none, &place)),
        ("all", how(stabilise, &both, &place)),
    ]
}

/// A click is kept as the place of the file's picture that is under the pointer, and the red lies on what
/// it takes, however the clip is shown.
#[test]
fn a_click_and_the_red_are_on_the_picture_that_is_shown() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-lying", true) else { return };
    h.state_mut().run(Command::Seek(rate().frames(12))).unwrap();
    let stabilise = shaken(&h, &clip);
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    let masks = |h: &App<'_>| serde_json::to_value(clip_of(h, &clip).effects.unwrap().masks).unwrap();
    // (Of 640 by 360, in frame 12.)
    let own = ((160.0 + 6.0 * 12.0 + 0.5) / 6.4, 50.0);
    let plain = disc(&h);
    for (name, mut how) in lying(&stabilise) {
        how["effects"]["masks"] = masks(&h);
        change(&mut h, &clip, how);
        let at = disc(&h);
        assert!(at.2 > 0.01 && (at.0 - plain.0).abs() > 0.01, "{name}: it lies as it did: {at:?}");
        let rect = h.state().program_rect.unwrap();
        let screen = |h: &mut App<'_>| {
            let image = h.render().unwrap();
            let by = image.width() as f32 / h.ctx.content_rect().width();
            let of = |v: f32| (v * by).round() as u32;
            let part =
                image::imageops::crop_imm(&image, of(rect.min.x), of(rect.min.y), of(rect.width()), of(rect.height()));
            let part = part.to_image();
            (part.width(), part.pixels().map(|p| p.0).collect::<Vec<[u8; 4]>>())
        };
        let before = screen(&mut h);
        click_in(&mut h, (at.0, at.1), Modifiers::NONE);
        let c = mask(&h, &clip).clicks.unwrap()[0].clone();
        assert!((c.x - own.0).abs() < 1.0 && (c.y - own.1).abs() < 1.5, "{name}: {}, {} for {own:?}", c.x, c.y);
        h.event(Event::PointerMoved(Pos2::new(5.0, 5.0)));
        settle(&mut h);
        let (w, after) = screen(&mut h);
        shoot(&mut h, &format!("subject-12-{name}"));
        let red = middle(w, &after, |i, p| (0..3).any(|k| p[k].abs_diff(before.1[i][k]) > 12));
        let off = (red.0 - at.0).abs().max((red.1 - at.1).abs());
        assert!(off < 0.006 && (0.85..1.2).contains(&(red.2 / at.2)), "{name}: red at {red:?}, the disc at {at:?}");
        run(&mut h, SubjectEdit::StartOver(clip.clone(), MASK));
    }
}

/// The colour on the screen at a share of the monitor's picture.
fn on_screen(h: &mut App<'_>, (x, y): (f32, f32)) -> [u8; 3] {
    let rect = h.state().program_rect.unwrap();
    let image = h.render().unwrap();
    let by = image.width() as f32 / h.ctx.content_rect().width();
    let p =
        image.get_pixel(((rect.min.x + x * rect.width()) * by) as u32, ((rect.min.y + y * rect.height()) * by) as u32);
    [p.0[0], p.0[1], p.0[2]]
}

fn clip_of(h: &App<'_>, clip: &ClipId) -> Clip {
    (**h.state().doc.project().clip(clip).unwrap()).clone()
}

fn mask(h: &App<'_>, clip: &ClipId) -> Mask {
    MASK.of(&clip_of(h, clip)).unwrap().clone()
}

fn steps(h: &App<'_>) -> usize {
    h.state().doc.editor.undo_depth()
}

#[test]
fn a_thing_is_clicked_on_outlined_followed_and_corrected() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-click", true) else { return };
    let whole = seen(&h);
    assert!(whole.0 > 3000 && whole.1 > 20_000, "{whole:?}");
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    assert_eq!((steps(&h), mask(&h, &clip).shape.as_str()), (3, "subject"));
    h.get_by_label("Mask 1 · magic mask");
    assert!(h.query_by_label("Follow through the clip for mask 1").is_none(), "there is nothing to follow yet");
    // With the tool in hand all of the picture is there to click on, and it is looked at ahead.
    assert_eq!(seen(&h), whole);
    step_until(&mut h, "the picture to be looked at ahead", |_| LOOKS.load(Ordering::SeqCst) == 1);
    let (disc, beside) = ((0.25, 0.5), (0.75, 0.3));
    let (before, plain) = (on_screen(&mut h, disc), on_screen(&mut h, beside));
    shoot(&mut h, "subject-01-tool");

    click_in(&mut h, (0.27, 0.5), Modifiers::NONE);
    let m = mask(&h, &clip);
    let clicks = m.clicks.clone().unwrap();
    assert_eq!((clicks.len(), clicks[0].keep, clicks[0].time, clicks[0].object, steps(&h)), (1, true, 0, 0, 4));
    assert!((clicks[0].x - 27.0).abs() < 0.3 && (clicks[0].y - 50.0).abs() < 0.3, "{clicks:?}");
    // It is laid over the disc in colour, and over nothing else.
    let after = on_screen(&mut h, disc);
    assert!(after[1] + 10 < before[1] && after != before, "{before:?} {after:?}");
    assert_eq!(on_screen(&mut h, beside), plain);
    assert_eq!(seen(&h), whole, "the picture under it is as it was");
    shoot(&mut h, "subject-02-outlined");

    follow(&mut h, "Follow through the clip for mask 1");
    assert_eq!(MADE.load(Ordering::SeqCst), FRAMES - 1, "the clicked frame was there");
    h.get_by_label("47 frames worked out.");
    press(&mut h, Modifiers::NONE, Key::Escape);
    settle(&mut h);
    let cut = seen(&h);
    assert!(cut.0 > whole.0 * 8 / 10 && cut.1 < whole.1 / 50, "the disc alone: {cut:?} of {whole:?}");
    h.state_mut().run(Command::Seek(rate().frames(40))).unwrap();
    settle(&mut h);
    assert!(seen(&h).0 > whole.0 * 8 / 10 && seen(&h).1 < whole.1 / 50, "and in a later frame");
    shoot(&mut h, "subject-03-followed");

    // Alt leaves out: here all to the left. That is another outline, which has to be followed anew.
    h.get_by_label("Click in the picture").click();
    settle(&mut h);
    click_in(&mut h, (0.1, 0.1), Modifiers::ALT);
    let corrected = mask(&h, &clip);
    let clicks = corrected.clicks.clone().unwrap();
    assert_eq!((clicks.len(), clicks[1].keep), (2, false));
    assert!((clicks[1].time - 1_666_667).abs() < 10, "frame 40: {}", clicks[1].time);
    assert_ne!(corrected.map, m.map);
    assert!(h.query_by_label("47 frames worked out.").is_none(), "that was of the other clicks");
    h.get_by_label("Follow through the clip for mask 1");
    shoot(&mut h, "subject-04-corrected");
    // Taken back it is what it was, with all that was followed.
    h.get_by_label("Take back").click();
    settle(&mut h);
    assert_eq!((mask(&h, &clip).map, mask(&h, &clip).clicks), (m.map, m.clicks));
    assert!(h.query_by_label("Follow through the clip for mask 1").is_none());
    // Whoever starts over wants to click.
    press(&mut h, Modifiers::NONE, Key::Escape);
    settle(&mut h);
    h.get_by_label("Start over").click();
    settle(&mut h);
    assert!(h.state().subject.in_hand().is_some());
    assert_eq!((mask(&h, &clip).map, mask(&h, &clip).clicks), (None, None));
    press(&mut h, Modifiers::COMMAND, Key::Z);
    settle(&mut h);
    assert!(mask(&h, &clip).map.is_some());
    assert_eq!(MADE.load(Ordering::SeqCst), FRAMES - 1, "nothing was followed twice");
    // Another clip is chosen: the tool is put away.
    assert!(h.state().subject.in_hand().is_some());
    h.state_mut().run(Command::Select(vec![], SelectMode::Replace)).unwrap();
    settle(&mut h);
    assert!(h.state().subject.in_hand().is_none());
}

/// What is laid over the picture is made from the map that is there now, and not from one that was made again
/// since (by another window, or because it was damaged).
#[test]
fn the_colour_is_that_of_the_map_that_is_there_now() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-again", true) else { return };
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    click_in(&mut h, (0.27, 0.5), Modifiers::NONE);
    let beside = |h: &mut App<'_>| on_screen(h, (0.75, 0.3));
    let id = mask(&h, &clip).map.unwrap().id;
    let maps = Maps::new(h.state_mut().shared_maps().root());
    let old = maps.frame(&id, 0).expect("the clicked frame's outline is kept");
    let plain = beside(&mut h);
    let Data::Subject(d) = &old.data else { panic!("not an outline") };
    let new = Map { data: Data::Subject(vec![255; d.len()]), ..old };
    let of = splice_engine::maps::Span { from: Time::MIN, to: rate().frames(1) };
    maps.write(&maps.about(&id).unwrap()).unwrap().put(0, of, &new).unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    while beside(&mut h) == plain {
        assert!(Instant::now() < deadline, "all of it is taken now");
        std::thread::sleep(Duration::from_millis(50));
        settle(&mut h);
    }
}

#[test]
fn the_monitor_goes_along_until_the_user_goes_elsewhere() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-along", true) else { return };
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    h.state_mut().run(Command::Seek(rate().frames(5))).unwrap();
    settle(&mut h);
    click_in(&mut h, (0.3, 0.5), Modifiers::NONE);
    let begin = |h: &mut App<'_>| {
        HOLD.store(true, Ordering::SeqCst);
        run(h, SubjectEdit::Follow(clip.clone(), MASK));
    };
    let end = |h: &mut App<'_>| {
        HOLD.store(false, Ordering::SeqCst);
        step_until(h, "the thing to be followed", |a| a.map_progress().is_none());
        settle(h);
        rested(h);
    };
    // Frame 5 was clicked in: ten more are 0 to 10.
    let looks = LOOKS.load(Ordering::SeqCst);
    begin(&mut h);
    step_until(&mut h, "the playhead to go along", |a| a.doc.editor.time == rate().frames(10));
    settle(&mut h);
    shoot(&mut h, "subject-10-along");
    end(&mut h);
    assert_eq!(h.state().doc.editor.time, rate().frames(5), "back where it began");
    assert_eq!(LOOKS.load(Ordering::SeqCst), looks, "nothing else is looked at meanwhile");
    // The user goes elsewhere: there it stays.
    run(&mut h, SubjectEdit::StartOver(clip.clone(), MASK));
    click_in(&mut h, (0.8, 0.5), Modifiers::NONE);
    begin(&mut h);
    step_until(&mut h, "the playhead to go along", |a| a.doc.editor.time == rate().frames(10));
    h.state_mut().run(Command::Seek(rate().frames(30))).unwrap();
    end(&mut h);
    assert_eq!(h.state().doc.editor.time, rate().frames(30));
}

/// The outline of a click has looked at its frame: it is not looked at again when the playhead rests there. And
/// the tool that is taken anew has nothing to look at there: the next frame is looked at when the playhead rests.
#[test]
fn a_frame_that_was_clicked_in_is_not_looked_at_ahead() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-once", true) else { return };
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    // (No frame of the window between the two: the playhead has not rested there before the click.)
    h.state_mut().run(Command::Seek(rate().frames(5))).unwrap();
    let time = click_time((rate().frames(5), false));
    let click = Click { time, x: 30.0, y: 50.0, keep: true, ..Default::default() };
    run(&mut h, SubjectEdit::Click(clip.clone(), MASK, vec![click]));
    let looks = LOOKS.load(Ordering::SeqCst);
    rested(&mut h);
    assert_eq!(LOOKS.load(Ordering::SeqCst), looks, "the click has looked at it");
    run(&mut h, SubjectEdit::Tool(None));
    run(&mut h, SubjectEdit::Tool(Some((clip.clone(), MASK))));
    rested(&mut h);
    assert_eq!(LOOKS.load(Ordering::SeqCst), looks, "nor is it when the tool is taken again");
    let went = Instant::now();
    h.state_mut().run(Command::Seek(rate().frames(8))).unwrap();
    step_until(&mut h, "the next one to be looked at", |_| LOOKS.load(Ordering::SeqCst) > looks);
    assert!(went.elapsed() >= RESTS, "after {:?}, on the way past it", went.elapsed());
}

#[test]
fn what_is_round_it_is_blurred_hidden_or_graded() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-background", true) else { return };
    let whole = seen(&h);
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    click_in(&mut h, (0.27, 0.5), Modifiers::NONE);
    follow(&mut h, "Follow through the clip for mask 1");
    let map = mask(&h, &clip).map;
    let before = steps(&h);
    for (how, label, _) in Use::ALL {
        let (blur, mosaic) = match how {
            Use::Blur => (Some(2.0), None),
            Use::Hide => (None, Some(6.0)),
            Use::Background | Use::Itself => (None, None),
        };
        h.get_by_label(label).click();
        settle(&mut h);
        assert_eq!(steps(&h), before + 1, "{label}");
        let c = clip_of(&h, &clip);
        assert!(c.effects.as_ref().is_none_or(|e| e.masks.is_none()), "the mask became the window");
        let s = &splice_model::secondary::list(&c)[0];
        let w = s.window.as_ref().unwrap();
        assert_eq!(
            (&w.map, w.invert, w.clicks.as_ref().map(Vec::len)),
            (&map, (how != Use::Itself).then_some(true), Some(1))
        );
        let own = s.correction.clone().unwrap();
        assert_eq!((own.blur, own.mosaic), (blur, mosaic));
        let said = "Blurred as a background, for its look. To hide something, use Mosaic or draw a window over it.";
        assert_eq!(h.query_by_label(said).is_some(), how == Use::Blur, "{label}: its row says what the blur is for");
        assert!(h.state().secondaries.open == Some(s.id) && h.state().subject.in_hand().is_none());
        shoot(&mut h, &format!("subject-05-{}", label.split(' ').next().unwrap().to_lowercase()));
        // The clip is whole again: the disc is as it was, and what is round it there, changed or not.
        let now = seen(&h);
        assert!(now.0 > whole.0 * 95 / 100 && now.0 < whole.0 * 11 / 10, "{label}: {now:?} of {whole:?}");
        assert!(now.1 > whole.1 / 2, "{label}: {now:?} of {whole:?}");
        assert_eq!(now == whole, matches!(how, Use::Background | Use::Itself), "{label}: {now:?} of {whole:?}");
        press(&mut h, Modifiers::COMMAND, Key::Z);
        h.state_mut().run(Command::Subject(SubjectEdit::Mask(clip.clone()))).unwrap();
        settle(&mut h);
    }
}

#[test]
fn a_correction_s_window_is_a_magic_mask_as_well() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-window", true) else { return };
    h.state_mut().show_tab(splice_app::app::Tab::Colour);
    settle(&mut h);
    for group in ["Basic", "Wheels", "Curves", "Look LUT"] {
        h.get_by_label(group).click();
        settle(&mut h);
    }
    h.get_by_label("+ Correction").click();
    settle(&mut h);
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Window").click();
    settle(&mut h);
    h.get_by_label("Magic mask").click();
    settle(&mut h);
    assert_eq!(h.state().subject.in_hand(), Some((&clip, Target::Window(1))));
    click_in(&mut h, (0.27, 0.5), Modifiers::NONE);
    follow(&mut h, "Follow through the clip for Correction 1 window");
    let c = clip_of(&h, &clip);
    let w = Target::Window(1).of(&c).unwrap();
    assert!(w.map.is_some() && w.clicks.as_ref().unwrap().len() == 1);
    assert!(h.query_by_label("Blur background").is_none(), "it is a correction already");
    shoot(&mut h, "subject-06-window");
}

#[test]
fn a_title_goes_behind_it_in_one_step() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-behind", true) else { return };
    let (whole, before) = (seen(&h), steps(&h));
    let behind = SubjectEdit::TextBehind(clip.clone(), "HELLO WORLD".into());
    run(&mut h, behind.clone());
    assert_eq!(steps(&h), before + 1);
    let p = h.state().doc.project().clone();
    let title = p.clips.iter().find(|c| c.kind == ClipKind::Title).unwrap().clone();
    let copy = p.clips.iter().find(|c| c.kind == ClipKind::Video && c.id != clip).unwrap().clone();
    assert!(title.track.index() < copy.track.index() && clip_of(&h, &clip).track.index() < title.track.index());
    // (Asked for by its id, the assistant would write that id behind it. The user reads the title's words.)
    let of = json!({ "clip": copy.id, "clicks": [{ "x": 27, "y": 50, "at": 0 }], "text_behind": title.id });
    let tool = splice_app::agent::tools::named("magic_mask").unwrap();
    let says = (tool.says)(&p, &of);
    assert!(says.contains("put “HELLO WORLD” behind it") && !says.contains(title.id.as_str()), "{says}");
    // Nothing was clicked on yet: the tool is there for the copy.
    assert_eq!(h.state().subject.in_hand(), Some((&copy.id, MASK)));
    shoot(&mut h, "subject-07-behind-click");
    click_in(&mut h, (0.27, 0.5), Modifiers::NONE);
    follow(&mut h, "Follow through the clip for mask 1");
    press(&mut h, Modifiers::NONE, Key::Escape);
    settle(&mut h);
    // In a frame where the disc is where the text is, it covers the text; without the copy it does not.
    h.state_mut().run(Command::Seek(rate().frames(24))).unwrap();
    settle(&mut h);
    let covers = seen(&h);
    h.state_mut().run(Command::Action(Action::ToggleLinkedSelection)).unwrap();
    shoot(&mut h, "subject-08-behind");
    h.state_mut().run(Command::Select(vec![copy.id.clone()], SelectMode::Replace)).unwrap();
    h.state_mut().run(Command::Action(Action::ToggleEnabled)).unwrap();
    settle(&mut h);
    let covered = seen(&h);
    assert!(covered.0 < whole.0 * 8 / 10, "the text is over the disc: {covered:?} of {whole:?}");
    assert!(covers.0 > whole.0 * 95 / 100, "the disc is over the text: {covers:?} of {whole:?}");
    // Undone it is one clip again. A clip that has a mask gives it to the copy, and the title is chosen.
    while steps(&h) > before {
        h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    }
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    settle(&mut h);
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    click_in(&mut h, (0.27, 0.5), Modifiers::NONE);
    let map = mask(&h, &clip).map;
    // Where the copy would be seen it is refused, with the reason and without a trace.
    let look = clip_of(&h, &clip);
    change(&mut h, &clip, json!({ "opacity": 50 }));
    let now = steps(&h);
    let why = h.state_mut().run(Command::Subject(behind.clone())).unwrap_err();
    assert!(why.contains("not opaque") && steps(&h) == now, "{why}");
    change(&mut h, &clip, json!({ "opacity": look.opacity }));
    run(&mut h, behind);
    let said = h.state().status.as_ref().unwrap().text.clone();
    assert!(said.contains("whole again") && said.contains("change on the copy as well"), "{said}");
    let p = h.state().doc.project().clone();
    let copy = p.clips.iter().find(|c| c.kind == ClipKind::Video && c.id != clip).unwrap();
    assert_eq!(MASK.of(copy).unwrap().map, map);
    let title = p.clips.iter().find(|c| c.kind == ClipKind::Title).unwrap();
    assert_eq!(h.state().doc.editor.selected.as_ref(), Some(&title.id));
}

#[test]
fn another_film_takes_no_clicks_and_the_row_asks_for_new_ones() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-other-film", true) else { return };
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    click_in(&mut h, (0.27, 0.5), Modifiers::NONE);
    press(&mut h, Modifiers::NONE, Key::Escape);
    let of = clip_of(&h, &clip);
    let mine = h.state().doc.project().media_of(&of).unwrap().src.clone();
    let other = Path::new(&mine).with_file_name("other.mov");
    std::fs::copy(&mine, &other).unwrap();
    h.state_mut().run(Command::Import(vec![other.clone()])).unwrap();
    common::wait_probes(h.state_mut());
    let other = common::media_id(h.state(), &other);
    let says = |h: &App<'_>| h.state().status.as_ref().unwrap().text.clone();
    let replace = |h: &mut App<'_>, m| {
        let edit = splice_app::clipboard::ClipEdit::ReplaceWith(clip.clone(), m, None);
        h.state_mut().run(Command::Clip(edit)).unwrap();
        settle(h);
    };
    // The same film stays clicked on.
    replace(&mut h, of.media_id.clone().unwrap());
    assert!(!says(&h).contains("clicks") && mask(&h, &clip).clicks.is_some());
    replace(&mut h, other);
    assert!(says(&h).starts_with("Replaced the clip with other.mov"), "{}", says(&h));
    assert!(says(&h).contains("click on the person or thing again on"), "{}", says(&h));
    let m = mask(&h, &clip);
    assert!(m.clicks.is_none() && m.map.is_none(), "{m:?}");
    shoot(&mut h, "subject-15-other-film");
    assert!(h.query_by_label_contains("Follow through the clip").is_none(), "there is nothing to follow");
    h.get_by_label_contains("its magic mask has nothing to go by: click on");
    h.get_by_label("Click in the picture");
}

#[test]
fn without_the_model_its_window_opens_and_the_mask_waits_for_it() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-no-model", false) else { return };
    let before = steps(&h);
    h.state_mut().run(Command::Subject(SubjectEdit::Mask(clip.clone()))).unwrap();
    settle(&mut h);
    assert_eq!(steps(&h), before, "nothing is made");
    assert!(h.state().subject.in_hand().is_none());
    h.get_by_label("Fetch “Subject”");
    shoot(&mut h, "subject-09-no-model");
    // What another program asks for is refused in words, and a map cannot be made either.
    let e = h.state_mut().run(Command::Subject(SubjectEdit::Use(clip, 0, Use::Blur))).unwrap_err();
    assert!(e.contains("That mask is gone"), "{e}");
}

/// The assistant counts in the frame it was shown, however the clip lies in it, and is told in the same.
#[test]
fn the_assistant_s_places_are_those_of_the_frame_it_saw() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-chat-lying", true) else { return };
    h.state_mut().run(Command::Seek(rate().frames(12))).unwrap();
    let all = lying(&shaken(&h, &clip)).into_iter().last().unwrap().1;
    change(&mut h, &clip, all);
    let at = disc(&h);
    let click = json!({ "clip": clip.as_str(), "clicks": [{ "x": at.0 * 100.0, "y": at.1 * 100.0, "at": 0.5 }] });
    let beside = json!({ "clip": clip.as_str(), "clicks": [{ "x": 1, "y": 99, "at": 0.5 }] });
    let calls = [("look", json!({ "times": [0.5] })), ("magic_mask", beside), ("magic_mask", click)];
    let mut says: Vec<Says> = calls.into_iter().map(|c| Says::Answer("", vec![c])).collect();
    says.push(Says::Answer("Done.", vec![]));
    let stand = Stand::start(Form::Claude, says);
    let mut app = h.into_state();
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    app.prefs.assistant.let_see(true);
    let mut h = common::gui::harness(app, None, [1600.0, 1500.0]);
    h.state_mut().tell_assistant("cut the disc out", false).unwrap();
    until_idle(&mut h);
    let seen = did(&stand, 0, 0);
    assert!(seen.starts_with("The frame at 0.500 s"), "{seen}");
    let (text, failed) = told(&stand, 1, 0);
    assert!(failed && text.contains("picture is not at x 1, y 99 of that frame"), "{text}");
    let c = mask(&h, &clip).clicks.unwrap()[0].clone();
    assert!((c.x - 36.3).abs() < 1.0 && (c.y - 50.0).abs() < 1.5, "{c:?}");
    // "x 40 to 52, y 30 to 51 of the frame, …": the place it clicked on is in the middle of that.
    let answer = did(&stand, 2, 0);
    let words: Vec<f32> = answer.split([' ', ',', '%', '"']).filter_map(|w| w.parse().ok()).collect();
    let [l, r, t, b, share] = words[..5] else { panic!("{answer}") };
    assert!(((l + r) / 200.0 - at.0).abs() < 0.015 && ((t + b) / 200.0 - at.1).abs() < 0.015, "{answer}: {at:?}");
    assert!((share / 100.0 / at.2 - 1.0).abs() < 0.2, "{answer}: {at:?}");
    // It saw another picture there than the clip shows once it is slipped: it has to look again.
    let again = json!({ "clip": clip.as_str(), "clicks": [{ "x": at.0 * 100.0, "y": at.1 * 100.0, "at": 0.5 }] });
    change(&mut h, &clip, json!({ "in": rate().frames(6), "duration": rate().frames(36) }));
    let e = common::stand::try_call(h.state_mut(), "magic_mask", &again).unwrap_err();
    assert!(e.contains("Look at 0.500 s first"), "{e}");
}

/// The assistant clicks, is told where the outline is, follows, and makes something of it.
#[test]
fn the_assistant_makes_one_by_what_it_sees() {
    let _serial = serial();
    let Some((h, clip)) = opened("subject-chat", true) else { return };
    let mut app = h.into_state();
    let id = clip.as_str();
    let click = |at: f64, x: f64, more: Value| {
        let mut c = json!({ "x": x, "y": 50, "at": at });
        c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        json!({ "clip": id, "clicks": [c] })
    };
    let blur = json!({ "secondaries": [
        { "id": 1, "window": { "shape": "subject", "invert": true, "feather": 5 }, "correction": { "blur": 4 } }] });
    let mut corrected = click(1.0, 5.0, json!({ "leave_out": true }));
    corrected["window"] = 1.into();
    let script = [
        ("look", json!({ "times": [0, 1] })),
        ("magic_mask", click(0.5, 27.0, json!({}))),
        ("magic_mask", json!({ "clip": id })),
        ("magic_mask", click(9.0, 27.0, json!({}))),
        ("magic_mask", click(0.0, 27.0, json!({}))),
        ("magic_mask", json!({ "clip": id, "follow": true })),
        ("magic_mask", json!({ "clip": id, "use": "blur_background" })),
        ("magic_mask", json!({ "clip": id, "use": "blur_background", "follow": true })),
        ("magic_mask", json!({ "clip": id, "use": "blur_background", "follow": true, "window": 1 })),
        ("set_color", json!({ "clips": [id], "changes": blur })),
        ("magic_mask", corrected),
        ("magic_mask", json!({ "clip": id, "text_behind": "HELLO", "window": 1 })),
        ("magic_mask", json!({ "clip": id, "clicks": [{ "x": 27, "y": 50, "at": 0 }], "text_behind": "HELLO" })),
        ("magic_mask", json!({ "clip": id, "clicks": [{ "x": 27, "y": 50, "at": 0 }], "text_behind": id })),
    ];
    let mut says: Vec<Says> = script.into_iter().map(|c| Says::Answer("", vec![c])).collect();
    says.push(Says::Answer("Done.", vec![]));
    let stand = Stand::start(Form::Claude, says);
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    app.prefs.assistant.let_see(true);
    let before = app.doc.editor.undo_depth();
    let mut h = common::gui::harness(app, None, [1600.0, 1500.0]);
    HOLD.store(true, Ordering::SeqCst);
    LOSES.store(40, Ordering::SeqCst);
    h.state_mut().tell_assistant("blur what is behind it", false).unwrap();
    step_until(&mut h, "the following", |a| a.map_progress().is_some_and(|p| p.0 == 10));
    h.state_mut().show_tab(splice_app::app::Tab::Assistant);
    (0..3).for_each(|_| h.step());
    // (What takes minutes is counted, or it would look stuck.)
    h.get_by_label("Working… 10 of 47 frames");
    HOLD.store(false, Ordering::SeqCst);
    until_idle(&mut h);
    let refused = |n: usize, why: &str| {
        let (text, failed) = told(&stand, n, 0);
        assert!(failed && text.contains(why), "{n}: {text}");
    };
    refused(1, "Look at 0.500 s first");
    refused(2, "Say with clicks");
    refused(3, "from 0.00 to 2.00 s");
    let outlined = did(&stand, 4, 0);
    assert!(outlined.contains("x 17 to 3") && outlined.contains("% of it"), "{outlined}");
    assert!(outlined.contains("all but 47 frames"), "{outlined}");
    let whole = did(&stand, 5, 0);
    assert!(whole.contains("all of the clip") && whole.contains("in 8 of these frames, at 1.67 to 1.96 s"), "{whole}");
    assert!(did(&stand, 6, 0).contains("\"window\":1"), "{}", did(&stand, 6, 0));
    for (n, is) in [(5, false), (6, true), (9, true)] {
        assert_eq!(did(&stand, n, 0).contains("That hides nobody"), is, "{n}: {}", did(&stand, n, 0));
    }
    refused(7, "the window of correction 1: give window");
    refused(8, "leave use out");
    did(&stand, 9, 0);
    assert!(did(&stand, 10, 0).contains("\"followed\""), "{}", did(&stand, 10, 0));
    refused(11, "leave out use and window");
    let c = clip_of(&h, &clip);
    assert!(c.effects.as_ref().is_none_or(|e| e.masks.is_none()), "nothing half done is left");
    let s = &splice_model::secondary::list(&c)[0];
    let w = s.window.as_ref().unwrap();
    assert_eq!((w.invert, w.feather, s.correction.as_ref().unwrap().blur), (Some(true), Some(5.0), Some(4.0)));
    assert!(w.map.is_some() && w.clicks.as_ref().unwrap().iter().map(|c| c.keep).eq([true, false]), "{w:?}");
    assert_eq!(MADE.load(Ordering::SeqCst), FRAMES - 1);
    let title = h.state().doc.project().clips.iter().find(|c| c.kind == ClipKind::Title).unwrap().id.clone();
    assert!(did(&stand, 12, 0).contains(&format!("\"title\":\"{title}\"")), "{}", did(&stand, 12, 0));
    refused(13, "is the words of a new title, not an id");
    assert_eq!(steps(&h), before + 1, "one request is one step");
}

/// Exports the sequence; or why that is refused.
fn export(h: &mut App<'_>, dir: &Path) -> Result<(), String> {
    export_as(h, dir, |_| ())
}

fn export_as(h: &mut App<'_>, dir: &Path, set: impl FnOnce(&mut ExportSettings)) -> Result<(), String> {
    let mut s = ExportSettings::new("out", dir);
    let out = dir.join("out.mov");
    let _ = std::fs::remove_file(&out);
    (s.path, s.mixdown) = (out.clone(), splice_app::export::Mixdown::None);
    set(&mut s);
    if let Err(e) = h.state_mut().run(Command::Export(Box::new(s))) {
        assert!(!out.exists(), "refused, and yet written");
        return Err(e);
    }
    step_until(h, "the export", |a| a.queue.unfinished() == 0);
    h.step();
    if let Some(close) = h.query_by_label("Close") {
        close.click();
    }
    settle(h);
    assert!(out.exists());
    Ok(())
}

/// One thing is hidden and followed; a click on another makes that the film's too, so an export has to
/// say that it is not there yet, instead of showing it.
#[test]
fn an_export_asks_when_another_thing_is_to_be_hidden_as_well() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-export", true) else { return };
    let dir = common::scratch("subject-export-out");
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    click_in(&mut h, (0.27, 0.5), Modifiers::NONE);
    follow(&mut h, "Follow through the clip for mask 1");
    run(&mut h, SubjectEdit::Use(clip.clone(), 0, Use::Hide));
    let target = Target::Window(1);
    let window = |h: &App<'_>| target.of(&clip_of(h, &clip)).unwrap().clone();
    let first = window(&h);
    assert_eq!(export(&mut h, &dir), Ok(()));
    // The next one, through the window's own tool.
    run(&mut h, SubjectEdit::Tool(Some((clip.clone(), target))));
    click_in(&mut h, (0.8, 0.2), Modifiers::NONE);
    let both = window(&h);
    assert!(both.map.is_some() && both.map != first.map, "the map of the first clicks is not this one's");
    let refused = export(&mut h, &dir).unwrap_err();
    assert!(refused.contains("walk.mov at 0:00.0"), "{refused}");
    shoot(&mut h, "subject-11-export");
    // Taken back, by its button and by Undo, all of it is there again; and followed, both are.
    run(&mut h, SubjectEdit::TakeBack(clip.clone(), target));
    assert_eq!((window(&h).map, export(&mut h, &dir)), (first.map.clone(), Ok(())));
    press(&mut h, Modifiers::COMMAND, Key::Z);
    settle(&mut h);
    assert_eq!(window(&h).map, both.map);
    assert!(export(&mut h, &dir).is_err());
    press(&mut h, Modifiers::COMMAND, Key::Z);
    settle(&mut h);
    assert_eq!((window(&h).map, export(&mut h, &dir)), (first.map, Ok(())));
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
    settle(&mut h);
    h.get_by_label("Follow through the clip for Background hidden window");
    h.state_mut().run(Command::Subject(SubjectEdit::Follow(clip.clone(), target))).unwrap();
    step_until(&mut h, "both to be followed", |a| a.map_progress().is_none());
    settle(&mut h);
    assert_eq!(export(&mut h, &dir), Ok(()));
}

/// Where a thing was not found is said in the row, with a way there; and where it was to be hidden the
/// export asks once.
#[test]
fn where_it_was_lost_is_said_and_an_export_that_would_show_it_asks() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-lost", true) else { return };
    let dir = common::scratch("subject-lost-out");
    LOSES.store(30, Ordering::SeqCst);
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    click_in(&mut h, (0.27, 0.5), Modifiers::NONE);
    assert!(h.query_by_label("Go where mask 1 lost it").is_none());
    h.get_by_label_contains("To follow it takes less than a minute.");
    follow(&mut h, "Follow through the clip for mask 1");
    h.get_by_label("Not found in 18 frames. If it can be seen there, click on it there.");
    shoot(&mut h, "subject-13-lost");
    h.get_by_label("Go where mask 1 lost it").click();
    settle(&mut h);
    assert_eq!(h.state().doc.editor.time, rate().frames(30));
    // Cut out it is not there, and nothing more is seen than was meant to be.
    assert_eq!(export(&mut h, &dir), Ok(()));
    // Taken away, it would be seen in those frames.
    let mut masks = serde_json::to_value(clip_of(&h, &clip).effects.unwrap().masks).unwrap();
    masks[0]["invert"] = true.into();
    change(&mut h, &clip, json!({ "effects": { "masks": masks } }));
    let asked = export(&mut h, &dir).unwrap_err();
    assert!(asked.contains("walk.mov at") && asked.contains("was not found in 18 frames"), "{asked}");
    assert!(asked.contains("00:01:06 to ") && asked.ends_with("Export it like this?"), "{asked}");
    h.state_mut().open_export_dialog();
    if let Some(splice_app::dialogs::Dialog::Export(s, _)) = &mut h.state_mut().dialog {
        (s.path, s.mixdown) = (dir.join("asked.mov"), splice_app::export::Mixdown::None);
    }
    (0..3).for_each(|_| h.step());
    assert!(h.query_by_label("Export like this").is_none(), "it was not asked yet");
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Export").click();
    (0..3).for_each(|_| h.step());
    shoot(&mut h, "subject-14-export-asks");
    h.get_by_label("Export like this").click();
    step_until(&mut h, "the export", |a| a.queue.unfinished() == 0 && dir.join("asked.mov").exists());
    (0..3).for_each(|_| h.step());
    h.query_by_label("Close").iter().for_each(|c| c.click());
    settle(&mut h);
    // Once is enough for this map; another click makes another one.
    assert_eq!(export(&mut h, &dir), Ok(()));
    let at = Click { time: 0, x: 25.0, y: 52.0, keep: true, ..Default::default() };
    run(&mut h, SubjectEdit::Click(clip.clone(), MASK, vec![at]));
    run(&mut h, SubjectEdit::Follow(clip.clone(), MASK));
    step_until(&mut h, "the thing to be followed", |a| a.map_progress().is_none());
    settle(&mut h);
    assert!(export(&mut h, &dir).unwrap_err().ends_with("Export it like this?"));
    // The assistant cannot answer that for the user.
    let mut app = h.into_state();
    let to = |agreed: bool| json!({ "path": dir.join("tool.mov"), "format": "prores", "lost_agreed": agreed });
    let e = common::stand::try_call(&mut app, "export_video", &to(false)).unwrap_err();
    assert!(e.contains("was not found in 18 frames"), "{e}");
    common::stand::try_call(&mut app, "export_video", &to(true)).unwrap();
}

/// Followed, and not found from frame 30 on.
fn lost_there<'a>(name: &str) -> Option<(App<'a>, ClipId, Value)> {
    let (mut h, clip) = opened(name, true)?;
    LOSES.store(30, Ordering::SeqCst);
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    click_in(&mut h, (0.27, 0.5), Modifiers::NONE);
    follow(&mut h, "Follow through the clip for mask 1");
    run(&mut h, SubjectEdit::Tool(None));
    let mask = serde_json::to_value(mask(&h, &clip)).unwrap();
    Some((h, clip, mask))
}

/// What a magic mask lost and what lost its place are one question: one dialog with one list, and one yes. Each
/// yes keeps its own rule: the mask's is to the frames and kept with the map, the other to what was said since
/// Export was last pressed. Where a map is missing nothing can be agreed to, and both are named. The assistant's
/// question to the user has the same list.
#[test]
fn what_was_lost_and_what_lost_its_place_are_one_question() {
    use splice_app::dialogs::Dialog;
    use splice_engine::subject::LIKE_THIS;
    let _serial = serial();
    let Some((mut h, clip, mask)) = lost_there("subject-both") else { return };
    let dir = common::scratch("subject-both-out");
    let hides = |on: bool| {
        let mut m = mask.clone();
        m["invert"] = on.into();
        json!({ "effects": { "masks": [m] } })
    };
    change(&mut h, &clip, hides(true));
    // Three titles: one whose scene is gone, one whose corners cross, one whose corners stand still.
    let titles = ["The sign", "The screen", "The road"].map(|text| {
        let made = common::stand::call(h.state_mut(), "add_title", json!({ "text": text, "at": 0.0, "length": 2.0 }));
        ClipId::from(made["clips"][0]["id"].as_str().unwrap())
    });
    let placed =
        json!({ "camera": "gone", "position": [0, 0, 5], "rotation": [0, 0, 0], "size": 2, "anchor": [0.5, 0.5] });
    let key = |frame: i64, v: f64| json!({ "time": rate().frames(frame), "value": v });
    let still =
        json!({ "pin.found": [key(0, 1.0), key(12, 0.0), key(24, 1.0)], "pin.x1": [key(0, 0.0), key(24, 5.0)] });
    change(&mut h, &titles[0], json!({ "placed": placed }));
    change(&mut h, &titles[1], json!({ "cornerPin": { "x1": 150, "y1": 150 } }));
    change(&mut h, &titles[2], json!({ "cornerPin": { "x1": 0 }, "keyframes": still }));
    settle(&mut h);
    const LOST: &str = "was not found in 18 frames";
    const LEFT: [&str; 3] = ["the scene this stands in is gone", "corners cross each other", "corners do not go along"];
    let left = |why: &str| LEFT.iter().filter(|l| why.matches(**l).count() == 1).count();
    // (The mask's first, each once, and one question at the end.)
    let both = |why: &str| {
        why.find(LOST).is_some_and(|at| at < why.find(LEFT[0]).unwrap_or(0))
            && left(why) == 3
            && why.ends_with(LIKE_THIS)
            && why.matches(LIKE_THIS).count() == 1
    };

    let mut s = ExportSettings::new("both", &dir);
    (s.path, s.mixdown) = (dir.join("both.mov"), splice_app::export::Mixdown::None);
    h.state_mut().dialog = Some(Dialog::Export(Box::new(s), None));
    (0..3).for_each(|_| h.step());
    let click = |h: &mut App<'_>, label: &str| {
        h.get_by_role_and_label(egui::accesskit::Role::Button, label).click();
        (0..3).for_each(|_| h.step());
    };
    let said = |h: &App<'_>| match &h.state().dialog {
        Some(Dialog::Export(_, Some(why))) => why.clone(),
        _ => String::new(),
    };
    // While another mask's map is missing it is refused, and what is asked when it is there is said with it.
    let mut masks = hides(true);
    masks["effects"]["masks"].as_array_mut().unwrap().push(json!({ "shape": "depth" }));
    change(&mut h, &clip, masks);
    click(&mut h, "Export");
    let why = said(&h);
    assert!(why.contains("press Analyze") && why.contains(LOST) && left(&why) == 3, "{why}");
    assert!(why.matches("When that is there").count() == 1 && !why.contains(LIKE_THIS), "{why}");
    assert!(h.query_by_label("Export like this").is_none(), "a yes would not be enough");
    // (Also where no other mask asks anything.)
    change(&mut h, &clip, json!({ "effects": { "masks": [{ "shape": "depth" }] } }));
    click(&mut h, "Export");
    let why = said(&h);
    assert!(why.contains("press Analyze") && !why.contains(LOST) && left(&why) == 3, "{why}");
    assert!(why.matches("When that is there").count() == 1 && !why.contains(LIKE_THIS), "{why}");
    change(&mut h, &clip, hides(true));
    click(&mut h, "Export");
    assert!(both(&said(&h)), "{}", said(&h));
    // (A line for each, and the question by itself.)
    let why = said(&h);
    assert!(why.lines().count() == 5 && why.lines().all(|l| h.query_by_label(l).is_some()), "{why}");
    shoot(&mut h, "subject-20-one-question");
    // Something else crosses its corners before the yes: that is new, and what the mask lost is agreed to.
    change(&mut h, &titles[0], json!({ "cornerPin": { "x1": 150, "y1": 150 } }));
    click(&mut h, "Export like this");
    let why = said(&h);
    assert!(why.ends_with(LIKE_THIS) && !why.contains(LOST) && why.matches(LEFT[1]).count() == 2, "{why}");
    click(&mut h, "Export like this");
    step_until(&mut h, "the export", |a| a.queue.unfinished() == 0 && a.export.is_none());
    assert!(dir.join("both.mov").exists());
    h.state_mut().dialog = None;
    // The next export asks about what lost its place again; the mask's yes is kept with the map.
    let why = export(&mut h, &dir).unwrap_err();
    assert!(!why.contains(LOST) && why.contains(LEFT[1]) && why.ends_with(LIKE_THIS), "{why}");

    // The assistant: whatever its user has said about changes, they are asked, with the whole list. (As if the
    // map had been made again, before each.)
    change(&mut h, &titles[0], json!({ "placed": placed, "cornerPin": null }));
    let map = h.state_mut().shared_maps().root().join(mask["map"]["id"].as_str().unwrap());
    let unsay = || {
        let all = std::fs::read_dir(&map).unwrap().map(|e| e.unwrap().path());
        let said = all.filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("agreed-"));
        said.map(|p| std::fs::remove_file(p).unwrap()).count()
    };
    let film = json!({ "path": dir.join("chat.mov"), "format": "prores", "lost_agreed": true });
    let retry = json!({ "action": "retry", "lost_agreed": true });
    let says = |call: (&'static str, Value)| [Says::Answer("", vec![call]), Says::Answer("Done.", vec![])];
    let stand = Stand::start(
        Form::Claude,
        [says(("export_video", film)), says(("render_queue", retry))].into_iter().flatten().collect(),
    );
    talk_to(h.state_mut(), &stand, Form::Claude);
    h.state_mut().prefs.assistant.at_once = true;
    for (n, ask) in ["Export it.", "Again."].into_iter().enumerate() {
        assert_eq!(unsay(), 1);
        let asked = common::stand::asks(&mut h, ask);
        assert!(asked.len() == 1 && asked[0].contains(LOST) && left(&asked[0]) == 3, "{asked:?}");
        assert_eq!(asked[0].matches("something in it was lost").count(), 1, "{asked:?}");
        did(&stand, 2 * n, 0);
        step_until(&mut h, "the export", |a| a.queue.unfinished() == 0 && a.export.is_none());
        assert!(dir.join("chat.mov").exists());
        std::fs::remove_file(dir.join("chat.mov")).unwrap();
        h.state_mut().queue.jobs.last_mut().unwrap().state = splice_app::queue::State::Cancelled;
    }
}

/// Whether a mask hides the thing and shows it when it is lost is decided by what is drawn: every way in which
/// the mask, a correction's window and the correction itself can be turned round, with a mosaic, a blur, both
/// and neither, is looked at in a frame where the thing was found and in one where it was lost.
#[test]
fn what_would_be_seen_when_it_is_lost_is_what_is_drawn_then() {
    let _serial = serial();
    let Some((mut h, clip, mask)) = lost_there("subject-turned") else { return };
    let turned = |on: bool| {
        let mut m = mask.clone();
        m["invert"] = on.into();
        m
    };
    let maps = h.state_mut().shared_maps();
    let show = |h: &mut App<'_>, own: Option<bool>, window: Option<bool>, invert: bool, amount: &Value| {
        let own: Vec<Value> = own.into_iter().map(turned).collect();
        let s = json!({ "id": 1, "invert": invert, "window": window.map(turned), "correction": amount });
        change(h, &clip, json!({ "effects": { "masks": own }, "color": { "secondaries": [s] } }));
    };
    show(&mut h, None, None, false, &json!({}));
    let plain = [20, 40].map(|f| picture(&mut h, f));
    let ways = [None, Some(false), Some(true)];
    let amounts = [json!({}), json!({ "mosaic": 12 }), json!({ "blur": 25 }), json!({ "mosaic": 12, "blur": 25 })];
    let (mut seen, mut wrong) = (0, Vec::new());
    for (own, window) in ways.into_iter().flat_map(|o| ways.map(|w| (o, w))) {
        for (invert, amount) in [false, true].into_iter().flat_map(|i| amounts.iter().map(move |a| (i, a))) {
            show(&mut h, own, window, invert, amount);
            let hidden = disc_off(&mut h, &plain);
            // (The edge of the outline changes a little of what is seen as it was.)
            assert!(hidden.iter().all(|d| !(4.0..40.0).contains(d)), "neither hidden nor seen: {hidden:?}");
            let uncovers = hidden[0] > 40.0 && hidden[1] < 4.0;
            let asks = !splice_engine::subject::uncovered(h.state().doc.project(), &maps, (0, 48)).is_empty();
            // (More than it has to: what blurs or takes away anything by the thing's outline is asked about.)
            let can = own == Some(true) || window.is_some() && *amount != amounts[0];
            seen += usize::from(uncovers);
            if (uncovers && !asks) || asks != can {
                wrong.push(format!(
                    "mask {own:?}, window {window:?}, correction {invert} {amount}: {hidden:?}, asks {asks}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    // Six where a correction alone hides it (three amounts, turned round twice or not at all), and where the mask
    // takes it away all that do not cover everything else.
    assert_eq!(seen, 21);
}

/// The program's picture at a frame.
fn picture(h: &mut App<'_>, frame: i64) -> Vec<[u8; 4]> {
    h.state_mut().run(Command::Seek(rate().frames(frame))).unwrap();
    settle(h);
    let (_, _, px) = h.state().program.view.read_display(&h.state().gpu.clone().unwrap()).unwrap();
    px.as_chunks::<4>().0.to_vec()
}

/// How far the disc's own pixels in frames 20 (it is found) and 40 (it is lost) are from `plain`, the clip as
/// it is.
fn disc_off(h: &mut App<'_>, plain: &[Vec<[u8; 4]>; 2]) -> [f32; 2] {
    [0, 1].map(|i| {
        let now = picture(h, [20, 40][i]);
        let disc = plain[i].iter().zip(&now).filter(|(p, _)| p[0] > 40 && f32::from(p[0]) > 1.3 * f32::from(p[2]));
        let off = |(p, q): (&[u8; 4], &[u8; 4])| (0..3).map(|c| u32::from(p[c].abs_diff(q[c]))).sum::<u32>();
        let all: Vec<u32> = disc.map(off).collect();
        assert!(all.len() > 3000);
        all.iter().sum::<u32>() as f32 / all.len() as f32 / 3.0
    })
}

/// What hides it may come with a keyframe, and may lie on another clip: it is hidden where it is found, seen
/// where it is lost, and the export asks.
#[test]
fn what_hides_it_by_a_key_or_from_another_clip_asks_as_well() {
    let _serial = serial();
    let Some((mut h, clip, mask)) = lost_there("subject-keyed") else { return };
    let dir = common::scratch("subject-keyed-out");
    let with = |more: Value| {
        let mut m = mask.clone();
        m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        m
    };
    let set = |h: &mut App<'_>, fields: Value| {
        change(h, &clip, json!({ "effects": {}, "color": {}, "keyframes": {} }));
        change(h, &clip, fields);
    };
    let correction =
        |w: Value, c: Value| json!({ "color": { "secondaries": [{ "id": 1, "window": w, "correction": c }] } });
    let asks = |h: &mut App<'_>, what: &str, plain: &[Vec<[u8; 4]>; 2]| {
        let off = disc_off(h, plain);
        assert!(off[0] > 30.0 && off[1] < 4.0, "{what}: hidden, then seen: {off:?}");
        let e = export(h, &dir).expect_err(what);
        assert!(e.contains("was not found in 18 frames") && e.ends_with("Export it like this?"), "{what}: {e}");
    };
    set(&mut h, json!({}));
    let plain = [20, 40].map(|f| picture(&mut h, f));
    let grown = [
        ("secondary.1.window.opacity", 100.0, correction(with(json!({ "opacity": 0 })), json!({ "mosaic": 12 }))),
        ("secondary.1.mosaic", 12.0, correction(with(json!({})), json!({}))),
        ("secondary.1.blur", 25.0, correction(with(json!({})), json!({}))),
        ("mask.0.opacity", 100.0, json!({ "effects": { "masks": [with(json!({ "invert": true, "opacity": 0 }))] } })),
    ];
    for (key, to, fields) in grown {
        set(&mut h, fields);
        let keys = json!([{ "time": 0.0, "value": 0.0 }, { "time": 0.4, "value": to }]);
        let args = json!({ "clip": clip.to_string(), "value": key, "keys": keys });
        common::stand::try_call(h.state_mut(), "set_keyframes", &args).unwrap();
        settle(&mut h);
        asks(&mut h, key, &plain);
    }
    // A copy above that is pixelated all over and cut out.
    set(&mut h, json!({}));
    let whole = h.state().doc.project().clone();
    let mosaics = [
        json!({ "color": { "secondaries": [{ "id": 1, "correction": { "mosaic": 12 } }] } }),
        json!({ "finish": { "mosaic": { "amount": 12 } } }),
    ];
    for how in mosaics {
        let mut p = whole.to_project();
        let mut v = serde_json::to_value(&**p.clips.get(p.clip_index(&clip).unwrap()).unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("linkGroup");
        let own = json!({ "id": "patch", "track": 2, "effects": { "masks": [mask] } });
        for more in [&own, &how] {
            v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        }
        p.clips.push(Arc::new(serde_json::from_value(v).unwrap()));
        h.state_mut().doc.editor.replace_current(splice_model::ValidProject::check(p).unwrap());
        h.state_mut().program.renderer.redraw();
        settle(&mut h);
        asks(&mut h, &how.to_string(), &plain);
    }
    h.state_mut().doc.editor.replace_current(whole);
    // And what only changes the colour of the thing goes out without a word.
    set(&mut h, correction(with(json!({})), json!({ "saturation": 0, "temperature": 30, "exposure": 0.5 })));
    assert_eq!(export(&mut h, &dir), Ok(()));
}

/// A map from before the present version of what follows says nothing of what was lost: it is not taken for
/// a whole one, and is made again.
#[test]
fn a_map_of_an_earlier_version_is_followed_again() {
    let _serial = serial();
    let Some((mut h, clip, mask)) = lost_there("subject-earlier") else { return };
    let dir = common::scratch("subject-earlier-out");
    let maps = h.state_mut().shared_maps();
    let id = mask["map"]["id"].as_str().unwrap();
    let mut old = maps.about(id).unwrap();
    old.by_version -= 1;
    let mut w = maps.write(&old).unwrap();
    for n in 0..FRAMES {
        let at = |n: usize| rate().frames(n as i64);
        let from = if n == 0 { Time::MIN } else { at(n) };
        let to = if n + 1 == FRAMES { Time::MAX } else { at(n + 1) };
        w.put(n as u64, splice_engine::maps::Span { from, to }, &maps.frame(id, n as u64).unwrap()).unwrap();
    }
    let mut m = mask.clone();
    (m["invert"], m["map"]["id"]) = (true.into(), old.id().into());
    change(&mut h, &clip, json!({ "effects": { "masks": [m] } }));
    h.get_by_label_contains("was worked out by another version of Splice: the monitor shows that one");
    let e = export(&mut h, &dir).unwrap_err();
    assert!(e.contains("another version of Splice: press Follow through the clip"), "{e}");
    follow(&mut h, "Follow through the clip for mask 1");
    assert_eq!(self::mask(&h, &clip).map.unwrap().id, id);
    assert!(export(&mut h, &dir).unwrap_err().contains("was not found in 18 frames"));
}

/// Exports left from last time whose yes is not there any more: their rows ask, and the button there is the
/// answer to what the row says. The assistant's question for such an export names the same.
#[test]
fn a_kept_export_asks_in_its_row_and_its_button_is_a_yes() {
    let _serial = serial();
    let Some((mut h, clip, mask)) = lost_there("subject-kept") else { return };
    let dir = common::scratch("subject-kept-out");
    let mut m = mask.clone();
    m["invert"] = true.into();
    change(&mut h, &clip, json!({ "effects": { "masks": [m] } }));
    // (Each of another sequence, so that what is said of one is not said of the others.)
    let names = ["one", "two", "three"];
    for name in names {
        let mut p = h.state().doc.project().to_project();
        p.name = name.into();
        h.state_mut().doc.editor.replace_current(splice_model::ValidProject::check(p).unwrap());
        export(&mut h, &dir).unwrap_err();
        // (Large enough that it is not over before it is written down.)
        let mut s = ExportSettings { size: Some((1920, 1080)), ..ExportSettings::new("kept", &dir) };
        (s.path, s.mixdown) = (dir.join(name).with_extension("mov"), splice_app::export::Mixdown::None);
        s.lost = true;
        h.state_mut().queue_export(s).unwrap();
    }
    let kept = h.state().config_dir.join("queue");
    step_until(&mut h, "all are written down", |_| std::fs::read_dir(&kept).map_or(0, Iterator::count) >= names.len());
    if let Some(e) = h.state_mut().export.take() {
        e.cancel();
        let _ = e.wait(Duration::from_secs(60));
        std::mem::forget(e);
    }
    let home = h.state().config_dir.parent().unwrap().to_path_buf();
    let (maps, three) = (h.state_mut().shared_maps(), h.state().doc.project().clone());
    drop(h);
    // (As if the analyses had been deleted and this one made again.)
    let folder = maps.root().join(mask["map"]["id"].as_str().unwrap());
    let said = std::fs::read_dir(&folder).unwrap().map(|f| f.unwrap().path());
    let said: Vec<_> = said.filter(|f| f.file_name().unwrap().to_string_lossy().starts_with("agreed-")).collect();
    said.iter().for_each(|f| std::fs::remove_file(f).unwrap());
    let (app, rs) = common::gui::gpu_app_started(&home, false).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 1500.0]);
    step_until(&mut h, "they are read", |a| a.queue.jobs.len() == names.len());
    h.state_mut().show_tab(splice_app::app::Tab::Queue);
    let press = |h: &mut App<'_>, button: &str, n: usize| {
        (0..3).for_each(|_| h.step());
        h.get_all_by_label(button).nth(n).unwrap().click();
        (0..3).for_each(|_| h.step());
        step_until(h, "it is tried", |a| a.queue.unfinished() == 0 && a.export.is_none());
        (0..3).for_each(|_| h.step());
    };
    names.iter().for_each(|_| press(&mut h, "Start", 0));
    let made = || names.map(|n| dir.join(n).with_extension("mov").exists());
    const YES: &str = "Export like this";
    assert_eq!((h.get_all_by_label(YES).count(), made()), (3, [false; 3]));
    assert!(h.get_all_by_label_contains("was not found in 18 frames").count() >= 3);
    press(&mut h, YES, 0);
    assert_eq!(made(), [true, false, false], "it is what the row says");

    // Less is left to ask than the third's row says: it says that now, and the next yes is to that.
    let u = splice_engine::subject::uncovered(&three, &maps, (0, 48));
    maps.agree(&u[0].map, &u[0].place, &u[0].what[..1]).unwrap();
    press(&mut h, YES, 1);
    assert_eq!(made(), [true, false, false]);
    h.get_by_label_contains("was not found in 17 frames");
    press(&mut h, YES, 1);
    assert_eq!(made(), [true, false, true]);

    // The assistant may change what it likes, and asks all the same.
    let call = json!({ "action": "retry", "export": h.state().queue.jobs[1].id, "lost_agreed": true });
    let stand = Stand::start(
        Form::Claude,
        vec![Says::Answer("", vec![("render_queue", call)]), Says::Answer("It is made.", vec![])],
    );
    talk_to(h.state_mut(), &stand, Form::Claude);
    h.state_mut().prefs.assistant.at_once = true;
    let asked = common::stand::asks(&mut h, "Make the second one again.");
    assert_eq!(asked.len(), 1, "{asked:?}");
    let named = ["two.mov", "walk.mov at 0:00.0", "was not found in 18 frames", "00:01:06 to "];
    assert!(named.iter().all(|n| asked[0].contains(n)), "{asked:?}");
    did(&stand, 0, 0);
    step_until(&mut h, "the export", |a| a.queue.unfinished() == 0 && a.export.is_none());
    assert_eq!(made(), [true; 3]);
}

/// "Hide background", and then the correction's own Invert: that hides the thing, and where it is lost the
/// export asks. The user's yes is to the frames that were named, there: a longer range, another sequence and
/// another clip ask again, and say what is new.
#[test]
fn a_yes_is_to_the_frames_that_were_named() {
    let _serial = serial();
    let Some((mut h, clip, _)) = lost_there("subject-agreed") else { return };
    let dir = common::scratch("subject-agreed-out");
    run(&mut h, SubjectEdit::Use(clip.clone(), 0, Use::Hide));
    let mut color = serde_json::to_value(clip_of(&h, &clip).color).unwrap();
    color["secondaries"][0]["invert"] = true.into();
    change(&mut h, &clip, json!({ "color": color.clone() }));
    let agreed = |s: &mut ExportSettings| s.lost = true;
    let e = export_as(&mut h, &dir, agreed).unwrap_err();
    assert!(e.contains("not found in 18 frames") && e.ends_with("Export it like this?"), "nobody was asked: {e}");
    // A marked part with one of them.
    h.state_mut().focus = splice_app::app::Focus::Program;
    for (frame, mark) in [(10, Action::MarkIn), (30, Action::MarkOut)] {
        h.state_mut().run(Command::Seek(rate().frames(frame))).unwrap();
        h.state_mut().run(Command::Action(mark)).unwrap();
    }
    let part = |lost: bool| move |s: &mut ExportSettings| (s.span, s.lost) = (Span::InOut, lost);
    // (What was said of the whole was not agreed to.)
    let one = export_as(&mut h, &dir, part(false)).unwrap_err();
    assert!(one.contains("not found in one frame (") && one.contains("00:01:06)"), "{one}");
    assert_eq!(export_as(&mut h, &dir, part(true)), Ok(()));
    assert_eq!(export_as(&mut h, &dir, part(false)), Ok(()), "that is agreed to");
    let rest = export(&mut h, &dir).unwrap_err();
    assert!(rest.contains("not found in 17 frames (") && rest.contains("00:01:07 to "), "{rest}");
    assert_eq!(export_as(&mut h, &dir, agreed), Ok(()));
    assert_eq!(export(&mut h, &dir), Ok(()));
    // Nor is it to what the clip becomes: turned round, it is something else that would be seen.
    let mut other = color.clone();
    other["secondaries"][0]["invert"] = false.into();
    change(&mut h, &clip, json!({ "color": other }));
    let e = export(&mut h, &dir).unwrap_err();
    assert!(e.contains("not found in 18 frames") && e.ends_with("Export it like this?"), "{e}");
    change(&mut h, &clip, json!({ "color": color }));
    assert_eq!(export(&mut h, &dir), Ok(()), "that was agreed to");
    // The same clip in another sequence, and the clip once more in this one.
    let whole = h.state().doc.project().clone();
    let mut p = whole.to_project();
    p.name = "Another".into();
    h.state_mut().doc.editor.replace_current(splice_model::ValidProject::check(p).unwrap());
    // (A yes to all of it, of which one frame was named: that is not to the others.)
    let one = export_as(&mut h, &dir, part(false)).unwrap_err();
    assert!(one.contains("not found in one frame ("), "{one}");
    let e = export_as(&mut h, &dir, agreed).unwrap_err();
    assert!(e.contains("not found in 18 frames"), "{e}");
    h.state_mut().doc.editor.replace_current(whole);
    h.state_mut().run(Command::Seek(rate().frames(60))).unwrap();
    h.state_mut().run(Command::Clip(ClipEdit::Copy(vec![clip.clone()]))).unwrap();
    h.state_mut().run(Command::Clip(ClipEdit::Paste(PasteMode::Overwrite))).unwrap();
    settle(&mut h);
    let e = export(&mut h, &dir).unwrap_err();
    assert!(e.matches("was not found").count() == 1 && e.contains("walk.mov at 0:02.5"), "only the new one: {e}");
}

/// The button in a row of the render queue is a yes to what the row says, and not to what was said elsewhere.
#[test]
fn a_row_s_button_agrees_to_what_the_row_says() {
    let _serial = serial();
    let Some((mut h, clip, mask)) = lost_there("subject-row") else { return };
    let dir = common::scratch("subject-row-out");
    let mut m = mask.clone();
    m["invert"] = true.into();
    change(&mut h, &clip, json!({ "effects": { "masks": [m] } }));
    let (maps, p) = (h.state_mut().shared_maps(), h.state().doc.project().clone());
    let folder = maps.root().join(mask["map"]["id"].as_str().unwrap());
    let unsay = || {
        let all = std::fs::read_dir(&folder).unwrap().map(|f| f.unwrap().path());
        let said = all.filter(|f| f.file_name().unwrap().to_string_lossy().starts_with("agreed-"));
        said.for_each(|f| std::fs::remove_file(f).unwrap());
    };
    let left = || splice_engine::subject::uncovered(&p, &maps, (0, 48));
    export(&mut h, &dir).unwrap_err();
    let mut s = ExportSettings::new("row", &dir);
    (s.path, s.mixdown, s.lost) = (dir.join("row.mov"), splice_app::export::Mixdown::None, true);
    h.state_mut().queue_export(s).unwrap();
    // (Taken back before it starts, but for one frame.)
    unsay();
    maps.agree(&left()[0].map, &left()[0].place, &left()[0].what[..1]).unwrap();
    step_until(&mut h, "it is tried", |a| a.queue.unfinished() == 0 && a.export.is_none());
    // That one is taken back as well, and an export of another name tells the user of all of them.
    unsay();
    assert!(export(&mut h, &dir).unwrap_err().contains("not found in 18 frames"));
    h.state_mut().dialog = None;
    h.state_mut().show_tab(splice_app::app::Tab::Queue);
    let press = |h: &mut App<'_>| {
        (0..4).for_each(|_| h.step());
        h.get_by_label("Export like this").click();
        (0..3).for_each(|_| h.step());
        step_until(h, "it is tried", |a| a.queue.unfinished() == 0 && a.export.is_none());
        (0..3).for_each(|_| h.step());
    };
    h.step();
    let says = |h: &App<'_>, n: u32| h.get_all_by_label_contains(&format!("was not found in {n} frames")).count() > 0;
    assert!(says(&h, 17));
    press(&mut h);
    assert_eq!((dir.join("row.mov").exists(), left()[0].frames), (false, 18), "it said 17");
    assert!(says(&h, 18));
    press(&mut h);
    assert_eq!((dir.join("row.mov").exists(), left().len()), (true, 0));
}

/// A nested sequence that is an angle of a multicam clip is looked into as any other: for what is hidden in it,
/// and for the maps that it needs.
#[test]
fn an_angle_that_is_a_nested_sequence_asks_as_well() {
    let _serial = serial();
    let Some((mut h, clip, mask)) = lost_there("subject-angle") else { return };
    let dir = common::scratch("subject-angle-out");
    let hides = json!([{ "id": 1, "window": mask, "correction": { "mosaic": 12 } }]);
    change(&mut h, &clip, json!({ "effects": {}, "color": { "secondaries": hides } }));
    let film = clip_of(&h, &clip).media_id.unwrap();
    h.state_mut().selection = [clip.clone()].into();
    h.state_mut().run(Command::Nest("Hidden".into())).unwrap();
    settle(&mut h);
    let nest = h.state().doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    // (The nested sequence is the first, whose item is what the multicam clip's is made from.)
    let (by, sound) = (splice_app::multicam::SyncBy::InPoints, splice_model::schema::AudioMode::Camera1);
    let cam = h.state_mut().create_multicam(&[nest, film], by, sound, None).unwrap();
    let item = h.state().doc.project().media_by_id(&cam).unwrap().clone();
    assert_eq!((item.nested_project.is_some(), item.nested_sequence.clone()), (false, None));
    let shows = |h: &mut App<'_>, angle: u8| {
        let mut p = h.state().doc.project().to_project();
        let at = p.clips.iter().position(|c| c.kind == splice_model::schema::ClipKind::Video).unwrap();
        let mut c = (*p.clips[at]).clone();
        (c.media_id, c.multicam_angle) = (Some(cam.clone()), Some(angle));
        p.clips.set(at, Arc::new(c));
        h.state_mut().doc.editor.replace_current(splice_model::ValidProject::check(p).unwrap());
        settle(h);
    };
    shows(&mut h, 1);
    assert_eq!(export(&mut h, &dir), Ok(()), "that is the film");
    shows(&mut h, 0);
    let e = export(&mut h, &dir).unwrap_err();
    assert!(e.contains("was not found in 18 frames") && e.ends_with("Export it like this?"), "{e}");
    h.state_mut().shared_maps().delete(mask["map"]["id"].as_str().unwrap()).unwrap();
    let e = export(&mut h, &dir).unwrap_err();
    assert!(e.contains("press Follow through the clip"), "{e}");
}

/// The assistant's question to the user names the clip and the frames that would be seen, whatever the user
/// said about changes, and a yes is to that. What was never asked is not agreed to for them.
#[test]
fn the_assistant_s_question_names_what_would_be_seen() {
    let _serial = serial();
    let Some((mut h, clip, mask)) = lost_there("subject-agreed-chat") else { return };
    let dir = common::scratch("subject-agreed-chat-out");
    let mut out = mask.clone();
    out["invert"] = true.into();
    change(&mut h, &clip, json!({ "effects": { "masks": [out] } }));
    // Another program has no question of Splice's: the first call is refused with it.
    let to = |name: &str| json!({ "path": dir.join(name), "format": "prores", "lost_agreed": true });
    let e = common::stand::try_call(h.state_mut(), "export_video", &to("mcp.mov")).unwrap_err();
    assert!(e.contains("was not found in 18 frames") && h.state().queue.jobs.is_empty(), "{e}");
    let stand = Stand::start(
        Form::Claude,
        vec![
            Says::Answer("", vec![("export_video", to("chat.mov"))]),
            Says::Answer("It is made.", vec![]),
            Says::Answer("", vec![("export_video", to("again.mov"))]),
            Says::Answer("That too.", vec![]),
        ],
    );
    talk_to(h.state_mut(), &stand, Form::Claude);
    h.state_mut().prefs.assistant.at_once = true;
    let asked = common::stand::asks(&mut h, "Export it.");
    assert_eq!(asked.len(), 1, "{asked:?}");
    let named = ["chat.mov", "walk.mov at 0:00.0", "was not found in 18 frames", "00:01:06 to ", "may be seen there"];
    assert!(named.iter().all(|n| asked[0].contains(n)), "{asked:?}");
    did(&stand, 0, 0);
    step_until(&mut h, "the export", |a| a.queue.unfinished() == 0);
    assert!(dir.join("chat.mov").exists());
    // Agreed to, there is nothing to name any more.
    let asked = common::stand::asks(&mut h, "Once more.");
    assert!(asked.iter().all(|a| !a.contains("not found")), "{asked:?}");
    step_until(&mut h, "the export", |a| a.queue.unfinished() == 0);
}

/// A title behind a thing is deleted, and nothing else with it; that the copy is left is said.
#[test]
fn who_deletes_the_title_keeps_the_shot() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-untitled", true) else { return };
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    click_in(&mut h, (0.27, 0.5), Modifiers::NONE);
    let clips = h.state().doc.project().clips.len();
    run(&mut h, SubjectEdit::TextBehind(clip.clone(), "HELLO".into()));
    // (It is what is selected then.)
    press(&mut h, Modifiers::NONE, Key::Delete);
    settle(&mut h);
    let p = h.state().doc.project().clone();
    assert!(p.clip(&clip).is_some() && p.clips.len() == clips + 1, "the shot and its copy are there");
    assert!(!p.clips.iter().any(|c| c.kind == ClipKind::Title));
    let said = h.state().status.as_ref().unwrap().text.clone();
    assert!(
        said.contains("The title is gone") && said.contains("walk.mov") && said.contains("Linked selection"),
        "{said}"
    );
    shoot(&mut h, "subject-15-untitled");
    // Cut instead of deleted.
    press(&mut h, Modifiers::COMMAND, Key::Z);
    settle(&mut h);
    let title = h.state().doc.project().clips.iter().find(|c| c.kind == ClipKind::Title).unwrap().id.clone();
    h.state_mut().run(Command::Select(vec![title], SelectMode::Replace)).unwrap();
    h.state_mut().run(Command::Action(Action::Cut)).unwrap();
    settle(&mut h);
    assert!(!h.state().doc.project().clips.iter().any(|c| c.kind == ClipKind::Title));
    assert_eq!(h.state().status.as_ref().unwrap().text, said);
    // The shot takes its copy along.
    h.state_mut().run(Command::Delete { ids: vec![clip.clone()], ripple: false }).unwrap();
    assert!(!h.state().doc.project().clips.iter().any(|c| c.kind == ClipKind::Video));
}

/// The nets and the film are let go of when nobody has clicked for a while, and with the project.
#[test]
fn the_nets_are_not_kept_for_ever() {
    let _serial = serial();
    let Some((mut h, clip)) = opened("subject-rest", true) else { return };
    run(&mut h, SubjectEdit::Mask(clip.clone()));
    click_in(&mut h, (0.27, 0.5), Modifiers::NONE);
    assert!(h.state().subject.holds());
    h.state_mut().subject.keeps = Duration::ZERO;
    settle(&mut h);
    assert!(!h.state().subject.holds());
    h.state_mut().subject.keeps = Duration::from_secs(300);
    click_in(&mut h, (0.28, 0.5), Modifiers::NONE);
    assert!(h.state().subject.holds() && mask(&h, &clip).clicks.unwrap().len() == 2);
    // (A model that is open cannot be deleted everywhere. Here it is not there to be deleted.)
    let _ = h.state_mut().run(Command::Models(splice_app::models_ui::Do::Remove(splice_app::subject::PACK)));
    assert!(!h.state().subject.holds());
    click_in(&mut h, (0.29, 0.5), Modifiers::NONE);
    assert!(h.state().subject.holds());
    h.state_mut().run(Command::NewProject { name: "Next".into(), width: 640, height: 360, rate: rate() }).unwrap();
    assert!(!h.state().subject.holds());
}

/// The assistant changes a clip's masks: a magic mask keeps its own clicks, never another's.
#[test]
fn a_list_of_masks_never_mixes_up_whose_clicks_are_whose() {
    let _serial = serial();
    let Some((h, clip)) = opened("subject-lists", true) else { return };
    let mut app = h.into_state();
    let magic = |x: f64| {
        json!({ "shape": "subject", "clicks": [{ "time": 0, "x": x, "y": 50, "keep": true, "object": 0 }],
            "map": { "id": format!("{:032x}", x as u32), "source": [0.0, 2.0] } })
    };
    let mut c = (**app.doc.project().clip(&clip).unwrap()).clone();
    let masks = json!([{ "shape": "ellipse" }, magic(20.0), magic(70.0)]);
    c.effects = Some(serde_json::from_value(json!({ "masks": masks })).unwrap());
    let fx = splice_app::effects::ClipFx::of(&c);
    app.run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
    let mut set = |masks: Value| {
        let args = json!({ "clips": [clip.as_str()], "changes": { "effects": { "masks": masks } } });
        common::stand::try_call(&mut app, "set_effects", &args).map(|_| {
            let c = app.doc.project().clip(&clip).unwrap().clone();
            let masks = c.effects.as_ref().and_then(|e| e.masks.clone()).unwrap_or_default();
            masks.iter().map(|m| m.clicks.as_ref().map_or(0.0, |c| c[0].x)).collect::<Vec<_>>()
        })
    };
    let one = || json!({ "shape": "subject", "feather": 5 });
    assert_eq!(set(json!([one(), one()])), Ok(vec![20.0, 70.0]), "without the one that stood before them");
    assert!(set(json!([one()])).unwrap_err().contains("2 magic masks"), "which of them?");
    assert!(set(json!([one(), one(), one()])).is_err());
    assert_eq!(set(json!([one(), { "shape": "rectangle" }, one()])), Ok(vec![20.0, 0.0, 70.0]));
    assert_eq!(set(json!([])), Ok(vec![]));
    assert!(set(json!([one()])).unwrap_err().contains("magic_mask makes one"));
    let window = json!({ "secondaries": [{ "id": 3, "window": { "shape": "subject" }, "correction": { "blur": 4 } }] });
    let args = json!({ "clips": [clip.as_str()], "changes": window });
    let e = common::stand::try_call(&mut app, "set_color", &args).unwrap_err();
    assert!(e.contains("magic_mask makes one"), "{e}");
}
