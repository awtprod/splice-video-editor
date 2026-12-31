//! Titles through scripted interface sessions on the software GPU: made from the Edit menu, the
//! shortcut and the bins (each one edit, above the video tracks, selected), their text, size,
//! typeface, anchor, alignment, outline and colours edited in the inspector (one edit each),
//! undone and redone, saved and reopened, and exported as the program monitor shows them.

mod common;

use std::time::{Duration, Instant};

use common::gui::{control, gpu_app, harness, press, shoot, step_until, type_text};
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::Command;
use splice_app::export::{ExportSettings, Mixdown, Span};
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_model::edit::titles::TitlePatch;
use splice_model::schema::{ClipKind, TrackRef};
use splice_model::{ClipId, FrameRate, Time};

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn titles(app: &SpliceApp) -> Vec<(ClipId, TrackRef, Time)> {
    app.doc
        .project()
        .clips
        .iter()
        .filter(|c| c.kind == ClipKind::Title)
        .map(|c| (c.id.clone(), c.track, c.start))
        .collect()
}

fn style(app: &SpliceApp, id: &ClipId) -> serde_json::Map<String, serde_json::Value> {
    let c = app.doc.project().clip(id).cloned().unwrap();
    c.title_style.as_ref().and_then(|v| v.as_object()).cloned().unwrap_or_default()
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

/// Brings the control labelled `label` into view and clicks it.
fn reveal(h: &mut Harness<'_, SpliceApp>, label: &str) {
    h.get_by_label(label).scroll_to_me();
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label(label).click();
    h.step();
    h.step();
}

/// Types `text` into the number field labelled `label` and presses Enter.
fn set_number(h: &mut Harness<'_, SpliceApp>, label: &str, text: &str) {
    reveal(h, label);
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, text);
    press(h, Modifiers::NONE, Key::Enter);
    h.step();
}

fn pick(h: &mut Harness<'_, SpliceApp>, combo: &str, option: &str) {
    reveal(h, combo);
    h.get_all_by_label(option).last().expect("the option").click();
    h.step();
    h.step();
}

fn display_code(signal: u8) -> f64 {
    let l = (f64::from(signal) / 255.0).powf(2.4);
    let e = if l <= 0.0031308 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
    e * 255.0
}

