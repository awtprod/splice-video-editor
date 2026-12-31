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
    assert_eq!(
        splice_app::grade::neighbour(&clip, Some(exposure), Time::ZERO, true, rate().frame()),
        Some(rate().frames(24))
    );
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
    let top_red: u32 = (0..d.columns as usize)
        .map(|c| d.parade[0][c * levels + levels * 3 / 4..(c + 1) * levels].iter().sum::<u32>())
        .sum();
    assert!(top_red > 0);
    shoot(&mut h, "pro-scopes-waveform");
    for kind in [
        splice_app::scopes::ScopeKind::Parade,
        splice_app::scopes::ScopeKind::Vectorscope,
        splice_app::scopes::ScopeKind::Histogram,
    ] {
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
            let near: u32 = (row - 1..=row + 1)
                .flat_map(|r| (col - 1..=col + 1).map(move |c| (r, c)))
                .map(|(r, c)| d.vector[r * n + c])
                .sum();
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

/// Two angles of one event: different pictures, the same sound, B's recording started 0.5 s
/// before A's (A's timecode is 12 frames later at 24 fps).
fn angles(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let a = dir.join("angle-a.mov");
    let b = dir.join("angle-b.mov");
    if a.exists() && b.exists() {
        return (a, b);
    }
    // Irregular bursts of noise: a sound with clear onsets to sync on.
    let rate = 48_000usize;
    let total = rate * 5;
    let mut x = 987_654_321u32;
    let mut rnd = || {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (x >> 8) as f32 / 16_777_216.0
    };
    let mut sound = vec![0.0f32; total];
    let mut t = 0usize;
    while t < total {
        let len = (rate as f32 * (0.05 + 0.25 * rnd())) as usize;
        let gap = (rate as f32 * (0.05 + 0.4 * rnd())) as usize;
        for s in sound.iter_mut().skip(t).take(len) {
            *s = (rnd() - 0.5) * 0.8;
        }
        t += len + gap;
    }
    let write = |path: &Path, samples: &[f32]| {
        let bytes: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        std::fs::write(path, bytes).unwrap();
    };
    let skip = rate / 2;
    let raw_a = dir.join("a.f32");
    let raw_b = dir.join("b.f32");
    // A starts 0.5 s into the event; B at its start: both 4 s long.
    write(&raw_a, &sound[skip..skip + rate * 4]);
    write(&raw_b, &sound[..rate * 4]);
    for (out, raw, src, tc) in [
        (&a, &raw_a, "testsrc2=s=640x360:r=24:d=4", "01:00:00:12"),
        (&b, &raw_b, "smptebars=s=640x360:r=24:d=4", "01:00:00:00"),
    ] {
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            src,
            "-f",
            "f32le",
            "-ar",
            "48000",
            "-ac",
            "1",
            "-i",
            raw.to_str().unwrap(),
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "12",
            "-c:a",
            "pcm_s16le",
            "-timecode",
            tc,
            "-shortest",
            out.to_str().unwrap(),
        ]);
    }
    (a, b)
}

fn multicam_media(app: &SpliceApp) -> splice_model::schema::Media {
    app.doc.project().media.iter().find(|m| m.multicam.is_some()).map(|m| (**m).clone()).expect("a multicam item")
}

fn offsets(m: &splice_model::schema::Media) -> Vec<Time> {
    m.multicam.as_ref().unwrap().angles.iter().map(|a| a.offset.unwrap_or(Time::ZERO)).collect()
}

#[test]
fn multicam_made_by_sound_and_timecode_switches_angles_by_key_and_click() {
    let _serial = serial();
    let dir = common::scratch("pro-multicam");
    let (a, b) = angles(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let r24 = FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "Multicam".into(), width: 1280, height: 720, rate: r24 }).unwrap();
    app.run(Command::Import(vec![a.clone(), b.clone()])).unwrap();
    common::wait_probes(&mut app);
    let (ia, ib) = (common::media_id(&app, &a), common::media_id(&app, &b));
    // Timecode sync (the command): A's timecode is half a second later.
    app.run(Command::CreateMulticam {
        media: vec![ia.clone(), ib.clone()],
        sync: splice_app::multicam::SyncBy::Timecode,
        audio: splice_model::schema::AudioMode::Follow,
        name: Some("By timecode".into()),
    })
    .unwrap();
    assert_eq!(offsets(&multicam_media(&app)), vec![r24.frames(12), Time::ZERO]);
    app.run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    // Sound sync from the panel's dialog.
    app.bins.selected = [ia.clone(), ib.clone()].into_iter().collect();
    app.show_tab(Tab::Multicam);
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    h.step();
    h.get_by_label("Create multicam…").click();
    h.step();
    h.step();
    h.step();
    assert!(matches!(h.state().dialog, Some(splice_app::dialogs::Dialog::Multicam(_))), "the create dialog opens");
    h.get_by_label("Sync by").click();
    for _ in 0..3 {
        h.step();
    }
    h.get_by_label("Sound").click();
    for _ in 0..3 {
        h.step();
    }
    h.get_by_label("Audio").click();
    for _ in 0..3 {
        h.step();
    }
    h.get_by_label("Follow active angle").click();
    for _ in 0..3 {
        h.step();
    }
    shoot(&mut h, "pro-multicam-create");
    h.get_by_label("Create").click();
    h.step();
    h.step();
    // (The sound is listened to on a thread of its own.)
    common::gui::step_until(&mut h, "the sound sync", |a| a.multicam_listening.is_none());
    h.step();
    assert!(
        h.state().doc.project().media.iter().any(|m| m.multicam.is_some()),
        "created: {:?}",
        h.state().status.as_ref().map(|s| s.text.clone())
    );
    let mc = multicam_media(h.state());
    let by_id: std::collections::HashMap<_, _> = mc
        .multicam
        .as_ref()
        .unwrap()
        .angles
        .iter()
        .map(|g| (g.media_id.clone(), g.offset.unwrap_or(Time::ZERO)))
        .collect();
    assert_eq!((by_id[&ia], by_id[&ib]), (r24.frames(12), Time::ZERO), "sound sync finds the half second");
    // The angles are in the bin's order.
    let pool: Vec<_> =
        h.state().doc.project().media.iter().filter(|m| m.multicam.is_none()).map(|m| m.id.clone()).collect();
    let order: Vec<_> = mc.multicam.as_ref().unwrap().angles.iter().map(|g| g.media_id.clone()).collect();
    assert_eq!(order, pool);
    assert_eq!(mc.multicam.as_ref().unwrap().extra.get("syncMethod").and_then(|v| v.as_str()), Some("sound"));
    // On the timeline, the angles in the viewer.
    h.state_mut().run(Command::OpenSource(mc.id.clone())).unwrap();
    h.state_mut().run(Command::Place(PlaceMode::Overwrite)).unwrap();
    h.state_mut().run(Command::Seek(r24.frames(36))).unwrap();
    step_until(&mut h, "the angles", |a| {
        a.program.renderer.grid().0.is_some_and(|g| g.tiles.len() == 2) && a.program.extra_view.presented > 0
    });
    settle(&mut h);
    shoot(&mut h, "pro-multicam-viewer");
    // The viewer says that it shows what the clip hides.
    let covered = "what this clip hides is covered in the program";
    assert!(h.query_by_label_contains(covered).is_none());
    let hides = serde_json::json!({"secondaries": [{"id": 1, "correction": {"mosaic": 12}}]});
    let clip = h.state().doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).unwrap().id.clone();
    let grade = splice_app::grade::GradeCopy { color: serde_json::from_value(hides).unwrap(), keys: Vec::new() };
    h.state_mut().run(Command::SetGrade(clip, Box::new(grade))).unwrap();
    settle(&mut h);
    h.get_by_label_contains(covered);
    h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    settle(&mut h);
    let video = |a: &SpliceApp| {
        let mut v: Vec<_> = a
            .doc
            .project()
            .clips
            .iter()
            .filter(|c| c.kind == ClipKind::Video)
            .map(|c| (c.start, c.multicam_angle))
            .collect();
        v.sort();
        v
    };
    assert_eq!(video(h.state()), vec![(Time::ZERO, Some(0))]);
    // 2 cuts to angle 2 at the playhead; its sound follows.
    common::gui::press(&mut h, egui::Modifiers::NONE, egui::Key::Num2);
    assert_eq!(video(h.state()), vec![(Time::ZERO, Some(0)), (r24.frames(36), Some(1))]);
    let sound: Vec<_> = h
        .state()
        .doc
        .project()
        .clips
        .iter()
        .filter(|c| c.kind == ClipKind::Audio)
        .map(|c| (c.start, c.multicam_angle))
        .collect();
    assert!(sound.contains(&(r24.frames(36), Some(1))), "the sound follows the picture: {sound:?}");
    // Shift+1 switches that clip back without a cut.
    common::gui::press(&mut h, egui::Modifiers::SHIFT, egui::Key::Num1);
    assert_eq!(video(h.state()), vec![(Time::ZERO, Some(0)), (r24.frames(36), Some(0))]);
    // A click on a tile while playing cuts where the playhead is.
    step_until(&mut h, "the engine to warm", |a| a.program.renderer.warmed());
    h.state_mut().run(Command::Seek(r24.frames(48))).unwrap();
    h.state_mut().play_program(1.0);
    for _ in 0..6 {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    h.get_by_label("Angle 2").click();
    h.step();
    h.state_mut().stop_program();
    let v = video(h.state());
    assert_eq!(v.len(), 3, "a cut while playing: {v:?}");
    assert_eq!(v[2].1, Some(1));
    assert!(v[2].0 >= r24.frames(48), "the cut is at the playhead: {v:?}");
    // The sound's mode: one angle.
    let id = mc.id.clone();
    h.state_mut()
        .run(Command::MulticamAudio { media: id, mode: splice_model::schema::AudioMode::Fixed, angle: Some(1) })
        .unwrap();
    let m = multicam_media(h.state());
    assert_eq!(m.multicam.as_ref().unwrap().audio_mode, Some(splice_model::schema::AudioMode::Fixed));
    assert_eq!(m.multicam.as_ref().unwrap().audio_angle, Some(1));
    // A source with no common sound is refused in plain words.
    let tone = common::media(&dir).tone;
    h.state_mut().run(Command::Import(vec![tone.clone()])).unwrap();
    common::wait_probes(h.state_mut());
    let it = common::media_id(h.state(), &tone);
    let e = h
        .state_mut()
        .run(Command::CreateMulticam {
            media: vec![ia, it],
            sync: splice_app::multicam::SyncBy::Sound,
            audio: splice_model::schema::AudioMode::Camera1,
            name: None,
        })
        .unwrap_err();
    assert!(e.starts_with("Could not find the sound of"), "{e}");
}

