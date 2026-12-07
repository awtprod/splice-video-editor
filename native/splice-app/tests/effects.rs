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

#[test]
fn stabilisation_analyses_in_the_background_cancels_finishes_and_is_reused_after_reopening() {
    let _serial = serial();
    let dir = common::scratch("fx-stab");
    // A second of a shaking pattern: a debug build analyses it in some seconds, long enough
    // to cancel it while it runs.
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
    let deadline = Instant::now() + Duration::from_secs(20);
    let state = loop {
        let s = again.stabilise_state(&c);
        if s != StabiliseState::Checking || Instant::now() > deadline {
            break s;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(matches!(state, StabiliseState::Done(_)), "the cached analysis is used: {state:?}");
    let mut h = harness(again, Some(rs), [1600.0, 1200.0]);
    open_group(&mut h, "Stabilization");
    settle(&mut h);
    h.get_by_label("Analyze again");
    let after = std::fs::metadata(store.join(&id).join("native-motion.json")).unwrap().modified().unwrap();
    assert_eq!(mtime, after, "not analysed again");
    shoot(&mut h, "fx-08-reopened");
}