/// The frame at the playhead exported (ProRes, Rec. 709 video range), decoded to R'G'B'.
fn export_frame(h: &mut Harness<'_, SpliceApp>, dir: &std::path::Path, name: &str) -> Vec<u8> {
    h.state_mut().focus = splice_app::app::Focus::Program;
    h.state_mut().run(Command::Action(Action::MarkIn)).unwrap();
    h.state_mut().run(Command::Action(Action::MarkOut)).unwrap();
    let out = dir.join(format!("{name}.mov"));
    let mut s = ExportSettings::new(name, dir);
    s.path = out.clone();
    s.span = Span::InOut;
    s.mixdown = Mixdown::None;
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(h, "the export", |a| a.export.is_none());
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

/// The light in each band of rows (a fraction of the frame each), as the mean of R'G'B' display
/// codes: the monitor's (RGBA, any size) and the export's (RGB, 1280×720).
fn bands(monitor: &(u32, u32, Vec<u8>), export: &[u8], rows: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let (mw, mh, md) = monitor;
    let mean = |w: usize, h: usize, px: usize, at: &dyn Fn(usize) -> f64, (a, b): (f64, f64)| {
        let (y0, y1) = ((a * h as f64) as usize, (b * h as f64) as usize);
        let mut sum = 0.0;
        for y in y0..y1 {
            for x in 0..w {
                let i = (y * w + x) * px;
                sum += at(i) + at(i + 1) + at(i + 2);
            }
        }
        sum / ((y1 - y0) * w * 3) as f64
    };
    rows.iter()
        .map(|r| {
            let m = mean(*mw as usize, *mh as usize, 4, &|i| f64::from(md[i]), *r);
            let e = mean(1280, 720, 3, &|i| display_code(export[i]), *r);
            (m, e)
        })
        .collect()
}

/// The mean colour of the lit pixels (any channel over 100) in the rows `(a, b)` of the export.
fn ink(export: &[u8], (a, b): (f64, f64)) -> [f64; 3] {
    let (mut sum, mut n) = ([0.0f64; 3], 0.0f64);
    for y in (a * 720.0) as usize..(b * 720.0) as usize {
        for x in 0..1280 {
            let i = (y * 1280 + x) * 3;
            if export[i..i + 3].iter().any(|v| *v > 100) {
                for k in 0..3 {
                    sum[k] += f64::from(export[i + k]);
                }
                n += 1.0;
            }
        }
    }
    sum.map(|v| v / n.max(1.0))
}

#[test]
fn a_title_is_made_edited_undone_saved_reopened_and_exported_as_the_monitor_shows() {
    let _serial = serial();
    let dir = common::scratch("titles-make");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Titles".into(), width: 1280, height: 720, rate }).unwrap();
    app.show_tab(Tab::Inspector);
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    for _ in 0..4 {
        h.step();
    }
    let depth = h.state().doc.editor.undo_depth();
    // The Edit menu: V4 (above every video track), at the playhead, four seconds, selected.
    h.get_by_label("Edit").click();
    h.step();
    h.step();
    h.get_all_by_label_contains("New title").next().expect("the menu item").click();
    for _ in 0..3 {
        h.step();
    }
    let made = titles(h.state());
    assert_eq!(made.len(), 1, "one from the menu");
    assert_eq!(made[0].1, TrackRef::video(4).unwrap(), "V4 at least");
    assert_eq!(made[0].2, Time::ZERO);
    let id = made[0].0.clone();
    assert_eq!(h.state().selection.iter().cloned().collect::<Vec<_>>(), vec![id.clone()], "selected");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one edit");
    let c = h.state().doc.project().clip(&id).cloned().unwrap();
    assert_eq!(c.title.as_deref(), Some("Your title"));
    assert_eq!(c.duration, rate.frames(96), "four seconds of whole frames");
    // The shortcut and the bins' Title button: each one more, stepping over the one there.
    press(&mut h, Modifiers::COMMAND, Key::T);
    assert_eq!(titles(h.state()).len(), 2, "one from the shortcut");
    assert_eq!(titles(h.state())[1].1, TrackRef::video(5).unwrap(), "over the title on V4");
    h.state_mut().show_tab(Tab::Bins);
    h.step();
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Title").click();
    for _ in 0..3 {
        h.step();
    }
    assert_eq!(titles(h.state()).len(), 3, "one from the bins");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 3, "one edit each");
    for _ in 0..2 {
        h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    }
    assert_eq!(titles(h.state()).len(), 1);
    h.state_mut().run(Command::Select(vec![id.clone()], splice_app::commands::SelectMode::Replace)).unwrap();
    h.state_mut().show_tab(Tab::Inspector);
    h.step();
    h.step();
    // The inspector: the transform of any picture, and no name field (its text is the name).
    assert!(h.query_by_label("Scale").is_some() && h.query_by_label("Name").is_none(), "a transform, no name");
    let depth = h.state().doc.editor.undo_depth();
    // The text, on two lines: committed when the field is left.
    control(&h, "Text").click();
    h.step();
    press(&mut h, Modifiers::COMMAND, Key::A);
    type_text(&mut h, "Splice");
    press(&mut h, Modifiers::NONE, Key::Enter);
    type_text(&mut h, "titles");
    assert_eq!(h.state().doc.editor.undo_depth(), depth, "nothing while typing");
    set_number(&mut h, "Size", "14");
    let c = h.state().doc.project().clip(&id).cloned().unwrap();
    assert_eq!(c.title.as_deref(), Some("Splice\ntitles"), "two lines");
    assert_eq!(style(h.state(), &id).get("fontSize").and_then(|v| v.as_f64()), Some(14.0));
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 2, "one edit each");
    set_number(&mut h, "Vertical anchor", "40");
    set_number(&mut h, "Horizontal anchor", "10");
    set_number(&mut h, "Outline", "3");
    pick(&mut h, "Text alignment", "left");
    pick(&mut h, "Typeface", "IBM Plex Mono");
    // A colour picked (the picker's own drag is covered by its commit-on-release rule).
    h.state_mut()
        .run(Command::SetTitle(
            id.clone(),
            Box::new(TitlePatch { color: Some("#ffcc00".into()), ..Default::default() }),
        ))
        .unwrap();
    let s = style(h.state(), &id);
    assert_eq!(s.get("y").and_then(|v| v.as_f64()), Some(40.0));
    assert_eq!(s.get("x").and_then(|v| v.as_f64()), Some(10.0));
    assert_eq!(s.get("strokeWidth").and_then(|v| v.as_f64()), Some(3.0));
    assert_eq!(s.get("align").and_then(|v| v.as_str()), Some("left"));
    assert_eq!(s.get("fontFamily").and_then(|v| v.as_str()), Some("IBM Plex Mono"));
    assert_eq!(s.get("color").and_then(|v| v.as_str()), Some("#ffcc00"));
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 8, "one edit each");
    // One this computer lacks is kept and said to be drawn in DM Sans.
    let elsewhere = TitlePatch { font: Some("Font Of Another Computer".into()), ..Default::default() };
    h.state_mut().run(Command::SetTitle(id.clone(), Box::new(elsewhere))).unwrap();
    step_until(&mut h, "the computer's fonts", |_| splice_engine::fonts::fonts().ready().is_some());
    h.step();
    assert!(h.query_by_label_contains("is not on this computer").is_some(), "the fallback is said");
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert_eq!(style(h.state(), &id).get("fontFamily").and_then(|v| v.as_str()), Some("IBM Plex Mono"), "undone");
    // Undo and redo one edit.
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert!(style(h.state(), &id).get("color").is_none(), "the colour undone");
    h.state_mut().run(Command::Action(Action::Redo)).unwrap();
    assert_eq!(style(h.state(), &id).get("color").and_then(|v| v.as_str()), Some("#ffcc00"), "redone");
    // Opacity is the inspector's own row (the clip's opacity).
    set_number(&mut h, "Opacity", "80");
    assert_eq!(h.state().doc.project().clip(&id).unwrap().opacity, Some(80.0));
    // Saved and reopened: the same project.
    let path = dir.join("titles.splice");
    h.state_mut().run(Command::SaveAs(path.clone())).unwrap();
    common::settle(h.state_mut());
    let saved = h.state().doc.project().clone();
    let mut again = common::app(&dir);
    again.run(Command::Open(path)).unwrap();
    assert_eq!(*again.doc.project(), saved, "reopened as saved");
    // The safe areas, and the monitor at one second.
    reveal(&mut h, "Show title and action safe areas");
    assert!(h.state().safe_areas, "the safe areas on");
    h.state_mut().run(Command::Seek(Time::from_secs(1))).unwrap();
    settle(&mut h);
    shoot(&mut h, "title-01-inspector");
    // The monitor and the export agree band by band: black above the text, the text's light
    // in the rows it covers (y 40 %, 14 % high, two lines), black below.
    let gpu = h.state().gpu.clone().unwrap();
    let monitor = h.state().program.view.read_display(&gpu).unwrap();
    let export = export_frame(&mut h, &dir, "title");
    let rows = [(0.0, 0.2), (0.25, 0.55), (0.65, 1.0)];
    let b = bands(&monitor, &export, &rows);
    println!("bands (monitor, export): {b:?}");
    assert!(b[0].0 < 2.0 && b[0].1 < 2.0, "black above: {b:?}");
    assert!(b[2].0 < 2.0 && b[2].1 < 2.0, "black below: {b:?}");
    assert!(b[1].0 > 1.5 && b[1].1 > 1.5, "the text: {b:?}");
    assert!((b[1].0 - b[1].1).abs() <= b[1].1 * 0.08, "the monitor and the export carry the same light: {b:?}");
    // Its colour (#ffcc00 at 80 %: red over blue) and its anchor (left-aligned at 10 %: nothing
    // in the right third).
    let top = ink(&export, (0.25, 0.55));
    println!("the text's colour: {top:?}");
    assert!(top[0] > 140.0 && top[0] > top[1] && top[2] < top[1] - 60.0, "yellow text: {top:?}");
    let right: f64 =
        (0..720).filter(|y| (180..400).contains(y)).map(|y| f64::from(export[(y * 1280 + 1100) * 3])).sum();
    assert!(right < 1.0, "left-aligned at 10 %: nothing at the right");
}

#[test]
fn a_title_on_a_locked_track_or_out_of_range_is_refused_and_unchanged() {
    let _serial = serial();
    let dir = common::scratch("titles-refuse");
    let mut app = common::app(&dir);
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Refuse".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    let id = titles(&app)[0].0.clone();
    let before = app.doc.project().clone();
    for bad in [
        TitlePatch { size: Some(150.0), ..Default::default() },
        TitlePatch { x: Some(-1.0), ..Default::default() },
        TitlePatch { stroke_width: Some(9.0), ..Default::default() },
        TitlePatch { align: Some("justify".into()), ..Default::default() },
        TitlePatch { color: Some("yellow".into()), ..Default::default() },
        TitlePatch { text: Some("x".repeat(501)), ..Default::default() },
    ] {
        assert!(app.run(Command::SetTitle(id.clone(), Box::new(bad.clone()))).is_err(), "refused: {bad:?}");
    }
    assert_eq!(*app.doc.project(), before, "nothing changed");
}
