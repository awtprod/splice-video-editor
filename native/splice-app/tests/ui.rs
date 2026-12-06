//! Off-screen interface tests: real egui frames of the whole application with scripted mouse and
//! keyboard input (egui_kittest), rendered on the software GPU (lavapipe on Linux, WARP on
//! Windows) through the same `wgpu` device the monitors composite on.
//!
//! Screenshots go to `SPLICE_SCREENS` (a folder) when it is set, else under the target folder.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::monitor::GpuContext;
use splice_model::schema::ClipKind;
use splice_model::{FrameRate, Time};
use splice_render::{Gpu, GpuOptions};

fn screens() -> PathBuf {
    let d = std::env::var_os("SPLICE_SCREENS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_TARGET_TMPDIR")).join("screens"));
    std::fs::create_dir_all(&d).expect("screens folder");
    d
}

/// The software GPU and an application using it, or `None` (with a note) when there is none.
fn gpu_app(dir: &Path) -> Option<(SpliceApp, egui_wgpu::RenderState)> {
    let gpu = match Gpu::new(&GpuOptions { software: true, ..Default::default() }) {
        Ok(g) => Arc::new(g),
        Err(e) => {
            // CI sets SPLICE_TEST_REQUIRE_GPU: there the software adapter must be present and a
            // test that cannot render fails instead of passing silently.
            if std::env::var_os("SPLICE_TEST_REQUIRE_GPU").is_some_and(|v| v == "1") {
                panic!("no software GPU, and SPLICE_TEST_REQUIRE_GPU=1: {e}");
            }
            eprintln!("no software GPU, skipped: {e}");
            return None;
        }
    };
    let rs =
        egui_kittest::wgpu::create_render_state(GpuContext::wgpu_setup(&gpu), egui_wgpu::RendererOptions::PREDICTABLE);
    let ctx = GpuContext::new(gpu, rs.clone());
    Some((common::app_with(dir, Some(ctx)), rs))
}

fn harness(app: SpliceApp, rs: Option<egui_wgpu::RenderState>, size: [f32; 2]) -> Harness<'static, SpliceApp> {
    let mut b = Harness::builder().with_size(size).with_accessibility_check(false).with_max_steps(400);
    if let Some(rs) = rs {
        b = b.renderer(egui_kittest::wgpu::WgpuTestRenderer::from_render_state(rs));
    }
    let mut h = b.build_ui_state(|ui, app: &mut SpliceApp| app.frame(ui), app);
    splice_app::theme::apply(&h.ctx);
    h.step();
    h
}

/// Steps frames until `done` holds (the application works in the background between frames).
fn step_until(h: &mut Harness<'_, SpliceApp>, what: &str, mut done: impl FnMut(&SpliceApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done(h.state()) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn shoot(h: &mut Harness<'_, SpliceApp>, name: &str) {
    match h.render() {
        Ok(img) => {
            let out = screens().join(format!("{name}.png"));
            img.save(&out).expect("write screenshot");
            for (tab, r) in h.state().panel_rects.clone() {
                let ppp = h.ctx.pixels_per_point();
                let (x, y) = ((r.min.x * ppp) as u32, (r.min.y * ppp) as u32);
                let (w, hh) = ((r.width() * ppp) as u32, (r.height() * ppp) as u32);
                if w > 4 && hh > 4 && x + w <= img.width() && y + hh <= img.height() {
                    let crop = image::imageops::crop_imm(&img, x, y, w, hh).to_image();
                    crop.save(screens().join(format!("{name}-{}.png", tab.title().to_lowercase())))
                        .expect("write crop");
                }
            }
            eprintln!("wrote {}", out.display());
        }
        Err(e) => {
            assert!(
                !std::env::var_os("SPLICE_TEST_REQUIRE_GPU").is_some_and(|v| v == "1"),
                "render failed with SPLICE_TEST_REQUIRE_GPU=1: {e}"
            );
            eprintln!("render failed ({e}); no screenshot");
        }
    }
}

fn press(h: &mut Harness<'_, SpliceApp>, mods: Modifiers, key: Key) {
    h.key_press_modifiers(mods, key);
    h.step();
    h.step();
}

fn type_text(h: &mut Harness<'_, SpliceApp>, text: &str) {
    h.event(Event::Text(text.into()));
    h.step();
}

