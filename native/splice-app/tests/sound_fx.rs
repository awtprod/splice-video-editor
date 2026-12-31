//! The sound controls, as used and as exported: fade handles, the effects panel for a clip, a
//! track and the master, gain in dB and the boost, channels, and the loudness meter. What they do
//! is measured in exported files with `ffmpeg`.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode, SoundTarget};
use splice_app::export::{ExportSettings, Mixdown};
use splice_app::sound_fx::FxTarget;
use splice_model::edit::Edge;
use splice_model::edit::ops::PlaceMode;
use splice_model::edit::project_ops::ClipSound;
use splice_model::schema::{AudioFx, ChannelMap, Clip};
use splice_model::{FrameRate, Time, ValidProject};

/// One software GPU: one test at a time (Windows' is slow enough for a wait to time out).
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn rate() -> FrameRate {
    FrameRate::new(25, 1).unwrap()
}

/// `seconds` of sound made by an `aevalsrc` expression per channel, in stereo.
fn tone(dir: &Path, name: &str, left: &str, right: &str, seconds: u32) -> PathBuf {
    let out = dir.join(format!("{name}.wav"));
    let src = format!("aevalsrc='{left}|{right}':s=48000:d={seconds}");
    splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", &src, "-c:a", "pcm_f32le", out.to_str().unwrap()]);
    out
}

/// An application with `sound` on A1, selected.
fn sounding(name: &str, left: &str, right: &str, seconds: u32) -> Option<(Harness<'static, SpliceApp>, PathBuf)> {
    let dir = common::scratch(name);
    let file = tone(&dir, "source", left, right, seconds);
    let (mut app, rs) = gpu_app(&dir)?;
    app.run(Command::NewProject { name: "Sound".into(), width: 640, height: 360, rate: rate() }).unwrap();
    app.run(Command::Import(vec![file.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &file);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::SetTargets { picture: None, sound: SoundTarget::Track(1) }).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let clip = app.doc.project().clips.iter().next().unwrap().id.clone();
    app.run(Command::Select(vec![clip], SelectMode::Replace)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let mut h = harness(app, Some(rs), [1800.0, 1000.0]);
    h.step();
    Some((h, dir))
}

fn clip(h: &Harness<'_, SpliceApp>) -> Clip {
    (**h.state().doc.project().clips.iter().next().unwrap()).clone()
}

/// Exports the sequence and returns the file.
fn export(h: &mut Harness<'_, SpliceApp>, dir: &Path, name: &str) -> PathBuf {
    let mut s = ExportSettings::new(name, dir);
    s.preset = "prores_proxy".into();
    s.mixdown = Mixdown::Stereo;
    let out = s.path.clone();
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(h, "the export", |a| a.export.is_none());
    h.state_mut().dialog = None;
    h.step();
    out
}

/// The exported sound, as (left, right) samples at 48 kHz.
fn decoded(file: &Path) -> Vec<[f64; 2]> {
    let raw = splice_testmedia::ffmpeg_output(&[
        "-v",
        "error",
        "-i",
        file.to_str().unwrap(),
        "-map",
        "0:a:0",
        "-ac",
        "2",
        "-ar",
        "48000",
        "-f",
        "f32le",
        "-",
    ]);
    raw.as_chunks::<8>()
        .0
        .iter()
        .map(|b| [0, 4].map(|i| f64::from(f32::from_le_bytes(b[i..i + 4].try_into().unwrap()))))
        .collect()
}

/// RMS in dBFS of a channel between two times.
fn level(s: &[[f64; 2]], ch: usize, from: f64, to: f64) -> f64 {
    let v = &s[(from * 48e3) as usize..(to * 48e3) as usize];
    10.0 * (v.iter().map(|x| x[ch] * x[ch]).sum::<f64>() / v.len() as f64).max(1e-20).log10()
}

/// The level in dBFS (RMS) of frequency `f` in a channel between two times.
fn level_at(s: &[[f64; 2]], ch: usize, f: f64, from: f64, to: f64) -> f64 {
    let v = &s[(from * 48e3) as usize..(to * 48e3) as usize];
    let (mut re, mut im) = (0.0, 0.0);
    for (i, x) in v.iter().enumerate() {
        let a = std::f64::consts::TAU * f * i as f64 / 48e3;
        re += x[ch] * a.cos();
        im += x[ch] * a.sin();
    }
    let amp = 2.0 * (re * re + im * im).sqrt() / v.len() as f64;
    20.0 * (amp / 2f64.sqrt()).max(1e-10).log10()
}

fn drag(h: &mut Harness<'_, SpliceApp>, from: Pos2, to: Pos2) {
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(button(from, true));
    h.step();
    for i in 1..=6 {
        h.event(Event::PointerMoved(from + (to - from) * (i as f32 / 6.0)));
        h.step();
    }
    h.event(button(to, false));
    h.step();
    h.step();
}

/// Scrolls the panel until the control is in view and still.
fn reveal(h: &mut Harness<'_, SpliceApp>, role: Role, label: &str) {
    h.get_by_role_and_label(role, label).scroll_to_me();
    let (mut at, mut still) = (egui::Rect::NOTHING, 0);
    for _ in 0..60 {
        h.step();
        let now = h.get_by_role_and_label(role, label).rect();
        still = if now == at { still + 1 } else { 0 };
        if still == 3 {
            return;
        }
        at = now;
    }
    panic!("{label} did not come to rest");
}

/// Types `text` into the number field labelled `label`.
fn enter(h: &mut Harness<'_, SpliceApp>, label: &str, text: &str) {
    reveal(h, Role::SpinButton, label);
    h.get_by_role_and_label(Role::SpinButton, label).click();
    h.step();
    h.step();
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, text);
    press(h, Modifiers::NONE, Key::Enter);
    h.step();
}

fn check(h: &mut Harness<'_, SpliceApp>, label: &str) {
    reveal(h, Role::CheckBox, label);
    h.get_by_role_and_label(Role::CheckBox, label).click();
    h.step();
    h.step();
}

fn choose(h: &mut Harness<'_, SpliceApp>, list: &str, item: &str) {
    reveal(h, Role::ComboBox, list);
    h.get_by_role_and_label(Role::ComboBox, list).click();
    h.step();
    h.step();
    h.get_all_by_label(item).last().expect("the entry").click();
    h.step();
    h.step();
}

const SINE: &str = "0.1*sin(2*PI*1000*t)";

#[test]
fn a_fade_handle_dragged_is_the_fade_exported() {
    let _serial = serial();
    let Some((mut h, dir)) = sounding("fx-fade", SINE, SINE, 4) else { return };
    h.state_mut().timeline.pps = 200.0;
    h.step();
    let id = clip(&h).id;
    let depth = h.state().doc.editor.undo_depth();
    let from = h.state().fade_handle(&id, Edge::Start).unwrap();
    let x0 = h.state().timeline.rect.min.x + h.state().timeline.x_of(Time::ZERO);
    drag(&mut h, from, from + vec2(200.0, 0.0));
    let from = h.state().fade_handle(&id, Edge::End).unwrap();
    drag(&mut h, from, from - vec2(100.0, 0.0));
    let c = clip(&h);
    assert_eq!(
        (c.fade_in, c.fade_out),
        (Some(Time::from_secs(1)), Some(rate().snap(Time::from_secs_f64(0.5).unwrap())))
    );
    assert_eq!((c.start, c.duration), (Time::ZERO, Time::from_secs(4)), "not trimmed or moved");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 2);
    // The handle is where the fade ends.
    let at = h.state().fade_handle(&id, Edge::Start).unwrap();
    assert!((at.x - x0 - 200.0).abs() < 0.6, "{at:?}");
    shoot(&mut h, "fx-01-fades");
    let s = decoded(&export(&mut h, &dir, "fades"));
    let full = level(&s, 0, 1.5, 3.0);
    let out = 4.0 - c.fade_out.unwrap().as_secs_f64() / 2.0;
    let (half, late) = (level(&s, 0, 0.495, 0.505) - full, level(&s, 0, out - 0.005, out + 0.005) - full);
    println!(
        "fade in, half way: {half:.2} dB; fade out, half way: {late:.2} dB; start {:.1} dB",
        level(&s, 0, 0.0, 0.01)
    );
    assert!((half + 6.02).abs() < 0.3 && (late + 6.02).abs() < 0.3, "{half} {late}");
    assert!(level(&s, 0, 0.0, 0.01) < full - 35.0);
}