#[test]
fn trim_mode_rolls_and_ripples_with_the_keys() {
    let _serial = serial();
    let dir = common::scratch("pro-trim");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    // Three one-second pieces of the bars, with half a second of handle each side.
    let r = rate();
    app.run(Command::NewProject { name: "Trim".into(), width: 1280, height: 720, rate: r }).unwrap();
    app.run(Command::Import(vec![m.h264.clone()])).unwrap();
    common::wait_probes(&mut app);
    let src = common::media_id(&app, &m.h264);
    app.run(Command::OpenSource(src)).unwrap();
    app.run(Command::SourceMark(splice_model::edit::Edge::Start, Some(r.frames(12)))).unwrap();
    app.run(Command::SourceMark(splice_model::edit::Edge::End, Some(r.frames(35)))).unwrap();
    for _ in 0..3 {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    let mut v: Vec<_> = app.doc.project().clips.iter().filter(|c| c.kind == ClipKind::Video).cloned().collect();
    v.sort_by_key(|c| c.start);
    let clips: Vec<ClipId> = v.iter().map(|c| c.id.clone()).collect();
    let at = |a: &SpliceApp, id: &ClipId| {
        let c = a.doc.project().clip(id).unwrap().clone();
        (r.frame_round(c.start), r.frame_round(c.duration))
    };
    let (c1, c2, c3) = (clips[0].clone(), clips[1].clone(), clips[2].clone());
    let len = at(&app, &c1).1;
    app.run(Command::Select(vec![c1.clone()], SelectMode::Replace)).unwrap();
    app.run(Command::Seek(r.frames(len - 3))).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    let press = |h: &mut Harness<'_, SpliceApp>, m: egui::Modifiers, k: egui::Key| common::gui::press(h, m, k);
    // T enters on the nearest cut (c1 | c2): a roll.
    press(&mut h, egui::Modifiers::NONE, egui::Key::T);
    let t = h.state().trim.clone().expect("trim mode");
    assert_eq!(t.kind, splice_app::trim::TrimKind::Roll);
    assert_eq!(r.frame_round(t.at), len);
    shoot(&mut h, "pro-trim-mode");
    // . rolls the cut a frame later.
    press(&mut h, egui::Modifiers::NONE, egui::Key::Period);
    assert_eq!(at(h.state(), &c1), (0, len + 1));
    assert_eq!(at(h.state(), &c2), (len + 1, len - 1));
    assert_eq!(h.state().doc.editor.time, r.frames(len + 1));
    // T: ripple out; Shift+, takes ten frames off c1 and later clips follow.
    press(&mut h, egui::Modifiers::NONE, egui::Key::T);
    assert_eq!(h.state().trim.as_ref().unwrap().kind, splice_app::trim::TrimKind::RippleOut);
    press(&mut h, egui::Modifiers::SHIFT, egui::Key::Comma);
    assert_eq!(at(h.state(), &c1), (0, len - 9));
    assert_eq!(at(h.state(), &c2).0, len - 9);
    assert_eq!(at(h.state(), &c3).0, len - 9 + len - 1);
    // The playhead is on c1's last frame (an out trim).
    assert_eq!(h.state().doc.editor.time, r.frames(len - 10));
    // Down goes to the next cut; Escape leaves.
    press(&mut h, egui::Modifiers::NONE, egui::Key::ArrowDown);
    assert_eq!(h.state().trim.as_ref().unwrap().at, r.frames(len - 9 + len - 1));
    press(&mut h, egui::Modifiers::NONE, egui::Key::Escape);
    assert!(h.state().trim.is_none());
    // Without trim mode the period key is overwrite again (not a trim): nothing moved.
    assert_eq!(at(h.state(), &c1), (0, len - 9));
    // Each trim was one undo step.
    h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    assert_eq!(at(h.state(), &c1), (0, len + 1));
}

#[test]
fn markers_panel_edits_navigates_and_exports_through_the_guard() {
    let _serial = serial();
    let dir = common::scratch("pro-markers");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clips = bars(&mut app, &m, 2);
    let r = rate();
    app.run(Command::Seek(r.frames(10))).unwrap();
    app.run(Command::Action(splice_app::keymap::Action::AddMarker)).unwrap();
    app.run(Command::Seek(r.frames(30))).unwrap();
    app.run(Command::Action(splice_app::keymap::Action::AddMarker)).unwrap();
    app.run(Command::Select(vec![clips[1].clone()], SelectMode::Replace)).unwrap();
    app.run(Command::Seek(r.frames(60))).unwrap();
    app.run(Command::Action(splice_app::keymap::Action::AddClipMarker)).unwrap();
    let rows = splice_app::markers::rows(app.doc.project());
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].at, r.frames(60));
    assert!(rows[2].clip.is_some());
    // Colour, name, note and length.
    let id = rows[0].id.clone();
    let patch = splice_model::edit::ops::MarkerPatch {
        color: Some("red".into()),
        name: Some("Laugh, big".into()),
        note: Some("keep".into()),
        duration: Some(r.frames(12)),
        ..Default::default()
    };
    app.run(Command::EditMarker(id.clone(), Some(Box::new(patch)))).unwrap();
    let bad = splice_model::edit::ops::MarkerPatch { color: Some("pink".into()), ..Default::default() };
    assert!(
        app.run(Command::EditMarker(id.clone(), Some(Box::new(bad)))).unwrap_err().starts_with("Marker colours are")
    );
    app.show_tab(Tab::Markers);
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    h.step();
    shoot(&mut h, "pro-markers");
    // A click on a row's timecode goes there.
    let tc = h.state().doc.project().timecode().label(r.frames(30));
    h.get_by_label(&tc).click();
    h.step();
    h.step();
    assert_eq!(h.state().doc.editor.time, r.frames(30));
    // Filter by colour: the red one.
    h.state_mut().markers.color = Some("red".into());
    h.step();
    assert!(h.query_by_label("1 of 3").is_some());
    h.state_mut().markers.color = None;
    // Export: CSV, then again (asks to replace), and a media file is refused.
    let out = dir.join("Pro markers.csv");
    let _ = std::fs::remove_file(&out);
    h.get_by_label("Export…").click();
    h.step();
    common::gui::browse_to(&mut h, &dir);
    h.get_by_label("Export").click();
    h.step();
    h.step();
    let text = std::fs::read_to_string(&out).expect("the markers file");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "Name,In,Out,Duration (frames),Colour,Kind,Note");
    assert_eq!(lines.len(), 4);
    assert!(lines[1].starts_with("\"Laugh, big\","), "{}", lines[1]);
    assert!(lines[1].ends_with(",12,red,sequence,keep"), "{}", lines[1]);
    assert!(lines[3].contains(",clip,"));
    let e = h.state_mut().run(Command::ExportMarkers(out.clone(), None)).unwrap_err();
    assert!(e.contains("already exists"), "{e}");
    h.state_mut().run(Command::ExportMarkers(out.clone(), Some(out.clone()))).unwrap();
    let e = h.state_mut().run(Command::ExportMarkers(m.h264.clone(), Some(m.h264.clone()))).unwrap_err();
    assert!(e.contains("Splice will not write over it"), "{e}");
    // The panel removes a marker (one undo step).
    let id2 = splice_app::markers::rows(h.state().doc.project())[1].id.clone();
    h.state_mut().run(Command::EditMarker(id2, None)).unwrap();
    assert_eq!(splice_app::markers::rows(h.state().doc.project()).len(), 2);
}