fn click_at(h: &mut Harness<'_, SpliceApp>, pos: Pos2, mods: Modifiers) {
    h.event_modifiers(Event::PointerMoved(pos), mods);
    h.step();
    h.event_modifiers(
        Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: mods },
        mods,
    );
    h.step();
    h.event_modifiers(
        Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: mods },
        mods,
    );
    h.step();
    h.step();
}

/// A drag with `mods` held throughout.
fn drag(h: &mut Harness<'_, SpliceApp>, from: Pos2, to: Pos2, mods: Modifiers) {
    h.event_modifiers(Event::PointerMoved(from), mods);
    h.step();
    h.event_modifiers(
        Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: mods },
        mods,
    );
    h.step();
    for i in 1..=8 {
        let p = from + (to - from) * (i as f32 / 8.0);
        h.event_modifiers(Event::PointerMoved(p), mods);
        h.step();
    }
    h.event_modifiers(
        Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: mods },
        mods,
    );
    h.step();
    h.step();
}

/// Types a path into the file browser's Folder field and presses Enter.
fn browse_to(h: &mut Harness<'_, SpliceApp>, path: &Path) {
    // A new modal sizes itself invisibly on its first frame.
    h.step();
    h.step();
    h.get_by_label("Folder").click();
    h.step();
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, &path.to_string_lossy());
    press(h, Modifiers::NONE, Key::Enter);
}

