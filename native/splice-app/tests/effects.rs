//! The effect controls through scripted interface sessions on the software GPU: masks drawn and
//! keyframed with their monitor handles (undo, save and reopen, the export against the
//! monitor, the matte view), the chroma key's eyedropper, the crop, key and blend controls, and
//! stabilisation in the background (start, cancel, finish, the cached analysis after reopening).

mod common;

use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, shoot, step_until};
use egui::{Event, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, KeyEdit, SelectMode};
use splice_app::effects::{Handle, StabiliseState};
use splice_app::export::{ExportSettings, Mixdown, Span};
use splice_app::program::Drawn;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::ClipKind;
use splice_model::{ClipId, FrameRate, Time};

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn rate() -> FrameRate {
    FrameRate::new(24000, 1001).unwrap()
}

/// A 720p sequence of `media` once on V1, the clip selected and the effect controls open.
fn one_clip(app: &mut SpliceApp, media: &std::path::Path) -> ClipId {
    app.run(Command::NewProject { name: "Effects".into(), width: 1280, height: 720, rate: rate() }).unwrap();
    app.run(Command::Import(vec![media.to_path_buf()])).unwrap();
    common::wait_probes(app);
    let id = common::media_id(app, media);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let clip = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).map(|c| c.id.clone()).unwrap();
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Effects);
    clip
}

/// Waits until the paused program monitor shows the playhead's frame of the current project.
fn settle(h: &mut Harness<'_, SpliceApp>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        h.step();
        let a = h.state();
        if a.program.last != Drawn::Waiting && a.program.renderer.shown() == Some((a.doc.editor.time, false)) {
            h.step();
            h.step();
            if h.state().program.last != Drawn::Waiting {
                return;
            }
        }
        assert!(Instant::now() < deadline, "the program monitor did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Opens a group of the effect controls (its header), stepping until its contents are laid out.
fn open_group(h: &mut Harness<'_, SpliceApp>, title: &str) {
    // The header's label may carry a badge ("Masks  ·  1").
    h.get_all_by_label_contains(title).next().expect("the group").click();
    for _ in 0..4 {
        h.step();
    }
}

fn click_at(h: &mut Harness<'_, SpliceApp>, pos: Pos2) {
    let m = Modifiers::NONE;
    h.event(Event::PointerMoved(pos));
    h.step();
    h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: m });
    h.step();
    h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: m });
    h.step();
    h.step();
}

fn drag(h: &mut Harness<'_, SpliceApp>, from: Pos2, to: Pos2) {
    let m = Modifiers::NONE;
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: m });
    h.step();
    for i in 1..=8 {
        h.event(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
    h.event(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: m });
    h.step();
    h.step();
}

fn handle(h: &mut Harness<'_, SpliceApp>, which: Handle) -> Pos2 {
    h.state_mut()
        .mask_handles()
        .expect("the mask's handles")
        .into_iter()
        .find(|(k, _)| *k == which)
        .expect("the handle")
        .1
}

fn mask_value(h: &Harness<'_, SpliceApp>, clip: &ClipId, field: &str) -> f64 {
    let c = h.state().doc.project().clip(clip).cloned().unwrap();
    let p = splice_app::grade::prop_named(&format!("mask.0.{field}")).unwrap();
    splice_app::grade::value_at(&c, p, h.state().clip_local(&c))
}

fn keys(h: &Harness<'_, SpliceApp>, clip: &ClipId, name: &str) -> Vec<(f64, f64)> {
    let c = h.state().doc.project().clip(clip).cloned().unwrap();
    c.keyframes
        .as_ref()
        .and_then(|k| k.get(name))
        .map(|v| v.iter().map(|k| (k.time.as_secs_f64(), k.value)).collect())
        .unwrap_or_default()
}

fn display_code(signal: u8) -> f64 {
    let l = (f64::from(signal) / 255.0).powf(2.4);
    let e = if l <= 0.0031308 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
    e * 255.0
}

/// The frame at the playhead exported (ProRes, Rec. 709 video range) and decoded to R'G'B'.
fn export_frame(h: &mut Harness<'_, SpliceApp>, dir: &std::path::Path, name: &str) -> Vec<u8> {
    h.state_mut().focus = splice_app::app::Focus::Program;
    h.state_mut().run(Command::Action(splice_app::keymap::Action::MarkIn)).unwrap();
    h.state_mut().run(Command::Action(splice_app::keymap::Action::MarkOut)).unwrap();
    let out = dir.join(format!("{name}.mov"));
    let mut s = ExportSettings::new(name, dir);
    s.path = out.clone();
    s.span = Span::InOut;
    s.mixdown = Mixdown::None;
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(h, "the export", |a| a.export.is_none());
    // The report's dialog.
    h.step();
    if let Some(close) = h.query_by_label("Close") {
        close.click();
        h.step();
        h.step();
    }
    splice_testmedia::ffmpeg_output(&[
        "-v",
        "error",
        "-i",
        out.to_str().unwrap(),
        "-frames:v",
        "1",
        "-vf",
        "scale=in_color_matrix=bt709:in_range=tv:out_range=pc:flags=accurate_rnd+full_chroma_int,format=rgb24",
        "-f",
        "rawvideo",
        "-",
    ])
}

/// Monitor display codes and export signal codes at frame fractions `(u, v)`.
fn both_at(monitor: &(u32, u32, Vec<u8>), export: &[u8], u: f64, v: f64) -> ([u8; 3], [f64; 3]) {
    let (mw, mh, md) = monitor;
    let (ew, eh) = (1280usize, 720usize);
    let (x, y) = ((u * ew as f64) as usize, (v * eh as f64) as usize);
    let i = (y * ew + x) * 3;
    let e = [export[i], export[i + 1], export[i + 2]].map(display_code);
    let scale = (*mw as f64 / ew as f64).min(*mh as f64 / eh as f64);
    let (ox, oy) = ((*mw as f64 - ew as f64 * scale) / 2.0, (*mh as f64 - eh as f64 * scale) / 2.0);
    let (mx, my) = ((ox + (x as f64 + 0.5) * scale) as usize, (oy + (y as f64 + 0.5) * scale) as usize);
    let j = (my * *mw as usize + mx) * 4;
    ([md[j], md[j + 1], md[j + 2]], e)
}