#[test]
fn the_mixer_meters_tracks_and_mutes_and_solos_from_its_strips() {
    let _serial = serial();
    let dir = common::scratch("pro-mixer");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.run(Command::NewProject { name: "Mix".into(), width: 1280, height: 720, rate: rate() }).unwrap();
    app.run(Command::Import(vec![m.prores.clone(), m.tone.clone()])).unwrap();
    common::wait_probes(&mut app);
    let (p, t) = (common::media_id(&app, &m.prores), common::media_id(&app, &m.tone));
    // Eight seconds of both (a slow host must not reach the end before the checks are done).
    app.run(Command::OpenSource(p)).unwrap();
    for _ in 0..4 {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    app.run(Command::OpenSource(t)).unwrap();
    app.run(Command::SetTargets { picture: None, sound: splice_app::commands::SoundTarget::Track(2) }).unwrap();
    for i in 0..4 {
        app.run(Command::Seek(rate().frames(48 * i))).unwrap();
        app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    }
    app.run(Command::Seek(Time::ZERO)).unwrap();
    app.show_tab(Tab::Mixer);
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    step_until(&mut h, "the engine to warm", |a| a.program.renderer.warmed());
    h.state_mut().play_program(1.0);
    step_until(&mut h, "both tracks heard", |a| {
        a.levels.tracks.get(&-1).is_some_and(|l| *l > 0.01) && a.levels.tracks.get(&-2).is_some_and(|l| *l > 0.01)
    });
    shoot(&mut h, "pro-mixer");
    // Mute A2 from its strip: its meter falls silent, A1 plays on.
    h.get_by_label("Mixer: mute A2").click();
    h.step();
    let mix =
        |a: &SpliceApp, k: &str| a.doc.project().track_mix.as_ref().and_then(|m| m.get(k)).cloned().unwrap_or_default();
    assert_eq!(mix(h.state(), "-2").mute, Some(true));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        h.step();
        let a = h.state();
        let a2 = a.levels.tracks.get(&-2).copied().unwrap_or(0.0);
        if a2 < 1e-3 && a.levels.tracks.get(&-1).is_some_and(|l| *l > 0.01) {
            break;
        }
        assert!(Instant::now() < deadline, "A2 still heard after mute: {a2}");
        std::thread::sleep(Duration::from_millis(10));
    }
    // Solo A2 (and unmute it): A1 goes silent.
    h.get_by_label("Mixer: mute A2").click();
    h.step();
    h.step();
    assert_ne!(mix(h.state(), "-2").mute, Some(true), "unmuted");
    h.get_by_label("Mixer: solo A2").click();
    h.step();
    assert_eq!(mix(h.state(), "-2").solo, Some(true));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        h.step();
        let a1 = h.state().levels.tracks.get(&-1).copied().unwrap_or(0.0);
        if a1 < 1e-3 {
            break;
        }
        assert!(Instant::now() < deadline, "A1 still heard while A2 is soloed: {a1}");
        std::thread::sleep(Duration::from_millis(10));
    }
    // A fader move from the strip: one edit, heard as it goes.
    h.state_mut().preview_mix(2, splice_model::edit::project_ops::MixPatch { gain: Some(50.0), ..Default::default() });
    h.step();
    h.state_mut().run(Command::TrackGain(2, 50.0)).unwrap();
    assert_eq!(mix(h.state(), "-2").gain, Some(50.0));
    h.state_mut().stop_program();
    // (That mix changes never starve the device is measured without a software GPU competing
    // for the processor: splice-audio's realtime tests and the app's sound tests.)
}

fn click_file_menu(h: &mut Harness<'_, SpliceApp>, item: &str) {
    h.get_by_label("File").click();
    h.step();
    h.step();
    h.get_by_label(item).click();
    h.step();
    h.step();
    h.step();
}

fn wait_job(h: &mut Harness<'_, SpliceApp>) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while h.state().interchange.is_some() {
        assert!(Instant::now() < deadline, "the interchange job did not finish");
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    h.step();
    h.step();
}