#[test]
fn scripted_session_open_import_edit_undo_save_reopen() {
    let dir = common::scratch("ui-session");
    let m = common::media(&dir);
    let Some((app, rs)) = gpu_app(&dir) else { return };
    // A project to open.
    let start = dir.join("start.splice");
    let mut d = splice_app::document::Document::new("Short film", 1920, 1080, FrameRate::new(24000, 1001).unwrap());
    d.save(Some(&start)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    shoot(&mut h, "01-empty");

    // Open it through the File menu and the file browser.
    h.get_by_label("File").click();
    h.step();
    h.step();
    h.get_by_label("Open project… Ctrl+O").click();
    h.step();
    h.step();
    assert!(h.state().dialog.is_some(), "the open dialog is up");
    browse_to(&mut h, &start);
    h.get_by_label("Open").click();
    h.step();
    h.step();
    assert_eq!(h.state().doc.path.as_deref(), Some(start.as_path()));
    assert_eq!(h.state().doc.project().name, "Short film");

    // Import two files with Ctrl+I: browse to the folder, Ctrl+click both, Import.
    press(&mut h, Modifiers::COMMAND, Key::I);
    browse_to(&mut h, &dir);
    h.get_by_label("camera-a.mov").click();
    h.step();
    h.get_by_label("tone.wav").click_modifiers(Modifiers::COMMAND);
    h.step();
    h.get_by_label("Import").click();
    h.step();
    step_until(&mut h, "the probes", |a| a.prober.pending() == 0 && a.doc.project().media.len() == 2);
    assert!(h.state().dialog.is_none());
    for _ in 0..10 {
        h.step();
    }
    shoot(&mut h, "02-imported");

    // Open the camera clip in the source monitor from its context menu.
    h.get_by_label("video camera-a.mov").click_secondary();
    for _ in 0..3 {
        h.step();
    }
    h.get_by_label("Open in source monitor").click();
    step_until(&mut h, "the source frame", |a| a.source.media.is_some() && a.source.view.presented > 0);
    // Mark frames 12 to 35 with the keys, then overwrite with "." (period).
    for _ in 0..12 {
        press(&mut h, Modifiers::NONE, Key::ArrowRight);
    }
    press(&mut h, Modifiers::NONE, Key::I);
    for _ in 0..23 {
        press(&mut h, Modifiers::NONE, Key::ArrowRight);
    }
    press(&mut h, Modifiers::NONE, Key::O);
    let rate = h.state().source.frame_rate;
    assert_eq!(h.state().source.mark_in, Some(rate.frames(12)));
    assert_eq!(h.state().source.mark_out, Some(rate.frames(36)), "Out includes the frame under it");
    press(&mut h, Modifiers::NONE, Key::Period);
    assert_eq!(h.state().doc.project().clips.len(), 2, "picture and sound placed");
    // Park the playhead inside the edit: the program shows its picture.
    h.state_mut().run(splice_app::Command::Seek(rate.frames(6))).unwrap();
    step_until(&mut h, "the program frame", |a| a.program.last == splice_app::program::Drawn::Picture);
    for _ in 0..5 {
        h.step();
    }
    shoot(&mut h, "03-overwrite");

    // Click the picture clip in the timeline, see it in the inspector, delete it, undo.
    let p = h.state().doc.project().clone();
    let v = p.clips.iter().find(|c| c.kind == ClipKind::Video).unwrap().id.clone();
    let at = h.state().timeline.clip_center(&p, &v).expect("the clip is in view");
    click_at(&mut h, at, Modifiers::NONE);
    assert!(h.state().selection.contains(&v), "a click selects the clip");
    assert_eq!(h.state().selection.len(), 2, "with linked selection, its sound too");
    for _ in 0..3 {
        h.step();
    }
    shoot(&mut h, "04-selected");
    press(&mut h, Modifiers::NONE, Key::Delete);
    assert_eq!(h.state().doc.project().clips.len(), 0);
    press(&mut h, Modifiers::COMMAND, Key::Z);
    assert_eq!(h.state().doc.project(), &p, "Ctrl+Z undoes the delete");

    // Drag the clip pair later on the timeline (snapping off so the drop lands exactly).
    press(&mut h, Modifiers::NONE, Key::N);
    let pps = h.state().timeline.pps as f32;
    drag(&mut h, at, at + egui::vec2(pps * 2.0, 0.0), Modifiers::NONE);
    let moved = h.state().doc.project().clip(&v).unwrap().start;
    assert!((moved.as_secs_f64() - 2.0).abs() < 0.1, "dragged two seconds later: {moved:?}");
    press(&mut h, Modifiers::COMMAND, Key::Z);
    assert_eq!(h.state().doc.project(), &p);

    // Save with Ctrl+S and reopen in a fresh application: equal.
    assert!(h.state().doc.dirty());
    press(&mut h, Modifiers::COMMAND, Key::S);
    wait_settled(&mut h);
    assert!(!h.state().doc.dirty(), "saved");
    let saved = h.state().doc.project().clone();
    let mut again = common::app(&dir);
    again.run(splice_app::Command::Open(start.clone())).unwrap();
    assert_eq!(again.doc.project(), &saved, "reopened equal");
    let _ = m;
}

#[test]
fn timeline_mouse_edits_trim_roll_slip_razor_marquee() {
    let dir = common::scratch("ui-timeline");
    let mut app = common::app(&dir);
    app.replace_document(splice_app::document::Document::from_valid(splice_app::document::bench_project(60, None)));
    app.prefs.snapping = false;
    let mut h = harness(app, None, [1400.0, 900.0]);
    for _ in 0..3 {
        h.step();
    }
    {
        let a = h.state_mut();
        a.timeline.pps = 30.0;
        a.timeline.left = 0.0;
        let p = a.doc.project().clone();
        a.timeline.scroll_to_track(&p, splice_model::schema::TrackRef::video(1).unwrap());
    }
    h.step();
    let p = h.state().doc.project().clone();
    let first = |p: &splice_model::Project| {
        p.clips
            .iter()
            .filter(|c| c.kind == ClipKind::Video && c.track.index() == 1)
            .min_by_key(|c| c.start)
            .unwrap()
            .clone()
    };
    let c = first(&p);
    let tl = h.state().timeline.rect;
    let pps = h.state().timeline.pps as f32;
    let y = h.state().timeline.clip_center(&p, &c.id).unwrap().y;
    let x_of = |h: &Harness<'_, SpliceApp>, t: Time| tl.min.x + h.state().timeline.x_of(t);
    // Trim the end two seconds earlier by dragging its edge.
    let end = Pos2::new(x_of(&h, c.end()) - 2.0, y);
    drag(&mut h, end, end - egui::vec2(pps, 0.0), Modifiers::NONE);
    let after = h.state().doc.project().clip(&c.id).unwrap().clone();
    assert!(after.end() < c.end(), "the end moved earlier: {:?} → {:?} ({:?})", c.end(), after.end(), h.state().status);
    let partner = p.clips.iter().find(|o| o.link_group == c.link_group && o.id != c.id).unwrap();
    assert_eq!(h.state().doc.project().clip(&partner.id).unwrap().end(), after.end(), "the linked sound followed");
    press(&mut h, Modifiers::COMMAND, Key::Z);
    // Alt+drag slips the source under the clip.
    let mid = h.state().timeline.clip_center(&p, &c.id).unwrap();
    drag(&mut h, mid, mid + egui::vec2(pps * 0.5, 0.0), Modifiers::ALT);
    assert_ne!(h.state().doc.project().clip(&c.id).unwrap().source_in, c.source_in, "slipped");
    assert_eq!(h.state().doc.project().clip(&c.id).unwrap().start, c.start, "a slip keeps the clip in place");
    press(&mut h, Modifiers::COMMAND, Key::Z);
    // The razor tool (C) cuts where clicked; V returns to selection.
    press(&mut h, Modifiers::NONE, Key::C);
    let n = h.state().doc.project().clips.len();
    let cut = Pos2::new(x_of(&h, c.start + Time::from_ticks(c.duration.ticks() / 2)), y);
    click_at(&mut h, cut, Modifiers::NONE);
    assert_eq!(h.state().doc.project().clips.len(), n + 2, "the razor cut the picture and its linked sound");
    press(&mut h, Modifiers::NONE, Key::V);
    press(&mut h, Modifiers::COMMAND, Key::Z);
    // Shift+drag on the cut between two adjacent V1 clips rolls it: one edge out, the other in.
    let v1: Vec<_> = {
        let mut v: Vec<_> =
            p.clips.iter().filter(|c| c.kind == ClipKind::Video && c.track.index() == 1).cloned().collect();
        v.sort_by_key(|c| c.start);
        v
    };
    let (left, right) = v1
        .windows(2)
        .map(|w| (w[0].clone(), w[1].clone()))
        .find(|(a, b)| a.end() == b.start)
        .expect("two adjacent clips");
    let cut = Pos2::new(x_of(&h, left.end()) - 2.0, y);
    let target = left.end() - p.frame_rate.frames(6);
    let to = Pos2::new(x_of(&h, target), y);
    drag(&mut h, cut, to, Modifiers::SHIFT);
    let now = h.state().doc.project().clone();
    let (l2, r2) = (now.clip(&left.id).unwrap(), now.clip(&right.id).unwrap());
    assert!(l2.end() < left.end(), "the outgoing clip got shorter: {:?} ({:?})", l2.end(), h.state().status);
    assert_eq!(l2.end(), r2.start, "the cut moved as one: a roll");
    assert_eq!(r2.end(), right.end(), "the incoming clip's end stayed");
    press(&mut h, Modifiers::COMMAND, Key::Z);
    assert_eq!(h.state().doc.project().clip(&left.id).unwrap().end(), left.end());
    // A marquee from the empty space after the last clip back over V1 selects V1's clips.
    h.state_mut().select(Vec::new(), splice_app::commands::SelectMode::Replace);
    let last_end = p.timeline_end();
    let from = Pos2::new(x_of(&h, last_end) + 30.0, y + 8.0);
    assert!(from.x < tl.max.x - 10.0, "empty space is in view");
    let to = Pos2::new(x_of(&h, c.start) + 4.0, y - 8.0);
    drag(&mut h, from, to, Modifiers::NONE);
    let selected = h.state().selection.clone();
    for clip in &v1 {
        assert!(selected.contains(&clip.id), "{} is inside the rectangle", clip.id.as_str());
    }
    assert!(
        selected.iter().all(|id| h.state().doc.project().clip(id).is_some_and(|c| c.track.index() == 1)),
        "only V1/A1 clips: {selected:?}"
    );
    // Ctrl+wheel zooms around the pointer.
    let before = h.state().timeline.pps;
    h.event_modifiers(Event::PointerMoved(mid), Modifiers::COMMAND);
    h.step();
    for _ in 0..4 {
        h.event_modifiers(
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, 2.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: Modifiers::COMMAND,
            },
            Modifiers::COMMAND,
        );
        h.step();
    }
    h.step();
    assert!(h.state().timeline.pps > before, "Ctrl+wheel zoomed in: {before} → {}", h.state().timeline.pps);
    // Shuttle and stop on the program.
    press(&mut h, Modifiers::NONE, Key::L);
    assert_eq!(h.state().transport.rate, 1.0);
    press(&mut h, Modifiers::NONE, Key::L);
    assert_eq!(h.state().transport.rate, 2.0, "L again doubles");
    press(&mut h, Modifiers::NONE, Key::K);
    assert_eq!(h.state().transport.rate, 0.0);
    h.state_mut().run(splice_app::Command::Seek(Time::from_secs(4))).unwrap();
    press(&mut h, Modifiers::NONE, Key::J);
    assert_eq!(h.state().transport.rate, -1.0);
    press(&mut h, Modifiers::NONE, Key::K);
}