#[test]
fn a_mask_is_drawn_keyframed_undone_saved_reopened_and_exported_as_the_monitor_shows() {
    let _serial = serial();
    let dir = common::scratch("fx-mask");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &m.prores);
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    // A rectangle, from the panel: half the picture, feather 2 (`effects-ui.js`).
    open_group(&mut h, "Masks");
    h.get_by_label("+ Rectangle").click();
    h.step();
    h.step();
    settle(&mut h);
    let depth0 = h.state().doc.editor.undo_depth();
    assert_eq!(mask_value(&h, &clip, "width"), 50.0);
    assert_eq!(mask_value(&h, &clip, "feather"), 2.0);
    shoot(&mut h, "fx-01-rectangle");
    // Size it with its lower-right corner on the monitor: to 60 % by 70 %.
    let from = handle(&mut h, Handle::Size(1.0, 1.0));
    let to = h.state_mut().picture_point(0.5 + 0.30, 0.5 + 0.35).unwrap();
    drag(&mut h, from, to);
    settle(&mut h);
    let (w, hh) = (mask_value(&h, &clip, "width"), mask_value(&h, &clip, "height"));
    assert!((w - 60.0).abs() <= 0.6 && (hh - 70.0).abs() <= 0.6, "sized to {w} x {hh}");
    assert_eq!(h.state().doc.editor.undo_depth(), depth0 + 1, "a drag is one edit");
    // Move it with its centre, feather it with its feather handle.
    let from = handle(&mut h, Handle::Move);
    let to = h.state_mut().picture_point(0.45, 0.5).unwrap();
    drag(&mut h, from, to);
    assert!((mask_value(&h, &clip, "x") - 45.0).abs() <= 0.6, "moved to {}", mask_value(&h, &clip, "x"));
    let from = handle(&mut h, Handle::Feather);
    drag(&mut h, from, from + egui::vec2(12.0, 0.0));
    let feather = mask_value(&h, &clip, "feather");
    assert!(feather > 3.0, "feathered to {feather}");
    // Animate the width: a key at the start, then the handle at one second keys it there.
    h.state_mut().run(Command::Key { clip: clip.clone(), prop: "mask.0.width", edit: KeyEdit::Animate(true) }).unwrap();
    h.state_mut().run(Command::Seek(rate().frames(24))).unwrap();
    settle(&mut h);
    let from = handle(&mut h, Handle::Size(1.0, 1.0));
    let v = from_v(&mut h, from);
    let to = h.state_mut().picture_point(0.45 + 0.15, v).unwrap();
    drag(&mut h, from, to);
    settle(&mut h);
    let k = keys(&h, &clip, "mask.0.width");
    println!("width keys {k:?}");
    assert_eq!(k.len(), 2, "a key at the start and one at the playhead: {k:?}");
    assert!((k[0].1 - 60.0).abs() <= 0.6 && (k[1].1 - 30.0).abs() <= 1.0, "{k:?}");
    shoot(&mut h, "fx-02-keyed");
    // Undo the keyed drag and redo it.
    h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    assert_eq!(keys(&h, &clip, "mask.0.width").len(), 1);
    h.state_mut().run(Command::Action(splice_app::keymap::Action::Redo)).unwrap();
    assert_eq!(keys(&h, &clip, "mask.0.width").len(), 2);
    // Save and reopen: the same project.
    let path = dir.join("masked.splice");
    h.state_mut().run(Command::SaveAs(path.clone())).unwrap();
    common::settle(h.state_mut());
    let saved = h.state().doc.project().clone();
    let mut again = common::app(&dir);
    again.run(Command::Open(path)).unwrap();
    assert_eq!(*again.doc.project(), saved, "reopened as saved");
    // Half a second in: the width between its keys. The monitor and the export agree: the
    // picture inside the mask, black outside, the same codes.
    h.state_mut().run(Command::Seek(rate().frames(12))).unwrap();
    settle(&mut h);
    let gpu = h.state().gpu.clone().unwrap();
    let monitor = h.state().program.view.read_display(&gpu).unwrap();
    let export = export_frame(&mut h, &dir, "masked");
    let width = mask_value(&h, &clip, "width");
    let x = mask_value(&h, &clip, "x") / 100.0;
    let mut worst = 0.0f64;
    for (u, v, inside) in [
        (x, 0.5, true),
        (x - width / 200.0 + 0.04, 0.3, true),
        (x + width / 200.0 + 0.06, 0.5, false),
        (0.03, 0.5, false),
        (x, 0.5 + 0.35 + 0.06, false),
    ] {
        let (mon, exp) = both_at(&monitor, &export, u, v);
        let d = (0..3).map(|k| (f64::from(mon[k]) - exp[k]).abs()).fold(0.0, f64::max);
        worst = worst.max(d);
        let lit = mon.iter().any(|c| *c > 20);
        println!("at {u:.3},{v:.3}: monitor {mon:?}, export (display) {exp:.1?}, inside {inside}");
        assert_eq!(lit, inside, "masked at {u:.3},{v:.3}: monitor {mon:?}");
    }
    assert!(worst <= 3.0, "the monitor and the export differ by {worst:.1} codes");
    // The matte view: the clip's alpha as grey on the monitor (white inside, black outside).
    // The masks' controls folded away, the key's shown.
    open_group(&mut h, "Masks");
    open_group(&mut h, "Chroma key");
    h.get_by_label("View alpha matte (monitor only)").click();
    h.step();
    assert!(h.state().effects.matte, "the matte view is on");
    // The same frame drawn again (the playhead did not move): wait for it.
    let deadline = Instant::now() + Duration::from_secs(20);
    let (inside, outside) = loop {
        h.step();
        let matte = h.state().program.view.read_display(&gpu).unwrap();
        let (inside, _) = both_at(&matte, &export, x, 0.5);
        let (outside, _) = both_at(&matte, &export, 0.03, 0.5);
        if inside[0] == inside[1] && inside[1] == inside[2] || Instant::now() > deadline {
            break (inside, outside);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    println!("matte inside {inside:?} outside {outside:?}");
    assert!(inside.iter().all(|c| *c > 235) && outside.iter().all(|c| *c < 20), "{inside:?} {outside:?}");
    shoot(&mut h, "fx-03-matte");
}

/// The picture V of screen point `p` (to drag a handle sideways only).
fn from_v(h: &mut Harness<'_, SpliceApp>, p: Pos2) -> f64 {
    let a = h.state_mut().picture_point(0.0, 0.0).unwrap();
    let b = h.state_mut().picture_point(0.0, 1.0).unwrap();
    f64::from((p.y - a.y) / (b.y - a.y))
}

#[test]
fn the_eyedropper_takes_the_key_colour_from_the_clip_s_own_picture() {
    let _serial = serial();
    let dir = common::scratch("fx-pick");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &m.h264);
    // A grade that greys the picture: the eyedropper samples the clip before it.
    let grey = splice_model::schema::ClipColor { saturation: Some(0.0), ..Default::default() };
    app.run(Command::SetColour(clip.clone(), Some(Box::new(grey)))).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    open_group(&mut h, "Chroma key");
    h.get_by_label("Eyedropper").click();
    h.step();
    assert!(h.state().effects.picking);
    settle(&mut h);
    // The green bar of the SMPTE bars (fourth of seven, upper part).
    let (u, v) = (0.125 + 0.75 * (3.5 / 7.0) * 1.0, 0.3);
    let at = h.state_mut().picture_point(u, v).unwrap();
    let depth = h.state().doc.editor.undo_depth();
    click_at(&mut h, at);
    let picked = h.state().effects.picked.clone();
    let status = h.state().status.clone().map(|s| s.text);
    println!("picked {picked:?} (status {status:?})");
    let picked = picked.expect("a colour was picked");
    // The source's own colour there, decoded to R'G'B' codes.
    let rgb = splice_testmedia::ffmpeg_output(&[
        "-v",
        "error",
        "-i",
        m.h264.to_str().unwrap(),
        "-frames:v",
        "1",
        "-vf",
        "scale=in_color_matrix=bt709:in_range=tv:out_range=pc:flags=accurate_rnd+full_chroma_int,format=rgb24",
        "-f",
        "rawvideo",
        "-",
    ]);
    let (x, y) = ((u * 1280.0) as usize, (v * 720.0) as usize);
    let i = (y * 1280 + x) * 3;
    let want = [rgb[i], rgb[i + 1], rgb[i + 2]];
    let got = splice_app::effects::parse_hex(&picked);
    println!("source {want:?}, picked {got:?}");
    assert!((0..3).all(|k| got[k].abs_diff(want[k]) <= 6), "picked {got:?}, the source has {want:?}");
    assert!(got[1] > got[0] + 40 && got[1] > got[2] + 40, "a saturated green, not the graded grey: {got:?}");
    let c = h.state().doc.project().clip(&clip).cloned().unwrap();
    let key = c.effects.as_ref().and_then(|e| e.key.clone()).expect("a key");
    assert_eq!(key.color.as_deref(), Some(picked.as_str()));
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one edit");
    assert!(!h.state().effects.picking, "the eyedropper is done");
    shoot(&mut h, "fx-04-picked");
}