#[test]
fn timelines_export_to_every_format_through_the_guard_and_import_back() {
    let _serial = serial();
    let dir = common::scratch("pro-interchange");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let _ = bars(&mut app, &m, 2);
    app.run(Command::Seek(rate().frames(30))).unwrap();
    app.run(Command::Action(splice_app::keymap::Action::AddMarker)).unwrap();
    let out = dir.join("turnover");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    click_file_menu(&mut h, "Export timeline…");
    assert!(matches!(h.state().dialog, Some(splice_app::dialogs::Dialog::TimelineExport(..))));
    // The folder, and every format.
    if let Some(splice_app::dialogs::Dialog::TimelineExport(s, _)) = h.state_mut().dialog.as_mut() {
        s.folder = out.clone();
        s.name = "Cut".into();
    }
    h.step();
    h.step();
    for f in ["FCP 7 XML", "EDL (CMX 3600)", "OTIO"] {
        h.get_by_label(f).click();
        h.step();
    }
    shoot(&mut h, "pro-export-timeline");
    h.get_by_label("Export").click();
    h.step();
    wait_job(&mut h);
    let names = |d: &Path| {
        let mut v: Vec<String> =
            std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    };
    let written = names(&out);
    assert!(written.contains(&"Cut.fcpxml".to_string()), "{written:?}");
    assert!(written.contains(&"Cut.xml".to_string()) && written.contains(&"Cut.otio".to_string()), "{written:?}");
    assert!(written.iter().any(|n| n.ends_with(".edl")), "{written:?}");
    assert!(written.contains(&"Cut-REPORT.txt".to_string()));
    // (The media are used where they are; the report does not say that they are not linked.)
    let report = std::fs::read_to_string(out.join("Cut-REPORT.txt")).unwrap();
    assert!(report.contains(": file at ") && !report.contains("not linked"), "{report}");
    assert!(matches!(&h.state().dialog, Some(splice_app::dialogs::Dialog::Notes(t, _)) if t == "Export report"));
    shoot(&mut h, "pro-export-report");
    h.state_mut().dialog = None;
    // Again: the files exist, so it asks; replacing rewrites them.
    let before = std::fs::metadata(out.join("Cut.fcpxml")).unwrap().modified().unwrap();
    let s = splice_app::timeline_io::TimelineExport {
        folder: out.clone(),
        name: "Cut".into(),
        formats: vec!["fcpxml".into()],
        ..splice_app::timeline_io::TimelineExport::new("Cut", &out)
    };
    h.state_mut().run(Command::ExportTimeline(Box::new(s))).unwrap();
    wait_job(&mut h);
    let asked = match &h.state().dialog {
        Some(splice_app::dialogs::Dialog::TimelineExport(s, Some(why))) => {
            assert!(why.contains("already exist"), "{why}");
            s.replace.clone()
        }
        other => panic!("expected the replace question, got {}", other.is_some()),
    };
    assert_eq!(asked.len(), 2, "the timeline and its report: {asked:?}");
    std::thread::sleep(Duration::from_millis(20));
    h.get_by_label("Replace and export").click();
    h.step();
    wait_job(&mut h);
    assert!(std::fs::metadata(out.join("Cut.fcpxml")).unwrap().modified().unwrap() > before);
    // A link named like an output file but pointing at a media file is refused.
    #[cfg(unix)]
    {
        let link = out.join("Linked.fcpxml");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&m.h264, &link).unwrap();
        let media_before = std::fs::read(&m.h264).unwrap();
        let s = splice_app::timeline_io::TimelineExport {
            name: "Linked".into(),
            replace: vec![link.clone()],
            ..splice_app::timeline_io::TimelineExport::new("Linked", &out)
        };
        h.state_mut().run(Command::ExportTimeline(Box::new(s))).unwrap();
        wait_job(&mut h);
        // The media file is byte for byte what it was, and the link still points at it.
        assert!(std::fs::read(&m.h264).unwrap() == media_before, "the media file was written over");
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link is untouched");
        let err = h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
        assert!(err.contains("Splice will not write over it"), "{err}");
    }
    // Import the FCPXML back: a new project with the same cut.
    let clips = h.state().doc.project().clips.len();
    h.state_mut().run(Command::ImportTimeline(out.join("Cut.fcpxml"))).unwrap();
    wait_job(&mut h);
    assert!(h.state().doc.path.is_none(), "an imported timeline is unsaved");
    assert_eq!(h.state().doc.project().clips.len(), clips);
    assert_eq!(h.state().doc.project().markers.as_ref().map(Vec::len), Some(1));
    // An EDL takes the project's frame rate.
    let edl = written.iter().find(|n| n.ends_with(".edl")).unwrap();
    h.state_mut().run(Command::ImportTimeline(out.join(edl))).unwrap();
    wait_job(&mut h);
    assert!(h.state().doc.project().clips.iter().any(|c| c.kind == ClipKind::Video));
    shoot(&mut h, "pro-import-timeline");
}

/// The reference's synthetic Resolve library (Python 3 and FFmpeg), or `None` (skipped unless
/// the fixtures are required).
/// Every file under a folder with its bytes.
fn tree(dir: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.insert(p.clone(), std::fs::read(&p).unwrap_or_default());
            }
        }
    }
    out
}

fn resolve_library(dir: &Path) -> Option<serde_json::Value> {
    resolve_library_in(dir, "library", "media")
}

fn resolve_library_in(dir: &Path, library: &str, media: &str) -> Option<serde_json::Value> {
    let _ = std::fs::remove_dir_all(dir.join(library));
    let out = std::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/resolve_fixtures.py"))
        .arg("show")
        .arg(dir.join(library))
        .arg(dir.join(media))
        .output();
    match out {
        Ok(o) if o.status.success() => Some(serde_json::from_slice(&o.stdout).unwrap()),
        other => {
            assert!(
                std::env::var_os("SPLICE_REQUIRE_FIXTURES").is_none(),
                "the Resolve fixture could not be made: {other:?}"
            );
            eprintln!("skipped: the Resolve fixture needs Python 3 and FFmpeg");
            None
        }
    }
}