#[test]
fn typing_in_a_field_does_not_trigger_shortcuts_and_the_keymap_remaps() {
    let dir = common::scratch("ui-keys");
    let mut app = common::app(&dir);
    app.replace_document(splice_app::document::Document::from_valid(splice_app::document::bench_project(10, None)));
    let mut h = harness(app, None, [1400.0, 900.0]);
    h.get_by_label("Search").click();
    h.step();
    type_text(&mut h, "jkl i");
    press(&mut h, Modifiers::NONE, Key::J);
    assert_eq!(h.state().transport.rate, 0.0, "J went to the search field");
    assert_eq!(h.state().bins.filter, "jkl i");
    assert!(h.state().doc.project().marks.is_none(), "I did not mark");
    // Remap play/pause to P.
    let text = splice_app::keymap::DEFAULT_KEYMAP.replace("play-pause = Space", "play-pause = P");
    let km = splice_app::keymap::Keymap::parse(&text).unwrap();
    h.state_mut().keymap = km;
    h.event(Event::PointerMoved(Pos2::new(5.0, 300.0)));
    h.ctx.memory_mut(|m| {
        if let Some(f) = m.focused() {
            m.surrender_focus(f);
        }
    });
    h.step();
    press(&mut h, Modifiers::NONE, Key::P);
    assert_eq!(h.state().transport.rate, 1.0, "P plays after remapping");
}