#[test]
fn the_panel_shapes_a_clip_a_track_and_the_master_in_the_export() {
    let _serial = serial();
    // Tones at 100 Hz and 1 kHz, 6 dB apart from full by 20 dB.
    let mix = "0.1*sin(2*PI*100*t)+0.1*sin(2*PI*1000*t)";
    let Some((mut h, dir)) = sounding("fx-panel", mix, mix, 4) else { return };
    let before = decoded(&export(&mut h, &dir, "before"));
    // The clip: the inspector's button opens the panel, which shows the selected clip.
    reveal(&mut h, Role::Button, "Sound effects…");
    h.get_by_label("Sound effects…").click();
    h.step();
    h.step();
    assert!(h.state().visible.contains(&Tab::SoundFx));
    reveal(&mut h, Role::Button, "Add band");
    h.get_by_label("Add band").click();
    h.step();
    h.step();
    enter(&mut h, "Band 1 frequency", "100");
    enter(&mut h, "Band 1 gain", "-12");
    let eq = clip(&h).audio_fx.unwrap().eq.unwrap();
    assert_eq!((eq.bands.len(), eq.bands[0].freq, eq.bands[0].gain), (1, 100.0, Some(-12.0)));
    shoot(&mut h, "fx-02-clip-eq");
    // The track, from its strip in the mixer: a boost of 10 dB.
    h.state_mut().show_tab(Tab::Mixer);
    h.step();
    h.step();
    h.get_by_label("Sound effects of A1").click();
    h.step();
    h.step();
    assert_eq!(h.state().sound_fx.target, Some(FxTarget::Track(1)));
    enter(&mut h, "Boost", "10");
    let mixes = h.state().doc.project().track_mix.clone().unwrap();
    assert_eq!(mixes.get("-1").unwrap().fx.as_ref().unwrap().boost, Some(10.0));
    let s = decoded(&export(&mut h, &dir, "clip-and-track"));
    let d = |f| level_at(&s, 0, f, 1.0, 3.0) - level_at(&before, 0, f, 1.0, 3.0);
    let want = splice_app::sound_fx::response_db(&eq, 1000.0);
    println!("100 Hz {:+.2} dB (want -2.00), 1 kHz {:+.2} dB (want {:+.2})", d(100.0), d(1000.0), 10.0 + want);
    assert!((d(100.0) + 2.0).abs() < 0.05 && (d(1000.0) - 10.0 - want).abs() < 0.05);
    // The master: EQ and compressor only.
    choose(&mut h, "Effects of", "Master");
    assert!(h.query_by_role_and_label(Role::CheckBox, "Gate").is_none());
    assert!(h.query_by_role_and_label(Role::SpinButton, "Boost").is_none());
    check(&mut h, "Compressor");
    enter(&mut h, "Threshold", "-30");
    enter(&mut h, "Ratio", "20");
    shoot(&mut h, "fx-03-master-comp");
    let t = decoded(&export(&mut h, &dir, "master"));
    let (loud, held) = (level(&s, 0, 1.0, 3.0), level(&t, 0, 1.0, 3.0));
    println!("master compressor: {loud:.2} dBFS held to {held:.2} dBFS");
    assert!(held < loud - 8.0 && held > -36.0, "{loud} {held}");
    // Off, the settings are kept and the sound is what it was; Reset puts the defaults back.
    check(&mut h, "Compressor");
    let comp = h.state().doc.project().master_fx.clone().unwrap().comp.unwrap();
    assert_eq!((comp.enabled, comp.settings["threshold"].as_f64()), (Some(false), Some(-30.0)));
    let u = decoded(&export(&mut h, &dir, "master-off"));
    assert!((level(&u, 0, 1.0, 3.0) - loud).abs() < 0.001);
    reveal(&mut h, Role::Button, "Reset Compressor");
    h.get_by_label("Reset Compressor").click();
    h.step();
    h.step();
    assert_eq!(h.state().doc.project().master_fx, None, "off and at its defaults: nothing stored");
}

