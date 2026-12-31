//! The settings of camera RAW clips that a maker's program develops (a mock one: this binary under
//! another name): what it cannot do is off, a dragged value decodes one frame, a decoder whose
//! settings nobody wants any more is ended (for the monitor and for a thumbnail), a slow one shows a picture now and then all the same, and one
//! that is installed later is found.

mod common;
#[path = "../../splice-raw/tests/support/mock_decoder.rs"]
mod mock;

use std::path::Path;
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, shoot};
use egui::accesskit::Role;
use egui::{Event, Modifiers, PointerButton, Pos2, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use serde_json::{Value, json};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::program::Drawn;
use splice_model::ClipId;
use splice_model::camera_raw::Change;

type App<'a> = Harness<'a, SpliceApp>;

fn drawn(a: &SpliceApp) -> bool {
    a.program.last != Drawn::Waiting && a.program.renderer.shown() == Some((a.doc.editor.time, false))
}

fn wait(h: &mut App<'_>, what: &str, done: impl Fn(&SpliceApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut still = 0;
    while still < 3 {
        h.step();
        still = if done(h.state()) { still + 1 } else { 0 };
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn settle(h: &mut App<'_>) {
    wait(h, "the monitor settles", |a| drawn(a) && a.raw.ready());
}

fn point(h: &mut App<'_>, pos: Pos2, pressed: bool) {
    h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    h.step();
}

/// The display codes in the middle of the picture.
fn middle(h: &App<'_>) -> [u8; 3] {
    let gpu = h.state().gpu.clone().unwrap();
    let (w, hh, px) = h.state().program.view.read_display(&gpu).unwrap();
    let i = ((hh / 2 * w + w / 2) * 4) as usize;
    [px[i], px[i + 1], px[i + 2]]
}

fn raw_of(h: &App<'_>) -> Value {
    serde_json::to_value(&h.state().doc.project().clip("c").unwrap().raw_settings).unwrap()
}

/// One clip of this file, selected, with its section open on the Colour page, on the monitor and
/// without thumbnails.
fn opened<'a>(dir: &Path, name: &str, format: &str) -> Option<App<'a>> {
    let (mut app, rs) = clip_at(0, dir, name, format)?;
    app.strips = Default::default();
    Some(harness(app, Some(rs), [1366.0, 1200.0]))
}

/// The same with thumbnails, the clip at this second.
fn clip_at(start: u32, dir: &Path, name: &str, format: &str) -> Option<(SpliceApp, egui_wgpu::RenderState)> {
    let d = dir.join(format);
    std::fs::create_dir_all(&d).unwrap();
    let file = d.join(name);
    std::fs::write(&file, vec![0u8; 1024]).unwrap();
    let v = json!({"name": "raw", "width": 64, "height": 48, "fps": 24,
        "media": [{"id": "m", "name": name, "src": file.to_string_lossy(), "type": "video", "duration": 1, "raw": true,
                   "rawFormat": format, "fps": 24, "width": 64, "height": 48}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": start, "duration": 1, "in": 0}]});
    let project = d.join("raw.splice");
    std::fs::write(&project, v.to_string()).unwrap();
    let (mut app, rs) = gpu_app(&d)?;
    app.run(Command::Open(project)).unwrap();
    common::settle(&mut app);
    app.show_tab(Tab::Colour);
    app.run(Command::Select(vec![ClipId::from("c")], SelectMode::Replace)).unwrap();
    app.run(Command::Seek(splice_model::Time::from_secs_f64(0.25).unwrap())).unwrap();
    Some((app, rs))
}

fn redline(d: &Path, exe: &Path) {
    let Some(mut h) = opened(d, "A001_C002.R3D", "r3d") else { return };
    settle(&mut h);
    h.get_by_label("Developed by REDline.");
    h.get_by_label("REDline cannot take highlight recovery: that control is off for this clip.");
    assert!(h.get_by_role_and_label(Role::CheckBox, "Highlight recovery").accesskit_node().is_disabled());
    assert!(!h.get_by_role_and_label(Role::SpinButton, "ISO").accesskit_node().is_disabled());
    h.get_by_label("No picker: only its decoder knows how this camera sees colour.");
    shoot(&mut h, "raw-redline");
    // Whoever asks for it all the same is told.
    let on = Command::Raw(vec!["c".into()], Change::HighlightRecovery(true));
    let why = h.state_mut().run(on).unwrap_err();
    assert_eq!((why.as_str(), raw_of(&h)), ("REDline cannot take highlight recovery.", Value::Null));

    // Dragged at rest: one frame at a time, and the last is the one let go.
    mock::calls(exe);
    let r = h.get_by_role_and_label(Role::Slider, "ISO").rect();
    let at = |x: f32| pos2(r.min.x + 6.0 + (r.width() - 12.0) * x, r.center().y);
    h.event(Event::PointerMoved(at(0.5)));
    h.step();
    point(&mut h, at(0.5), true);
    for x in [0.5, 0.55, 0.6, 0.65, 0.7] {
        h.event(Event::PointerMoved(at(x)));
        settle(&mut h);
    }
    point(&mut h, at(0.7), false);
    settle(&mut h);
    let iso = raw_of(&h)["iso"].as_f64().unwrap();
    let calls = mock::calls(exe);
    let of = |a: &[String], k: &str| a[a.iter().position(|x| x == k).unwrap() + 1].clone();
    assert!(calls.len() >= 4, "{calls:?}");
    assert!(calls.iter().all(|a| of(a, "--frameCount") == "1" && of(a, "--start") == "6"), "{calls:?}");
    assert_eq!(of(calls.last().unwrap(), "--iso"), format!("{iso}"));

    // Another curve: turned into the sequence's colours, or as REDline gives it.
    h.state_mut().run(Command::Raw(vec!["c".into()], Change::Gamma("linear".into()))).unwrap();
    settle(&mut h);
    let turned = middle(&h);
    h.get_by_role_and_label(Role::CheckBox, "Turn into the sequence's colours").click();
    h.step();
    settle(&mut h);
    let plain = middle(&h);
    assert_eq!(raw_of(&h)[splice_model::camera_raw::TRANSFORM], false);
    assert!(turned[1] > plain[1] + 30, "{turned:?} {plain:?}");
}

/// A decoder that takes longer than anybody waits is ended when its settings are changed.
fn outdated(d: &Path, slow: &Path) {
    let Some(mut h) = opened(d, "A001.crm", "canon_crm") else { return };
    let folder = slow.parent().unwrap();
    let first = started(&mut h, folder);
    let edit = Command::Raw(vec!["c".into()], Change::Iso(400.0));
    h.state_mut().run(edit).unwrap();
    let asked = Instant::now();
    let second = started(&mut h, folder);
    for w in &first {
        assert!(w.exits_within(Duration::from_secs(2)), "it goes on with settings nobody wants");
    }
    assert!(asked.elapsed() < Duration::from_secs(15), "{:?}", asked.elapsed());
    let calls = mock::calls(slow);
    let iso = |a: &[String]| a[a.iter().position(|x| x == "--iso").unwrap() + 1].clone();
    assert_eq!((iso(&calls[0]), iso(calls.last().unwrap())), ("800".to_string(), "400".to_string()));
    drop(second);
}

/// The same of a thumbnail: the monitor stands before the clip and shows black.
fn outdated_thumbnail(d: &Path, slow: &Path) {
    splice_raw::vendor::save_decoder_path("nraw", &slow.to_string_lossy()).unwrap();
    let Some((app, rs)) = clip_at(1, d, "C001.NEV", "nraw") else { return };
    let mut h = harness(app, Some(rs), [1366.0, 1200.0]);
    let folder = slow.parent().unwrap();
    let mut first = started(&mut h, folder);
    // (On a slow computer it may begin once more, when what is known of the file has come.)
    let mut since = Instant::now();
    while since.elapsed() < Duration::from_millis(500) {
        h.step();
        std::thread::sleep(Duration::from_millis(5));
        if folder.join("pids").exists() {
            (first, since) = (started(&mut h, folder), Instant::now());
        }
    }
    let of = |a: &[String], k: &str| a[a.iter().position(|x| x == k).unwrap() + 1].clone();
    let before = mock::calls(slow);
    assert!(!before.is_empty() && before.iter().all(|a| of(a, "--iso") == "800"), "{before:?}");
    h.state_mut().run(Command::Raw(vec!["c".into()], Change::Iso(400.0))).unwrap();
    let second = started(&mut h, folder);
    for w in &first {
        assert!(w.exits_within(Duration::from_secs(2)), "it goes on with settings nobody wants");
    }
    let calls = mock::calls(slow);
    assert_eq!(calls.iter().map(|a| of(a, "--iso")).collect::<Vec<_>>(), ["400"]);
    assert!(
        before.iter().chain(&calls).all(|a| of(a, "--quality") == "eighth" && of(a, "--frames") == "1"),
        "{calls:?}"
    );
    // The clip is gone, and so is the last of them.
    h.state_mut().run(Command::Delete { ids: vec!["c".into()], ripple: false }).unwrap();
    (0..3).for_each(|_| h.step());
    for w in &second {
        assert!(w.exits_within(Duration::from_secs(2)), "it goes on for a clip that is gone");
    }
    splice_raw::vendor::save_decoder_path("nraw", "").unwrap();
}

/// Steps until the slow decoder runs (and its helper), and takes hold of both.
fn started(h: &mut App<'_>, folder: &Path) -> Vec<mock::Watch> {
    let pids = folder.join("pids");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        h.step();
        if pids.exists() {
            let all = mock::wait_for_pids(folder, Duration::from_secs(5));
            let _ = std::fs::remove_file(&pids);
            return all.into_iter().map(mock::watch).collect();
        }
        assert!(Instant::now() < deadline, "the decoder was not started");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A decoder set while the clip is on the monitor: found, and the picture is there.
fn found_later(d: &Path, exe: &Path) {
    let Some(mut h) = opened(d, "B001.NEV", "nraw") else { return };
    settle(&mut h);
    h.get_by_label("Nothing here reads this format.");
    splice_raw::vendor::save_decoder_path("nraw", &exe.to_string_lossy()).unwrap();
    wait(&mut h, "the decoder is found", |a| drawn(a) && a.raw.ready() && a.program.renderer.notices().is_empty());
    assert!(h.query_by_label("Nothing here reads this format.").is_none());
    // Red counts the frames, 6 of them at 0.25 s, and green is a quarter: as a display shows them.
    let light = |code: f64| {
        let v = code.powf(2.4);
        (255.0 * if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }).round() as u8
    };
    let (got, want) = (middle(&h), [6.0 * 2048.0 / 65535.0, 0.25].map(light));
    assert!(got[0].abs_diff(want[0]) <= 1 && got[1].abs_diff(want[1]) <= 1, "{got:?} {want:?}");
    // Forgotten again, that is said too.
    splice_raw::vendor::save_decoder_path("nraw", "").unwrap();
    let none =
        |f: &splice_engine::camera_raw::Facts| matches!(f.decoder, splice_engine::camera_raw::Decoder::Missing(_));
    let file = d.join("nraw").join("B001.NEV");
    wait(&mut h, "the decoder is gone", |a| a.raw.facts(&file).is_some_and(none));
}

/// One that takes over a second a frame: in a drag that never rests a picture comes now and then,
/// and the value let go is the one that stays. (Now and then: how often is the computer's matter. One
/// drawing is given up after a second, the next goes on to its end.)
fn late(d: &Path, exe: &Path) {
    splice_raw::vendor::save_decoder_path("nraw", &exe.to_string_lossy()).unwrap();
    let Some(mut h) = opened(d, "A001.NEV", "nraw") else { return };
    settle(&mut h);
    let r = h.get_by_role_and_label(Role::Slider, "ISO").rect();
    let at = |x: f32| pos2(r.min.x + 6.0 + (r.width() - 12.0) * x, r.center().y);
    h.event(Event::PointerMoved(at(0.1)));
    h.step();
    point(&mut h, at(0.1), true);
    let (began, mut seen, mut i) = (Instant::now(), vec![middle(&h)], 0);
    while seen.len() < 3 && began.elapsed() < Duration::from_secs(60) {
        i += 1;
        h.event(Event::PointerMoved(at(0.2 + 0.3 * ((i % 41) as f32 / 41.0))));
        h.step();
        let now = middle(&h);
        if seen.last() != Some(&now) {
            seen.push(now);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(seen.len() >= 3, "pictures in a minute of dragging: {seen:?}");
    point(&mut h, at(0.02), false);
    settle(&mut h);
    let last = middle(&h);
    let iso = raw_of(&h)["iso"].as_f64().unwrap();
    h.state_mut().run(Command::Raw(vec!["c".into()], Change::Iso(100.0))).unwrap();
    settle(&mut h);
    let hundred = middle(&h);
    assert!(iso < 100.0 && last[1] < hundred[1], "ISO {iso}: {last:?}, at 100 {hundred:?}");
    splice_raw::vendor::save_decoder_path("nraw", "").unwrap();
}

fn main() {
    mock::run_if_mock();
    let d = mock::scratch("app-raw-vendor");
    let red = mock::install(&d, "red", "REDline");
    let slow = mock::install(&d, "slow", "crm-bridge");
    let slow_too = mock::install(&d.join("more"), "slow", "nraw-bridge");
    let nikon = mock::install(&d, "plain", "nraw-bridge");
    let late_one = mock::install(&d, "late", "nraw-bridge");
    // SAFETY: nothing else runs yet.
    unsafe {
        std::env::set_var("SPLICE_REDLINE", &red);
        std::env::set_var("SPLICE_CRM_CMD", &slow);
        std::env::set_var("SPLICE_DATA_DIR", d.join("data"));
        std::env::remove_var("SPLICE_NRAW_CMD");
        std::env::remove_var("SPLICE_RAW_DECODERS");
    }
    std::fs::create_dir_all(d.join("data")).unwrap();
    type Test = (&'static str, fn(&Path, &Path));
    let tests: [(Test, &Path); 5] = [
        (("redline", redline), &red),
        (("outdated", outdated), &slow),
        (("outdated_thumbnail", outdated_thumbnail), &slow_too),
        (("late", late), &late_one),
        (("found_later", found_later), &nikon),
    ];
    let mut failed = false;
    for ((name, test), exe) in tests {
        let ok = std::panic::catch_unwind(|| test(&d, exe)).is_ok();
        // (One that failed leaves its decoder to the next.)
        splice_raw::vendor::save_decoder_path("nraw", "").unwrap();
        println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
        failed |= !ok;
    }
    let _ = std::fs::remove_dir_all(&d);
    println!("test result: {}.", if failed { "FAILED" } else { "ok" });
    std::process::exit(i32::from(failed));
}