#[test]
fn ten_thousand_clips_stay_cheap_to_draw() {
    let dir = common::scratch("ui-10k");
    let mut app = common::app(&dir);
    app.replace_document(splice_app::document::Document::from_valid(splice_app::document::bench_project(10_000, None)));
    let mut h = harness(app, None, [1600.0, 960.0]);
    h.step();
    let mut ms: Vec<f64> = Vec::new();
    let tl = h.state().timeline.rect;
    let mid = Pos2::new(tl.center().x, tl.min.y + 80.0);
    for i in 0..120 {
        h.event(Event::PointerMoved(mid));
        h.event(Event::Zoom(if i < 60 { 0.92 } else { 1.0 / 0.92 }));
        let t = Instant::now();
        h.step();
        ms.push(t.elapsed().as_secs_f64() * 1e3);
    }
    for _ in 0..60 {
        h.event(Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(-60.0, 0.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        });
        let t = Instant::now();
        h.step();
        ms.push(t.elapsed().as_secs_f64() * 1e3);
    }
    ms.sort_by(|a, b| a.total_cmp(b));
    let p50 = ms[ms.len() / 2];
    let p95 = ms[ms.len() * 95 / 100];
    eprintln!(
        "10,000 clips, interface CPU per frame (kittest, no GPU): p50 {p50:.2} ms, p95 {p95:.2} ms, max {:.2} ms; drawn last frame {}",
        ms[ms.len() - 1],
        h.state().timeline.drawn
    );
    // A generous bound for unoptimised test builds on shared CI machines: the point is that
    // culling works (a frame that drew all 10,000 clips with text took far longer).
    assert!(p95 < 250.0, "p95 {p95:.1} ms");
}