#[test]
fn a_gate_and_a_de_noise_work_in_the_export() {
    let _serial = serial();
    // Half a second of tone, half a second of faint hiss, over and over.
    let on_off = "if(lt(mod(t,1),0.5),0.2*sin(2*PI*1000*t),0)+0.002*(random(0)-0.5)";
    let Some((mut h, dir)) = sounding("fx-gate", on_off, on_off, 6) else { return };
    let before = decoded(&export(&mut h, &dir, "before"));
    h.state_mut().run(Command::OpenSoundFx(None)).unwrap();
    h.step();
    h.step();
    check(&mut h, "Gate");
    enter(&mut h, "Range", "-40");
    let gated = decoded(&export(&mut h, &dir, "gate"));
    let d = |s: &[[f64; 2]], from| level(s, 0, from, from + 0.1) - level(&before, 0, from, from + 0.1);
    println!("gate: tone {:+.2} dB, hiss {:+.2} dB", d(&gated, 3.2), d(&gated, 3.85));
    assert!(d(&gated, 3.2).abs() < 0.1 && d(&gated, 3.85) < -20.0);
    check(&mut h, "Gate");
    check(&mut h, "De-noise");
    enter(&mut h, "Noise floor", "-60");
    let clean = decoded(&export(&mut h, &dir, "denoise"));
    println!("de-noise: tone {:+.2} dB, hiss {:+.2} dB", d(&clean, 3.2), d(&clean, 3.85));
    assert!(d(&clean, 3.2).abs() < 0.5 && d(&clean, 3.85) < -8.0);
    shoot(&mut h, "fx-04-gate-denoise");
    let c = clip(&h);
    assert!(c.audio_fx.as_ref().unwrap().gate.as_ref().unwrap().enabled == Some(false));
    reveal(&mut h, Role::Button, "Remove all effects");
    h.get_by_label("Remove all effects").click();
    h.step();
    h.step();
    assert_eq!(clip(&h).audio_fx, None);
}

#[test]
fn channels_and_gain_in_db() {
    let _serial = serial();
    let Some((mut h, dir)) = sounding("fx-gain", SINE, "0", 2) else { return };
    let id = clip(&h).id;
    choose(&mut h, "Channels", "Left to both channels");
    assert_eq!(clip(&h).channel_map, Some(ChannelMap::Left));
    // Volume typed in dB, and a boost past what the volume can do.
    enter(&mut h, "Volume", "-6 dB");
    assert!((clip(&h).volume.unwrap() - 50.119).abs() < 0.001, "{:?}", clip(&h).volume);
    enter(&mut h, "Boost", "20");
    let s = decoded(&export(&mut h, &dir, "gain"));
    let (l, r) = (level(&s, 0, 0.5, 1.5), level(&s, 1, 0.5, 1.5));
    println!("a -23.01 dBFS sine at -6 +20 dB: left {l:.2} right {r:.2} dBFS");
    assert!((l + 9.01).abs() < 0.02 && (r + 9.01).abs() < 0.02);
    shoot(&mut h, "fx-05-inspector");
    // Out of bounds is refused with the mix's words and leaves the project as it was.
    let before = clip(&h);
    let fx = AudioFx { boost: Some(60.0), ..Default::default() };
    let e = h.state_mut().run(Command::SoundFx(FxTarget::Clip(id.clone()), Some(Box::new(fx)))).unwrap_err();
    assert!(e.contains("0 to 36"), "{e}");
    let long = ClipSound { fade_in: Some(Time::from_secs(9)), ..Default::default() };
    assert!(h.state_mut().run(Command::SetSound(id, Box::new(long))).is_err());
    assert_eq!(clip(&h), before);
    // The track in dB, in the mixer.
    h.state_mut().show_tab(Tab::Mixer);
    h.step();
    h.step();
    enter(&mut h, "A1 volume in dB", "-12");
    let gain = h.state().doc.project().track_mix.as_ref().unwrap().get("-1").unwrap().gain.unwrap();
    assert!((gain - 25.119).abs() < 0.001, "{gain}");
    shoot(&mut h, "fx-06-mixer");
}