#[test]
fn save_to_resolve_library_checks_then_saves_a_new_project_and_refuses_plainly() {
    let _serial = serial();
    let dir = common::scratch("pro-resolve-save");
    let Some(made) = resolve_library(&dir) else { return };
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let db = std::path::PathBuf::from(made["db"].as_str().unwrap());
    app.run(Command::OpenForeign(db.clone(), 0)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    wait_job(&mut h);
    h.state_mut().dialog = None;
    // Its media, found on this computer.
    for (name, key) in [("pic.mov", "pic"), ("snd.wav", "snd")] {
        let id = h.state().doc.project().media.iter().find(|m| m.name == name).map(|m| m.id.clone()).expect(name);
        h.state_mut().run(Command::Relink(id, made[key].as_str().unwrap().into())).unwrap();
    }
    // A mask that follows a track (of another film than the one there, so it stands still).
    let followed = common::follow_a_track(h.state_mut());
    let follows = |report: &serde_json::Value| {
        let said = report["following"].as_array().expect("what follows a track").clone();
        let line = said.iter().filter_map(|l| l.as_str()).collect::<Vec<_>>().join("\n");
        assert!(
            line.contains(&format!("A mask of “{followed}” at ")) && line.contains("it stands still there: "),
            "{line}"
        );
    };
    click_file_menu(&mut h, "Save to Resolve library…");
    let library = dir.join("library");
    match &h.state().dialog {
        Some(splice_app::dialogs::Dialog::ResolveSave(s)) => {
            assert_eq!(
                Path::new(&s.library).canonicalize().unwrap(),
                library.canonicalize().unwrap(),
                "the library it came from"
            );
        }
        _ => panic!("the Resolve save dialog"),
    }
    // Saved into another library, chosen in the dialog (a library seed may go anywhere).
    let Some(_) = resolve_library_in(&dir, "other-library", "other-media") else { return };
    let chosen = dir.join("other-library").canonicalize().unwrap();
    let seed_library = library.canonicalize().unwrap();
    let tree_before = tree(&seed_library);
    if let Some(splice_app::dialogs::Dialog::ResolveSave(s)) = h.state_mut().dialog.as_mut() {
        s.library = chosen.display().to_string();
        s.name = "From Splice".into();
        s.path_map = format!("{} => E:\\Show", dir.join("media").display());
    }
    h.step();
    h.get_by_label("Check").click();
    h.step();
    // The name changes while the check runs: the check approves the name it checked, not this.
    if let Some(splice_app::dialogs::Dialog::ResolveSave(s)) = h.state_mut().dialog.as_mut() {
        assert!(s.running, "the check is running");
        s.name = "Changed meanwhile".into();
    }
    wait_job(&mut h);
    let meanwhile = match &h.state().dialog {
        Some(splice_app::dialogs::Dialog::ResolveSave(s)) => (**s).clone(),
        _ => panic!("the dialog stays"),
    };
    let checked_name = meanwhile.checked.as_ref().and_then(|c| c.0.pointer("/payload/name").cloned());
    assert_eq!(checked_name, Some(serde_json::json!("From Splice")), "the check is bound to what it checked");
    let e = h.state_mut().start_resolve_save(&meanwhile, true).unwrap_err();
    assert!(e.starts_with("Check the save first"), "a name never checked is not saved: {e}");
    if let Some(splice_app::dialogs::Dialog::ResolveSave(s)) = h.state_mut().dialog.as_mut() {
        s.name = "From Splice".into();
    }
    h.step();
    let checked = match &h.state().dialog {
        Some(splice_app::dialogs::Dialog::ResolveSave(s)) => s.checked.clone().expect("checked"),
        _ => panic!("the dialog stays"),
    };
    let report = checked.1.clone().unwrap_or_else(|e| panic!("the check was refused: {e}"));
    assert_eq!(report["written"], serde_json::json!(false));
    follows(&report);
    h.get_by_label("What follows a track");
    shoot(&mut h, "pro-resolve-check");
    // Settings changed since the check: saving is refused until checked again.
    let mut changed = match &h.state().dialog {
        Some(splice_app::dialogs::Dialog::ResolveSave(s)) => (**s).clone(),
        _ => unreachable!(),
    };
    changed.name = "Other name".into();
    let e = h.state_mut().start_resolve_save(&changed, true).unwrap_err();
    assert!(e.starts_with("Check the save first"), "{e}");
    // Save.
    h.get_by_label("Save new project").click();
    h.step();
    wait_job(&mut h);
    let saved = match &h.state().dialog {
        Some(splice_app::dialogs::Dialog::ResolveSave(s)) => s.saved.clone().expect("saved"),
        _ => panic!("the dialog stays"),
    };
    let report = saved.unwrap_or_else(|e| panic!("the save was refused: {e}"));
    follows(&report);
    let path = std::path::PathBuf::from(report["project"]["path"].as_str().unwrap()).canonicalize().unwrap();
    // In the library chosen, as a new project there; the library it came from is unchanged.
    assert!(path.starts_with(&chosen), "{path:?} is not in the chosen library {chosen:?}");
    assert!(!path.starts_with(&seed_library), "{path:?} went into the seed's library");
    assert!(path.ends_with("From Splice/Project.db"), "{path:?}");
    assert!(tree(&seed_library) == tree_before, "the seed's library was changed");
    shoot(&mut h, "pro-resolve-saved");
    // The same name again: refused in plain words, nothing changed.
    let mut again = changed.clone();
    again.name = "From Splice".into();
    again.checked = None;
    again.saved = None;
    h.state_mut().dialog = Some(splice_app::dialogs::Dialog::ResolveSave(Box::new(again.clone())));
    h.state_mut().start_resolve_save(&again, false).unwrap();
    wait_job(&mut h);
    match &h.state().dialog {
        Some(splice_app::dialogs::Dialog::ResolveSave(s)) => {
            let e = s.checked.as_ref().unwrap().1.clone().unwrap_err();
            assert!(e.to_lowercase().contains("already"), "{e}");
        }
        _ => panic!("the dialog stays"),
    }
    // Never into a project's own folder.
    let mut inside = again.clone();
    inside.library = db.parent().unwrap().display().to_string();
    let e = h.state().resolve_request(&inside, false).unwrap_err();
    assert!(e.contains("inside a Resolve project"), "{e}");
}

/// Where the white frame marker is across a monitor picture's top rows, as a fraction of the
/// picture's width (the picture is fitted in the view, black bars aside).
fn marker_x(px: &(u32, u32, Vec<u8>)) -> Option<f64> {
    let (w, h, d) = px;
    let at = |x: u32, y: u32| {
        let i = ((y * w + x) * 4) as usize;
        [d[i], d[i + 1], d[i + 2]]
    };
    let lit = |x: u32, y: u32| at(x, y).iter().map(|v| u32::from(*v)).sum::<u32>() > 30;
    // The picture's extent.
    let cols: Vec<u32> = (0..*w).filter(|x| (0..*h).step_by(4).any(|y| lit(*x, y))).collect();
    let rows: Vec<u32> = (0..*h).filter(|y| (0..*w).step_by(4).any(|x| lit(x, *y))).collect();
    let (left, right) = (*cols.first()?, *cols.last()?);
    let (top, bottom) = (*rows.first()?, *rows.last()?);
    // The marker: near-white, in the top 3 % of the picture.
    let y = top + (bottom - top) * 3 / 100;
    let white: Vec<u32> = (left..=right).filter(|x| at(*x, y).iter().all(|v| *v > 220)).collect();
    let mid = (*white.first()? + *white.last()?) / 2;
    Some(f64::from(mid - left) / f64::from((right - left).max(1)))
}

#[test]
fn the_source_monitor_develops_a_cinemadng_sequence_through_the_engine() {
    let _serial = serial();
    let dir = common::scratch("pro-raw-source");
    let seq = dir.join("A001");
    let _ = std::fs::remove_dir_all(&seq);
    let spec = splice_raw::fixtures::DngSpec::default();
    let files = splice_raw::fixtures::write_sequence(&seq, "A001_", 12, &spec).unwrap();
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let r24 = FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "Raw".into(), width: 1280, height: 720, rate: r24 }).unwrap();
    // One frame of the sequence stands for all of it.
    app.run(Command::Import(vec![files[0].clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &files[0]);
    let m = app.doc.project().media_by_id(&id).unwrap().clone();
    assert_eq!(m.raw, Some(true));
    assert_eq!(m.extra.get("rawFormat").and_then(|v| v.as_str()), Some("cinemadng"));
    assert_eq!(m.duration, r24.frames(12));
    app.run(Command::OpenSource(id.clone())).unwrap();
    app.focus = splice_app::app::Focus::Source;
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    let drawn = |a: &SpliceApp| {
        a.source.engine.as_ref().is_some_and(|e| e.last == Drawn::Picture) && a.source.view.presented > 0
    };
    step_until(&mut h, "the developed picture", drawn);
    assert!(h.state().source.status.is_empty(), "{}", h.state().source.status);
    let gpu = h.state().gpu.clone().unwrap();
    let first = h.state().source.view.read_display(&gpu).unwrap();
    let lit =
        first.2.as_chunks::<4>().0.iter().filter(|p| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]) > 60).count();
    assert!(lit > (first.0 * first.1 / 8) as usize, "the source shows a picture ({lit} pixels lit)");
    let x0 = marker_x(&first).expect("the marker");
    shoot(&mut h, "pro-raw-source");
    // Frame 6: its marker is 4 × 6 = 24 pixels further right (of 96).
    h.state_mut().source.step(6);
    let presented = h.state().source.view.presented;
    step_until(&mut h, "frame 6", |a| drawn(a) && a.source.view.presented > presented && a.source.shown == Some(6));
    let x6 = marker_x(&h.state().source.view.read_display(&gpu).unwrap()).expect("the marker");
    let moved = (x6 - x0) * f64::from(spec.width);
    assert!((moved - 24.0).abs() <= 2.5, "the marker moved {moved:.1} pixels (from {x0:.3} to {x6:.3})");
    // Playing runs to the end and stops there.
    h.state_mut().source.seek(Time::ZERO);
    h.state_mut().source.set_rate(1.0);
    let t0 = Instant::now();
    let mut seen = std::collections::BTreeSet::new();
    while h.state().source.rate != 0.0 && t0.elapsed() < Duration::from_secs(10) {
        h.step();
        if let Some(n) = h.state().source.shown {
            seen.insert(n);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(h.state().source.rate, 0.0, "playback stops at the end");
    assert!(seen.len() >= 4, "frames shown while playing: {seen:?}");
    assert_eq!(h.state().source.position(), r24.frames(11));
    // Marks and placing work as for any source.
    h.state_mut().run(Command::SourceMark(splice_model::edit::Edge::Start, Some(r24.frames(2)))).unwrap();
    h.state_mut().run(Command::Place(PlaceMode::Overwrite)).unwrap();
    let c = h.state().doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).cloned().unwrap();
    assert_eq!(c.source_in, r24.frames(2));
}

