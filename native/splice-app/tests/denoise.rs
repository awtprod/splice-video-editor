//! Noise reduction through scripted interface sessions on the software GPU: switched on and measured
//! in one undo step, its strengths and frames, what it takes out on the monitor, and the exported
//! file.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};
use splice_app::app::{Focus, SpliceApp, Tab};
use splice_app::clipboard::ClipEdit;
use splice_app::commands::{Command, SelectMode};
use splice_app::document::Document;
use splice_app::effects::ClipFx;
use splice_app::export::{ExportSettings, Mixdown, Span};
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_app::queue::State;
use splice_model::denoise::Denoise;
use splice_model::edit::attributes::Attributes;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::ClipKind;
use splice_model::{ClipId, FrameRate, Time, ValidProject};
use splice_testmedia as tm;

type App<'a> = Harness<'a, SpliceApp>;

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn rate() -> FrameRate {
    FrameRate::new(24, 1).unwrap()
}

/// Soft shades with noise, new on every frame.
fn noisy(dir: &Path, name: &str, strength: u32) -> PathBuf {
    let path = dir.join(name);
    let shades =
        "nullsrc=s=640x360:r=24:d=2,format=yuv444p,geq=lum='90+50*sin(X/90)*cos(Y/70)':cb='118+10*sin(Y/80)':cr=136";
    let picture = format!("{shades},noise=alls={strength}:allf=t,format=yuv420p");
    let mut args = vec!["-f", "lavfi", "-i", &picture, "-c:v", "libx264", "-qp", "8", "-pix_fmt", "yuv420p"];
    args.extend(["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]);
    args.push(path.to_str().unwrap());
    tm::ffmpeg(&args);
    path
}

/// The film once on V1, selected, with the effect controls' group open.
fn opened<'a>(name: &str) -> Option<(App<'a>, ClipId, PathBuf)> {
    let dir = common::scratch(name);
    let media = noisy(&dir, "night.mov", 16);
    let (mut app, rs) = gpu_app(&dir)?;
    app.run(Command::NewProject { name: "Night".into(), width: 640, height: 360, rate: rate() }).unwrap();
    app.run(Command::Import(vec![media.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &media);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Seek(rate().frames(10))).unwrap();
    let clip = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).map(|c| c.id.clone()).unwrap();
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Effects);
    let mut h = harness(app, Some(rs), [1600.0, 1400.0]);
    settle(&mut h);
    h.get_all_by_label_contains("Speed ramp").next().unwrap().click();
    settle(&mut h);
    click(&mut h, "Noise reduction");
    Some((h, clip, dir))
}

/// Waits until the paused monitor shows the playhead's frame of the current project.
fn settle(h: &mut App<'_>) {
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

#[track_caller]
fn click(h: &mut App<'_>, label: &str) {
    h.get_by_label(label).scroll_to_me();
    settle(h);
    h.get_by_label(label).click();
    settle(h);
}

/// Types into the number on the row called `label`.
#[track_caller]
fn enter(h: &mut App<'_>, label: &str, text: &str) {
    h.get_by_label(label).scroll_to_me();
    settle(h);
    let row = h.get_by_label(label).rect();
    let beside =
        |n: &egui_kittest::Node<'_>| (n.rect().center().y - row.center().y).abs() < 6.0 && n.rect().min.x > row.min.x;
    let number = h.get_all_by_role(Role::SpinButton).find(beside);
    number.unwrap_or_else(|| panic!("no number beside {label}")).focus();
    h.step();
    h.step();
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, text);
    press(h, Modifiers::NONE, Key::Enter);
    settle(h);
}

fn denoise(h: &App<'_>, id: &ClipId) -> Option<Denoise> {
    h.state().doc.project().clip(id).unwrap().denoise.clone()
}

fn depth(h: &App<'_>) -> usize {
    h.state().doc.editor.undo_depth()
}

fn undo(h: &mut App<'_>) {
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    settle(h);
}

/// Waits for the measurement of `id` and for the picture with it.
fn measured(h: &mut App<'_>, id: &ClipId) {
    step_until(h, "the noise to be measured", |a| !a.measuring_noise(id));
    settle(h);
}

type Picture = (u32, u32, Vec<u8>);