#[test]
fn fade_handles_stop_at_each_other_and_a_locked_track_holds_them() {
    let _serial = serial();
    let Some((mut h, _dir)) = sounding("fx-fades-meet", SINE, SINE, 4) else { return };
    h.state_mut().timeline.pps = 200.0;
    h.step();
    let id = clip(&h).id;
    let pull = |h: &mut Harness<'_, SpliceApp>, edge, dx: f32| {
        let from = h.state().fade_handle(&id, edge).unwrap();
        drag(h, from, from + vec2(dx, 0.0));
    };
    // A fade out of 1 s; the fade in pulled to 3.6 s goes to 3 s, where the other begins.
    pull(&mut h, Edge::End, -200.0);
    pull(&mut h, Edge::Start, 720.0);
    let secs = |s| Some(Time::from_secs(s));
    assert_eq!((clip(&h).fade_in, clip(&h).fade_out), (secs(3), secs(1)));
    // And the other way: shortened to 2 s, the fade out pulled over it stops at 2 s.
    pull(&mut h, Edge::Start, -200.0);
    pull(&mut h, Edge::End, -500.0);
    assert_eq!((clip(&h).fade_in, clip(&h).fade_out), (secs(2), secs(2)));
    // On a locked track the handle moves nothing, and the status bar says why.
    h.state_mut().run(Command::TrackLock(splice_model::schema::TrackRef::audio(1).unwrap(), true)).unwrap();
    h.step();
    pull(&mut h, Edge::Start, -200.0);
    assert_eq!((clip(&h).fade_in, clip(&h).fade_out), (secs(2), secs(2)));
    let told = h.state().status.clone().expect("told");
    assert!(told.error && told.text.contains("Unlock audio track 1"), "{}", told.text);
}

#[test]
fn an_automation_point_stops_a_frame_short_of_its_neighbours() {
    let _serial = serial();
    let Some((mut h, _dir)) = sounding("fx-neighbours", SINE, SINE, 4) else { return };
    h.state_mut().timeline.pps = 200.0;
    h.step();
    h.get_by_label("Show A1 volume and pan automation").click();
    h.step();
    h.step();
    let points = |h: &Harness<'_, SpliceApp>| -> Vec<(i64, f64)> {
        splice_app::automation::Curve::Volume
            .points(h.state().doc.project(), 1)
            .iter()
            .map(|k| (rate().frame_round(k.time), k.value.round()))
            .collect()
    };
    let at = |h: &Harness<'_, SpliceApp>, frame: i64, v: f64| {
        h.state().automation_pos(1, rate().frames(frame), v).expect("shown")
    };
    // Points at 1, 2 and 3 s, at 100, 50 and 100 %.
    for (frame, value) in [(25, 100.0), (75, 100.0), (50, 50.0)] {
        let (from, to) = (at(&h, frame, 100.0), at(&h, frame, value));
        drag(&mut h, from, to);
    }
    assert_eq!(points(&h), [(25, 100.0), (50, 50.0), (75, 100.0)]);
    // The middle one pulled past the last, then past the first: it keeps its place between them.
    for (from, to, stops) in [(50, 90, 74), (74, 5, 26)] {
        let y = at(&h, from, 50.0);
        let x = at(&h, to, 50.0).x;
        drag(&mut h, y, egui::pos2(x, y.y));
        assert_eq!(points(&h), [(25, 100.0), (stops, 50.0), (75, 100.0)]);
    }
}

#[test]
fn the_meter_is_whole_in_a_small_window() {
    let _serial = serial();
    let dir = common::scratch("fx-small");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.run(Command::NewProject { name: "Small".into(), width: 640, height: 360, rate: rate() }).unwrap();
    let mut h = harness(app, Some(rs), [1280.0, 720.0]);
    h.state_mut().show_tab(Tab::Mixer);
    for _ in 0..3 {
        h.step();
    }
    let window = egui::Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
    let mut seen: Vec<egui::Rect> = Vec::new();
    for label in [
        "Loudness",
        "Reset the loudness meter",
        "Momentary loudness – LUFS",
        "Short-term loudness – LUFS",
        "Integrated loudness – LUFS",
        "Range loudness – LU",
        "True peak loudness – dBTP",
    ] {
        let r = h.get_all_by_label(label).next().unwrap().rect();
        assert!(window.shrink(4.0).contains_rect(r), "{label} at {r:?}");
        assert!(seen.iter().all(|s| !s.shrink(1.0).intersects(r)), "{label} at {r:?} is over another figure");
        seen.push(r);
    }
    shoot(&mut h, "fx-09-small-window");
}

#[test]
fn an_export_says_what_the_limiter_did_and_that_a_file_clips() {
    let _serial = serial();
    // Peaks 4.1 dB over full scale.
    const LOUD: &str = "1.6*sin(2*PI*1000*t)";
    let Some((mut h, dir)) = sounding("fx-ceiling", LOUD, LOUD, 1) else { return };
    let mut run = |name: &str, ceiling: Option<f64>, volume: f64| {
        let id = clip(&h).id;
        let sound = ClipSound { volume: Some(volume), ..Default::default() };
        h.state_mut().run(Command::SetSound(id, Box::new(sound))).unwrap();
        let mut s = ExportSettings::new(name, &dir);
        s.preset = "prores_proxy".into();
        s.mixdown = Mixdown::Stereo;
        assert_eq!(s.ceiling, Some(-1.0), "the ceiling is on unless it is switched off");
        s.ceiling = ceiling;
        h.state_mut().run(Command::Export(Box::new(s))).unwrap();
        step_until(&mut h, "the export", |a| a.export.is_none());
        let Some(splice_app::dialogs::Dialog::ExportDone(text, warnings, true)) = h.state_mut().dialog.take() else {
            panic!("no report")
        };
        println!("{name}: {text} | {warnings:?}");
        (text, warnings)
    };
    // Limited: by the 4.1 dB and the 1 dB under full scale.
    let (text, warnings) = run("limited", Some(-1.0), 100.0);
    let by = text.split("limiter took off up to ").nth(1).and_then(|t| t.split(' ').next()).expect("said");
    assert!((by.parse::<f64>().unwrap() - 5.1).abs() < 0.3, "{by} dB");
    assert!(warnings.is_empty(), "{warnings:?}");
    // The ceiling off: the file clips, by how much.
    let (text, warnings) = run("clipped", None, 100.0);
    assert!(!text.contains("limiter"), "{text}");
    assert!(warnings.iter().any(|w| w.contains("clips") && w.contains("4.1 dB over full scale")), "{warnings:?}");
    // Quiet enough: neither is mentioned.
    for (name, ceiling) in [("under", Some(-1.0)), ("quiet", None)] {
        let (text, warnings) = run(name, ceiling, 50.0);
        assert!(!text.contains("limiter") && warnings.is_empty(), "{text} {warnings:?}");
    }
}