/// Writes the idle measurement's project (graded clips, a multicam at the playhead) and a layout
/// with the editing panels in front: `SPLICE_IDLE_PROJECT`, `SPLICE_IDLE_CONFIG`,
/// `SPLICE_IDLE_FRONT` (scopes or multicam). Run with `--ignored`.
#[test]
#[ignore]
fn idle_fixture() {
    let (Some(project), Some(config)) =
        (std::env::var_os("SPLICE_IDLE_PROJECT"), std::env::var_os("SPLICE_IDLE_CONFIG"))
    else {
        return;
    };
    let project = std::path::PathBuf::from(project);
    let dir = project.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&dir).unwrap();
    let m = common::media(&dir);
    let (a, b) = angles(&dir);
    let mut app = SpliceApp::new(
        splice_app::Startup {
            project: None,
            config_dir: Some(config.into()),
            no_recovery: true,
            audio: Some(splice_app::sound::null_opener(48_000, 2)),
            log_dir: None,
            alone: None,
        },
        None,
    );
    let clips = bars(&mut app, &m, 2);
    app.run(Command::Key { clip: clips[0].clone(), prop: "exposure", edit: KeyEdit::Value(0.5) }).unwrap();
    app.run(Command::Import(vec![a.clone(), b.clone()])).unwrap();
    common::wait_probes(&mut app);
    let ids = vec![common::media_id(&app, &a), common::media_id(&app, &b)];
    app.run(Command::CreateMulticam {
        media: ids,
        sync: splice_app::multicam::SyncBy::Timecode,
        audio: splice_model::schema::AudioMode::Follow,
        name: None,
    })
    .unwrap();
    let mc = multicam_media(&app);
    app.run(Command::OpenSource(mc.id.clone())).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    app.run(Command::SetTargets { picture: Some(2), sound: splice_app::commands::SoundTarget::None }).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    app.run(Command::Select(vec![clips[0].clone()], SelectMode::Replace)).unwrap();
    app.run(Command::SaveAs(project.clone())).unwrap();
    app.wait_background(Duration::from_secs(60));
    let front = std::env::var("SPLICE_IDLE_FRONT").unwrap_or_default();
    app.show_tab(if front == "multicam" { Tab::Multicam } else { Tab::Scopes });
    app.show_tab(Tab::Colour);
    app.save_layout();
}

// Review of #53.

#[test]
fn exports_never_touch_files_at_their_staging_names_and_never_place_over_a_late_file() {
    let _serial = serial();
    let dir = common::scratch("pro-staging");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let _ = bars(&mut app, &m, 1);
    app.run(Command::Action(splice_app::keymap::Action::AddMarker)).unwrap();
    let out = dir.join("staging");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    // Unrelated files with the names a temporary file of these exports used to take.
    let sentinels = [".Cut.fcpxml.splice-tmp", ".Cut-REPORT.txt.splice-tmp", "notes.splice-tmp"];
    for (i, n) in sentinels.iter().enumerate() {
        std::fs::write(out.join(n), format!("private {i}")).unwrap();
    }
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    let s = splice_app::timeline_io::TimelineExport::new("Cut", &out);
    h.state_mut().run(Command::ExportTimeline(Box::new(s))).unwrap();
    wait_job(&mut h);
    h.state_mut().run(Command::ExportMarkers(out.join("notes.csv"), None)).unwrap();
    for (i, n) in sentinels.iter().enumerate() {
        assert_eq!(std::fs::read_to_string(out.join(n)).ok(), Some(format!("private {i}")), "{n} was touched");
    }
    let mut names: Vec<String> =
        std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    let mut want: Vec<String> = ["Cut-REPORT.txt", "Cut.fcpxml", "notes.csv"].iter().map(|s| s.to_string()).collect();
    want.extend(sentinels.iter().map(|s| s.to_string()));
    want.sort();
    assert_eq!(names, want, "only the exports and the untouched files; no temporary file is left");
    // A file that appears at a new destination after it was checked is never replaced.
    let late = out.join("late.csv");
    let dest = splice_app::guard::Dest::New(late.clone());
    std::fs::write(&late, "arrived meanwhile").unwrap();
    let e = splice_app::guard::publish(&dest, b"mine").unwrap_err();
    assert!(e.contains("appeared while it was being written"), "{e}");
    assert_eq!(std::fs::read_to_string(&late).unwrap(), "arrived meanwhile");
    // An export name is one file name: a folder in it is refused before anything is written.
    let s = splice_app::timeline_io::TimelineExport::new("sub/Cut", &out);
    let e = h.state_mut().run(Command::ExportTimeline(Box::new(s))).unwrap_err();
    assert!(e.contains("is not a file name"), "{e}");
    assert!(!out.join("sub").exists() && !out.join("sub-Cut.fcpxml").exists());
}

