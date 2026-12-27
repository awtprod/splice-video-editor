//! Clips brought to a level and music ducked under speech, by the windows a person uses, and what
//! the exported file then measures (`ffmpeg`'s loudness meter, and tones).

mod common;

use std::path::{Path, PathBuf};

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;
use splice_app::automation::Curve;
use splice_app::commands::{Command, SelectMode, SoundTarget};
use splice_app::export::{ExportSettings, Mixdown};
use splice_app::keymap::Action;
use splice_app::sound_jobs::{Do, Window};
use splice_audio::duck::Ducking;
use splice_audio::level::{Level, Target};
use splice_model::edit::ops::{Move, PlaceMode};
use splice_model::edit::project_ops::ClipSound;
use splice_model::schema::{AutomationPoint, Clip, TrackRef};
use splice_model::{ClipId, FrameRate, Time, ValidProject};

type H = Harness<'static, SpliceApp>;

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn secs(t: f64) -> Time {
    Time::from_secs_f64(t).unwrap()
}

/// An application with these sounds (an `aevalsrc` expression, seconds, sound track), each at the
/// end of its track, its clips in that order.
fn app(name: &str, sounds: &[(&str, u32, u16)]) -> Option<(H, PathBuf, Vec<ClipId>)> {
    let dir = common::scratch(name);
    let (mut app, rs) = gpu_app(&dir)?;
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Sound".into(), width: 640, height: 360, rate }).unwrap();
    let mut ids = Vec::new();
    for (i, (expr, seconds, track)) in sounds.iter().enumerate() {
        let file = dir.join(format!("sound-{i}.wav"));
        let src = format!("aevalsrc='{expr}|{expr}':s=48000:d={seconds}");
        splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", &src, "-c:a", "pcm_f32le", file.to_str().unwrap()]);
        app.run(Command::Import(vec![file.clone()])).unwrap();
        common::wait_probes(&mut app);
        app.run(Command::OpenSource(common::media_id(&app, &file))).unwrap();
        app.run(Command::SetTargets { picture: None, sound: SoundTarget::Track(*track) }).unwrap();
        let on = |p: &ValidProject| p.clips.iter().filter(|c| c.track.index() == *track).map(|c| c.end()).max();
        let end = on(app.doc.project()).unwrap_or(Time::ZERO);
        app.run(Command::Seek(end)).unwrap();
        app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
        let p = app.doc.project();
        ids.push(p.clips.iter().find(|c| !ids.contains(&c.id)).unwrap().id.clone());
    }
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 900.0]);
    h.step();
    Some((h, dir, ids))
}

fn clip(h: &H, id: &ClipId) -> Clip {
    h.state().doc.project().clip(id).unwrap().as_ref().clone()
}

fn select(h: &mut H, ids: &[ClipId]) {
    h.state_mut().run(Command::Select(ids.to_vec(), SelectMode::Replace)).unwrap();
    h.step();
}

/// (A window that opens takes a few frames to lay itself out.)
fn click(h: &mut H, role: Role, label: &str) {
    for _ in 0..10 {
        if h.query_by_role_and_label(role, label).is_some() {
            break;
        }
        h.step();
    }
    h.get_by_role_and_label(role, label).click();
    h.step();
    h.step();
}

fn enter(h: &mut H, label: &str, text: &str) {
    click(h, Role::SpinButton, label);
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, text);
    press(h, Modifiers::NONE, Key::Enter);
    h.step();
}

/// Waits for the listening to end; the most of it that was shown on the way.
fn listen(h: &mut H) -> f64 {
    let most = std::cell::Cell::new(0.0f64);
    step_until(h, "the listening", |a| match a.sound_jobs.progress() {
        Some(f) => {
            most.set(most.get().max(f));
            false
        }
        None => true,
    });
    h.step();
    most.get()
}