#[test]
fn a_file_that_clips_on_one_side_only_says_so() {
    let _serial = serial();
    const LOUD: &str = "1.6*sin(2*PI*1000*t)";
    const QUIET: &str = "0.1*sin(2*PI*1000*t)";
    for (name, left, right) in [("fx-clip-left", LOUD, QUIET), ("fx-clip-right", QUIET, LOUD)] {
        let Some((mut h, dir)) = sounding(name, left, right, 1) else { return };
        let mut s = ExportSettings::new(name, &dir);
        s.preset = "prores_proxy".into();
        s.mixdown = Mixdown::Stereo;
        s.ceiling = None;
        h.state_mut().run(Command::Export(Box::new(s))).unwrap();
        step_until(&mut h, "the export", |a| a.export.is_none());
        let Some(splice_app::dialogs::Dialog::ExportDone(_, warnings, true)) = h.state_mut().dialog.take() else {
            panic!("no report")
        };
        assert!(warnings.iter().any(|w| w.contains("4.1 dB over full scale")), "{name}: {warnings:?}");
    }
}

#[test]
fn volume_automation_drawn_on_the_lane_is_what_is_exported() {
    let _serial = serial();
    let Some((mut h, dir)) = sounding("fx-automation", SINE, SINE, 4) else { return };
    h.state_mut().timeline.pps = 200.0;
    h.step();
    let before = decoded(&export(&mut h, &dir, "before"));
    h.get_by_label("Show A1 volume and pan automation").click();
    h.step();
    h.step();
    let points = |h: &Harness<'_, SpliceApp>| -> Vec<(f64, f64)> {
        splice_app::automation::Curve::Volume
            .points(h.state().doc.project(), 1)
            .iter()
            .map(|k| (k.time.as_secs_f64(), k.value))
            .collect()
    };
    let at =
        |h: &Harness<'_, SpliceApp>, t: i64, v: f64| h.state().automation_pos(1, Time::from_secs(t), v).expect("shown");
    // A click adds a point on the curve, which changes nothing by itself; pressed and pulled down
    // in one go, a second.
    let depth = h.state().doc.editor.undo_depth();
    let p = at(&h, 1, 100.0);
    drag(&mut h, p, p);
    assert_eq!(points(&h), [(1.0, 100.0)]);
    let (p, q) = (at(&h, 3, 100.0), at(&h, 3, 0.0));
    drag(&mut h, p, q);
    assert_eq!(points(&h), [(1.0, 100.0), (3.0, 0.0)]);
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 2);
    // The last one is selected: its value typed in the inspector, in dB.
    enter(&mut h, "Volume", "-20 dB");
    let v = points(&h)[1].1;
    assert!((v - 10.0).abs() < 1e-6, "{v}");
    shoot(&mut h, "fx-08-automation");
    let s = decoded(&export(&mut h, &dir, "automated"));
    let d = |t: f64| level(&s, 0, t - 0.01, t + 0.01) - level(&before, 0, t - 0.01, t + 0.01);
    println!("automation: {:+.2} dB at 0.5 s, {:+.2} at 2 s, {:+.2} at 3.5 s", d(0.5), d(2.0), d(3.5));
    assert!(d(0.5).abs() < 0.01 && (d(3.5) + 20.0).abs() < 0.01);
    assert!((d(2.0) - 20.0 * 0.55f64.log10()).abs() < 0.05, "half way from 100 to 10 %");
    // The fader has no say while there are points; Delete removes the selected one only.
    press(&mut h, Modifiers::NONE, Key::Delete);
    assert_eq!(points(&h), [(1.0, 100.0)]);
    assert_eq!(h.state().doc.project().clips.len(), 1);
    press(&mut h, Modifiers::COMMAND, Key::Z);
    assert_eq!(points(&h).len(), 2);
    // The pan has a curve of its own.
    h.get_by_label("A1 pan automation").click();
    h.step();
    h.step();
    let p = at(&h, 2, 0.0);
    let q = at(&h, 2, -100.0);
    drag(&mut h, p, q);
    let t = decoded(&export(&mut h, &dir, "panned"));
    println!("panned: left {:.1} dBFS, right {:.1} dBFS", level(&t, 0, 0.2, 0.8), level(&t, 1, 0.2, 0.8));
    assert!(level(&t, 1, 0.2, 0.8) < -80.0 && level(&t, 0, 0.2, 0.8) > -30.0);
    assert_eq!(points(&h).len(), 2, "the volume is as it was");
}