#[test]
fn every_panel_renders_with_thumbnails_and_a_reference_project() {
    let dir = common::scratch("ui-panels");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.run(splice_app::Command::Import(vec![m.prores.clone(), m.h264.clone(), m.tone.clone()])).unwrap();
    common::wait_probes(&mut app);
    let a = common::media_id(&app, &m.prores);
    let b = common::media_id(&app, &m.h264);
    let tone = common::media_id(&app, &m.tone);
    app.run(splice_app::Command::AddBin("Cameras".into())).unwrap();
    app.run(splice_app::Command::OpenSource(b.clone())).unwrap();
    app.run(splice_app::Command::Place(splice_model::edit::ops::PlaceMode::Append)).unwrap();
    app.run(splice_app::Command::OpenSource(a.clone())).unwrap();
    app.run(splice_app::Command::Place(splice_model::edit::ops::PlaceMode::Append)).unwrap();
    app.run(splice_app::Command::OpenSource(tone)).unwrap();
    app.run(splice_app::Command::SetTargets { picture: None, sound: splice_app::commands::SoundTarget::Track(3) })
        .unwrap();
    app.run(splice_app::Command::Place(splice_model::edit::ops::PlaceMode::Append)).unwrap();
    app.run(splice_app::Command::OpenSource(a.clone())).unwrap();
    app.run(splice_app::Command::SourceMark(splice_model::edit::Edge::Start, Some(Time::from_secs_f64(0.5).unwrap())))
        .unwrap();
    app.run(splice_app::Command::SourceMark(splice_model::edit::Edge::End, Some(Time::from_secs_f64(1.5).unwrap())))
        .unwrap();
    app.run(splice_app::Command::SourceSeek(Time::from_secs_f64(1.0).unwrap())).unwrap();
    app.run(splice_app::Command::Seek(Time::from_secs_f64(2.5).unwrap())).unwrap();
    let first = app.doc.project().clips.iter().find(|c| c.media_id.as_ref() == Some(&a)).unwrap().id.clone();
    app.run(splice_app::Command::Select(vec![first.clone()], splice_app::commands::SelectMode::Replace)).unwrap();
    app.timeline.zoom_to_fit(app.doc.project().timeline_end());
    app.prefs.bin_thumbnails = true;
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "both monitors", |a| {
        eprintln!(
            "program {} source {} thumbs {} last {:?} source status {:?}",
            a.program.view.presented,
            a.source.view.presented,
            a.thumbs.len(),
            a.program.last,
            a.source.status
        );
        a.program.last == splice_app::program::Drawn::Picture && a.source.view.presented > 0 && !a.thumbs.is_empty()
    });
    for _ in 0..10 {
        h.step();
    }
    // The program monitor shows the camera clip's picture (not black).
    let gpu = h.state().gpu.clone().unwrap();
    let (w, hh, px) = h.state().program.view.read_display(&gpu).unwrap();
    let lit = px.as_chunks::<4>().0.iter().filter(|p| p[0] as u32 + p[1] as u32 + p[2] as u32 > 60).count();
    assert!(lit > (w * hh / 4) as usize, "the program monitor shows a picture ({lit} of {} pixels lit)", w * hh);
    shoot(&mut h, "05-panels");
    for tab in Tab::ALL {
        assert!(h.state().panel_rects.contains_key(&tab), "{tab:?} drawn");
    }
    h.state_mut().prefs.bin_thumbnails = false;
    h.step();
    h.step();
    shoot(&mut h, "06-bin-list");
    // Kept for running the real window on the same project.
    let saved = dir.join("panels.splice");
    h.state_mut().run(splice_app::Command::SaveAs(saved.clone())).unwrap();
    h.state_mut().wait_background(Duration::from_secs(30));
    eprintln!("saved {}", saved.display());
}

fn reference_project(dir: &Path, media: &Path) -> PathBuf {
    let orig = dir.join("old.splice.json");
    let v = serde_json::json!({"name": "Old", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "a", "name": "A", "src": media, "type": "video", "duration": 2.002}], "clips": []});
    std::fs::write(&orig, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    orig
}

fn wait_settled(h: &mut Harness<'_, SpliceApp>) {
    for _ in 0..4 {
        h.step();
    }
    h.state_mut().wait_background(Duration::from_secs(30));
    for _ in 0..4 {
        h.step();
    }
}

