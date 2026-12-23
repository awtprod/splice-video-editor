//! The effect controls' speed ramp through scripted sessions on the software GPU: a preset is
//! one edit on the clip and its sound, keeps the source In and Out, draws on the monitor what the
//! export writes, saves and reopens; a key at the playhead, the ramp's sound and removing it; the
//! inspector says the ramp sets the speed.

mod common;

use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, shoot, step_until};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::export::{ExportSettings, Mixdown, Span};
use splice_app::program::Drawn;
use splice_model::edit::curves::{ramp_points, ramp_source};
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::ClipKind;
use splice_model::{ClipId, FrameRate, Time};

fn rate() -> FrameRate {
    FrameRate::new(24000, 1001).unwrap()
}

fn one_clip(app: &mut SpliceApp, media: &std::path::Path) -> ClipId {
    app.run(Command::NewProject { name: "Ramp".into(), width: 1280, height: 720, rate: rate() }).unwrap();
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

/// Two seconds whose every frame is one flat grey (luma 5 × its number), with a tone: a frame's
/// grey says which it is.
fn counter(dir: &std::path::Path) -> std::path::PathBuf {
    let p = dir.join("counter.mov");
    if !p.exists() {
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "nullsrc=s=320x180:r=24000/1001:d=2,format=yuv444p,geq=lum='16+4*N':cb=128:cr=128",
            "-f",
            "lavfi",
            "-i",
            "sine=r=48000:f=440:d=2",
            "-c:v",
            "prores_ks",
            "-profile:v",
            "3",
            "-c:a",
            "pcm_s16le",
            "-shortest",
            p.to_str().unwrap(),
        ]);
    }
    p
}

/// Source frame `n` of `path`, decoded to R'G'B' (its first pixel).
fn source_frame(path: &std::path::Path, n: usize) -> [u8; 3] {
    let rgb = splice_testmedia::ffmpeg_output(&[
        "-v",
        "error",
        "-i",
        path.to_str().unwrap(),
        "-vf",
        &format!(
            "select=eq(n\\,{n}),scale=in_color_matrix=bt709:in_range=tv:out_range=pc:flags=accurate_rnd+full_chroma_int,format=rgb24"
        ),
        "-frames:v",
        "1",
        "-f",
        "rawvideo",
        "-",
    ]);
    [rgb[0], rgb[1], rgb[2]]
}

#[test]
fn a_preset_ramp_is_one_edit_on_the_clip_and_its_sound_and_the_monitor_draws_what_the_export_writes() {
    let dir = common::scratch("ramp-preset");
    let counter = counter(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &counter);
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    let before = h.state().doc.project().clip(&clip).cloned().unwrap();
    let span = before.duration.as_secs_f64() * before.speed();
    let depth = h.state().doc.editor.undo_depth();
    // The group is open: a preset from it.
    h.get_by_label("Smooth Slow-Mo").click();
    h.step();
    h.step();
    let p = h.state().doc.project().clone();
    let c = p.clip(&clip).cloned().unwrap();
    let keys = ramp_points(&c).expect("a ramp");
    assert_eq!(keys.len(), 4);
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one edit");
    let plays = ramp_source(&keys, c.duration.as_secs_f64());
    println!("ramped: {:.3} s long, plays {plays:.3} s of {span:.3}", c.duration.as_secs_f64());
    assert!((plays - span).abs() < 0.05, "the source In and Out kept: {plays} of {span}");
    assert!(c.duration > before.duration, "a slow-motion ramp lengthens the clip");
    let sound = p.clips.iter().find(|o| o.kind == ClipKind::Audio && o.link_group == c.link_group).cloned().unwrap();
    assert_eq!(sound.duration, c.duration, "its sound follows");
    assert_eq!(sound.keyframes.as_ref().unwrap()["speed"], c.keyframes.as_ref().unwrap()["speed"]);
    shoot(&mut h, "ramp-01-preset");
    // Inside the slow part: the monitor and the export draw the same frame, the source frame
    // the ramp reaches there (each of the counter clip's frames is its own flat grey).
    let at = rate().frames(60);
    h.state_mut().run(Command::Seek(at)).unwrap();
    settle(&mut h);
    let gpu = h.state().gpu.clone().unwrap();
    let (mw, mh, md) = h.state().program.view.read_display(&gpu).unwrap();
    let mon = md[((mh / 2 * mw + mw / 2) * 4) as usize];
    let export = export_frame(&mut h, &dir, "ramped");
    let exp = display_code(export[(360 * 1280 + 640) * 3]);
    let source_s = ramp_source(&keys, at.as_secs_f64());
    let frame = (source_s * rate().as_f64() + 1e-6).floor() as usize;
    let want = display_code(source_frame(&counter, frame)[0]);
    println!(
        "at {:.3} s: source {source_s:.3} s (frame {frame}); monitor {mon}, export {exp:.1}, source frame {want:.1}",
        at.as_secs_f64()
    );
    assert!((f64::from(mon) - exp).abs() <= 3.0, "the monitor ({mon}) and the export ({exp:.1}) differ");
    assert!((exp - want).abs() <= 3.0, "the export ({exp:.1}) is not source frame {frame} ({want:.1})");
    let depth_after = h.state().doc.editor.undo_depth();
    // Saved and reopened: the same project.
    let path = dir.join("ramped.splice");
    h.state_mut().run(Command::SaveAs(path.clone())).unwrap();
    common::settle(h.state_mut());
    let saved = h.state().doc.project().clone();
    let mut again = common::app(&dir);
    again.run(Command::Open(path)).unwrap();
    assert_eq!(*again.doc.project(), saved, "reopened as saved");
    // Undone (the marks the export set first): no ramp, the old length.
    for _ in depth..depth_after {
        h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    }
    let c = h.state().doc.project().clip(&clip).cloned().unwrap();
    assert!(c.ramp().is_none());
    assert_eq!(c.duration, before.duration);
}