#[test]
fn an_effect_changed_while_playing_is_heard_without_a_gap() {
    let _serial = serial();
    let Some((mut h, _dir)) = sounding("fx-live", SINE, SINE, 20) else { return };
    h.state_mut().show_tab(Tab::Mixer);
    h.state_mut().play_program(1.0);
    step_until(&mut h, "the sound", |a| a.levels.tracks.get(&-1).is_some_and(|l| *l > 0.05));
    let run = |h: &mut Harness<'_, SpliceApp>, s: f64| {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs_f64(s) {
            h.step();
        }
    };
    run(&mut h, 0.5);
    let level = |h: &Harness<'_, SpliceApp>| h.state().sound_fx.loudness.unwrap().momentary;
    run(&mut h, 0.3);
    let start = level(&h);
    let stats = h.state().program.audio.engine_stats().unwrap();
    let asked = h.state().program.audio.mix_generations().unwrap().0;
    // (A boost of 12 dB on the clip, then a deep cut at the tone on the master.)
    let id = clip(&h).id;
    let fx = AudioFx { boost: Some(12.0), ..Default::default() };
    h.state_mut().run(Command::SoundFx(FxTarget::Clip(id), Some(Box::new(fx)))).unwrap();
    run(&mut h, 0.9);
    let boosted = level(&h);
    let cut = serde_json::json!({"eq": {"bands": [{"type": "peak", "freq": 1000, "q": 1, "gain": -24}]}});
    let fx: AudioFx = serde_json::from_value(cut).unwrap();
    h.state_mut().run(Command::SoundFx(FxTarget::Master, Some(Box::new(fx)))).unwrap();
    run(&mut h, 0.9);
    let lowered = level(&h);
    let after = h.state().program.audio.engine_stats().unwrap();
    println!(
        "momentary {start:.1}, boosted {boosted:.1}, cut {lowered:.1} LUFS; {} switches with {} underruns in them",
        after.switches - stats.switches,
        after.switch_underruns - stats.switch_underruns
    );
    assert_eq!(h.state().program.audio.mix_generations(), Some((asked + 2, asked + 2)), "both heard");
    assert!((boosted - start - 12.0).abs() < 0.3 && (lowered - boosted + 24.0).abs() < 0.5);
    assert_eq!(after.switch_underruns, stats.switch_underruns, "no gap");
    assert!(h.state().transport.rate == 1.0, "still playing");
    h.state_mut().stop_program();
}

/// Every setting of every effect is inside the panel as wide as it opens.
#[test]
fn no_setting_is_cut_off_at_the_panels_edge() {
    use egui_kittest::kittest::NodeT;
    let _serial = serial();
    let Some((mut h, _dir)) = sounding("fx-edge", SINE, SINE, 2) else { return };
    let set = serde_json::json!({
        "hum": {"strength": 30}, "denoise": {}, "gate": {}, "pitch": {"semitones": -12}, "deess": {"amount": 24},
        "comp": {"makeup": 36}, "echo": {"amount": 100, "time": 2000}, "reverb": {"amount": 100, "predelay": 200},
        "limiter": {"ceiling": -24, "release": 1000}
    });
    let id = clip(&h).id;
    let fx: AudioFx = serde_json::from_value(set).unwrap();
    h.state_mut().run(Command::SoundFx(FxTarget::Clip(id), Some(Box::new(fx)))).unwrap();
    h.state_mut().show_tab(Tab::SoundFx);
    h.step();
    h.step();
    let right = h.ctx.content_rect().right();
    let mut seen = 0;
    for n in h.get_all_by_role(Role::SpinButton) {
        let r = n.rect();
        assert!(r.right() <= right, "{:?} ends at {} of {right}", n.accesskit_node().label(), r.right());
        seen += 1;
    }
    assert!(seen >= 29, "{seen} settings are shown");
}