fn monitor(h: &App<'_>) -> Picture {
    h.state().program.view.read_display(&h.state().gpu.clone().unwrap()).unwrap()
}

/// The noise of a picture: how far a green code is from the mean of those beside it.
fn noise((w, h, px): &Picture) -> f64 {
    let stride = px.len() / (w * h) as usize;
    let at = |x: u32, y: u32| f64::from(px[(y * w + x) as usize * stride + 1]);
    let (mut sum, mut n) = (0.0, 0.0);
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            sum += (at(x, y) - (at(x - 1, y) + at(x + 1, y) + at(x, y - 1) + at(x, y + 1)) / 4.0).powi(2);
            n += 1.0;
        }
    }
    f64::sqrt(sum / n)
}

/// The frame at the playhead, exported and decoded.
fn exported(h: &mut App<'_>, dir: &Path, name: &str) -> Picture {
    h.state_mut().focus = Focus::Program;
    h.state_mut().run(Command::Action(Action::MarkIn)).unwrap();
    h.state_mut().run(Command::Action(Action::MarkOut)).unwrap();
    let out = dir.join(format!("{name}.mov"));
    let mut s = ExportSettings::new(name, dir);
    s.path = out.clone();
    s.span = Span::InOut;
    s.mixdown = Mixdown::None;
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(h, "the export", |a| a.queue.unfinished() == 0);
    if let Some(State::Failed(why, _)) = h.state().queue.jobs.last().map(|j| &j.state) {
        panic!("the export of {name} failed: {why}");
    }
    h.step();
    if let Some(close) = h.query_by_label("Close") {
        close.click();
    }
    settle(h);
    let filter = "scale=in_color_matrix=bt709:in_range=tv:out_range=pc:flags=accurate_rnd+full_chroma_int,format=rgb24";
    let args = ["-v", "error", "-i", out.to_str().unwrap(), "-frames:v", "1", "-vf", filter, "-f", "rawvideo", "-"];
    (640, 360, tm::ffmpeg_output(&args))
}

#[test]
fn it_is_switched_on_measured_set_and_exported() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("denoise-panel") else { return };
    let plain = monitor(&h);
    let (before, file_before) = (noise(&plain), noise(&exported(&mut h, &dir, "before")));
    assert!(before > 5.0, "{before}");
    let steps = depth(&h);
    click(&mut h, "Reduce noise");
    measured(&mut h, &clip);
    let found = denoise(&h, &clip).unwrap().noise.expect("the clip's own noise");
    assert!((1.0..5.0).contains(&found.luma) && found.width == Some(640.0), "{found:?}");
    assert_eq!(depth(&h), steps + 1, "one step");
    shoot(&mut h, "denoise-01-on");
    let clean = monitor(&h);
    assert!(noise(&clean) < 0.3 * before, "{before} {}", noise(&clean));
    let file = noise(&exported(&mut h, &dir, "after"));
    assert!(file < 0.3 * file_before, "exported: {file_before} {file}");
    undo(&mut h);
    assert!(denoise(&h, &clip).is_none() && monitor(&h) == plain, "as it was");
    h.state_mut().run(Command::Action(Action::Redo)).unwrap();
    settle(&mut h);
    assert!(denoise(&h, &clip).unwrap().noise == Some(found.clone()) && monitor(&h) == clean);
    // Less of it, by the number; each a step.
    let steps = depth(&h);
    enter(&mut h, "Brightness", "30");
    enter(&mut h, "Colours", "50");
    assert_eq!((denoise(&h, &clip).unwrap().amounts(), depth(&h)), ([0.3, 0.5], steps + 2));
    let less = noise(&monitor(&h));
    assert!(less > 1.5 * noise(&clean) && less < 0.95 * before, "{less}");
    enter(&mut h, "Brightness", "100");
    enter(&mut h, "Colours", "100");
    // Within the frame, with one and with two frames on each side.
    let mut left = Vec::new();
    for (label, n) in [("Off", 0), ("±2 frames", 2), ("±1 frame", 1)] {
        click(&mut h, label);
        assert_eq!(denoise(&h, &clip).unwrap().each_side(), n);
        left.push(monitor(&h));
    }
    assert!(left[2] == clean && noise(&left[1]) < noise(&left[0]) && left[0] != left[1]);
    // What is taken out: on grey, on the monitor alone.
    click(&mut h, "View what is taken out (monitor only)");
    shoot(&mut h, "denoise-02-removed");
    let removed = monitor(&h);
    let middle = removed.2.as_chunks::<4>().0.iter().map(|p| f64::from(p[1])).sum::<f64>() / f64::from(640 * 360);
    assert!(noise(&removed) > 2.0 * before && removed != clean, "{} {middle}", noise(&removed));
    assert!(noise(&exported(&mut h, &dir, "viewed")) < 0.3 * file_before, "the export has the picture");
    click(&mut h, "View what is taken out (monitor only)");
    assert!(monitor(&h) == clean);
    // Off and on again keep what was measured and set.
    click(&mut h, "Reduce noise");
    assert!(monitor(&h) == plain && denoise(&h, &clip).unwrap().noise == Some(found.clone()));
    click(&mut h, "Reduce noise");
    assert!(!h.state().measuring_noise(&clip) && monitor(&h) == clean);
    click(&mut h, "Reset noise reduction");
    assert!(denoise(&h, &clip).is_none() && monitor(&h) == plain);
}

