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
use splice_app::app::{Focus, SpliceApp, Tab};
use splice_app::clipboard::ClipEdit;
use splice_app::commands::{Command, SelectMode};
use splice_app::export::{ExportSettings, Mixdown, Span};
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_app::queue::State;
use splice_model::denoise::Denoise;
use splice_model::edit::attributes::Attributes;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::ClipKind;
use splice_model::{ClipId, FrameRate, Time};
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
fn noisy(dir: &Path) -> PathBuf {
    let path = dir.join("night.mov");
    let shades =
        "nullsrc=s=640x360:r=24:d=2,format=yuv444p,geq=lum='90+50*sin(X/90)*cos(Y/70)':cb='118+10*sin(Y/80)':cr=136";
    let picture = format!("{shades},noise=alls=16:allf=t,format=yuv420p");
    let mut args = vec!["-f", "lavfi", "-i", &picture, "-c:v", "libx264", "-qp", "8", "-pix_fmt", "yuv420p"];
    args.extend(["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]);
    args.push(path.to_str().unwrap());
    tm::ffmpeg(&args);
    path
}

/// The film once on V1, selected, with the effect controls' group open.
fn opened<'a>(name: &str) -> Option<(App<'a>, ClipId, PathBuf)> {
    let dir = common::scratch(name);
    let media = noisy(&dir);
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
    step_until(h, "the export", |a| a.export.is_none());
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
    // Another edit first: what is found is a step of its own, after it.
    let steps = depth(&h);
    let app = h.state_mut();
    app.run(Command::SwitchDenoise(clip.clone(), true)).unwrap();
    assert!(app.measuring_noise(&clip) && app.doc.project().clip(&clip).unwrap().denoise == Some(Denoise::default()));
    app.run(Command::Action(Action::AddMarker)).unwrap();
    let marked = app.doc.project().clone();
    measured(&mut h, &clip);
    assert!(denoise(&h, &clip).unwrap().noise.is_some());
    let now = depth(&h);
    assert_eq!(now, steps + 3);
    undo(&mut h);
    assert_eq!(*h.state().doc.project(), marked, "the other edit is still there");
    // Undone meanwhile: it stays undone.
    let app = h.state_mut();
    (0..2).for_each(|_| app.run(Command::Action(Action::Undo)).unwrap());
    app.run(Command::SwitchDenoise(clip.clone(), true)).unwrap();
    app.run(Command::Action(Action::Undo)).unwrap();
    measured(&mut h, &clip);
    assert!(denoise(&h, &clip).is_none());
    // Switched off meanwhile: nothing is measured on.
    let app = h.state_mut();
    app.run(Command::SwitchDenoise(clip.clone(), true)).unwrap();
    app.run(Command::SwitchDenoise(clip.clone(), false)).unwrap();
    assert!(!app.measuring_noise(&clip));
    settle(&mut h);
    let d = denoise(&h, &clip).unwrap();
    assert!(!d.is_on() && d.noise.is_none());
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