/// A control held while the program plays is heard where it stands, before it is let go; the
/// project does not change until it is, and then once; let go with Escape, all is as it was.
#[test]
fn a_control_held_while_playing_is_heard_before_it_is_let_go() {
    let _serial = serial();
    let Some((mut h, _dir)) = sounding("fx-held", SINE, SINE, 60) else { return };
    let set = serde_json::json!({
        "eq": {"bands": [{"type": "peak", "freq": 1000, "q": 1, "gain": 0.5}]},
        "limiter": {"ceiling": 0}, "reverb": {"amount": 0, "size": 20}
    });
    let fx: AudioFx = serde_json::from_value(set).unwrap();
    let id = clip(&h).id;
    h.state_mut().run(Command::SoundFx(FxTarget::Clip(id), Some(Box::new(fx)))).unwrap();
    h.state_mut().show_tab(Tab::SoundFx);
    h.state_mut().play_program(1.0);
    step_until(&mut h, "the sound", |a| a.levels.tracks.get(&-1).is_some_and(|l| *l > 0.05));
    let run = |h: &mut Harness<'_, SpliceApp>, s: f64| {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs_f64(s) {
            h.step();
        }
    };
    let level = |h: &Harness<'_, SpliceApp>| h.state().sound_fx.loudness.unwrap().momentary;
    // The level once the meter stands still: it is over the last 400 ms, and what is changed is
    // heard after what the device has been handed.
    let settled = |h: &mut Harness<'_, SpliceApp>| {
        run(h, 0.7);
        let mut last = level(h);
        for _ in 0..10 {
            run(h, 0.2);
            let now = level(h);
            if (now - last).abs() < 0.05 {
                return now;
            }
            last = now;
        }
        panic!("the level does not come to rest: {last:.1} LUFS");
    };
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    run(&mut h, 0.8);
    // Each: the control, which way it is dragged, how much louder the sound must get.
    let controls = [
        (Tab::SoundFx, "Band 1 gain", 60.0, (3.0, 9.0)),
        (Tab::SoundFx, "Ceiling", -230.0, (-30.0, -3.0)),
        (Tab::Inspector, "Boost", 50.0, (2.0, 9.0)),
        (Tab::Inspector, "Volume", -120.0, (-20.0, -3.0)),
    ];
    for (tab, label, by, (least, most)) in controls {
        h.state_mut().show_tab(tab);
        h.step();
        reveal(&mut h, Role::SpinButton, label);
        let at = h.get_by_role_and_label(Role::SpinButton, label).rect().center();
        let (stored, start) = (h.state().doc.project().clone(), settled(&mut h));
        let before = h.state().program.audio.engine_stats().unwrap();
        for keep in [false, true] {
            h.event(Event::PointerMoved(at));
            h.step();
            h.event(button(at, true));
            h.step();
            for i in 1..=30 {
                h.event(Event::PointerMoved(at + vec2(by * i as f32 / 30.0, 0.0)));
                h.step();
            }
            // Held still: heard, and nothing stored.
            let held = settled(&mut h) - start;
            println!("{label}: {held:+.1} LU while it is held");
            assert!((least..most).contains(&held), "{label}: {held:.1} LU while it is held");
            assert!(
                ValidProject::ptr_eq(h.state().doc.project(), &stored),
                "{label}: nothing is stored while it is held"
            );
            if !keep {
                press(&mut h, Modifiers::NONE, Key::Escape);
            }
            h.event(button(at + vec2(by, 0.0), false));
            h.step();
            let after = settled(&mut h) - start;
            if keep {
                assert!((after - held).abs() < 0.3, "{label}: {held:.1} LU held, {after:.1} let go");
                assert!(!ValidProject::ptr_eq(h.state().doc.project(), &stored), "{label}: stored");
            } else {
                assert!(ValidProject::ptr_eq(h.state().doc.project(), &stored), "{label}: Escape stores nothing");
                assert!(after.abs() < 0.3, "{label}: after Escape {after:.1} LU from where it was");
            }
        }
        let after = h.state().program.audio.engine_stats().unwrap();
        // (Not asserted: a busy machine leaves gaps here with nothing dragged as well. That a drag
        // leaves none is `splice-audio`'s test, on a clock of its own.)
        println!("{label}: {} blocks came late", after.underruns - before.underruns);
        assert_eq!(after.builds, before.builds, "{label}: no other mix was built");
        h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
        assert_eq!(**h.state().doc.project(), *stored, "{label}: one undo takes the drag back");
        run(&mut h, 0.5);
    }
    h.state_mut().stop_program();
}