/// The measurement comes while something else happens.
#[test]
fn a_measurement_never_undoes_or_revives_anything() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("denoise-meanwhile") else { return };
    // Another edit first: what is found joins the step that switched it on, and the edit stays.
    let steps = depth(&h);
    let app = h.state_mut();
    app.run(Command::SwitchDenoise(clip.clone(), true)).unwrap();
    assert!(app.measuring_noise(&clip) && app.doc.project().clip(&clip).unwrap().denoise == Some(Denoise::default()));
    app.run(Command::Action(Action::AddMarker)).unwrap();
    let markers = app.doc.project().markers.iter().flatten().count();
    measured(&mut h, &clip);
    let own = denoise(&h, &clip).unwrap().noise.expect("measured");
    assert_eq!((depth(&h), h.state().doc.project().markers.iter().flatten().count()), (steps + 2, markers));
    undo(&mut h);
    assert!(
        h.state().doc.project().markers.iter().flatten().count() < markers
            && denoise(&h, &clip).unwrap().noise == Some(own.clone())
    );
    undo(&mut h);
    assert!(denoise(&h, &clip).is_none());
    // Undone meanwhile: it stays undone, and is measured when it is done again.
    let app = h.state_mut();
    app.run(Command::SwitchDenoise(clip.clone(), true)).unwrap();
    h.step();
    undo(&mut h);
    assert!(!h.state().measuring_noise(&clip) && denoise(&h, &clip).is_none());
    h.state_mut().run(Command::Action(Action::Redo)).unwrap();
    measured(&mut h, &clip);
    assert!(denoise(&h, &clip).unwrap().noise == Some(own) && depth(&h) == steps + 1);
    undo(&mut h);
    // Switched off meanwhile: nothing is measured on.
    let app = h.state_mut();
    app.run(Command::SwitchDenoise(clip.clone(), true)).unwrap();
    app.run(Command::SwitchDenoise(clip.clone(), false)).unwrap();
    assert!(!app.measuring_noise(&clip));
    settle(&mut h);
    let d = denoise(&h, &clip).unwrap();
    assert!(!d.is_on() && d.noise.is_none());
}

/// A second file after the clip on V1; both clips, and the second file.
fn beside(h: &mut App<'_>, dir: &Path, name: &str, strength: u32) -> (ClipId, PathBuf) {
    let media = noisy(dir, name, strength);
    let app = h.state_mut();
    app.run(Command::Import(vec![media.clone()])).unwrap();
    common::wait_probes(app);
    let id = common::media_id(app, &media);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let clips = app.doc.project().clips.iter().filter(|c| c.kind == ClipKind::Video);
    let last = clips.max_by_key(|c| c.start).unwrap().id.clone();
    app.run(Command::Seek(rate().frames(10))).unwrap();
    settle(h);
    (last, media)
}

fn luma(h: &App<'_>, id: &ClipId) -> Option<f64> {
    denoise(h, id)?.noise.map(|n| n.luma)
}

/// Waits until nothing in the open sequence is being measured.
fn all_measured(h: &mut App<'_>) {
    let none = |a: &SpliceApp| !a.doc.project().clips.iter().any(|c| a.measuring_noise(&c.id));
    step_until(h, "all to be measured", none);
    settle(h);
}