#[test]
fn crop_key_and_blend_controls_are_one_edit_each_and_draw_on_the_monitor() {
    let _serial = serial();
    let dir = common::scratch("fx-controls");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &m.prores);
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    let fx = |h: &Harness<'_, SpliceApp>| h.state().doc.project().clip(&clip).and_then(|c| c.effects.clone());
    let depth = h.state().doc.editor.undo_depth();
    // The speed ramp (open as the reference's) folded: the groups below show in the panel.
    open_group(&mut h, "Speed ramp");
    open_group(&mut h, "Crop");
    // The group's checkbox switches the crop on (a crop with nothing cut).
    let boxes = h.get_all_by_label("Crop").count();
    assert!(boxes >= 2, "the group and its checkbox");
    h.get_all_by_label("Crop").last().unwrap().click();
    h.step();
    h.step();
    assert!(fx(&h).and_then(|e| e.crop).is_some(), "a crop");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1);
    // A keyframeable crop value through the keyframe buttons' command: the left 25 %.
    h.state_mut().run(Command::Key { clip: clip.clone(), prop: "crop.left", edit: KeyEdit::Value(25.0) }).unwrap();
    assert_eq!(fx(&h).and_then(|e| e.crop).and_then(|c| c.left), Some(25.0));
    settle(&mut h);
    let gpu = h.state().gpu.clone().unwrap();
    let (w, hh, px) = h.state().program.view.read_display(&gpu).unwrap();
    let at = |u: f64| {
        let i = (((f64::from(hh) * 0.5) as u32 * w + (f64::from(w) * u) as u32) * 4) as usize;
        [px[i], px[i + 1], px[i + 2]]
    };
    assert!(at(0.1).iter().all(|c| *c < 12), "cropped at the left: {:?}", at(0.1));
    assert!(at(0.6).iter().any(|c| *c > 30), "the picture to the right: {:?}", at(0.6));
    // Blend mode: Screen, one edit; undone.
    open_group(&mut h, "Blend mode");
    let depth = h.state().doc.editor.undo_depth();
    h.get_by_label("Mode").click();
    h.step();
    h.step();
    h.step();
    h.get_by_label("Screen").click();
    h.step();
    h.step();
    assert_eq!(fx(&h).and_then(|e| e.blend).as_deref(), Some("screen"));
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1);
    h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    assert_eq!(fx(&h).and_then(|e| e.blend), None);
    // The chroma key: on, with the reference's green.
    open_group(&mut h, "Chroma key");
    h.get_all_by_label("Chroma key").last().unwrap().click();
    h.step();
    h.step();
    let key = fx(&h).and_then(|e| e.key).expect("a key");
    assert_eq!(key.color.as_deref(), Some("#00ff00"));
    shoot(&mut h, "fx-05-controls");
    // Bypass, then reset: every effect gone, the crop's keys too.
    h.get_by_label("Reset effects").click();
    h.step();
    h.step();
    let c = h.state().doc.project().clip(&clip).cloned().unwrap();
    assert!(c.effects.is_none(), "{:?}", c.effects);
    assert!(c.keyframes.as_ref().is_none_or(|k| !k.keys().any(|n| n.starts_with("crop."))));
}

/// Waits until the clip's stabilisation is in a state `done` accepts.
fn wait_state(
    h: &mut Harness<'_, SpliceApp>,
    clip: &ClipId,
    what: &str,
    secs: u64,
    done: impl Fn(&StabiliseState) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        h.step();
        let c = h.state().doc.project().clip(clip).cloned().unwrap();
        let s = h.state_mut().stabilise_state(&c);
        if done(&s) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A second of a shaking pattern: a debug build analyses it in some seconds, long enough to
/// cancel it while it runs.
fn shaky(dir: &std::path::Path) -> std::path::PathBuf {
    let shaky = dir.join("shaky.mp4");
    if !shaky.exists() {
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=640x360:r=24000/1001:d=1.2",
            "-vf",
            "crop=600:330:20+12*sin(t*7):15+10*cos(t*9),scale=640:360",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "24",
            shaky.to_str().unwrap(),
        ]);
    }
    shaky
}