fn export(h: &mut H, dir: &Path, name: &str) -> PathBuf {
    let mut s = ExportSettings::new(name, dir);
    s.preset = "prores_proxy".into();
    s.mixdown = Mixdown::Stereo;
    s.ceiling = None;
    let out = s.path.clone();
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(h, "the export", |a| a.export.is_none());
    h.state_mut().dialog = None;
    h.step();
    out
}

/// The integrated loudness and the sample peak `ffmpeg` measures from `from` to `to` seconds.
fn measured(file: &Path, from: f64, to: f64) -> (f64, f64) {
    let cut = format!("atrim={from}:{to},asetpts=PTS-STARTPTS,ebur128=peak=sample");
    let out = std::process::Command::new(splice_testmedia::ffmpeg_program())
        .args(["-hide_banner", "-nostats", "-i", file.to_str().unwrap(), "-vn", "-af", &cut, "-f", "null", "-"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    let summary = text.split("Summary:").nth(1).expect("a summary").to_string();
    let read = |key: &str| -> f64 {
        let line = summary.lines().find(|l| l.trim().starts_with(key)).expect(key);
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    };
    (read("I:"), read("Peak:"))
}

/// The level in dB of a tone in the exported sound between two times.
fn tone_at(file: &Path, f: f64, from: f64, to: f64) -> f64 {
    let (a, d) = (format!("{from}"), format!("{}", to - from));
    let raw = splice_testmedia::ffmpeg_output(&[
        "-v",
        "error",
        "-i",
        file.to_str().unwrap(),
        "-ss",
        &a,
        "-t",
        &d,
        "-vn",
        "-af",
        "pan=mono|c0=c0",
        "-ar",
        "48000",
        "-f",
        "f32le",
        "-",
    ]);
    let v: Vec<f64> = raw.as_chunks::<4>().0.iter().map(|b| f64::from(f32::from_le_bytes(*b))).collect();
    let (mut re, mut im) = (0.0, 0.0);
    for (i, x) in v.iter().enumerate() {
        let w = std::f64::consts::TAU * f * i as f64 / 48e3;
        re += x * w.cos();
        im += x * w.sin();
    }
    20.0 * (2.0 * (re * re + im * im).sqrt() / v.len() as f64).max(1e-9).log10()
}

/// Speech-like: a voice that swells and falls three times a second.
const LOUD: &str = "0.5*sin(2*PI*220*t)*(0.55+0.45*sin(2*PI*3*t))";
const QUIET: &str = "0.006*sin(2*PI*330*t)*(0.55+0.45*sin(2*PI*3*t))";

#[test]
fn clips_are_normalised_by_the_window_in_one_step_and_the_export_measures_it() {
    let _serial = serial();
    let sounds = [(LOUD, 5, 1), (QUIET, 5, 1), (LOUD, 5, 1)];
    let Some((mut h, dir, ids)) = app("jobs-normalise", &sounds) else { return };
    let before = h.state().doc.project().clone();
    select(&mut h, &ids[..2]);
    // From the Sequence menu, as a person finds it.
    click(&mut h, Role::Button, "Sequence");
    click(&mut h, Role::Button, "Normalise volume of clips…");
    enter(&mut h, "Level", "-18");
    shoot(&mut h, "jobs-01-normalise");
    let depth = h.state().doc.editor.undo_depth();
    click(&mut h, Role::Button, "Normalise");
    listen(&mut h);
    let said = h.state().status.as_ref().unwrap().text.clone();
    assert_eq!(said, "All 2 clips are at -18.0 LUFS.");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one step");
    let (a, b) = (Level::of(&clip(&h, &ids[0])), Level::of(&clip(&h, &ids[1])));
    println!("{a:?} {b:?}");
    assert!(a.boost == 0.0 && a.volume < 200.0 && b.volume > 199.0 && b.boost > 5.0);
    assert_eq!(clip(&h, &ids[2]), **before.clip(&ids[2]).unwrap(), "not selected, not touched");
    let file = export(&mut h, &dir, "loudness");
    for (from, to) in [(0.0, 5.0), (5.0, 10.0)] {
        let (lufs, _) = measured(&file, from, to);
        println!("{from} to {to} s: {lufs} LUFS");
        assert!((lufs + 18.0).abs() <= 0.11, "{lufs}");
    }
    // By peak, one clip. Its button says how many are selected.
    select(&mut h, &ids[2..]);
    click(&mut h, Role::RadioButton, "Highest peak");
    enter(&mut h, "Level", "-1");
    click(&mut h, Role::Button, "Normalise");
    listen(&mut h);
    assert_eq!(h.state().status.as_ref().unwrap().text, "The clip is at -1.0 dBFS.");
    let file = export(&mut h, &dir, "peak");
    let (_, peak) = measured(&file, 10.0, 15.0);
    assert!((peak + 1.0).abs() <= 0.11, "{peak}");
    // One undo each.
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert_eq!(**h.state().doc.project(), *before);
}

#[test]
fn listening_can_be_cancelled_and_what_was_changed_meanwhile_stays() {
    let _serial = serial();
    let sounds = [(LOUD, 60, 1), (LOUD, 60, 1)];
    let Some((mut h, _dir, ids)) = app("jobs-cancel", &sounds) else { return };
    let start = h.state().doc.project().clone();
    let normalise = |clips: &[ClipId]| Command::Sound(Do::Normalise { clips: clips.to_vec(), to: Target::Peak(-9.0) });
    h.state_mut().run(normalise(&ids)).unwrap();
    (0..3).for_each(|_| h.step());
    shoot(&mut h, "jobs-02-listening");
    assert!(h.state_mut().run(normalise(&ids)).unwrap_err().contains("listened to already"));
    click(&mut h, Role::Button, "Cancel");
    assert!(h.state().sound_jobs.progress().is_none());
    for _ in 0..20 {
        h.step();
    }
    assert!(ValidProject::ptr_eq(h.state().doc.project(), &start), "nothing was changed");
    // One clip changed, the other moved, while they are listened to.
    h.state_mut().run(normalise(&ids)).unwrap();
    let sound = ClipSound { volume: Some(33.0), ..Default::default() };
    h.state_mut().run(Command::SetSound(ids[0].clone(), Box::new(sound))).unwrap();
    let to = Move { id: ids[1].clone(), start: secs(70.0), track: -2 };
    h.state_mut().run(Command::MoveClips(vec![to])).unwrap();
    assert!(listen(&mut h) > 0.0, "it says how far it is");
    let said = h.state().status.as_ref().unwrap().text.clone();
    println!("{said}");
    assert!(said.starts_with("1 of 2 clips are at -9.0 dBFS.") && said.contains("left as it is"), "{said}");
    assert_eq!(clip(&h, &ids[0]).volume, Some(33.0));
    let moved = clip(&h, &ids[1]);
    assert!(moved.volume.is_some_and(|v| (65.0..75.0).contains(&v)) && moved.start == secs(70.0), "{:?}", moved.volume);
}

#[test]
fn music_is_ducked_by_the_window_and_ducked_again_in_place_of_it() {
    let _serial = serial();
    // Speech from 3 to 6 s and from 10 to 11 s; music throughout, its fader at 50 %.
    let words = "0.2*sin(2*PI*300*t)*(between(t,3,6)+between(t,10,11))";
    let Some((mut h, dir, _)) = app("jobs-duck", &[(words, 15, 1), ("0.4*sin(2*PI*1000*t)", 15, 2)]) else { return };
    h.state_mut().run(Command::TrackGain(2, 50.0)).unwrap();
    let plain = h.state().doc.project().clone();
    h.state_mut().run(Command::Sound(Do::Show(Window::Duck))).unwrap();
    h.step();
    h.step();
    enter(&mut h, "Turn down by", "18");
    enter(&mut h, "Fade up", "0.4");
    let depth = h.state().doc.editor.undo_depth();
    click(&mut h, Role::Button, "Duck");
    listen(&mut h);
    shoot(&mut h, "jobs-03-ducked");
    assert_eq!(h.state().status.as_ref().unwrap().text, "A2 goes down 2 times under the speech on A1.");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one step");
    let points = |h: &H| Curve::Volume.points(h.state().doc.project(), 2).to_vec();
    assert_eq!(points(&h).len(), 8);
    let file = export(&mut h, &dir, "ducked");
    let full = tone_at(&file, 1000.0, 0.5, 2.0);
    println!("the music at {full:.2} dB");
    assert!((full - 20.0 * 0.2f64.log10()).abs() < 0.05, "as loud as its fader says: {full}");
    for (from, to) in [(3.0, 6.0), (10.0, 11.0)] {
        let under = tone_at(&file, 1000.0, from, to) - full;
        println!("under speech {under:.2} dB");
        assert!((under + 18.0).abs() < 0.1, "{under}");
    }
    assert!((tone_at(&file, 1000.0, 7.0, 9.5) - full).abs() < 0.05, "back between");
    // Points of one's own, and one of the ducking's moved: again, with other settings.
    let mut mine = points(&h);
    let own = |t: f64, value: f64| AutomationPoint {
        time: secs(t),
        value,
        ease: None,
        duck: None,
        extra: Default::default(),
    };
    mine[1].value = 90.0;
    mine.extend([own(0.0, 80.0), own(14.0, 20.0)]);
    h.state_mut().run(Command::SetAutomation(2, Curve::Volume, mine)).unwrap();
    enter(&mut h, "Turn down by", "6");
    click(&mut h, Role::Button, "Duck again");
    listen(&mut h);
    let now = points(&h);
    let left: Vec<_> = now.iter().filter(|p| p.duck.is_none()).map(|p| (p.time, p.value)).collect();
    assert_eq!(left, [(secs(0.0), 80.0), (secs(14.0), 20.0)], "one's own are as they were");
    assert_eq!(now.len(), 10);
    // It goes down from the line between them: 80 to 20 % over 14 s.
    let first = now.iter().find(|p| p.time > secs(2.9)).unwrap();
    let line = 80.0 - 60.0 * first.time.as_secs_f64() / 14.0;
    assert!(first.time <= secs(3.0) && (first.value - line * 10f64.powf(-0.3)).abs() < 0.01, "{first:?}");
    // The speech changed while it is listened to: it is not ducked by where it was.
    click(&mut h, Role::Button, "Duck again");
    let speech = h.state().doc.project().clips.iter().find(|c| c.track.signed() == -1).unwrap().id.clone();
    h.state_mut().run(Command::MoveClips(vec![Move { id: speech, start: secs(2.0), track: -1 }])).unwrap();
    listen(&mut h);
    let said = h.state().status.as_ref().unwrap().text.clone();
    assert!(said.contains("A1 was changed while it was listened to. Duck again."), "{said}");
    assert_eq!(points(&h), now);
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    click(&mut h, Role::Button, "Remove ducking");
    assert_eq!(points(&h).len(), 2);
    for _ in 0..4 {
        h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    }
    assert_eq!(**h.state().doc.project(), *plain);
}

/// A room's hum over the threshold is taken for speech from end to end: that is said, with what to
/// do about it, and doing it ducks under the speech.
#[test]
fn noise_that_is_taken_for_speech_is_said() {
    let _serial = serial();
    let words = "0.03*sin(2*PI*60*t)+0.2*sin(2*PI*300*t)*between(t,4,6)";
    let Some((mut h, _dir, _)) = app("jobs-noise", &[(words, 12, 1), (LOUD, 12, 2)]) else { return };
    let mut duck = |threshold: f64| {
        let how = Ducking { threshold, ..Default::default() };
        h.state_mut().run(Command::Sound(Do::Duck { music: 2, speech: 1, how })).unwrap();
        listen(&mut h);
        let points = Curve::Volume.points(h.state().doc.project(), 2).len();
        (h.state().status.as_ref().unwrap().text.clone(), points)
    };
    let (said, _) = duck(-40.0);
    assert!(said.contains("never under -40 dBFS for a whole clip") && said.contains("\"Speech is over\""), "{said}");
    assert_eq!(duck(-25.0), ("A2 goes down once under the speech on A1.".into(), 4));
}

#[test]
fn what_cannot_be_done_is_said_and_changes_nothing() {
    let _serial = serial();
    let words = "0.001*sin(2*PI*300*t)";
    let Some((mut h, _dir, ids)) = app("jobs-refused", &[(words, 3, 1), (LOUD, 3, 2)]) else { return };
    let start = h.state().doc.project().clone();
    let mut refused = |what: Do| h.state_mut().run(Command::Sound(what)).unwrap_err();
    let how = Ducking::default();
    let to = Target::Loudness(-16.0);
    assert_eq!(refused(Do::Normalise { clips: vec![], to }), "Select one or more clips with sound first.");
    assert_eq!(
        refused(Do::Normalise { clips: ids.clone(), to: Target::Loudness(-3.0) }),
        "The loudness to reach is -36 to -8 LUFS."
    );
    let level = |volume, boost| Do::Levels(vec![(ids[0].clone(), Level { volume, boost })]);
    assert_eq!(refused(level(201.0, 0.0)), "Clip volume is 0 to 200 %.");
    assert_eq!(refused(level(100.0, f64::NAN)), "Boost is 0 to 36 dB.");
    assert_eq!(refused(Do::Duck { music: 1, speech: 1, how }), "The music and the speech have to be on two tracks.");
    assert_eq!(refused(Do::Duck { music: 9, speech: 1, how }), "The sound tracks are A1 to A3.");
    let loud = Ducking { threshold: 3.0, ..how };
    assert_eq!(refused(Do::Duck { music: 2, speech: 1, how: loud }), "The speech threshold is -60 to 0 dBFS.");
    assert_eq!(refused(Do::RemoveDucking(2)), "There is no ducking on A2.");
    h.state_mut().run(Command::Sound(Do::Duck { music: 2, speech: 1, how })).unwrap();
    listen(&mut h);
    let said = h.state().status.as_ref().unwrap().text.clone();
    assert!(said.contains("there is no speech over -40 dBFS on A1"), "{said}");
    assert!(ValidProject::ptr_eq(h.state().doc.project(), &start));
    // A locked track is said before anything is listened to.
    h.state_mut().run(Command::TrackLock(TrackRef::audio(1).unwrap(), true)).unwrap();
    let e = h.state_mut().run(Command::Sound(Do::Normalise { clips: ids.clone(), to })).unwrap_err();
    assert_eq!(e, "Unlock audio track 1 before editing.");
    assert!(h.state().sound_jobs.progress().is_none());
}

/// What is listened to is of the sequence that was open: another one is not changed by it.
#[test]
fn another_project_or_nest_ends_the_listening() {
    let _serial = serial();
    let Some((mut h, _dir, ids)) = app("jobs-left", &[(LOUD, 60, 1), (LOUD, 60, 2)]) else { return };
    h.state_mut().run(Command::Select(ids[1..].to_vec(), SelectMode::Replace)).unwrap();
    h.state_mut().nest_selection("Nest").unwrap();
    let start = h.state().doc.project().clone();
    let nest = start.media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    let normalise = Command::Sound(Do::Normalise { clips: ids[..1].to_vec(), to: Target::Peak(-9.0) });
    h.state_mut().run(normalise.clone()).unwrap();
    h.state_mut().run(Command::EnterNest(nest)).unwrap();
    assert!(h.state().sound_jobs.progress().is_none());
    assert!(h.state().status.as_ref().unwrap().text.contains("not listened to any more"));
    h.state_mut().run(Command::ExitNest(0)).unwrap();
    // A copy of the project has clips of the same names.
    h.state_mut().run(normalise).unwrap();
    let copy = splice_app::document::Document::from_valid(start.clone());
    h.state_mut().replace_document(copy);
    assert!(h.state().sound_jobs.progress().is_none());
    (0..20).for_each(|_| h.step());
    assert!(ValidProject::ptr_eq(h.state().doc.project(), &start));
}