/// Several clips are measured one after the other, each by its own file; the pieces of one that is cut
/// meanwhile get what it was measured for, and one that is switched off leaves the others alone.
#[test]
fn every_clip_that_waits_is_measured() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("denoise-queue") else { return };
    let (quiet, _) = beside(&mut h, &dir, "quiet.mov", 4);
    let (third, _) = beside(&mut h, &dir, "third.mov", 10);
    let steps = depth(&h);
    for id in [&clip, &quiet, &third] {
        h.state_mut().run(Command::SwitchDenoise(id.clone(), true)).unwrap();
        h.step();
    }
    assert!([&clip, &quiet, &third].iter().all(|id| luma(&h, id).is_some() || h.state().measuring_noise(id)));
    h.state_mut().run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    h.state_mut().run(Command::Action(Action::AddEdit)).unwrap();
    h.state_mut().run(Command::SwitchDenoise(third.clone(), false)).unwrap();
    all_measured(&mut h);
    let of = |media: &str| {
        let p = h.state().doc.project().clone();
        let mut own: Vec<_> = p.clips.iter().filter(|c| c.kind == ClipKind::Video).cloned().collect();
        own.retain(|c| p.media_of(c).unwrap().name == media);
        own.iter().map(|c| c.denoise.as_ref().unwrap().noise.as_ref().map(|n| n.luma)).collect::<Vec<_>>()
    };
    let (night, soft) = (of("night.mov"), of("quiet.mov"));
    assert!(night.len() == 2 && night[0] == night[1], "both pieces: {night:?}");
    let (loud, soft) = (night[0].expect("measured"), soft[0].expect("measured"));
    assert!(loud > 2.0 * soft && soft > 0.1, "each its own: {loud} {soft}");
    assert!(of("third.mov") == [None], "it was switched off");
    assert_eq!(depth(&h), steps + 5, "what was found makes no steps");
}

/// A slider held while the measurement ends changes itself alone.
#[test]
fn a_held_slider_keeps_what_was_measured() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("denoise-held") else { return };
    h.get_by_label("Reduce noise").click();
    h.step();
    h.step();
    assert!(h.state().measuring_noise(&clip));
    let row = h.get_by_label("Brightness").rect();
    let below = |n: &egui_kittest::Node<'_>| n.rect().center().y - row.center().y;
    let slider =
        h.get_all_by_role(Role::Slider).filter(|n| below(n) > -6.0).min_by(|a, b| below(a).total_cmp(&below(b)));
    let slider = slider.unwrap().rect();
    let (at, to) = (slider.center(), slider.center() + egui::vec2(slider.width() * -0.25, 0.0));
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    h.event(egui::Event::PointerMoved(at));
    h.event(button(at, true));
    h.step();
    h.event(egui::Event::PointerMoved(at + egui::vec2(-3.0, 0.0)));
    h.step();
    assert!(h.state().effects.preview.is_some(), "the slider is held");
    step_until(&mut h, "the noise to be measured", |a| !a.measuring_noise(&clip));
    let own = denoise(&h, &clip).unwrap().noise.expect("measured while the slider was held");
    h.event(egui::Event::PointerMoved(to));
    h.step();
    h.event(button(to, false));
    h.step();
    settle(&mut h);
    let d = denoise(&h, &clip).unwrap();
    assert!(d.noise == Some(own) && d.amounts()[0] < 0.9 && d.color.is_none(), "{d:?}");
}