/// The clip's stabilisation state once the worker has answered (not "checking").
fn answered_state(
    app: &mut SpliceApp,
    c: &splice_model::schema::Clip,
    until: impl Fn(&StabiliseState) -> bool,
) -> StabiliseState {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let s = app.stabilise_state(c);
        if (s != StabiliseState::Checking && until(&s)) || Instant::now() > deadline {
            return s;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn stabilisation_analyses_in_the_background_cancels_finishes_and_is_reused_after_reopening() {
    let _serial = serial();
    let dir = common::scratch("fx-stab");
    let shaky = shaky(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &shaky);
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    open_group(&mut h, "Stabilization");
    h.get_by_label("Analyze").click();
    h.step();
    h.step();
    let c = h.state().doc.project().clip(&clip).cloned().unwrap();
    let s = c.effects.as_ref().and_then(|e| e.stabilize.clone()).expect("the analysis it uses");
    let id = s.analysis.clone().unwrap();
    assert_eq!(id.len(), 32);
    wait_state(&mut h, &clip, "the analysis to run", 30, |s| matches!(s, StabiliseState::Running(_)));
    shoot(&mut h, "fx-06-analysing");
    h.get_by_label("Cancel").click();
    h.step();
    wait_state(&mut h, &clip, "the cancel", 60, |s| matches!(s, StabiliseState::Failed(e) if e.contains("cancelled")));
    // Again, to the end.
    h.get_by_label("Analyze again").click();
    h.step();
    let started = Instant::now();
    wait_state(&mut h, &clip, "the analysis", 300, |s| matches!(s, StabiliseState::Done(_)));
    println!("analysed in {:.1} s", started.elapsed().as_secs_f64());
    let store = h.state().stabilize_store();
    assert!(store.join(&id).join("native-motion.json").is_file(), "kept by its file and range");
    // The paused monitor draws the finished analysis without a change to the project.
    let depth = h.state().doc.editor.undo_depth();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        h.step();
        let notices: Vec<String> = h.state().program.renderer.notices().iter().map(ToString::to_string).collect();
        if h.state().program.last == Drawn::Picture && !notices.iter().any(|n| n.to_lowercase().contains("stabili")) {
            break;
        }
        assert!(Instant::now() < deadline, "the monitor still shows the frame before the analysis: {notices:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(h.state().doc.editor.undo_depth(), depth, "the project did not change");
    // Tripod mode and smoothing: edits of the settings, not new analyses.
    h.get_by_label("Tripod").scroll_to_me();
    (0..4).for_each(|_| h.step());
    h.get_by_label("Tripod").click();
    h.step();
    h.step();
    let c = h.state().doc.project().clip(&clip).cloned().unwrap();
    let s = c.effects.as_ref().and_then(|e| e.stabilize.clone()).unwrap();
    assert_eq!(s.tripod, Some(true));
    assert_eq!(s.analysis.as_deref(), Some(id.as_str()));
    settle(&mut h);
    let notices: Vec<String> = h.state().program.renderer.notices().iter().map(ToString::to_string).collect();
    assert!(!notices.iter().any(|n| n.to_lowercase().contains("stabili")), "drawn stabilised: {notices:?}");
    shoot(&mut h, "fx-07-stabilised");
    // Saved, reopened by a fresh application: the analysis is there, nothing runs again.
    let path = dir.join("stabilised.splice");
    h.state_mut().run(Command::SaveAs(path.clone())).unwrap();
    common::settle(h.state_mut());
    let mtime = std::fs::metadata(store.join(&id).join("native-motion.json")).unwrap().modified().unwrap();
    drop(h);
    let Some((mut again, rs)) = gpu_app(&dir) else { return };
    again.run(Command::Open(path)).unwrap();
    again.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    again.show_tab(Tab::Effects);
    let c = again.doc.project().clip(&clip).cloned().unwrap();
    // Asked off the interface thread: checking, then the cached analysis.
    let state = answered_state(&mut again, &c, |_| true);
    assert!(matches!(state, StabiliseState::Done(_)), "the cached analysis is used: {state:?}");
    // A clip trimmed inside the analysed range uses it as it is.
    let mut inner = (*c).clone();
    inner.source_in += rate().frames(5);
    inner.duration -= rate().frames(10);
    let state = answered_state(&mut again, &inner, |_| true);
    assert!(matches!(state, StabiliseState::Done(_)), "a range inside the analysed one: {state:?}");
    let mut h = harness(again, Some(rs), [1600.0, 1200.0]);
    // Folded, the panel asks nothing about the analysis (it once read the motion file every
    // frame on the interface thread).
    for _ in 0..4 {
        h.step();
    }
    let asked = h.state().stabilise_answers();
    for _ in 0..30 {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(h.state().stabilise_answers(), asked, "asked while folded");
    open_group(&mut h, "Stabilization");
    settle(&mut h);
    h.get_by_label("Analyze again");
    let after = std::fs::metadata(store.join(&id).join("native-motion.json")).unwrap().modified().unwrap();
    assert_eq!(mtime, after, "not analysed again");
    step_until(&mut h, "a question once open", |a| a.stabilise_answers() > asked);
    shoot(&mut h, "fx-08-reopened");
    // The file replaced in place (the same path, the same bytes, another file): stale, not
    // "never analysed".
    let copy = dir.join("shaky-copy.mp4");
    std::fs::copy(&shaky, &copy).unwrap();
    std::fs::rename(&copy, &shaky).unwrap();
    // Settled answers are kept (no polling): the user looks again, folding and opening the group.
    open_group(&mut h, "Stabilization");
    open_group(&mut h, "Stabilization");
    let c = h.state().doc.project().clip(&clip).cloned().unwrap();
    let state = answered_state(h.state_mut(), &c, |s| matches!(s, StabiliseState::Stale(_)));
    println!("after the file was replaced: {state:?}");
    assert!(
        matches!(&state, StabiliseState::Stale(why) if why.contains("changed")),
        "the source changed since it was analysed: {state:?}"
    );
}

#[test]
fn a_shared_analysis_stops_only_when_no_clip_uses_it_and_a_locked_clip_starts_none() {
    // Two clips of one file and range share one analysis: resetting one once cancelled the
    // other's; resetting every effect of the last left it running.
    let _serial = serial();
    let dir = common::scratch("fx-stab-shared");
    let shaky = shaky(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let a = one_clip(&mut app, &shaky);
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let b = app
        .doc
        .project()
        .clips
        .iter()
        .filter(|c| c.kind == ClipKind::Video)
        .map(|c| c.id.clone())
        .find(|id| *id != a)
        .unwrap();
    // A locked track: Analyze starts nothing (the edit is refused first).
    let third = like(&app, &a, serde_json::json!({"id": "locked-v2", "track": 2, "linkGroup": null}));
    reshape(&mut app, &[], vec![third], vec![], &["video:2"]);
    let locked = ClipId::from("locked-v2");
    assert!(app.run(Command::Analyse(locked.clone())).is_err(), "a locked clip is not changed");
    assert!(app.analyses_running().is_empty(), "nothing started for a refused edit");
    app.run(Command::Analyse(a.clone())).unwrap();
    app.run(Command::Analyse(b.clone())).unwrap();
    let id = |app: &SpliceApp, c: &ClipId| {
        app.doc.project().clip(c).and_then(|c| c.effects.clone()).and_then(|e| e.stabilize).and_then(|s| s.analysis)
    };
    let shared = id(&app, &a).unwrap();
    assert_eq!(id(&app, &b).as_deref(), Some(shared.as_str()));
    // Reset A's stabilisation from its panel: B's analysis runs on.
    app.run(Command::Select(vec![a.clone()], SelectMode::Replace)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    open_group(&mut h, "Stabilization");
    h.get_by_label("Reset").click();
    for _ in 0..10 {
        h.step();
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(id(h.state(), &a), None);
    assert_eq!(h.state().analyses_running(), vec![shared.clone()], "B still uses it");
    let cb = h.state().doc.project().clip(&b).cloned().unwrap();
    let state = h.state_mut().stabilise_state(&cb);
    assert!(matches!(state, StabiliseState::Running(_) | StabiliseState::Checking), "B: {state:?}");
    // Reset every effect of B, the last to use it: the analysis stops.
    h.state_mut().run(Command::Select(vec![b.clone()], SelectMode::Replace)).unwrap();
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label("Reset effects").click();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !h.state().analyses_running().is_empty() {
        assert!(Instant::now() < deadline, "the analysis no clip uses still runs");
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    let st = h.state_mut().shared_stabilizer().status(&shared);
    assert!(!matches!(st, splice_engine::stabilize::Status::Running { .. }), "{st:?}");
}

#[test]
fn reset_effects_removes_every_effect_and_keeps_the_speed_keys() {
    // `effects-ui.js` removes the whole effects object (its sound-during-ramp choice too) and
    // keeps the speed keyframes.
    let _serial = serial();
    let dir = common::scratch("fx-reset");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &m.prores);
    let zero = serde_json::to_value(Time::ZERO).unwrap();
    let one = serde_json::to_value(rate().frames(24)).unwrap();
    reshape(
        &mut app,
        &[(
            &clip,
            serde_json::json!({
                "effects": {"speedAudio": "mute", "blend": "screen", "masks": [{"shape": "ellipse"}]},
                "keyframes": {"speed": [{"time": zero, "value": 100.0}, {"time": one, "value": 50.0}],
                              "mask.0.x": [{"time": zero, "value": 20.0}]}
            }),
        )],
        vec![],
        vec![],
        &[],
    );
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    h.get_by_label("Reset effects").click();
    h.step();
    h.step();
    let c = h.state().doc.project().clip(&clip).cloned().unwrap();
    assert!(c.effects.is_none(), "every effect gone, the sound during the ramp too: {:?}", c.effects);
    let k = c.keyframes.clone().unwrap_or_default();
    assert_eq!(k.get("speed").map(Vec::len), Some(2), "the speed keys stay: {k:?}");
    assert!(!k.contains_key("mask.0.x"));
}

/// Every control of the effect panel ends inside it (the window's right edge: the panel is
/// the rightmost).
fn panel_overflow(h: &Harness<'_, SpliceApp>, width: f32) -> Vec<String> {
    // The panel's body, under its tab bar (the dock's, scrolled by it).
    let tab = h.get_by_label("Inspector").rect();
    let (left, top) = (tab.min.x - 6.0, tab.max.y + 2.0);
    let mut out = Vec::new();
    use egui_kittest::kittest::NodeT as _;
    for n in h.query_all(egui_kittest::kittest::by().predicate(|_| true)) {
        let Some(b) = n.accesskit_node().bounding_box() else { continue };
        if b.x0 as f32 >= left && b.y0 as f32 >= top && b.x1 > b.x0 && b.x1 as f32 > width + 0.5 {
            out.push(format!("{n:?} ends at {:.0}", b.x1));
        }
    }
    out
}

#[test]
fn the_effect_panel_lays_its_rows_out_to_its_width_narrow_and_normal() {
    // At the narrowest dock the values, keyframe buttons, Reset effects and + Polygon once ran
    // past the panel (rows kept a width of their own).
    let _serial = serial();
    let dir = common::scratch("fx-narrow");
    let m = common::media(&dir);
    for (name, size) in [("narrow", [900.0, 1000.0]), ("normal", [1600.0, 1200.0])] {
        let Some((mut app, rs)) = gpu_app(&dir) else { return };
        let clip = one_clip(&mut app, &m.prores);
        let zero = serde_json::to_value(Time::ZERO).unwrap();
        let one = serde_json::to_value(rate().frames(24)).unwrap();
        reshape(
            &mut app,
            &[(
                &clip,
                serde_json::json!({
                    "effects": {"crop": {"left": 10}, "key": {"color": "#00ff00"},
                                "masks": [{"shape": "polygon", "width": 100, "height": 100,
                                           "points": [[-30, -30], [30, -30], [30, 30], [-30, 30]]}]},
                    "keyframes": {"mask.0.width": [{"time": zero, "value": 100.0}, {"time": one, "value": 60.0}]}
                }),
            )],
            vec![],
            vec![],
            &[],
        );
        app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
        app.effects.mask = Some(0);
        let mut h = harness(app, Some(rs), size);
        settle(&mut h);
        let panel = h.get_by_label("Bypass effects").rect().min.x;
        println!("{name}: the panel from x {panel:.0} to {}", size[0]);
        // Down the panel, group by group (what is scrolled out of view has no nodes).
        let mut over = Vec::new();
        for (i, (group, last)) in [
            ("Crop", "Edge feather"),
            ("Masks", "Opacity"),
            ("Chroma key", "Invert matte"),
            ("Stabilization", "Analyze"),
        ]
        .into_iter()
        .enumerate()
        {
            let head = h.get_all_by_label_contains(group).next().expect("the group");
            head.scroll_to_me();
            for _ in 0..3 {
                h.step();
            }
            if h.query_by_label(last).is_none() {
                h.get_all_by_label_contains(group).next().unwrap().click();
                for _ in 0..4 {
                    h.step();
                }
            }
            if let Some(n) = h.query_by_label(last) {
                n.scroll_to_me();
            }
            for _ in 0..3 {
                h.step();
            }
            shoot(&mut h, &format!("fx-12-panel-{name}-{i}-{}", group.to_lowercase().replace(' ', "-")));
            over.extend(panel_overflow(&h, size[0]).into_iter().map(|o| format!("{group}: {o}")));
        }
        assert!(over.is_empty(), "{name}: controls past the panel's edge: {over:#?}");
    }
}

#[test]
fn a_still_explains_why_it_cannot_be_stabilised_instead_of_offering_analyze() {
    let _serial = serial();
    let dir = common::scratch("fx-still");
    let still = dir.join("still.png");
    if !still.exists() {
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=640x360:d=1",
            "-frames:v",
            "1",
            still.to_str().unwrap(),
        ]);
    }
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let _clip = one_clip(&mut app, &still);
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    open_group(&mut h, "Stabilization");
    assert!(h.query_by_label("Analyze").is_none(), "no Analyze for a still");
    let why = splice_model::validate::features::STABILIZE_SOURCE;
    let head: String = why.chars().take(24).collect();
    assert!(h.query_by_label_contains(&head).is_some(), "the reason is shown: {why}");
}

// ---------------------------------------------------------------------------------------------
// The review's cases: transformed and anamorphic pictures, the eyedropper's source, expanded
// masks, shared and stale analyses, the reset, the narrow panel.

/// The project changed outside the interface (a clip's fields as JSON; clips and media added;
/// tracks locked): one replacement of the current project.
fn reshape(
    app: &mut SpliceApp,
    clips: &[(&ClipId, serde_json::Value)],
    add: Vec<serde_json::Value>,
    media: Vec<serde_json::Value>,
    locked: &[&str],
) {
    let mut p = app.doc.project().to_project();
    for (id, fields) in clips {
        let i = p.clips.position(id).unwrap();
        let mut v = serde_json::to_value(&**p.clips.get(i).unwrap()).unwrap();
        for (k, x) in fields.as_object().unwrap() {
            v[k] = x.clone();
        }
        p.clips.set(i, std::sync::Arc::new(serde_json::from_value(v).unwrap()));
    }
    for m in media {
        p.media.push(std::sync::Arc::new(serde_json::from_value(m).unwrap()));
    }
    for c in add {
        p.clips.push(std::sync::Arc::new(serde_json::from_value(c).unwrap()));
    }
    for t in locked {
        let s = p.track_state.get_or_insert_with(Default::default);
        s.insert((*t).to_string(), serde_json::from_value(serde_json::json!({"locked": true})).unwrap());
    }
    let next = splice_model::ValidProject::check(p).unwrap();
    app.doc.editor.replace_current(next);
}

/// A clip's JSON with `fields` changed (a new clip like it).
fn like(app: &SpliceApp, id: &ClipId, fields: serde_json::Value) -> serde_json::Value {
    let c = app.doc.project().clip(id).cloned().unwrap();
    let mut v = serde_json::to_value(&*c).unwrap();
    for (k, x) in fields.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

/// The source's own R'G'B' codes at picture fractions `(u, v)` (its first frame).
fn source_rgb(path: &std::path::Path, (w, h): (usize, usize), u: f64, v: f64) -> [u8; 3] {
    let rgb = splice_testmedia::ffmpeg_output(&[
        "-v",
        "error",
        "-i",
        path.to_str().unwrap(),
        "-frames:v",
        "1",
        "-vf",
        "scale=in_color_matrix=bt709:in_range=tv:out_range=pc:flags=accurate_rnd+full_chroma_int,format=rgb24",
        "-f",
        "rawvideo",
        "-",
    ]);
    let i = (((v * h as f64) as usize) * w + (u * w as f64) as usize) * 3;
    [rgb[i], rgb[i + 1], rgb[i + 2]]
}

/// The program monitor's display code at screen point `p`.
fn monitor_at(h: &Harness<'_, SpliceApp>, monitor: &(u32, u32, Vec<u8>), p: Pos2) -> [u8; 3] {
    let rect = h.state().program_rect.unwrap();
    let (w, hh, px) = monitor;
    let x = (((p.x - rect.min.x) / rect.width()) * *w as f32).clamp(0.0, *w as f32 - 1.0) as usize;
    let y = (((p.y - rect.min.y) / rect.height()) * *hh as f32).clamp(0.0, *hh as f32 - 1.0) as usize;
    let i = (y * *w as usize + x) * 4;
    [px[i], px[i + 1], px[i + 2]]
}

/// Picks the key colour at picture `(u, v)` of the selected clip with the eyedropper (the
/// Chroma key group open): the colour picked, if any.
fn eyedrop(h: &mut Harness<'_, SpliceApp>, u: f64, v: f64) -> Option<String> {
    if !h.state().effects.picking {
        h.get_by_label("Eyedropper").click();
        h.step();
    }
    settle(h);
    // The clip's own picture (the second one) is drawn for the eyedropper.
    step_until(h, "the eyedropper's picture", |a| a.program.renderer.extra_ready());
    settle(h);
    let before = h.state().effects.picked.clone();
    h.state_mut().effects.picked = None;
    let at = h.state_mut().picture_point(u, v).unwrap();
    click_at(h, at);
    let picked = h.state().effects.picked.clone();
    if picked.is_none() {
        h.state_mut().effects.picked = before;
    }
    picked
}

/// A clip scaled to 65 % and turned 35° (no grade, no effects, no opacity), and a second clip on
/// a locked V2 track above it.
fn turned_beside_a_locked_track(app: &mut SpliceApp, clip: &ClipId) {
    let other = like(
        app,
        clip,
        serde_json::json!({"id": "locked-v2", "track": 2, "transform": {"scale": 20, "x": -40, "y": -40}, "linkGroup": null}),
    );
    reshape(
        app,
        &[(clip, serde_json::json!({"transform": {"scale": 65, "rotation": 35}, "color": null}))],
        vec![other],
        vec![],
        &["video:2"],
    );
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
}

#[test]
fn the_eyedropper_picks_from_an_ungraded_scaled_and_turned_clip_beside_a_locked_track() {
    // An ungraded clip's own picture is the clip as it is drawn: making it was once an edit that
    // changed nothing, so it never came and the eyedropper asked for a click forever (and a
    // locked track could refuse it).
    let _serial = serial();
    let dir = common::scratch("fx-pick-turned");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &m.h264);
    turned_beside_a_locked_track(&mut app, &clip);
    let c = app.doc.project().clip(&clip).cloned().unwrap();
    assert!(c.color.is_none() && c.effects.is_none() && c.opacity.is_none());
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    open_group(&mut h, "Chroma key");
    let depth = h.state().doc.editor.undo_depth();
    // The yellow bar (second of seven, upper part).
    let (u, v) = (0.125 + 0.75 * (1.5 / 7.0), 0.3);
    let picked = eyedrop(&mut h, u, v);
    let status = h.state().status.clone().map(|s| s.text);
    println!("picked {picked:?} (status {status:?})");
    let got = splice_app::effects::parse_hex(&picked.expect("a colour was picked"));
    let want = source_rgb(&m.h264, (1280, 720), u, v);
    println!("source {want:?}, picked {got:?}");
    assert!((0..3).all(|k| got[k].abs_diff(want[k]) <= 6), "picked {got:?}, the source has {want:?}");
    assert!(got[0] > 150 && got[1] > 150 && got[2] < 60, "yellow: {got:?}");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one edit");
    shoot(&mut h, "fx-09-picked-turned");
}

#[test]
fn the_eyedropper_samples_the_source_in_normal_view_and_refuses_a_transparent_spot() {
    // The matte view once turned the sample white (the eyedropper's picture was drawn as the
    // matte); a hole in the clip's alpha is no colour (`effects-ui.js`: a mostly transparent
    // 3 × 3 block).
    let _serial = serial();
    let dir = common::scratch("fx-pick-alpha");
    let src = dir.join("holed.mov");
    if !src.exists() {
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "color=c=0xe01818:s=640x360:r=24000/1001:d=2,format=rgba,drawbox=x=200:y=100:w=240:h=160:color=black@0:t=fill:replace=1",
            "-c:v",
            "prores_ks",
            "-profile:v",
            "4444",
            "-pix_fmt",
            "yuva444p10le",
            src.to_str().unwrap(),
        ]);
    }
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let _clip = one_clip(&mut app, &src);
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    open_group(&mut h, "Chroma key");
    h.state_mut().effects.matte = true;
    let depth = h.state().doc.editor.undo_depth();
    // The hole: refused, nothing changes, the eyedropper still out.
    let picked = eyedrop(&mut h, 0.5, 0.5);
    let status = h.state().status.clone().map(|s| s.text).unwrap_or_default();
    println!("hole: picked {picked:?}, status {status:?}");
    assert_eq!(picked, None, "a transparent spot is no colour");
    assert!(status.contains("Click inside the selected clip"), "{status}");
    assert_eq!(h.state().doc.editor.undo_depth(), depth);
    // The red, with the matte view on: red, not the matte's white.
    let picked = eyedrop(&mut h, 0.1, 0.1).expect("a colour was picked");
    let got = splice_app::effects::parse_hex(&picked);
    println!("red: picked {got:?}");
    assert!(got[0] > 190 && got[1] < 50 && got[2] < 50, "the source's red, not the matte: {got:?}");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one edit");
    assert!(h.state().effects.matte, "the matte view stays on");
}

/// Waits until the monitor shows the matte view (grey: r = g = b at the picture's centre).
fn matte(h: &mut Harness<'_, SpliceApp>) -> (u32, u32, Vec<u8>) {
    h.state_mut().effects.matte = true;
    let gpu = h.state().gpu.clone().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        h.step();
        let m = h.state().program.view.read_display(&gpu).unwrap();
        let c = h.state_mut().picture_point(0.5, 0.5).unwrap();
        let px = monitor_at(h, &m, c);
        if px[0] == px[1] && px[1] == px[2] && px[0] > 200 {
            settle(h);
            return h.state().program.view.read_display(&gpu).unwrap();
        }
        assert!(Instant::now() < deadline, "no matte view: {px:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn an_expanded_mask_s_outline_and_handles_are_on_the_edge_it_draws_and_hide_with_the_group() {
    // Expansion moves the drawn edge (a grown rectangle rounds its corners); the outline and the
    // handles once stayed on the box.
    let _serial = serial();
    let dir = common::scratch("fx-expand");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &m.prores);
    turned_beside_a_locked_track(&mut app, &clip);
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    open_group(&mut h, "Masks");
    h.get_by_label("+ Rectangle").click();
    h.step();
    h.step();
    for (prop, value) in [("mask.0.expansion", 24.0), ("mask.0.feather", 0.0)] {
        h.state_mut().run(Command::Key { clip: clip.clone(), prop, edit: KeyEdit::Value(value) }).unwrap();
    }
    settle(&mut h);
    let mon = matte(&mut h);
    shoot(&mut h, "fx-10-expanded");
    let centre = handle(&mut h, Handle::Move);
    let at = |h: &Harness<'_, SpliceApp>, p: Pos2, d: f32| {
        let dir = (p - centre).normalized();
        (monitor_at(h, &mon, p - dir * d)[0], monitor_at(h, &mon, p + dir * d)[0])
    };
    let mut bad = Vec::new();
    for which in [Handle::Size(1.0, 1.0), Handle::Size(-1.0, -1.0), Handle::Size(1.0, -1.0), Handle::Expansion] {
        let p = handle(&mut h, which);
        let (inside, outside) = at(&h, p, 5.0);
        println!("{which:?} at {p:?}: inside {inside}, outside {outside}");
        if inside < 200 || outside > 50 {
            bad.push(format!("{which:?}: inside {inside}, outside {outside}"));
        }
    }
    let outline = h.state_mut().mask_outline().expect("an outline");
    let points: Vec<Pos2> = outline.iter().flatten().copied().step_by(7).collect();
    assert!(points.len() > 20, "{} outline points", points.len());
    for p in &points {
        let (inside, outside) = at(&h, *p, 5.0);
        if inside < 200 || outside > 50 {
            bad.push(format!("outline {p:?}: inside {inside}, outside {outside}"));
        }
    }
    assert!(bad.is_empty(), "handles or outline off the drawn edge: {bad:?}");
    // A size drag from the grown corner keeps the box's size where the pointer is: no jump.
    let w0 = mask_value(&h, &clip, "width");
    let from = handle(&mut h, Handle::Size(1.0, 1.0));
    drag(&mut h, from, from + egui::vec2(0.5, 0.0));
    let w1 = mask_value(&h, &clip, "width");
    assert!((w1 - w0).abs() < 1.0, "grabbing the corner moved the width from {w0} to {w1}");
    // Folded: no handles, and a drag where one was changes nothing.
    open_group(&mut h, "Masks");
    assert!(h.state_mut().mask_handles().is_none(), "the handles hide with the Masks group");
    let depth = h.state().doc.editor.undo_depth();
    drag(&mut h, from, from + egui::vec2(60.0, 40.0));
    assert_eq!(h.state().doc.editor.undo_depth(), depth, "no handle to drag");
    assert_eq!(mask_value(&h, &clip, "width"), w1);
}

#[test]
fn the_overlay_maps_anamorphic_pictures_and_adjustment_windows_as_the_compositor_draws_them() {
    // 720 × 576 at 64:45 is a 16:9 picture: it fills a 1280 × 720 frame (once mapped at square
    // pixels, 900 wide). An adjustment's masks are in the frame, whatever its own transform.
    let _serial = serial();
    let dir = common::scratch("fx-anamorphic");
    let src = dir.join("pal-wide.mov");
    if !src.exists() {
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=720x576:r=25:d=2,setsar=64/45",
            "-c:v",
            "prores_ks",
            "-profile:v",
            "1",
            src.to_str().unwrap(),
        ]);
    }
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &src);
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    open_group(&mut h, "Masks");
    h.get_by_label("+ Rectangle").click();
    h.step();
    h.step();
    h.state_mut().run(Command::Key { clip: clip.clone(), prop: "mask.0.feather", edit: KeyEdit::Value(0.0) }).unwrap();
    settle(&mut h);
    let rect = h.state().program_rect.unwrap();
    let left = h.state_mut().picture_point(0.0, 0.5).unwrap();
    let right = h.state_mut().picture_point(1.0, 0.5).unwrap();
    println!("monitor {rect:?}; picture from {left:?} to {right:?}");
    assert!((right.x - left.x - rect.width()).abs() <= 2.0, "the picture fills the frame's width");
    let corner = handle(&mut h, Handle::Size(1.0, 1.0));
    assert!((corner.x - (rect.min.x + 0.75 * rect.width())).abs() <= 2.0, "a half-width mask: {corner:?}");
    // The drawn edge is there too.
    let mon = matte(&mut h);
    let y = rect.min.y + 0.5 * rect.height();
    let (inside, outside) = (
        monitor_at(&h, &mon, Pos2::new(rect.min.x + 0.72 * rect.width(), y))[0],
        monitor_at(&h, &mon, Pos2::new(rect.min.x + 0.78 * rect.width(), y))[0],
    );
    assert!(inside > 200 && outside < 50, "drawn edge at three quarters: {inside} {outside}");
    h.state_mut().effects.matte = false;
    // An adjustment clip above, scaled and moved, its mask a window of the frame.
    let hour = serde_json::to_value(Time::from_secs_f64(3600.0).unwrap()).unwrap();
    let adj = serde_json::json!({"id": "adj", "name": "Adjustment", "src": "", "type": "video", "duration": hour,
        "nativeGenerator": 1414680150, "adjustment": true});
    let layer = like(
        h.state(),
        &clip,
        serde_json::json!({"id": "adj-1", "mediaId": "adj", "track": 2, "linkGroup": null,
            "transform": {"scale": 50, "x": 20, "y": 10}, "color": {"saturation": 0},
            "effects": {"masks": [{"shape": "rectangle", "x": 50, "y": 50, "width": 50, "height": 50, "feather": 0}]}}),
    );
    reshape(h.state_mut(), &[], vec![layer], vec![adj], &[]);
    let adj_id = ClipId::from("adj-1");
    h.state_mut().run(Command::Select(vec![adj_id], SelectMode::Replace)).unwrap();
    h.state_mut().effects.mask = Some(0);
    settle(&mut h);
    for _ in 0..4 {
        h.step();
    }
    let corner = handle(&mut h, Handle::Size(1.0, 1.0));
    let want = Pos2::new(rect.min.x + 0.75 * rect.width(), rect.min.y + 0.75 * rect.height());
    println!("adjustment window corner {corner:?}, the frame's three quarters {want:?}");
    assert!(corner.distance(want) <= 2.0, "the window is in the frame, not the adjustment's transform");
    shoot(&mut h, "fx-11-adjustment-window");
}