#[test]
fn save_as_asks_before_replacing_and_never_replaces_the_reference_original() {
    let dir = common::scratch("ui-save-as");
    let m = common::media(&dir);
    let orig = reference_project(&dir, &m.prores);
    let other = dir.join("other.splice");
    splice_app::document::Document::new("Other", 1280, 720, FrameRate::whole(25).unwrap()).save(Some(&other)).unwrap();
    let (orig_bytes, other_bytes) = (std::fs::read(&orig).unwrap(), std::fs::read(&other).unwrap());
    let mut app = common::app(&dir);
    app.run(splice_app::Command::Open(orig.clone())).unwrap();
    let mut h = harness(app, None, [1400.0, 900.0]);
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
    h.step();
    match &h.state().dialog {
        Some(splice_app::dialogs::Dialog::File(b)) => {
            assert_eq!(b.dir, dir, "Save As starts beside the reference project");
            assert_ne!(dir.join(&b.name), orig, "the default name is not the original");
        }
        _ => panic!("Save As opened"),
    }
    browse_to(&mut h, &dir);
    // Choosing the original itself: refused, the file is untouched.
    h.get_by_label("old.splice.json").click();
    h.step();
    h.get_by_label("Save").click();
    wait_settled(&mut h);
    assert_eq!(std::fs::read(&orig).unwrap(), orig_bytes, "the reference original is never replaced");
    assert!(h.state().dialog.is_some(), "the dialog stays open and says why");
    // Choosing another existing project asks first; Cancel keeps it.
    h.get_by_label("other.splice").click();
    h.step();
    h.get_by_label("Save").click();
    for _ in 0..4 {
        h.step();
    }
    assert_eq!(std::fs::read(&other).unwrap(), other_bytes, "nothing written before the answer");
    // Pressing Save again is not consent: only Replace is.
    h.get_by_label("Save").click();
    h.state_mut().wait_background(Duration::from_secs(10));
    for _ in 0..4 {
        h.step();
    }
    assert_eq!(std::fs::read(&other).unwrap(), other_bytes, "a second Save does not replace it");
    h.get_by_label("Replace").click();
    wait_settled(&mut h);
    let written = std::fs::read_to_string(&other).unwrap();
    let state = match &h.state().dialog {
        Some(splice_app::dialogs::Dialog::File(b)) => format!("dialog open: {:?} {:?}", b.error, b.confirm_replace),
        _ => "no dialog".into(),
    };
    assert!(
        written.contains("schemaVersion") && written.contains("\"Old\""),
        "replaced after confirmation ({state}; {:?})",
        h.state().status
    );
    assert_eq!(h.state().doc.path.as_deref(), Some(other.as_path()));
}

#[test]
fn dont_save_then_cancel_keeps_unsaved_work_protected() {
    let dir = common::scratch("ui-discard");
    let mut app = common::app(&dir);
    app.run(splice_app::Command::AddTrack(splice_model::schema::TrackKind::Video)).unwrap();
    let autosave = app.doc.autosave_now().expect("autosaved");
    app.wait_background(Duration::from_secs(10));
    assert!(autosave.exists());
    let mut h = harness(app, None, [1400.0, 900.0]);
    let menu = |h: &mut Harness<'_, SpliceApp>, item: &str| {
        h.get_by_label("File").click();
        h.step();
        h.step();
        h.get_by_label(item).click();
        h.step();
        h.step();
        h.step();
    };
    // New → Don't save → Escape in the new-project dialog.
    menu(&mut h, "New project… Ctrl+Alt+N");
    h.get_by_label("Don't save").click();
    h.step();
    h.step();
    assert!(matches!(h.state().dialog, Some(splice_app::dialogs::Dialog::NewProject { .. })));
    press(&mut h, Modifiers::NONE, Key::Escape);
    assert!(h.state().dialog.is_none());
    assert!(h.state().doc.dirty(), "cancelling keeps the work unsaved");
    assert!(autosave.exists(), "and keeps its autosave");
    menu(&mut h, "New project… Ctrl+Alt+N");
    assert!(matches!(h.state().dialog, Some(splice_app::dialogs::Dialog::Unsaved(_))), "New asks again");
    h.get_by_label("Cancel").click();
    h.step();
    // Open → Don't save → cancel the browser → Quit still asks.
    menu(&mut h, "Open project… Ctrl+O");
    h.get_by_label("Don't save").click();
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label("Cancel").click();
    h.step();
    assert!(h.state().doc.dirty());
    menu(&mut h, "Quit");
    assert!(
        matches!(h.state().dialog, Some(splice_app::dialogs::Dialog::Unsaved(splice_app::dialogs::Then::Quit))),
        "Quit asks"
    );
    assert!(!h.state().close_now && !h.state().allow_close);
    assert!(autosave.exists());
}

#[test]
fn an_idle_window_stops_repainting_once_the_monitors_show_their_frames() {
    let dir = common::scratch("ui-idle");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.prefs.autosave_seconds = 0;
    app.run(splice_app::Command::Import(vec![m.prores.clone()])).unwrap();
    app.wait_background(Duration::from_secs(30));
    let a = common::media_id(&app, &m.prores);
    app.run(splice_app::Command::OpenSource(a)).unwrap();
    app.run(splice_app::Command::Place(splice_model::edit::ops::PlaceMode::Append)).unwrap();
    app.run(splice_app::Command::Seek(Time::from_secs_f64(0.5).unwrap())).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "both pictures", |a| {
        a.program.last == splice_app::program::Drawn::Picture && a.source.view.presented > 0
    });
    h.state_mut().status = None;
    // Nothing is playing or loading: the application must stop asking for frames.
    let settled = h.run_ok();
    assert!(settled.is_some(), "an idle window kept repainting");
}

