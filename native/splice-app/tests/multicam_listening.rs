//! A multicam clip synced by sound: the sound is listened to on a thread of its own, so the window
//! keeps drawing and the user can cancel; the clip is made as one undo step, and only if the
//! sources are still there and the project is the one it was started in.

mod common;

use std::path::PathBuf;

use common::gui::{gpu_app, harness, step_until};
use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::keymap::Action;
use splice_model::schema::AudioMode;
use splice_model::{FrameRate, MediaId};

type H = Harness<'static, SpliceApp>;

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn start(name: &str) -> Option<(H, Vec<MediaId>, PathBuf)> {
    let dir = common::scratch(name);
    let (a, b) = common::same_sound_twice(&dir);
    let (mut app, rs) = gpu_app(&dir)?;
    let rate = FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "Multicam".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::Import(vec![a.clone(), b.clone()])).unwrap();
    common::wait_probes(&mut app);
    let ids = vec![common::media_id(&app, &a), common::media_id(&app, &b)];
    let mut h = harness(app, Some(rs), [1200.0, 800.0]);
    h.step();
    Some((h, ids, dir))
}

fn listen(h: &mut H, ids: &[MediaId]) {
    h.state_mut()
        .run(Command::ListenForMulticam { media: ids.to_vec(), audio: AudioMode::Follow, name: None })
        .unwrap();
}

fn multicams(h: &H) -> usize {
    h.state().doc.project().media.iter().filter(|m| m.multicam.is_some()).count()
}

#[test]
fn the_sound_is_listened_to_off_the_window_and_made_in_one_step() {
    let _serial = serial();
    let Some((mut h, ids, _dir)) = start("multicam-listening") else { return };
    let before = h.state().doc.project().media.len();
    listen(&mut h, &ids);
    // The command returned at once with the work going on: nothing is made yet, and the window
    // says what it is doing and has a Cancel.
    assert!(h.state().multicam_listening.is_some(), "listening has started");
    assert_eq!(multicams(&h), 0);
    // (A window that opens takes a few frames to lay itself out.)
    let mut asks = false;
    for _ in 0..10 {
        h.step();
        asks = h.query_by_role_and_label(Role::Button, "Cancel").is_some();
        if asks || h.state().multicam_listening.is_none() {
            break;
        }
    }
    assert!(asks, "the window offers to cancel while it listens");
    step_until(&mut h, "the listening", |a| a.multicam_listening.is_none());
    h.step();
    assert_eq!(multicams(&h), 1, "{:?}", h.state().status.as_ref().map(|s| s.text.clone()));
    let m = h.state().doc.project().media.iter().find(|m| m.multicam.is_some()).cloned().unwrap();
    let offsets: Vec<_> =
        m.multicam.as_ref().unwrap().angles.iter().map(|a| a.offset.map_or(0.0, |t| t.as_secs_f64())).collect();
    assert!((offsets[0] - 0.5).abs() < 0.03 && offsets[1].abs() < 0.03, "{offsets:?}");
    // One undo step takes it away again.
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert_eq!(h.state().doc.project().media.len(), before);
}

#[test]
fn cancelling_the_listening_makes_nothing() {
    let _serial = serial();
    let Some((mut h, ids, _dir)) = start("multicam-listening-cancel") else { return };
    listen(&mut h, &ids);
    for _ in 0..10 {
        h.step();
        if h.query_by_role_and_label(Role::Button, "Cancel").is_some() {
            break;
        }
    }
    h.get_by_role_and_label(Role::Button, "Cancel").click();
    h.step();
    h.step();
    assert!(h.state().multicam_listening.is_none());
    std::thread::sleep(std::time::Duration::from_millis(500));
    h.step();
    assert_eq!(multicams(&h), 0);
}

#[test]
fn a_project_opened_while_listening_gets_no_multicam_clip() {
    let _serial = serial();
    let Some((mut h, ids, _dir)) = start("multicam-listening-replaced") else { return };
    listen(&mut h, &ids);
    let rate = FrameRate::new(24, 1).unwrap();
    h.state_mut().run(Command::NewProject { name: "Other".into(), width: 640, height: 360, rate }).unwrap();
    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        h.step();
    }
    assert!(h.state().multicam_listening.is_none());
    assert_eq!(multicams(&h), 0);
}

#[test]
fn a_source_removed_while_listening_is_told() {
    let _serial = serial();
    let Some((mut h, ids, _dir)) = start("multicam-listening-removed") else { return };
    listen(&mut h, &ids);
    // The media item goes while the sound is listened to.
    let mut next = h.state().doc.project().to_project();
    next.media.retain(|m| m.id != ids[1]);
    h.state_mut().edit(|p, c, _| splice_model::edit::commit(p, next.clone(), c)).unwrap();
    step_until(&mut h, "the listening", |a| a.multicam_listening.is_none());
    h.step();
    assert_eq!(multicams(&h), 0);
    let status = h.state().status.clone().expect("it says so");
    assert!(status.error && status.text.contains("removed"), "{}", status.text);
}

#[test]
fn a_failed_listening_says_why() {
    let _serial = serial();
    let Some((mut h, ids, dir)) = start("multicam-listening-fails") else { return };
    // Two sources that share no sound.
    let tone = dir.join("tone.wav");
    splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", "sine=r=48000:f=220:d=5", tone.to_str().unwrap()]);
    h.state_mut().run(Command::Import(vec![tone.clone()])).unwrap();
    common::wait_probes(h.state_mut());
    let t = common::media_id(h.state(), &tone);
    listen(&mut h, &[ids[0].clone(), t]);
    step_until(&mut h, "the listening", |a| a.multicam_listening.is_none());
    h.step();
    assert_eq!(multicams(&h), 0);
    let status = h.state().status.clone().expect("it says so");
    assert!(status.error && status.text.contains("Could not find the sound"), "{}", status.text);
}