/// A second shaking clip (another file, so another analysis).
fn shaky_b(dir: &std::path::Path) -> std::path::PathBuf {
    let f = dir.join("shaky-b.mp4");
    if !f.exists() {
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=640x360:r=24000/1001:d=1.2",
            "-vf",
            "crop=600:330:20+10*cos(t*6):15+12*sin(t*8),scale=640:360",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "24",
            f.to_str().unwrap(),
        ]);
    }
    f
}

/// A clip given an analysis the store does not have (its status is asked, and answered).
fn with_an_unknown_analysis(app: &mut SpliceApp, clip: &ClipId) {
    reshape(
        app,
        &[(clip, serde_json::json!({"effects": {"stabilize": {"analysis": "0".repeat(32), "source": [0.0, 1.2]}}}))],
        vec![],
        vec![],
        &[],
    );
}

#[test]
fn an_analysis_queued_behind_another_clip_s_status_still_redraws_the_paused_monitor_when_it_ends() {
    // The worker busy answering clip A's status while B's analysis is asked for: it once saw B
    // "ended" before B started, reported that end too early, and B's real end was never
    // reported (B's monitor kept the untreated picture and "being analyzed").
    let _serial = serial();
    let dir = common::scratch("fx-stab-race");
    let (a_file, b_file) = (shaky(&dir), shaky_b(&dir));
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let a = one_clip(&mut app, &a_file);
    app.run(Command::Import(vec![b_file.clone()])).unwrap();
    common::wait_probes(&mut app);
    let b_media = common::media_id(&app, &b_file);
    app.run(Command::OpenSource(b_media)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let b = app
        .doc
        .project()
        .clips
        .iter()
        .filter(|c| c.kind == ClipKind::Video)
        .map(|c| c.id.clone())
        .find(|id| *id != a)
        .unwrap();
    with_an_unknown_analysis(&mut app, &a);
    app.run(Command::Select(vec![a.clone()], SelectMode::Replace)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    // A's status question held in the worker.
    h.state_mut().hold_stabilise_status(true);
    open_group(&mut h, "Stabilization");
    for _ in 0..10 {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    // B under the paused playhead, its analysis asked for behind A's question.
    let b_start = h.state().doc.project().clip(&b).unwrap().start;
    h.state_mut().run(Command::Seek(b_start + rate().frames(12))).unwrap();
    h.state_mut().run(Command::Select(vec![b.clone()], SelectMode::Replace)).unwrap();
    h.state_mut().run(Command::Analyse(b.clone())).unwrap();
    let depth = h.state().doc.editor.undo_depth();
    for _ in 0..20 {
        h.step();
        std::thread::sleep(Duration::from_millis(15));
    }
    h.state_mut().hold_stabilise_status(false);
    let cb = h.state().doc.project().clip(&b).cloned().unwrap();
    wait_state(&mut h, &b, "B's analysis", 300, |s| matches!(s, StabiliseState::Done(_)));
    println!("B: {:?}", h.state_mut().stabilise_state(&cb));
    // The paused monitor draws B stabilised, with nothing changed in the project.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        h.step();
        let notices: Vec<String> = h.state().program.renderer.notices().iter().map(ToString::to_string).collect();
        if h.state().program.last == Drawn::Picture && !notices.iter().any(|n| n.to_lowercase().contains("stabili")) {
            break;
        }
        assert!(Instant::now() < deadline, "the monitor still shows B before its analysis: {notices:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(h.state().doc.editor.undo_depth(), depth, "the project did not change");
    assert!(h.state().analyses_running().is_empty());
    shoot(&mut h, "fx-13-queued-analysis-ended");
}

#[test]
fn the_stabilisation_panel_looks_for_no_file_on_the_interface_thread_as_it_redraws() {
    // Its status once found the clip's file (a stat of the media) on every pointer move.
    let _serial = serial();
    let dir = common::scratch("fx-stab-io");
    let file = shaky(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &file);
    with_an_unknown_analysis(&mut app, &clip);
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    open_group(&mut h, "Stabilization");
    let c = h.state().doc.project().clip(&clip).cloned().unwrap();
    let state = answered_state(h.state_mut(), &c, |_| true);
    println!("state {state:?}");
    // Asked directly: no lookup at all.
    let before = splice_app::document::resolved_on_this_thread();
    for _ in 0..100 {
        let _ = h.state_mut().stabilise_state(&c);
    }
    assert_eq!(splice_app::document::resolved_on_this_thread() - before, 0, "the status looked for the clip's file");
    // Redrawn with the pointer moving over the open group: no more lookups than with it folded
    // (the bins list finds its rows' files as it draws; the stabilisation adds none).
    let redraws = |h: &mut Harness<'_, SpliceApp>| {
        let at = h.get_all_by_label_contains("Stabilization").next().unwrap().rect().center();
        let before = splice_app::document::resolved_on_this_thread();
        for i in 0..40 {
            h.event(Event::PointerMoved(at + egui::vec2((i % 7) as f32 * 9.0, (i % 5) as f32 * 11.0)));
            h.step();
            std::thread::sleep(Duration::from_millis(15));
        }
        splice_app::document::resolved_on_this_thread() - before
    };
    let open = redraws(&mut h);
    open_group(&mut h, "Stabilization");
    let folded = redraws(&mut h);
    println!("lookups over 40 redraws: open {open}, folded {folded}");
    assert!(open <= folded, "the open group looked for files: {open} lookups open, {folded} folded");
}

/// The status worker's thread counters (Linux): voluntary context switches and read calls, summed
/// over its threads (`None` elsewhere).
fn worker_counters() -> Option<(u64, u64)> {
    let tasks = std::fs::read_dir("/proc/self/task").ok()?;
    let mut found = false;
    let (mut switches, mut reads) = (0u64, 0u64);
    for t in tasks.flatten() {
        let comm = std::fs::read_to_string(t.path().join("comm")).unwrap_or_default();
        if comm.trim() != splice_app::stabilise::WORKER {
            continue;
        }
        found = true;
        let field = |text: &str, key: &str| {
            text.lines().find_map(|l| l.strip_prefix(key)).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0)
        };
        let status = std::fs::read_to_string(t.path().join("status")).unwrap_or_default();
        switches += field(&status, "voluntary_ctxt_switches:");
        let io = std::fs::read_to_string(t.path().join("io")).unwrap_or_default();
        reads += field(&io, "syscr:");
    }
    found.then_some((switches, reads))
}

/// Three idle seconds of the interface (the playhead paused, the pointer still): what the
/// status worker did meanwhile (its disk calls, and on Linux its wake-ups and read calls).
fn idle(h: &mut Harness<'_, SpliceApp>) -> (u64, Option<(u64, u64)>) {
    let (disk, counters) = (h.state().stabilise_disk_calls(), worker_counters());
    for _ in 0..30 {
        h.step();
        std::thread::sleep(Duration::from_millis(100));
    }
    let after = worker_counters();
    let delta = counters.zip(after).map(|(a, b)| (b.0 - a.0, b.1 - a.1));
    (h.state().stabilise_disk_calls() - disk, delta)
}

#[test]
fn an_idle_status_worker_with_a_finished_analysis_touches_no_file() {
    // It once asked every analysis the clips use about itself every 200 ms: a finished one's
    // record was read and parsed and its file looked at again and again (15 times in 3 s).
    let _serial = serial();
    let dir = common::scratch("fx-stab-idle");
    let short = dir.join("shaky-short.mp4");
    if !short.exists() {
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:r=24000/1001:d=0.5",
            "-vf",
            "crop=300:165:10+6*sin(t*7):8+5*cos(t*9),scale=320:180",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            short.to_str().unwrap(),
        ]);
    }
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &short);
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    open_group(&mut h, "Stabilization");
    h.get_by_label("Analyze").click();
    h.step();
    wait_state(&mut h, &clip, "the analysis", 120, |s| matches!(s, StabiliseState::Done(_)));
    settle(&mut h);
    // The first answer is in; idle, open: nothing.
    let (disk, counters) = idle(&mut h);
    println!("idle, open: disk calls {disk}, worker (wake-ups, reads) {counters:?}");
    assert_eq!(disk, 0, "the worker looked at the disk while idle (group open)");
    if let Some((wakes, reads)) = counters {
        assert_eq!((wakes, reads), (0, 0), "the worker woke {wakes} times and read {reads} times while idle");
    }
    // Folded: nothing either.
    open_group(&mut h, "Stabilization");
    let (disk, counters) = idle(&mut h);
    println!("idle, folded: disk calls {disk}, worker (wake-ups, reads) {counters:?}");
    assert_eq!(disk, 0, "the worker looked at the disk while idle (group folded)");
    if let Some((wakes, reads)) = counters {
        assert_eq!((wakes, reads), (0, 0), "the worker woke {wakes} times and read {reads} times while idle");
    }
    // Opened again: worked out once more (the user looks), then idle again.
    let before = h.state().stabilise_disk_calls();
    open_group(&mut h, "Stabilization");
    step_until(&mut h, "the answer asked again", |a| a.stabilise_disk_calls() > before);
    let c = h.state().doc.project().clip(&clip).cloned().unwrap();
    assert!(matches!(h.state_mut().stabilise_state(&c), StabiliseState::Done(_)));
    let (disk, _) = idle(&mut h);
    assert_eq!(disk, 0, "asked again more than once");
}