#[test]
fn the_loudness_meter_reads_what_the_export_measures() {
    let _serial = serial();
    // Loud and quiet passages, with an off-grid peak.
    let voice = "0.35*sin(2*PI*997*t)*(0.25+0.75*lt(t,4))";
    let Some((mut h, dir)) = sounding("fx-loudness", voice, voice, 9) else { return };
    let fx = AudioFx { boost: Some(6.0), ..Default::default() };
    h.state_mut().run(Command::SoundFx(FxTarget::Track(1), Some(Box::new(fx)))).unwrap();
    h.state_mut().show_tab(Tab::Mixer);
    h.step();
    assert!(h.state().sound_fx.loudness.is_none(), "nothing measured yet");
    h.state_mut().play_program(1.0);
    step_until(&mut h, "the end", |a| a.transport.rate == 0.0);
    // Stopping shows the figures of everything played.
    step_until(&mut h, "the last figures", |a| !a.program.audio.measuring());
    h.step();
    let l = h.state().sound_fx.loudness.expect("measured");
    assert_eq!(l.missed, 0.0);
    shoot(&mut h, "fx-07-loudness");
    let file = export(&mut h, &dir, "loudness");
    let out = std::process::Command::new(splice_testmedia::ffmpeg_program())
        .args(["-hide_banner", "-nostats", "-i", file.to_str().unwrap(), "-af", "ebur128=peak=true", "-f", "null", "-"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    let summary = text.split("Summary:").nth(1).expect("ebur128's summary");
    let read = |key: &str| -> f64 {
        let line = summary.lines().find(|l| l.trim().starts_with(key)).expect(key);
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    };
    let (integrated, range, peak) = (read("I:"), read("LRA:"), read("Peak:"));
    println!(
        "meter I {:.2} LUFS, LRA {:.2} LU, TP {:.2} dBTP over {:.2} s; ffmpeg on the export I {integrated}, LRA {range}, TP {peak}",
        l.whole.integrated, l.whole.range, l.whole.true_peak, l.seconds
    );
    assert!((l.whole.integrated - integrated).abs() <= 0.11);
    assert!((l.whole.true_peak - peak).abs() <= 0.11);
    assert!((l.whole.range - range).abs() <= 0.3);
    // Reset starts again, and a scrub is not measured.
    h.state_mut().show_tab(Tab::Mixer);
    h.step();
    h.step();
    h.get_by_label("Reset the loudness meter").click();
    h.step();
    h.step();
    assert!(h.state().sound_fx.loudness.is_none());
    h.state_mut().run(Command::Seek(Time::from_secs(2))).unwrap();
    for _ in 0..30 {
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(h.state().sound_fx.loudness.is_none(), "a scrub's grain is not the program");
}

#[test]
fn seconds_of_unread_sound_do_not_hold_a_frame() {
    let _serial = serial();
    let Some((mut h, _dir)) = sounding("fx-backlog", SINE, SINE, 20) else { return };
    h.state_mut().play_program(1.0);
    step_until(&mut h, "figures", |a| a.sound_fx.loudness.is_some());
    let measured = |h: &Harness<'_, SpliceApp>| h.state().sound_fx.loudness.unwrap();
    // Ordinary frames, 33 ms apart.
    let mut costs: Vec<Duration> = (0..30)
        .map(|_| {
            std::thread::sleep(Duration::from_millis(33));
            let t = Instant::now();
            h.state_mut().program.audio.loudness();
            t.elapsed()
        })
        .collect();
    costs.sort();
    println!("the meter in an ordinary frame: {:?}, {:?} at worst", costs[15], costs[29]);
    h.step();
    let before = measured(&h);
    // The interface is held (a file dialog, a slow machine) while the sound plays on.
    std::thread::sleep(Duration::from_millis(4500));
    let t = Instant::now();
    h.state_mut().program.audio.loudness();
    let call = t.elapsed();
    h.step();
    let frame = t.elapsed();
    println!("4.5 s of unread sound: {call:?} for the meter, {frame:?} for the frame");
    // (Measuring it takes half a second in a debug build.)
    assert!(call < Duration::from_millis(100), "the meter held the interface for {call:?}");
    h.state_mut().stop_program();
    step_until(&mut h, "the last figures", |a| !a.program.audio.measuring());
    h.step();
    let after = measured(&h);
    assert_eq!(after.missed, 0.0);
    assert!(after.seconds - before.seconds > 4.3, "{} s, then {} s", before.seconds, after.seconds);
}

#[test]
fn a_layout_from_before_the_panel_keeps_its_places() {
    let _serial = serial();
    let dir = common::scratch("fx-layout");
    let config = dir.join("config");
    std::fs::create_dir_all(&config).unwrap();
    // The layout as the last version wrote it, with the markers in front of the right side.
    let mut dock = splice_app::app::default_layout();
    let at = dock.find_tab(&Tab::SoundFx).unwrap();
    dock.remove_tab(at).unwrap();
    let markers = dock.find_tab(&Tab::Markers).unwrap();
    dock.set_active_tab(markers).unwrap();
    std::fs::write(config.join("layout.ron"), ron::to_string(&dock).unwrap()).unwrap();
    let app = common::app(&dir);
    let (fx, mixer) = (app.dock.find_tab(&Tab::SoundFx).unwrap(), app.dock.find_tab(&Tab::Mixer).unwrap());
    assert_eq!(fx.node_path(), mixer.node_path(), "beside the mixer");
    let mut h = harness(app, None, [1600.0, 900.0]);
    h.step();
    assert!(h.state().visible.contains(&Tab::Markers), "the tab in front stays");
}

/// A point of the EQ's curve let go with Escape is where it was; a track's automation point is
/// heard while its value is dragged in the inspector.
#[test]
fn the_curves_points_and_an_automation_point_are_held_as_the_numbers_are() {
    let _serial = serial();
    let Some((mut h, _dir)) = sounding("fx-points", SINE, SINE, 20) else { return };
    let set = serde_json::json!({"eq": {"bands": [{"type": "peak", "freq": 1000, "q": 1, "gain": 3}]}});
    let id = clip(&h).id;
    let fx: AudioFx = serde_json::from_value(set).unwrap();
    h.state_mut().run(Command::SoundFx(FxTarget::Clip(id), Some(Box::new(fx)))).unwrap();
    h.state_mut().show_tab(Tab::SoundFx);
    h.step();
    reveal(&mut h, Role::Slider, "EQ band 1 point");
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let stored = h.state().doc.project().clone();
    for keep in [false, true] {
        let at = h.get_by_role_and_label(Role::Slider, "EQ band 1 point").rect().center();
        let to = at + vec2(20.0, -20.0);
        for e in [Event::PointerMoved(at), button(at, true), Event::PointerMoved(to), Event::PointerMoved(to)] {
            h.event(e);
            h.step();
        }
        if !keep {
            press(&mut h, Modifiers::NONE, Key::Escape);
        }
        h.event(button(to, false));
        h.step();
        h.step();
        assert_eq!(ValidProject::ptr_eq(h.state().doc.project(), &stored), !keep, "kept: {keep}");
    }
    // The track's curve, one point, selected by a click on it.
    h.get_by_label("Show A1 volume and pan automation").click();
    h.step();
    h.step();
    let point = h.state().automation_pos(1, Time::from_secs(1), 100.0).expect("shown");
    drag(&mut h, point, point);
    let stored = h.state().doc.project().clone();
    let points = |p: &ValidProject| splice_app::automation::Curve::Volume.points(p, 1).to_vec();
    assert_eq!(points(&stored).len(), 1);
    h.state_mut().show_tab(Tab::Inspector);
    h.state_mut().play_program(1.0);
    step_until(&mut h, "the sound", |a| a.levels.tracks.get(&-1).is_some_and(|l| *l > 0.05));
    let loud = h.state().levels.tracks[&-1];
    let at = h.get_by_role_and_label(Role::SpinButton, "Volume").rect().center();
    for e in [Event::PointerMoved(at), button(at, true)] {
        h.event(e);
        h.step();
    }
    for i in 1..=30 {
        h.event(Event::PointerMoved(at - vec2(10.0 * i as f32, 0.0)));
        h.step();
    }
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(1500) {
        h.step();
    }
    let held = h.state().levels.tracks[&-1];
    println!("{loud} before, {held} while it is held");
    assert!(held < loud * 0.8 && h.state().transport.rate == 1.0, "{loud} before, {held} while it is held");
    assert!(ValidProject::ptr_eq(h.state().doc.project(), &stored), "nothing is stored while it is held");
    h.event(button(at - vec2(300.0, 0.0), false));
    h.step();
    h.step();
    assert!(points(h.state().doc.project())[0].value < 90.0);
    h.state_mut().stop_program();
}