#[test]
fn every_frame_of_a_raw_sequence_is_protected_and_nothing_joins_it() {
    let _serial = serial();
    let dir = common::scratch("pro-raw-guard");
    let seq = dir.join("A002");
    let _ = std::fs::remove_dir_all(&seq);
    let files =
        splice_raw::fixtures::write_sequence(&seq, "A002_", 12, &splice_raw::fixtures::DngSpec::default()).unwrap();
    std::fs::write(seq.join("A002.wav"), b"RIFF").unwrap();
    let mut app = common::app(&dir);
    app.run(Command::NewProject { name: "Raw".into(), width: 1280, height: 720, rate: rate() }).unwrap();
    app.run(Command::Import(vec![files[0].clone()])).unwrap();
    common::wait_probes(&mut app);
    let g = app.guard();
    // Its sound file too.
    for f in [&files[0], &files[1], &files[11], &seq.join("A002.wav")] {
        let e = g.check(f, None).unwrap_err();
        assert!(e.contains("Splice will not write over it"), "{}: {e}", f.display());
    }
    // A new name that would be read as another frame of it.
    let e = g.check(&seq.join("A002_000013.dng"), None).unwrap_err();
    assert!(e.contains("would be a frame of"), "{e}");
    // Other names in that folder are fine.
    assert!(matches!(g.check(&seq.join("notes.csv"), None), Ok(splice_app::guard::Dest::New(_))));
    // Through the markers export, with consent for the very file: still refused, bytes kept.
    let before = std::fs::read(&files[1]).unwrap();
    let e = app.run(Command::ExportMarkers(files[1].clone(), Some(files[1].clone()))).unwrap_err();
    assert!(e.contains("Splice will not write over it"), "{e}");
    assert!(std::fs::read(&files[1]).unwrap() == before);
}

#[test]
fn opening_another_project_never_shows_the_previous_projects_angles() {
    let _serial = serial();
    let dir = common::scratch("pro-multicam-doc");
    let a_dir = dir.join("a");
    std::fs::create_dir_all(&a_dir).unwrap();
    let (a, b) = angles(&a_dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let r24 = FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "A".into(), width: 1280, height: 720, rate: r24 }).unwrap();
    app.run(Command::Import(vec![a.clone(), b.clone()])).unwrap();
    common::wait_probes(&mut app);
    let ids = vec![common::media_id(&app, &a), common::media_id(&app, &b)];
    app.run(Command::CreateMulticam {
        media: ids,
        sync: splice_app::multicam::SyncBy::InPoints,
        audio: splice_model::schema::AudioMode::Follow,
        name: None,
    })
    .unwrap();
    let mc = multicam_media(&app);
    app.run(Command::OpenSource(mc.id.clone())).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    app.run(Command::Seek(r24.frames(30))).unwrap();
    let pa = dir.join("a.splice");
    app.run(Command::SaveAs(pa.clone())).unwrap();
    app.wait_background(Duration::from_secs(60));
    // B: the same cut with its footage offline.
    let text = std::fs::read_to_string(&pa)
        .unwrap()
        .replace(&a_dir.display().to_string(), &dir.join("gone").display().to_string());
    let pb = dir.join("b.splice");
    std::fs::write(&pb, text).unwrap();
    app.show_tab(Tab::Multicam);
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    step_until(&mut h, "A's angles", |a| a.program.renderer.extra_ready() && a.program.renderer.grid().0.is_some());
    settle(&mut h);
    let gpu = h.state().gpu.clone().unwrap();
    let lit =
        |px: &(u32, u32, Vec<u8>)| px.2.as_chunks::<4>().0.iter().filter(|p| p[..3].iter().any(|v| *v > 40)).count();
    assert!(lit(&h.state().program.extra_view.read_display(&gpu).unwrap()) > 1000, "A's angles are on screen");
    h.state_mut().run(Command::Open(pb)).unwrap();
    // Before B's first frame: nothing of A's angles is shown or kept.
    assert!(!h.state().program.renderer.extra_ready(), "no second picture of B yet");
    assert_eq!(lit(&h.state().program.extra_view.read_display(&gpu).unwrap()), 0, "A's angles still in the viewer");
    h.step();
    assert!(h.state().program.renderer.grid().0.is_none() || h.state().program.renderer.extra_ready());
}

#[test]
fn match_frame_develops_a_raw_clip_with_its_own_settings() {
    let _serial = serial();
    let dir = common::scratch("pro-raw-match");
    let seq = dir.join("A003");
    let _ = std::fs::remove_dir_all(&seq);
    let files =
        splice_raw::fixtures::write_sequence(&seq, "A003_", 6, &splice_raw::fixtures::DngSpec::default()).unwrap();
    let mut app = common::app(&dir);
    let r24 = FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "Raw".into(), width: 1280, height: 720, rate: r24 }).unwrap();
    app.run(Command::Import(vec![files[0].clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &files[0]);
    app.run(Command::OpenSource(id.clone())).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    let clip = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).unwrap().id.clone();
    // The clip's own development: exposure +2, decoded with the clip's settings.
    let settings: splice_model::schema::RawSettings =
        serde_json::from_value(serde_json::json!({"decodeUsing": "clip", "exposure": 2.0})).unwrap();
    app.edit(|p, c, _| splice_app::grade::edit_clip(p, &clip, c, |cl| cl.raw_settings = Some(settings.clone())))
        .unwrap();
    app.run(Command::OpenSource(id.clone())).unwrap();
    let source_settings = |a: &SpliceApp| {
        a.source.engine.as_ref().and_then(|e| e.project.clips.iter().next().and_then(|c| c.raw_settings.clone()))
    };
    assert_eq!(source_settings(&app), None, "opened from the bin: the item's defaults");
    app.run(Command::MatchFrameOf(clip)).unwrap();
    assert_eq!(source_settings(&app), Some(settings), "matched from the clip: its own settings");
}