/// A measurement never lands on another file, or in a project opened meanwhile; the view of what is taken out
/// ends with the project too.
#[test]
fn a_measurement_is_for_its_own_file() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("denoise-elsewhere") else { return };
    let quiet = noisy(&dir, "quiet.mov", 4);
    let media = common::media_id(h.state(), &dir.join("night.mov"));
    h.state_mut().run(Command::SwitchDenoise(clip.clone(), true)).unwrap();
    h.step();
    h.state_mut().run(Command::Relink(media, quiet)).unwrap();
    common::wait_probes(h.state_mut());
    assert!(h.state().measuring_noise(&clip), "the new file is measured");
    all_measured(&mut h);
    let soft = luma(&h, &clip).expect("measured");
    assert!((0.1..1.0).contains(&soft), "the noise of the new file: {soft}");
    // Undone, the clip plays the first file again, which has its own.
    undo(&mut h);
    all_measured(&mut h);
    let loud = luma(&h, &clip).expect("measured");
    assert!(loud > 2.0 * soft, "{loud} {soft}");
    // Another project whose clip has the same name, and is measured already.
    let other = h.state().doc.project().clone();
    let file = dir.join("other.splice");
    std::fs::write(&file, splice_model::migrate::save_native(&other).replace("night.mov", "quiet.mov")).unwrap();
    h.state_mut().run(Command::MeasureNoise(clip.clone())).unwrap();
    h.state_mut().effects.denoise.removed = true;
    h.step();
    assert!(h.state().measuring_noise(&clip));
    h.state_mut().replace_document(Document::open(&file).unwrap());
    assert!(!h.state().effects.denoise.removed);
    let opened = h.state().doc.project().clone();
    for _ in 0..200 {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ValidProject::ptr_eq(h.state().doc.project(), &opened), "nothing came into it");
    assert!(h.state().doc.editor.undo_depth() == 0 && !h.state().doc.dirty());
}

/// Pasted on a clip of another file, the settings go along and the noise is measured, in the paste's own step.
#[test]
fn a_paste_on_another_file_is_measured() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("denoise-paste") else { return };
    let (quiet, _) = beside(&mut h, &dir, "quiet.mov", 4);
    h.state_mut().run(Command::SwitchDenoise(clip.clone(), true)).unwrap();
    all_measured(&mut h);
    let steps = depth(&h);
    h.state_mut().run(ClipEdit::Copy(vec![clip.clone()]).into()).unwrap();
    let what = Attributes { effects: true, ..Attributes::default() };
    h.state_mut().run(ClipEdit::Attributes(vec![quiet.clone()], what).into()).unwrap();
    h.state_mut().run(Command::Select(vec![quiet.clone()], SelectMode::Replace)).unwrap();
    assert!(luma(&h, &quiet).is_none() && h.state().measuring_noise(&quiet));
    h.step();
    assert!(h.query_by_label_contains("Until then a usual camera's is taken").is_some());
    assert!(h.query_by_label_contains("Measured:").is_none());
    all_measured(&mut h);
    let (loud, soft) = (luma(&h, &clip).unwrap(), luma(&h, &quiet).expect("measured"));
    assert!(loud > 2.0 * soft && depth(&h) == steps + 1, "{loud} {soft}");
    undo(&mut h);
    assert!(denoise(&h, &quiet).is_none());
    // One that could not be told well says so for as long as it is so.
    let mut fx = ClipFx::of(h.state().doc.project().clip(&clip).unwrap());
    fx.denoise.as_mut().unwrap().noise.as_mut().unwrap().unsure = Some(true);
    h.state_mut().run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
    h.state_mut().run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    settle(&mut h);
    h.get_by_label_contains("Hard to tell from the picture's own detail").scroll_to_me();
    settle(&mut h);
    shoot(&mut h, "denoise-04-unsure");
    h.state_mut().run(Command::Select(vec![quiet], SelectMode::Replace)).unwrap();
    settle(&mut h);
    assert!(h.query_by_label_contains("Hard to tell").is_none());
}