#[test]
fn a_key_at_the_playhead_the_ramp_sound_and_removing_the_ramp() {
    let dir = common::scratch("ramp-keys");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &m.prores);
    app.run(Command::Seek(rate().frames(24))).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    settle(&mut h);
    // No ramp yet: a key at the playhead starts one (keys at the start, here and the end, all
    // at the clip's speed), the same length.
    let before = h.state().doc.project().clip(&clip).cloned().unwrap();
    h.get_by_label("Add speed key at playhead").click();
    h.step();
    h.step();
    let c = h.state().doc.project().clip(&clip).cloned().unwrap();
    let keys = ramp_points(&c).expect("a ramp");
    assert_eq!(keys.iter().map(|k| k.value).collect::<Vec<_>>(), vec![100.0; 3]);
    assert!((keys[1].time - rate().frames(24).as_secs_f64()).abs() < 1e-6, "at the playhead");
    assert_eq!(c.duration, before.duration, "a flat ramp keeps the length");
    // The ramp's sound: muted, on the clip and its sound.
    h.get_by_label("Ramp sound").click();
    h.step();
    h.step();
    h.get_by_label("Mute").click();
    h.step();
    h.step();
    let p = h.state().doc.project().clone();
    for o in p.clips.iter().filter(|o| o.link_group == c.link_group) {
        assert_eq!(o.effects.as_ref().and_then(|e| e.speed_audio.as_deref()), Some("mute"), "{}", o.id.as_str());
    }
    // The inspector says the ramp sets the speed.
    h.state_mut().show_tab(Tab::Inspector);
    for _ in 0..3 {
        h.step();
    }
    assert!(h.query_by_label("A speed ramp sets this clip's speed: edit it under Effects.").is_some());
    shoot(&mut h, "ramp-02-inspector");
    h.state_mut().show_tab(Tab::Effects);
    for _ in 0..3 {
        h.step();
    }
    shoot(&mut h, "ramp-03-keys");
    // Removed: no speed keys, the same length.
    h.get_by_label("Remove ramp").click();
    h.step();
    h.step();
    let c = h.state().doc.project().clip(&clip).cloned().unwrap();
    assert!(c.ramp().is_none());
    assert_eq!(c.duration, before.duration);
}

#[test]
fn a_freeze_shows_the_frame_under_the_playhead_on_the_monitor_and_in_the_export() {
    let dir = common::scratch("ramp-freeze");
    let counter = counter(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = one_clip(&mut app, &counter);
    let length = app.doc.project().clip(&clip).unwrap().duration;
    app.run(Command::Seek(rate().frames(20))).unwrap();
    app.run(Command::Action(splice_app::keymap::Action::FreezeFrame)).unwrap();
    let p = app.doc.project().clone();
    assert_eq!(p.timeline_end(), length, "nothing moved");
    assert_eq!(p.clips.iter().filter(|c| c.kind == ClipKind::Audio).count(), 1, "the sound plays on in one piece");
    app.show_tab(Tab::Inspector);
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    assert!(h.query_by_label_contains("A freeze frame").is_some(), "the inspector says what it is");
    let source_out = format!("{:.3} s", rate().frames(20).as_secs_f64());
    assert_eq!(h.get_all_by_label(&source_out).count(), 2, "it uses one instant of its source: In and Out");
    // The frame before, the first frozen one and the last: 19, 20 and 20.
    let last = rate().frame_round(length) - 1;
    for (at, source) in [(19, 19), (20, 20), (last, 20)] {
        h.state_mut().run(Command::Seek(rate().frames(at))).unwrap();
        settle(&mut h);
        let gpu = h.state().gpu.clone().unwrap();
        let (mw, mh, md) = h.state().program.view.read_display(&gpu).unwrap();
        let mon = f64::from(md[((mh / 2 * mw + mw / 2) * 4) as usize]);
        let exp = display_code(export_frame(&mut h, &dir, &format!("freeze-{at}"))[(360 * 1280 + 640) * 3]);
        let want = display_code(source_frame(&counter, source)[0]);
        println!("frame {at}: monitor {mon}, export {exp:.1}, source frame {source} {want:.1}");
        assert!((mon - want).abs() <= 1.6 && (exp - want).abs() <= 1.6, "frame {at}");
    }
    shoot(&mut h, "ramp-freeze");
}