#[test]
fn the_colour_page_fits_a_1400_by_900_window() {
    let _serial = serial();
    let dir = common::scratch("pro-colour-1400");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clips = bars(&mut app, &m, 1);
    app.run(Command::Select(vec![clips[0].clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Colour);
    let mut h = harness(app, Some(rs), [1400.0, 900.0]);
    h.step();
    h.step();
    let panel = h.state().panel_rects[&Tab::Colour];
    for label in ["Master", "Red", "Green", "Blue", "Hue vs sat"] {
        let r = h.get_by_label(label).rect();
        assert!(
            r.max.x <= panel.max.x + 0.5 && r.min.x >= panel.min.x - 0.5,
            "{label} at {r:?} is cut off by the panel {panel:?}"
        );
    }
    shoot(&mut h, "pro-colour-1400x900");
}

/// Multicam sync from item metadata against the reference's own results: `cases.json` run
/// through the reference's `multicam.js` `computeAngles` gives `expected.json`
/// (`node tests/data/multicam-sync/reference.mjs ../../multicam.js` regenerates it).
mod multicam_sync {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::Arc;

    use splice_app::multicam::{SyncBy, compute_angles};
    use splice_model::FrameRate;

    fn run(case: &str) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/multicam-sync");
        let read = |n: &str| -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(dir.join(n)).unwrap()).unwrap()
        };
        let (cases, expected) = (read("cases.json"), read("expected.json"));
        let c = &cases[case];
        let want = &expected[case];
        let fps = c["fps"].as_f64().unwrap();
        let frame_rate = c.get("frameRate").and_then(|v| v.as_str()).map(String::from).unwrap_or(format!("{fps}/1"));
        // Items as a project stores them (with a file field, here empty).
        let media: Vec<serde_json::Value> = c["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                let mut i = i.clone();
                i["src"] = serde_json::json!("");
                i
            })
            .collect();
        let project = serde_json::json!({
            "name": "Sync", "width": 640, "height": 360, "fps": fps, "frameRate": frame_rate,
            "media": media, "clips": c.get("clips").cloned().unwrap_or(serde_json::json!([])),
            "markers": c.get("markers").cloned().unwrap_or(serde_json::json!([])),
        });
        let p = splice_model::migrate::import_reference(&project, splice_model::migrate::ImportOptions::default())
            .unwrap()
            .valid()
            .unwrap();
        let items: Vec<Arc<splice_model::schema::Media>> = c["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| p.media.iter().find(|m| m.id.as_str() == i["id"].as_str().unwrap()).unwrap().clone())
            .collect();
        let by = match c["method"].as_str().unwrap() {
            "timecode" => SyncBy::Timecode,
            "marker" => SyncBy::Marker,
            _ => SyncBy::InPoints,
        };
        let rate: FrameRate = p.frame_rate;
        let got = compute_angles(&p, &items, by, &HashMap::new(), None);
        match (want.get("error"), got) {
            (Some(e), Err(g)) => assert_eq!(g, e.as_str().unwrap()),
            (Some(e), Ok(g)) => panic!("{case}: the reference refuses ({e}); native gave {g:?}"),
            (None, Err(g)) => panic!("{case}: the reference syncs; native refused: {g}"),
            (None, Ok(angles)) => {
                let want = want["angles"].as_array().unwrap();
                assert_eq!(angles.len(), want.len(), "{case}");
                for (a, w) in angles.iter().zip(want) {
                    assert_eq!(a.media.as_str(), w["mediaId"].as_str().unwrap(), "{case}");
                    let frames = (w["offset"].as_f64().unwrap() * rate.as_f64()).round() as i64;
                    assert_eq!(a.offset, rate.frames(frames), "{case}: {} offset", a.name);
                    assert!((a.source_in.as_secs_f64() - w["in"].as_f64().unwrap()).abs() < 1e-6, "{case}: in");
                    assert!(
                        (a.duration.as_secs_f64() - w["duration"].as_f64().unwrap()).abs() < 1e-6,
                        "{case}: duration"
                    );
                }
            }
        }
    }

    macro_rules! cases {
        ($($name:ident),* $(,)?) => { $( #[test] fn $name() { run(stringify!($name)); } )* };
    }

    cases!(
        timecode_text,
        timecode_frames,
        timecode_frames_at_the_items_rate,
        source_start_timecode_text,
        source_start_timecode_frames,
        null_timecode_falls_to_source_start,
        unreadable_timecode_is_not_replaced,
        drop_frame_timecode,
        marker_numbers,
        marker_numeric_text,
        marker_text_forms,
        marker_null_and_negative,
        unreadable_markers_fall_to_the_sequence,
    );
}

#[test]
fn kept_resolve_projects_are_bounded_at_startup_and_shown_in_about() {
    let dir = common::scratch("pro-kept");
    let config = dir.join("config");
    let _ = std::fs::remove_dir_all(&config);
    let kept = config.join("resolve-originals");
    std::fs::create_dir_all(&kept).unwrap();
    let (a, b, c) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
    let old = std::time::SystemTime::now() - Duration::from_secs(90 * 86_400);
    for sha in [&a, &b, &c] {
        let p = kept.join(format!("{sha}.db"));
        std::fs::write(&p, vec![0u8; 1000]).unwrap();
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(old).unwrap();
    }
    // A recent project refers to `a`, an autosave to `c`; nothing refers to `b`.
    let recent = dir.join("recent.splice");
    std::fs::write(&recent, serde_json::json!({"name": "R", "resolveSource": {"sha256": a}}).to_string()).unwrap();
    std::fs::create_dir_all(config.join("autosave")).unwrap();
    std::fs::write(config.join("autosave/x.splice"), serde_json::json!({"resolveSource": {"sha256": c}}).to_string())
        .unwrap();
    // What lies beside the autosaves (the mark of a run) is no project that cannot be read.
    std::fs::write(config.join("autosave/live-1a2b.lock"), "").unwrap();
    let prefs = splice_app::prefs::Prefs { recent: vec![recent], ..Default::default() };
    prefs.save(&config).unwrap();
    let app = common::app(&dir);
    assert!(kept.join(format!("{a}.db")).exists(), "referred to by a recent project");
    assert!(kept.join(format!("{c}.db")).exists(), "referred to by an autosave");
    assert!(!kept.join(format!("{b}.db")).exists(), "referred to by nothing and 90 days old");
    let about = app.about_folders().join("\n");
    assert!(about.contains("2 copies (2 referred to by a project)"), "{about}");
    assert!(about.contains(&kept.display().to_string()), "{about}");
}

/// The mode bits of a file or folder.
#[cfg(unix)]
fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn kept_resolve_copies_are_the_users_alone_whatever_the_umask() {
    use std::os::unix::fs::PermissionsExt;
    let _serial = serial();
    let dir = common::scratch("pro-kept-private");
    let Some(made) = resolve_library(&dir) else { return };
    let db = std::path::PathBuf::from(made["db"].as_str().unwrap());
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o600)).unwrap();
    // A usual umask, which would leave new files 0644 and folders 0755.
    // SAFETY: umask(2) only sets the process's file mode mask; it touches no memory.
    let old = unsafe { libc::umask(0o022) };
    let config = dir.join("config");
    let _ = std::fs::remove_dir_all(&config);
    let kept = config.join("resolve-originals");
    let opened = splice_app::interchange::open(&db, 0, Some(&kept));
    // SAFETY: as above, putting the mask back.
    unsafe { libc::umask(old) };
    opened.unwrap();
    let copies: Vec<_> = std::fs::read_dir(&kept).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert_eq!(mode(&kept), 0o700, "the kept-copies folder");
    assert_eq!(mode(&copies[0]), 0o600, "the copy");
    // A damaged copy is made again when the project is opened again.
    std::fs::write(&copies[0], b"not the project").unwrap();
    splice_app::interchange::open(&db, 0, Some(&kept)).unwrap();
    assert_eq!(std::fs::read(&copies[0]).unwrap(), std::fs::read(&db).unwrap());
    assert_eq!(std::fs::read_dir(&kept).unwrap().count(), 1, "nothing else is left there");
    // Copies an earlier version left readable by others are made the user's alone at startup.
    std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&copies[0], std::fs::Permissions::from_mode(0o644)).unwrap();
    let _app = common::app(&dir);
    assert_eq!((mode(&kept), mode(&copies[0])), (0o700, 0o600));
}

#[test]
fn a_recent_project_that_cannot_be_read_keeps_every_copy() {
    let dir = common::scratch("pro-kept-unplugged");
    let config = dir.join("config");
    let _ = std::fs::remove_dir_all(&config);
    let kept = config.join("resolve-originals");
    std::fs::create_dir_all(&kept).unwrap();
    // Its copy, 90 days old; the project that needs it is on a drive that is not plugged in.
    let sha = "d".repeat(64);
    let copy = kept.join(format!("{sha}.db"));
    std::fs::write(&copy, vec![0u8; 1000]).unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(90 * 86_400);
    std::fs::File::options().write(true).open(&copy).unwrap().set_modified(old).unwrap();
    let unplugged = dir.join("drive-not-plugged-in").join("show.splice");
    let prefs = splice_app::prefs::Prefs { recent: vec![unplugged.clone()], ..Default::default() };
    prefs.save(&config).unwrap();
    let app = common::app(&dir);
    assert!(copy.exists(), "a copy a project that could not be read may need was removed");
    let about = app.about_folders().join("\n");
    assert!(about.contains("None of them is removed while 1 recent project or autosave cannot be read"), "{about}");
    assert!(about.contains(&unplugged.display().to_string()), "{about}");
    // With the drive back (and the project not referring to it), the bound applies again.
    std::fs::create_dir_all(unplugged.parent().unwrap()).unwrap();
    std::fs::write(&unplugged, serde_json::json!({"name": "Show"}).to_string()).unwrap();
    let _app = common::app(&dir);
    assert!(!copy.exists(), "unreferenced and 90 days old once every project reads");
}
