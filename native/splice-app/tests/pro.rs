//! The editing features an editor coming from Premiere or Resolve expects, through scripted
//! interface sessions on the software GPU: the colour page (grade, LUT, keyframes, copy and
//! paste, before and after) with live scopes, keyframes in the inspector, the multicam viewer,
//! timeline interchange and the Resolve save, trim mode, markers and the mixer.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, shoot, step_until};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, KeyEdit, SelectMode};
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

/// A 720p sequence of the colour bars clip, `n` times on V1.
fn bars(app: &mut SpliceApp, m: &common::Media, n: usize) -> Vec<ClipId> {
    app.run(Command::NewProject { name: "Pro".into(), width: 1280, height: 720, rate: rate() }).unwrap();
    app.run(Command::Import(vec![m.h264.clone()])).unwrap();
    common::wait_probes(app);
    let id = common::media_id(app, &m.h264);
    app.run(Command::OpenSource(id)).unwrap();
    for _ in 0..n {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let mut v: Vec<_> = app.doc.project().clips.iter().filter(|c| c.kind == ClipKind::Video).cloned().collect();
    v.sort_by_key(|c| c.start);
    v.into_iter().map(|c| c.id.clone()).collect()
}

/// Waits until the paused program monitor shows the playhead's frame of the current project.
fn settle(h: &mut Harness<'_, SpliceApp>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        h.step();
        let a = h.state();
        if a.program.last != Drawn::Waiting && a.program.renderer.shown() == Some((a.doc.editor.time, false)) {
            // One more frame so a project change asked this frame is drawn too.
            h.step();
            h.step();
            let a = h.state();
            if a.program.last != Drawn::Waiting {
                return;
            }
        }
        assert!(Instant::now() < deadline, "the program monitor did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Mean R, G, B of a monitor picture (RGBA rows).
fn mean(px: &(u32, u32, Vec<u8>)) -> [f64; 3] {
    let (w, h, d) = px;
    let mut s = [0.0; 3];
    let mut n = 0.0;
    for y in (h / 4)..(h * 3 / 4) {
        for x in (w / 8)..(w * 7 / 8) {
            let i = ((y * w + x) * 4) as usize;
            for c in 0..3 {
                s[c] += f64::from(d[i + c]);
            }
            n += 1.0;
        }
    }
    s.map(|v| v / n)
}

/// The display code of an 8-bit signal code on the monitor (BT.1886 to light, then sRGB).
fn display_code(signal: f64) -> f64 {
    let l = (signal / 255.0).clamp(0.0, 1.0).powf(2.4);
    let e = if l <= 0.0031308 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
    e * 255.0
}

/// The signal code a display code shows.
fn signal_code(display: f64) -> f64 {
    let e = display / 255.0;
    let l = if e <= 0.04045 { e / 12.92 } else { ((e + 0.055) / 1.055).powf(2.4) };
    l.powf(1.0 / 2.4) * 255.0
}

fn pixels(h: &Harness<'_, SpliceApp>) -> (u32, u32, Vec<u8>) {
    let gpu = h.state().gpu.clone().unwrap();
    h.state().program.view.read_display(&gpu).expect("the monitor's picture")
}

fn monitor(h: &Harness<'_, SpliceApp>) -> [f64; 3] {
    let gpu = h.state().gpu.clone().unwrap();
    mean(&h.state().program.view.read_display(&gpu).expect("the monitor's picture"))
}

fn luma(c: [f64; 3]) -> f64 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn write_invert_cube(path: &Path) {
    let mut t = String::from("TITLE \"invert\"\nLUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                t.push_str(&format!("{} {} {}\n", 1 - r, 1 - g, 1 - b));
            }
        }
    }
    std::fs::write(path, t).unwrap();
}

#[test]
fn the_colour_page_grades_with_luts_keyframes_copy_paste_and_before_after() {
    let _serial = serial();
    let dir = common::scratch("pro-colour");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clips = bars(&mut app, &m, 2);
    let (a, b) = (clips[0].clone(), clips[1].clone());
    app.run(Command::Select(vec![a.clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Colour);
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    settle(&mut h);
    let plain = monitor(&h);
    let plain_px = pixels(&h);
    shoot(&mut h, "pro-colour-page");

    // Exposure +1 stop through the page's command: brighter; undo and redo.
    let key = |prop, edit| Command::Key { clip: a.clone(), prop, edit };
    h.state_mut().run(key("exposure", KeyEdit::Value(1.0))).unwrap();
    settle(&mut h);
    let bright = monitor(&h);
    assert!(luma(bright) > luma(plain) + 15.0, "exposure +1: {bright:?} vs {plain:?}");
    h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    settle(&mut h);
    assert!((luma(monitor(&h)) - luma(plain)).abs() < 1.0, "undo leaves the clip ungraded");
    h.state_mut().run(Command::Action(splice_app::keymap::Action::Redo)).unwrap();
    settle(&mut h);
    assert!((luma(monitor(&h)) - luma(bright)).abs() < 1.0);

    // Bypass from the page's checkbox shows the clip ungraded, one undo step.
    h.get_by_label("Bypass").click();
    h.step();
    settle(&mut h);
    assert!((luma(monitor(&h)) - luma(plain)).abs() < 1.0, "bypass shows the clip ungraded");
    let c = h.state().doc.project().clip(&a).unwrap().color.clone().unwrap();
    assert_eq!(c.grade.as_ref().and_then(|g| g.bypass), Some(true));
    h.get_by_label("Bypass").click();
    h.step();
    settle(&mut h);

    // A look LUT (an inverting .cube) and its intensity.
    h.state_mut().run(Command::SetColour(a.clone(), None)).unwrap();
    let cube = dir.join("invert.cube");
    write_invert_cube(&cube);
    h.state_mut().run(Command::LoadLut(a.clone(), cube.clone())).unwrap();
    settle(&mut h);
    // Each pixel shows the inverse of its signal.
    let inv_px = pixels(&h);
    let (w, hh, _) = plain_px;
    let mut err = 0.0;
    let mut n = 0.0;
    for y in (hh / 4..hh * 3 / 4).step_by(7) {
        for x in (w / 8..w * 7 / 8).step_by(7) {
            let i = ((y * w + x) * 4) as usize;
            for c in 0..3 {
                let want = display_code(255.0 - signal_code(f64::from(plain_px.2[i + c])));
                err += (f64::from(inv_px.2[i + c]) - want).abs();
                n += 1.0;
            }
        }
    }
    assert!(err / n < 3.0, "the inverting LUT: mean error {:.2} codes", err / n);
    let mut col = h.state().doc.project().clip(&a).unwrap().color.clone().unwrap();
    assert_eq!(col.lut.as_ref().map(|l| splice_app::grade::lut_title(l)), Some("invert".to_string()));
    col.lut_intensity = Some(0.0);
    h.state_mut().run(Command::SetColour(a.clone(), Some(Box::new(col)))).unwrap();
    settle(&mut h);
    assert!((luma(monitor(&h)) - luma(plain)).abs() < 1.5, "intensity 0 shows the clip as it was");
    shoot(&mut h, "pro-colour-lut");

    // The LUT browser lists the folder's .cube files; a click applies one.
    h.state_mut().run(Command::BrowseLuts(dir.clone())).unwrap();
    h.state_mut().run(Command::SetColour(a.clone(), None)).unwrap();
    h.step();
    // Fold the sections above it, so the list is in view.
    for section in ["Basic", "Wheels", "Curves"] {
        h.get_by_label(section).click();
        h.step();
    }
    h.step();
    h.get_by_label("invert").click();
    h.step();
    h.step();
    assert!(h.state().doc.project().clip(&a).unwrap().color.as_ref().is_some_and(|c| c.lut.is_some()));

    // Copy the grade and paste it on the second clip.
    h.state_mut().run(key("saturation", KeyEdit::Value(40.0))).unwrap();
    h.step();
    h.get_by_label("Copy grade").click();
    h.step();
    h.state_mut().run(Command::PasteGrade(vec![b.clone()])).unwrap();
    let p = h.state().doc.project().clone();
    assert_eq!(p.clip(&a).unwrap().color, p.clip(&b).unwrap().color);

    // Grade keyframes: exposure 0 at the first frame, 2 a second later; eased.
    h.state_mut().run(Command::SetColour(a.clone(), None)).unwrap();
    h.state_mut().run(key("exposure", KeyEdit::Animate(true))).unwrap();
    h.state_mut().run(Command::Seek(rate().frames(24))).unwrap();
    h.state_mut().run(key("exposure", KeyEdit::Value(2.0))).unwrap();
    let clip = h.state().doc.project().clip(&a).unwrap().clone();
    let exposure = splice_app::grade::prop_named("exposure").unwrap();
    assert_eq!(splice_app::grade::keys(&clip, exposure).len(), 2);
    let mid = splice_app::grade::value_at(&clip, exposure, rate().frames(12));
    assert!((mid - 1.0).abs() < 0.05, "linear between the keys: {mid}");
    settle(&mut h);
    let late = monitor(&h);
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    h.state_mut().run(key("exposure", KeyEdit::Easing(Some("easeIn".into())))).unwrap();
    let clip = h.state().doc.project().clip(&a).unwrap().clone();
    assert!(splice_app::grade::value_at(&clip, exposure, rate().frames(12)) < 0.9, "ease in starts slowly");
    settle(&mut h);
    let early = monitor(&h);
    assert!(luma(late) > luma(early) + 15.0, "the grade follows its keys: {late:?} vs {early:?}");
    assert_eq!(splice_app::grade::neighbour(&clip, Some(exposure), Time::ZERO, true, rate().frame()), Some(rate().frames(24)));
    // A key outside a clip's own controls is refused in plain words.
    let e = h.state_mut().run(key("exposure", KeyEdit::Remove)).map(|_| ());
    assert!(e.is_ok());
    let e = h.state_mut().run(key("exposure", KeyEdit::Remove)).unwrap_err();
    assert_eq!(e, "There is no keyframe at the playhead.");

    // Before and after: the split draws the ungraded frame beside the graded one.
    h.state_mut().run(Command::Seek(rate().frames(24))).unwrap();
    h.get_by_label("Before/after").click();
    h.step();
    step_until(&mut h, "the before picture", |a| a.program.aux_before.is_some() && a.program.extra_view.presented > 0);
    settle(&mut h);
    let gpu = h.state().gpu.clone().unwrap();
    let before = mean(&h.state().program.extra_view.read_display(&gpu).unwrap());
    let after = monitor(&h);
    assert!((luma(before) - luma(plain)).abs() < 2.0, "before is ungraded: {before:?} vs {plain:?}");
    assert!(luma(after) > luma(before) + 15.0, "after is graded: {after:?}");
    shoot(&mut h, "pro-colour-before-after");
}

#[test]
fn scopes_follow_the_program_live_during_playback() {
    let _serial = serial();
    let dir = common::scratch("pro-scopes");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clips = bars(&mut app, &m, 3);
    app.run(Command::Select(vec![clips[0].clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Scopes);
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    settle(&mut h);
    step_until(&mut h, "scopes", |a| a.scopes.updates > 0);
    let d = h.state().scopes.data.clone().unwrap();
    assert!(d.samples > 0);
    assert_eq!(d.waveform.iter().map(|v| u64::from(*v)).sum::<u64>(), u64::from(d.samples));
    // Bars: seven picture-wide columns of colour, so the parade's red reaches the top.
    let levels = d.levels as usize;
    let top_red: u32 = (0..d.columns as usize).map(|c| d.parade[0][c * levels + levels * 3 / 4..(c + 1) * levels].iter().sum::<u32>()).sum();
    assert!(top_red > 0);
    shoot(&mut h, "pro-scopes-waveform");
    for kind in [splice_app::scopes::ScopeKind::Parade, splice_app::scopes::ScopeKind::Vectorscope, splice_app::scopes::ScopeKind::Histogram] {
        h.get_by_label(kind.label()).click();
        h.step();
        h.step();
        shoot(&mut h, &format!("pro-scopes-{}", kind.label().to_lowercase()));
    }
    // A grade changes what they measure.
    let before = h.state().scopes.updates;
    h.state_mut().run(Command::Key { clip: clips[0].clone(), prop: "saturation", edit: KeyEdit::Value(0.0) }).unwrap();
    step_until(&mut h, "new scopes", |a| a.scopes.updates > before);
    settle(&mut h);
    let grey = |a: &SpliceApp| {
        a.scopes.data.as_ref().is_some_and(|d| {
            // Grey lands in the centre cell or beside it (the monitor's half floats round).
            let n = d.vector_cells as usize;
            let (row, col) = (n - 1 - n / 2, n / 2);
            let near: u32 = (row - 1..=row + 1).flat_map(|r| (col - 1..=col + 1).map(move |c| (r, c))).map(|(r, c)| d.vector[r * n + c]).sum();
            near as f64 > 0.97 * d.samples as f64
        })
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !grey(h.state()) {
        h.step();
        if Instant::now() > deadline {
            let d = h.state().scopes.data.clone().unwrap();
            let n = d.vector_cells as usize;
            let (i, c) = d.vector.iter().enumerate().max_by_key(|(_, c)| **c).unwrap();
            panic!("vectorscope busiest cell row {} col {} holds {c} of {} samples", i / n, i % n, d.samples);
        }
    }
    // Live while playing: several measurements a second.
    step_until(&mut h, "the engine to warm", |a| a.program.renderer.warmed());
    let start = h.state().scopes.updates;
    h.state_mut().play_program(1.0);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(1500) {
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    h.state_mut().stop_program();
    let live = h.state().scopes.updates - start;
    assert!(live >= 4, "scopes while playing: {live} in 1.5 s");
}