#[test]
fn the_source_patch_controls_fit_at_1400_by_900() {
    let dir = common::scratch("ui-1400");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    app.run(splice_app::Command::Import(vec![m.prores.clone()])).unwrap();
    app.wait_background(Duration::from_secs(30));
    let a = common::media_id(&app, &m.prores);
    app.run(splice_app::Command::OpenSource(a)).unwrap();
    let mut h = harness(app, None, [1400.0, 900.0]);
    for _ in 0..4 {
        h.step();
    }
    let panel = h.state().panel_rects[&Tab::Source];
    for label in ["Insert", "Overwrite", "Append", "Picture", "Sound"] {
        let r = h.get_by_label(label).rect();
        assert!(r.max.y <= panel.max.y + 0.5, "{label} at {r:?} is outside the source panel {panel:?}");
    }
}

#[test]
fn dragging_the_source_picture_onto_a_track_places_it_there() {
    let dir = common::scratch("ui-drop");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    app.prefs.snapping = false;
    app.run(splice_app::Command::Import(vec![m.prores.clone()])).unwrap();
    app.wait_background(Duration::from_secs(30));
    let a = common::media_id(&app, &m.prores);
    app.run(splice_app::Command::OpenSource(a.clone())).unwrap();
    let mut h = harness(app, None, [1600.0, 960.0]);
    for _ in 0..4 {
        h.step();
    }
    {
        let s = h.state_mut();
        s.timeline.pps = 60.0;
        s.timeline.left = 0.0;
        s.timeline.top = 0.0;
    }
    h.step();
    let from = h.state().source_picture_rect().expect("the source picture").center();
    let p = h.state().doc.project().clone();
    let rows = splice_app::timeline::rows(&p);
    let tops = h.state().timeline.row_tops(&rows);
    let v2 = rows.iter().position(|l| *l == splice_model::schema::TrackRef::video(2).unwrap()).unwrap();
    let tl = h.state().timeline.rect;
    let to = Pos2::new(tl.min.x + h.state().timeline.x_of(Time::from_secs(1)), tl.min.y + tops[v2] + 10.0);
    drag(&mut h, from, to, Modifiers::NONE);
    let p = h.state().doc.project().clone();
    let v = p.clips.iter().find(|c| c.kind == ClipKind::Video).expect("placed by the drop");
    assert_eq!(v.track, splice_model::schema::TrackRef::video(2).unwrap(), "on the track it was dropped on");
    assert!((v.start.as_secs_f64() - 1.0).abs() < 0.05, "at the drop time: {:?}", v.start);
    assert!(p.clips.iter().any(|c| c.kind == ClipKind::Audio && c.track.index() == 2), "its sound follows to A2");
}

#[test]
fn save_and_quit_keeps_edits_made_while_saving() {
    let dir = common::scratch("ui-save-quit");
    let path = dir.join("p.splice");
    let mut app = common::app(&dir);
    app.prefs.autosave_seconds = 0;
    app.doc.save(Some(&path)).unwrap();
    app.run(splice_app::Command::AddTrack(splice_model::schema::TrackKind::Video)).unwrap();
    let target = path.clone();
    let (gate, hook) = common::Gate::new(splice_app::prefs::WriteStage::Rename, move |p| p == target);
    app.set_write_hook(hook);
    let mut h = harness(app, None, [1400.0, 900.0]);
    h.get_by_label("File").click();
    h.step();
    h.step();
    h.get_by_label("Quit").click();
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label("Save").click();
    h.step();
    h.step();
    gate.wait_held();
    // An edit attempted while the save is being written.
    let _ = h.state_mut().run(splice_app::Command::AddTrack(splice_model::schema::TrackKind::Video));
    gate.release();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !(h.state().close_now || h.state().allow_close) {
        assert!(Instant::now() < deadline, "the quit never finished");
        h.state_mut().wait_background(Duration::from_millis(50));
        h.step();
    }
    let on_disk = splice_model::migrate::open_native(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(&on_disk, h.state().doc.project().project(), "what the window showed at exit is what is on disk");
    assert_eq!(splice_app::app::exit_code(), 0);
}