/// It goes along with the effects as attributes; it is a clip's own, so an adjustment clip and a title
/// have none, and a compound clip takes a usual camera's.
#[test]
fn it_is_pasted_and_offered_where_there_is_a_picture_to_clean() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("denoise-others") else { return };
    click(&mut h, "Reduce noise");
    measured(&mut h, &clip);
    let own = denoise(&h, &clip);
    h.state_mut().run(Command::Seek(rate().frames(48))).unwrap();
    h.state_mut().run(Command::Place(PlaceMode::Append)).unwrap();
    settle(&mut h);
    let clips = h.state().doc.project().clips.clone();
    let other = clips.iter().find(|c| c.kind == ClipKind::Video && c.id != clip).unwrap().id.clone();
    h.state_mut().run(ClipEdit::Copy(vec![clip.clone()]).into()).unwrap();
    let what = Attributes { effects: true, ..Attributes::default() };
    h.state_mut().run(ClipEdit::Attributes(vec![other.clone()], what).into()).unwrap();
    assert_eq!(denoise(&h, &other), own);
    h.state_mut().run(Command::Select(vec![other.clone()], SelectMode::Replace)).unwrap();
    settle(&mut h);
    click(&mut h, "Reset effects");
    assert!(denoise(&h, &other).is_none() && denoise(&h, &clip) == own);
    // A compound clip of it.
    h.state_mut().run(Command::Select(vec![other.clone()], SelectMode::Replace)).unwrap();
    h.state_mut().run(Command::Action(Action::Nest)).unwrap();
    settle(&mut h);
    h.get_by_label("Create nest").click();
    settle(&mut h);
    let nest = h.state().effects_clip().expect("the compound clip is selected").id.clone();
    click(&mut h, "Reduce noise");
    assert!(!h.state().measuring_noise(&nest));
    assert!(denoise(&h, &nest).unwrap() == Denoise::default());
    assert!(h.query_by_label_contains("A compound clip is not measured").is_some());
    assert!(h.query_by_label("Over time").is_none(), "it has no frames before and after");
    shoot(&mut h, "denoise-03-compound");
    // An adjustment clip over it.
    h.state_mut().run(Command::Action(Action::NewAdjustmentClip)).unwrap();
    settle(&mut h);
    let adjustment = h.state().effects_clip().unwrap();
    assert!(h.state().is_adjustment(&adjustment));
    assert!(h.query_by_label_contains("Noise reduction").is_none() && h.query_by_label("Blur").is_some());
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    settle(&mut h);
}

/// A project saved before the measurement was through is measured when it is opened, inside its compound clips
/// too; what cannot be measured is said once and not tried again and again.
#[test]
fn what_was_left_is_measured_and_what_cannot_be_is_let_be() {
    let _serial = serial();
    let dir = common::scratch("denoise-left");
    let media = noisy(&dir, "night.mov", 16);
    let black = dir.join("black.mov");
    let args = ["-f", "lavfi", "-i", "color=black:s=640x360:r=24:d=1", "-c:v", "libx264", "-pix_fmt", "yuv420p"];
    tm::ffmpeg(&[&args[..], &[black.to_str().unwrap()]].concat());
    let Some((app, rs)) = gpu_app(&dir) else { return };
    let file = |id: &str, path: &Path| json!({"id": id, "name": id, "src": path, "type": "video", "duration": 1});
    let clip = |id: &str, media: &str, start: u32| json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": start, "duration": 1, "in": 0, "denoise": {}});
    let sequence = |media: Value, clips: Value| json!({"name": "s", "width": 640, "height": 360, "fps": 24, "media": media, "clips": clips});
    let mut nest = file("n", Path::new(""));
    nest["nestedProject"] = sequence(json!([file("m", &media)]), json!([clip("in", "m", 0)]));
    let mut holds = clip("holds", "n", 0);
    holds["denoise"] = json!({"enabled": false});
    let whole = sequence(json!([nest, file("k", &black)]), json!([holds, clip("dark", "k", 1)]));
    let p = splice_model::migrate::open_any(&whole.to_string()).unwrap().project;
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    h.state_mut().replace_document(Document::from_valid(ValidProject::check(p).unwrap()));
    let nested = |a: &SpliceApp| {
        let m = a.doc.project().media_by_id("n").unwrap().nested_project.clone().unwrap();
        m.clip("in").unwrap().denoise.clone().unwrap().noise
    };
    let dark = ClipId::from("dark");
    step_until(&mut h, "both to be tried", |a| nested(a).is_some() && !a.measuring_noise(&dark));
    assert!((1.0..5.0).contains(&nested(h.state()).unwrap().luma) && depth(&h) == 0);
    let said = |h: &App<'_>| h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    assert!(said(&h).contains("The noise of black.mov could not be measured"), "{}", said(&h));
    let tried = |h: &mut App<'_>| {
        (0..100).any(|_| {
            h.step();
            std::thread::sleep(Duration::from_millis(5));
            h.state().measuring_noise(&dark)
        })
    };
    assert!(!tried(&mut h) && denoise(&h, &dark) == Some(Denoise::default()));
    h.state_mut().run(Command::MeasureNoise(dark.clone())).unwrap();
    assert!(tried(&mut h), "asked for, it is tried again");
}