/// A running analysis belongs to its clip wherever the clip is in the document: stepping the clip
/// into a compound clip (or into a nest, which leaves the open sequence) does not cancel it.
#[test]
fn an_analysis_of_a_clip_in_a_nest_is_not_cancelled() {
    let _serial = serial();
    let dir = common::scratch("fx-stab-nest");
    let shaky = shaky(&dir);
    let mut app = common::app(&dir);
    let clip = one_clip(&mut app, &shaky);
    app.run(Command::Analyse(clip.clone())).unwrap();
    let id = app
        .doc
        .project()
        .clip(&clip)
        .and_then(|c| c.effects.clone())
        .and_then(|e| e.stabilize)
        .unwrap()
        .analysis
        .unwrap();
    let started = Instant::now();
    while app.analyses_running().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(30), "the analysis did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(app.analyses_running(), vec![id.clone()]);
    app.run(Command::Nest("Compound".into())).unwrap();
    assert!(app.doc.project().clip(&clip).is_none(), "the clip is in the nest now");
    // Each frame, for as long as the analysis takes.
    let deadline = Instant::now() + Duration::from_secs(300);
    while !app.analyses_running().is_empty() {
        app.effects_housekeeping();
        assert!(Instant::now() < deadline, "the analysis did not end");
        std::thread::sleep(Duration::from_millis(20));
    }
    let store = app.stabilize_store();
    assert!(store.join(&id).join("native-motion.json").is_file(), "it ran to its end");
}
