//! Proxies and thumbnails of camera RAW clips, through scripted interface sessions with synthetic
//! CinemaDNG: a clip is shown from a proxy only when that was made with the clip's own settings,
//! films made by a camera are attached and taken away, exports read none of them, and what was left
//! to make is made after a restart. (With the stand-in for Blackmagic's library: `raw_bridge.rs`.)

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, shoot, step_until};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::export::ExportSettings;
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_app::proxies::{Do, OnImport, State};
use splice_engine::raw_proxy;
use splice_media::proxy;
use splice_model::camera_raw::Change;
use splice_model::{ClipId, MediaId, Time};
use splice_raw::fixtures::{DngSpec, write_sequence};

type App = Harness<'static, SpliceApp>;

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn settle(h: &mut App) {
    let mut still = 0;
    step_until(h, "the program monitor", |a| {
        let there = a.program.last != Drawn::Waiting
            && a.program.renderer.shown() == Some((a.doc.editor.time, false))
            && a.raw.ready();
        still = if there { still + 1 } else { 0 };
        still > 3
    });
}

fn run(h: &mut App, c: Command) {
    h.state_mut().run(c).unwrap();
    h.step();
}

/// The folder of a clip of 12 frames, and its first.
fn sequence(dir: &Path, name: &str, spec: &DngSpec) -> PathBuf {
    let d = dir.join(name);
    std::fs::create_dir_all(&d).unwrap();
    write_sequence(&d, &format!("{name}_"), 12, spec).unwrap()[0].clone()
}

fn spec() -> DngSpec {
    DngSpec { width: 480, height: 320, iso: Some(800), ..Default::default() }
}

/// A project of one RAW item and clips of it in a row with these RAW settings, saved and opened.
fn opened(dir: &Path, file: &Path, settings: &[Value], start: impl FnOnce(&mut SpliceApp)) -> Option<App> {
    let clips: Vec<Value> = settings
        .iter()
        .enumerate()
        .map(|(i, s)| {
            json!({"id": format!("c{i}"), "mediaId": "r", "type": "video", "track": 1, "start": 0.5 * i as f64,
                "duration": 0.5, "in": 0, "rawSettings": s})
        })
        .collect();
    let v = json!({"name": "raw", "width": 480, "height": 320, "fps": 24, "clips": clips,
        "media": [{"id": "r", "name": file.file_name().unwrap().to_string_lossy(), "src": file.to_string_lossy(),
            "type": "video", "duration": 0.5, "raw": true, "rawFormat": "cinemadng", "fps": 24, "width": 480,
            "height": 320}]});
    let project = dir.join("raw.splice");
    std::fs::write(&project, v.to_string()).unwrap();
    let (mut app, rs) = gpu_app(dir)?;
    start(&mut app);
    app.run(Command::Open(project)).unwrap();
    common::settle(&mut app);
    app.show_tab(Tab::Inspector);
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    settle(&mut h);
    Some(h)
}

/// The monitor's codes of the six patches of clip `i`, a quarter second in.
fn patches(h: &mut App, i: usize) -> Vec<[u8; 3]> {
    run(h, Command::Seek(Time::from_secs_f64(0.5 * i as f64 + 0.25).unwrap()));
    settle(h);
    read(h)
}

fn read(h: &App) -> Vec<[u8; 3]> {
    read_view(h, false)
}

fn read_view(h: &App, source: bool) -> Vec<[u8; 3]> {
    let a = h.state();
    let gpu = a.gpu.clone().unwrap();
    let view = if source { &a.source.view } else { &a.program.view };
    let (w, hh, px) = view.read_display(&gpu).unwrap();
    let at = |(u, v): (f64, f64)| {
        let i = ((f64::from(hh) * v) as usize * w as usize + (f64::from(w) * u) as usize) * 4;
        [px[i], px[i + 1], px[i + 2]]
    };
    [0.25, 0.75].into_iter().flat_map(|v| [1.0 / 6.0, 0.5, 5.0 / 6.0].map(|u| at((u, v)))).collect()
}

fn far(a: &[[u8; 3]], b: &[[u8; 3]]) -> u8 {
    a.iter().flatten().zip(b.iter().flatten()).map(|(a, b)| a.abs_diff(*b)).max().unwrap()
}

/// The monitor comes to show clip `i` like `want` (within `most` codes).
fn shows(h: &mut App, i: usize, want: &[[u8; 3]], most: u8, what: &str) {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let got = patches(h, i);
        if far(&got, want) <= most {
            return;
        }
        assert!(Instant::now() < until, "{what}: {got:?}, not {want:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn states(a: &SpliceApp) -> Vec<State> {
    a.proxies.jobs().iter().map(|j| j.state.clone()).collect()
}

fn made(h: &mut App, n: usize) {
    step_until(h, "the proxies", |a| {
        let s = states(a);
        if let Some(State::Failed(why)) = s.iter().find(|s| matches!(s, State::Failed(_))) {
            panic!("{why}");
        }
        s.len() == n && s.iter().all(|s| *s == State::Done)
    });
    (0..3).for_each(|_| h.step());
}

/// The file of the proxy of `original` for clip `id` as it is now.
fn proxy_of(h: &App, original: &Path, id: &str) -> PathBuf {
    let a = h.state();
    let p = a.doc.project();
    let (look, _) = raw_proxy::look_of(p.clip(id).map(|c| &**c), p.media_by_id("r").unwrap());
    let original = splice_model::paths::plain(original);
    let version = raw_proxy::version(&original).unwrap();
    a.config_dir.join("proxies").join(proxy::raw_name(&original, look, version, 1))
}

/// The labels on the screen that contain `text`.
fn said(h: &App, text: &str) -> usize {
    h.query_all_by(|n| n.label().is_some_and(|l| l.contains(text)) || n.value().is_some_and(|l| l.contains(text)))
        .count()
}

fn select(h: &mut App, id: &str) {
    run(h, Command::Select(vec![ClipId::from(id)], SelectMode::Replace));
    settle(h);
}

fn exported(h: &mut App, name: &str) -> Result<Vec<u8>, String> {
    let dir = h.state().config_dir.clone();
    let mut s = ExportSettings::new(name, &dir);
    s.path = dir.join(name);
    let out = s.path.clone();
    h.state_mut().run(Command::Export(Box::new(s)))?;
    step_until(h, "the export", |a| a.export.is_none());
    h.step();
    let failed = h.state().queue.jobs.last().and_then(|j| match &j.state {
        splice_app::queue::State::Failed(why, _) => Some(why.clone()),
        _ => None,
    });
    h.state_mut().dialog = None;
    h.state_mut().errors.clear();
    h.step();
    match failed {
        Some(why) => Err(why),
        None => Ok(splice_testmedia::ffmpeg_output(&["-i", out.to_str().unwrap(), "-an", "-f", "rawvideo", "-"])),
    }
}

/// The settings of a clip a stop brighter, in the camera's log.
fn bright() -> Value {
    json!({"decodeUsing": "clip", "exposure": 1.5, "gamma": "bmd_film_gen5", "colorSpace": "bmd_wide_gamut_gen5",
        "spliceTransform": true})
}

/// A film of one colour as a camera's proxy could be: `pictures` at `rate` a second.
fn film(to: &Path, size: &str, rate: &str, pictures: u32) -> PathBuf {
    coloured("0x2060c0", to, size, rate, pictures)
}

fn coloured(colour: &str, to: &Path, size: &str, rate: &str, pictures: u32) -> PathBuf {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    let source = format!("color=c={colour}:s={size}:r={rate}");
    let n = pictures.to_string();
    let common = ["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"];
    let mut args = vec!["-f", "lavfi", "-i", &source, "-frames:v", &n, "-c:v", "libx264", "-pix_fmt", "yuv420p"];
    args.extend(common);
    args.push(to.to_str().unwrap());
    splice_testmedia::ffmpeg(&args);
    to.to_path_buf()
}

#[test]
fn a_clip_is_shown_from_a_proxy_with_its_own_settings_only() {
    let _one = serial();
    let dir = common::scratch("raw-proxies");
    let file = sequence(&dir, "A001", &spec());
    let Some(mut h) = opened(&dir, &file, &[json!({}), bright()], |_| {}) else { return };
    let whole = [patches(&mut h, 0), patches(&mut h, 1)];
    assert!(far(&whole[0], &whole[1]) > 60, "{whole:?}");
    let export = exported(&mut h, "before.mov").unwrap();
    let (project, depth) = (h.state().doc.project().clone(), h.state().doc.editor.undo_depth());

    // One for each of the two looks, close to the originals' pictures.
    run(&mut h, Command::Proxies(Do::Make(vec![MediaId::from("r")])));
    made(&mut h, 2);
    run(&mut h, Command::Proxies(Do::Show(true)));
    for (i, whole) in whole.iter().enumerate() {
        shows(&mut h, i, whole, 4, "the proxy is the clip's picture");
    }
    let proxies = [proxy_of(&h, &file, "c0"), proxy_of(&h, &file, "c1")];
    assert!(proxies.iter().all(|p| p.is_file()), "{proxies:?}");
    select(&mut h, "c1");
    h.get_by_label("Camera RAW  ·  CinemaDNG").click();
    (0..12).for_each(|_| h.step());
    assert_eq!(said(&h, "The monitor shows a proxy made with these settings"), 1);
    shoot(&mut h, "raw-proxy-shown");

    // To see who reads which: the bright one lies under the plain one's name.
    std::fs::copy(&proxies[1], &proxies[0]).unwrap();
    run(&mut h, Command::Proxies(Do::Show(false)));
    shows(&mut h, 0, &whole[0], 0, "the original while proxies are off");
    run(&mut h, Command::Proxies(Do::Show(true)));
    let step = |h: &mut App| {
        // (The file is opened anew.)
        h.state_mut().forget_media(&proxies[0].clone());
        h.step();
    };
    step(&mut h);
    let marked = patches(&mut h, 0);
    assert!(far(&marked, &whole[0]) > 60, "the monitor reads the proxy: {marked:?}");
    assert_eq!(exported(&mut h, "after.mov").unwrap(), export, "an export reads the original");
    // The Source monitor shows it, too; a paused picture that is measured is the original.
    run(&mut h, Command::OpenSource(MediaId::from("r")));
    h.state_mut().source.seek(Time::from_secs_f64(0.25).unwrap());
    let source = |h: &mut App| {
        step_until(h, "the source", |a| a.source.shown == Some(6) && !a.source.redraw);
        read_view(h, true)
    };
    let until = Instant::now() + Duration::from_secs(20);
    while far(&source(&mut h), &marked) > 1 {
        assert!(Instant::now() < until, "the source monitor: {:?}", read_view(&h, true));
        h.step();
    }
    h.state_mut().show_tab(Tab::Scopes);
    shows(&mut h, 0, &whole[0], 0, "the original while scopes measure it");
    h.state_mut().show_tab(Tab::Source);
    shows(&mut h, 0, &marked, 0, "the proxy again");

    // Other settings: the original with a word, until a proxy is made with them.
    select(&mut h, "c0");
    run(&mut h, Command::Raw(vec!["c0".into()], Change::Exposure(-1.0)));
    settle(&mut h);
    let darker = patches(&mut h, 0);
    assert!(darker[0][0] < whole[0][0][0], "{darker:?}");
    assert_eq!(said(&h, "No proxy is made with these settings: the monitor shows the original."), 1);
    shoot(&mut h, "raw-proxy-other-settings");
    h.get_by_label("Make a proxy").click();
    (0..3).for_each(|_| h.step());
    step_until(&mut h, "the third proxy", |a| states(a).len() == 3 && states(a).iter().all(|s| *s == State::Done));
    shows(&mut h, 0, &darker, 4, "the third proxy is the clip's picture");
    step_until(&mut h, "the word", |_| true);
    assert_eq!(said(&h, "The monitor shows a proxy made with these settings"), 1);
    // Undone, it is the one of before; whether the picture is turned is not of the proxy.
    run(&mut h, Command::Action(Action::Undo));
    shows(&mut h, 0, &marked, 0, "the first proxy again");
    assert_eq!(h.state().doc.editor.undo_depth(), depth);
    run(&mut h, Command::Raw(vec!["c1".into()], Change::Transform(false)));
    let flat = patches(&mut h, 1);
    run(&mut h, Command::Proxies(Do::Show(false)));
    let original = patches(&mut h, 1);
    assert!(far(&flat, &original) <= 3 && far(&flat, &whole[1]) > 15, "{flat:?} {original:?}");
    run(&mut h, Command::Action(Action::Undo));
    // Nothing about proxies is an edit.
    assert!(h.state().doc.project().to_project() == project.to_project());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The files under `d` this process has open (Linux), but the lock that says this copy of Splice
/// runs: with an export in the queue it is held until the program ends, whatever is opened.
fn open_under(d: &Path) -> Vec<PathBuf> {
    let Ok(all) = std::fs::read_dir("/proc/self/fd") else { return Vec::new() };
    let of = |e: std::io::Result<std::fs::DirEntry>| std::fs::read_link(e.ok()?.path()).ok();
    let lock = |p: &PathBuf| {
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        p.starts_with(d.join("config/queue")) && name.starts_with("live-") && name.ends_with(".lock")
    };
    all.filter_map(of).filter(|p| p.starts_with(d) && !lock(p)).collect()
}

/// Nothing under `d` stays open (Linux).
fn closed(h: &mut App, d: &Path, when: &str) {
    let t = Instant::now();
    while !open_under(d).is_empty() {
        assert!(t.elapsed() < Duration::from_secs(10), "{when}: {:?}", open_under(d));
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Moves a folder whose clips were looked at, as a user does in another program: on Windows that
/// needs all of its files closed. (Looks at them, and a thumbnail's film, take a moment.)
fn moved(h: &mut App, from: &Path, to: &Path) {
    let t = Instant::now();
    loop {
        h.step();
        let open = open_under(from);
        let done =
            if open.is_empty() { std::fs::rename(from, to) } else { Err(std::io::ErrorKind::ResourceBusy.into()) };
        let Err(e) = done else { return };
        assert!(t.elapsed() < Duration::from_secs(10), "{e}: {open:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn without_the_original_it_is_said_which_proxy_is_shown() {
    let _one = serial();
    let dir = common::scratch("raw-proxies-gone");
    let file = sequence(&dir, "A001", &spec());
    let Some(mut h) = opened(&dir, &file, &[json!({}), bright()], |_| {}) else { return };
    let whole = patches(&mut h, 0);
    run(&mut h, Command::Proxies(Do::Make(vec![MediaId::from("r")])));
    made(&mut h, 2);
    std::fs::remove_file(proxy_of(&h, &file, "c1")).unwrap();
    let away = dir.join("away");
    moved(&mut h, &dir.join("A001"), &away);
    h.state_mut().forget_media(&file);
    // Proxies are off: a missing original is shown from one all the same.
    shows(&mut h, 0, &whole, 4, "the proxy of its settings");
    let notes = |h: &App| -> Vec<String> {
        h.state().program.renderer.notices().iter().map(|n| n.kind.text().to_string()).collect()
    };
    assert_eq!(notes(&h), Vec::<String>::new());
    shows(&mut h, 1, &whole, 4, "a proxy with other settings, there being none with its own");
    let words = notes(&h).concat();
    assert!(words.contains("this is a proxy made with other RAW settings"), "{words}");
    select(&mut h, "c1");
    h.get_by_label("Camera RAW  ·  CinemaDNG").click();
    (0..12).for_each(|_| h.step());
    assert_eq!(said(&h, "you see a proxy made with other RAW settings"), 1);
    shoot(&mut h, "raw-proxy-original-gone");
    let why = exported(&mut h, "none.mov").map(drop).expect_err("refused: its original is missing");
    assert!(why.contains("A001_000001.dng"), "{why}");
    // It is back: the original with the clip's own settings.
    moved(&mut h, &away, &dir.join("A001"));
    h.state_mut().forget_media(&file);
    step_until(&mut h, "the notice goes", |a| a.program.renderer.notices().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cameras_own_proxy_is_offered_checked_attached_and_taken_away() {
    let _one = serial();
    let dir = common::scratch("raw-attach");
    let file = sequence(&dir, "A001", &spec());
    let own = film(&dir.join("A001/Proxy/A001_000001.mp4"), "240x160", "24", 12);
    let Some(mut h) = opened(&dir, &file, &[json!({}), bright()], |a| a.prefs.use_proxies = true) else { return };
    let whole = [patches(&mut h, 0), patches(&mut h, 1)];
    let blue = |p: &[[u8; 3]]| p.iter().all(|c| c[2] > 150 && c[0] < 70);
    assert!(!blue(&whole[0]));
    step_until(&mut h, "the offer", |a| a.offers.ready());
    run(&mut h, Command::Proxies(Do::Show(true)));
    let attach = |h: &mut App, film: &Path| -> String {
        run(h, Command::Proxies(Do::Attach(vec![(MediaId::from("r"), film.to_path_buf())])));
        step_until(h, "the film is looked at", |a| a.offers.ready());
        h.step();
        h.state().status.as_ref().filter(|s| s.error).map(|s| s.text.clone()).unwrap_or_default()
    };

    // What does not fit is refused with the reason.
    let depth = h.state().doc.editor.undo_depth();
    let odd = dir.join("odd");
    let cases = [
        (film(&odd.join("short.mp4"), "240x160", "24", 9), "9 pictures"),
        (film(&odd.join("fast.mp4"), "240x160", "25", 12), "25.000 pictures a second"),
        (film(&odd.join("wide.mp4"), "320x160", "24", 12), "another shape"),
        (file.clone(), "is the clip itself"),
        (dir.join("nothing.mp4"), "cannot be read"),
    ];
    for (film, why) in &cases {
        let said: String = attach(&mut h, film);
        assert!(said.contains(why), "{film:?}: {said}");
    }
    assert_eq!(h.state().doc.editor.undo_depth(), depth);
    assert!(!blue(&patches(&mut h, 0)));

    // The one beside it: said in the window, attached from the item's menu.
    h.state_mut().open_proxies();
    (0..3).for_each(|_| h.step());
    shoot(&mut h, "raw-proxies-window");
    h.state_mut().proxies.open = false;
    h.get_by_label("video A001_000001.dng").click_secondary();
    (0..3).for_each(|_| h.step());
    shoot(&mut h, "raw-proxy-offer");
    h.get_by_label("Attach the camera's proxy (A001_000001.mp4)").click();
    (0..2).for_each(|_| h.step());
    step_until(&mut h, "it is attached", |a| a.offers.ready() && a.doc.editor.undo_depth() == depth + 1);
    let until = Instant::now() + Duration::from_secs(20);
    while !blue(&patches(&mut h, 0)) {
        assert!(Instant::now() < until, "the monitor shows it");
    }
    // It is a file of the project now: nothing is written over it.
    assert!(h.state().guard().check(&own, None).is_err());
    // Not for a clip with settings of its own, and not in an export.
    assert!(far(&patches(&mut h, 1), &whole[1]) == 0);
    select(&mut h, "c0");
    h.get_by_label("Camera RAW  ·  CinemaDNG").click();
    (0..12).for_each(|_| h.step());
    shoot(&mut h, "raw-proxy-attached");
    assert!(said(&h, "The monitor shows the attached proxy") > 0);
    let pixels = exported(&mut h, "attached.mov").unwrap();
    run(&mut h, Command::Proxies(Do::Show(false)));
    assert!(far(&patches(&mut h, 0), &whole[0]) == 0);
    assert_eq!(exported(&mut h, "plain.mov").unwrap(), pixels, "an export reads the original");
    // Its original gone, both clips are shown from it, the second with a word.
    moved(&mut h, &dir.join("A001"), &dir.join("away"));
    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
    std::fs::copy(dir.join("away/Proxy/A001_000001.mp4"), &own).unwrap();
    h.state_mut().forget_media(&file);
    let until = Instant::now() + Duration::from_secs(20);
    while !blue(&patches(&mut h, 1)) {
        assert!(Instant::now() < until, "the second clip from the attached proxy");
    }
    let words = |h: &App| format!("{:?}", h.state().program.renderer.notices());
    assert!(words(&h).contains("without the clip's RAW settings"), "{}", words(&h));
    patches(&mut h, 0);
    assert_eq!(words(&h), "[]");
    let t = Instant::now();
    while let Err(e) = std::fs::remove_dir_all(dir.join("A001")) {
        assert!(t.elapsed() < Duration::from_secs(10), "{e}");
        h.step();
    }
    moved(&mut h, &dir.join("away"), &dir.join("A001"));
    h.state_mut().forget_media(&file);
    run(&mut h, Command::Proxies(Do::Show(true)));
    step_until(&mut h, "it is back", |a| a.program.renderer.notices().is_empty());

    // Taken away, undone and done again; the file stays.
    run(&mut h, Command::Proxies(Do::Detach(vec![MediaId::from("r")])));
    shows(&mut h, 0, &whole[0], 0, "the original again");
    assert!(own.is_file());
    closed(&mut h, &dir.join("A001"), "detached");
    run(&mut h, Command::Action(Action::Undo));
    let until = Instant::now() + Duration::from_secs(20);
    while !blue(&patches(&mut h, 0)) {
        assert!(Instant::now() < until, "undone");
    }
    // An item that plays another take has none.
    let other = sequence(&dir, "B002", &DngSpec { reel: "B002".into(), ..spec() });
    run(&mut h, Command::Relink(MediaId::from("r"), other));
    common::settle(h.state_mut());
    shows(&mut h, 0, &whole[0], 0, "the other take's original");
    closed(&mut h, &dir.join("A001"), "another take");
    // Undone, the film is shown again; the project closed, nothing of it stays open.
    run(&mut h, Command::Action(Action::Undo));
    let until = Instant::now() + Duration::from_secs(20);
    while !blue(&patches(&mut h, 0)) {
        assert!(Instant::now() < until, "the first take again");
    }
    let rate = h.state().doc.project().frame_rate;
    run(&mut h, Command::NewProject { name: "After".into(), width: 640, height: 360, rate });
    closed(&mut h, &dir, "another project");
    let _ = std::fs::remove_dir_all(&dir);
}

fn attach(h: &mut App, film: &Path) -> String {
    run(h, Command::Proxies(Do::Attach(vec![(MediaId::from("r"), film.to_path_buf())])));
    step_until(h, "the film is looked at", |a| a.offers.ready());
    h.step();
    h.state().status.as_ref().filter(|s| s.error).map(|s| s.text.clone()).unwrap_or_default()
}

/// The monitor comes to show one colour all over that `is` this.
fn all_of(h: &mut App, what: &str, is: impl Fn(&[u8; 3]) -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let got = patches(h, 0);
        if got.iter().all(&is) {
            return;
        }
        assert!(Instant::now() < until, "{what}: {got:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn blue(c: &[u8; 3]) -> bool {
    c[2] > 150 && c[0] < 70
}

fn green(c: &[u8; 3]) -> bool {
    c[1] > 150 && c[0] < 90 && c[2] < 90
}

/// Moves the frames of a clip, not its folder.
fn frames(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for f in std::fs::read_dir(from).unwrap().flatten().filter(|f| f.path().is_file()) {
        let t = Instant::now();
        while let Err(e) = std::fs::rename(f.path(), to.join(f.file_name())) {
            assert!(t.elapsed() < Duration::from_secs(10), "{e}");
        }
    }
}

/// The RAW section of the first clip.
fn section(h: &mut App) {
    select(h, "c0");
    if said(h, "What reads") + said(h, "Decode using") == 0 {
        h.get_by_label("Camera RAW  ·  CinemaDNG").click();
    }
    (0..12).for_each(|_| h.step());
}

/// The words `text` stand in the RAW section and under the program monitor.
fn said_in_both(h: &mut App, text: &str) {
    // (Under the monitor with the clip's name before them.)
    let there = |h: &App| {
        let all = |f: &dyn Fn(&str) -> bool| h.query_all_by(|n| n.value().is_some_and(|l| f(&l))).count();
        (all(&|l| l.starts_with(text)), all(&|l| l.contains(&format!(": {text}"))))
    };
    let until = Instant::now() + Duration::from_secs(20);
    while there(h).0 == 0 || there(h).1 == 0 {
        assert!(Instant::now() < until, "{text}: {:?}, {}", there(h), said(h, text));
        h.step();
    }
}

/// Cards repeat names: an attached film is shown for the clip it was made for, wherever both lie, and
/// for no other, whatever that is called and wherever it lies.
#[test]
fn an_attached_film_is_of_one_clip_and_not_of_a_name() {
    let _one = serial();
    let dir = common::scratch("raw-attached-cards");
    let red = DngSpec { patches: vec![[0.6, 0.05, 0.01]; 6], ..spec() };
    let one = sequence(&dir.join("card1"), "A001", &spec());
    let two = sequence(&dir.join("card2"), "A001", &red);
    film(&dir.join("card1/A001/Proxy/A001_000001.mp4"), "240x160", "24", 12);
    let theirs = coloured("0x10d020", &dir.join("card2/A001/Proxy/A001_000001.mp4"), "240x160", "24", 12);
    let Some(mut h) = opened(&dir, &one, &[json!({})], |a| a.prefs.use_proxies = true) else { return };
    let r = || MediaId::from("r");
    let is_red = |c: &[u8; 3]| c[0] > 120 && c[1] < 100 && c[2] < 100;
    assert_eq!(attach(&mut h, &dir.join("card1/A001/Proxy/A001_000001.mp4")), "");
    all_of(&mut h, "the first card's film", blue);

    // The other card's clip of the same name: the original with words, until its own film is attached.
    let depth = h.state().doc.editor.undo_depth();
    run(&mut h, Command::Relink(r(), two.clone()));
    common::settle(h.state_mut());
    let until = Instant::now() + Duration::from_secs(3);
    all_of(&mut h, "the second card's clip", is_red);
    while Instant::now() < until {
        assert!(patches(&mut h, 0).iter().all(is_red), "never the first card's film again");
    }
    section(&mut h);
    said_in_both(&mut h, "The attached proxy A001_000001.mp4 was made for another file");
    shoot(&mut h, "raw-attached-other-card");
    // Its frames gone, too, it is no more the clip's than before.
    frames(&dir.join("card2/A001"), &dir.join("off"));
    h.state_mut().forget_media(&two);
    said_in_both(&mut h, "The proxy A001_000001.mp4 was attached for another file");
    assert!(!patches(&mut h, 0).iter().any(blue));
    frames(&dir.join("off"), &dir.join("card2/A001"));
    h.state_mut().forget_media(&two);
    all_of(&mut h, "the second card's clip is back", is_red);
    step_until(&mut h, "the offer", |a| a.offers.ready());
    (0..3).for_each(|_| h.step());
    h.get_by_label("Attach A001_000001.mp4").click();
    all_of(&mut h, "the second card's film", green);
    assert_eq!(said(&h, "was made for another file"), 0);
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 2);
    run(&mut h, Command::Action(Action::Undo));
    run(&mut h, Command::Action(Action::Undo));
    all_of(&mut h, "undone, the first card's", blue);

    // The card at another place with its Proxy folder: nothing needs doing, and it is known there, too,
    // when the frames are gone.
    run(&mut h, Command::Proxies(Do::Show(false)));
    moved(&mut h, &dir.join("card1"), &dir.join("backup"));
    let there = dir.join("backup/A001/A001_000001.dng");
    run(&mut h, Command::Relink(r(), there.clone()));
    common::settle(h.state_mut());
    run(&mut h, Command::Proxies(Do::Show(true)));
    all_of(&mut h, "moved", blue);
    let depth = h.state().doc.editor.undo_depth();
    let kept = |a: &SpliceApp| a.doc.project().media_by_id("r").unwrap().extra["spliceAttachedProxy"].clone();
    step_until(&mut h, "it goes by its name there", |a| kept(a)["of"].as_str() == there.to_str());
    assert_eq!(h.state().doc.editor.undo_depth(), depth, "no step of its own");
    let kept = kept(h.state());
    assert!(kept["path"].as_str().unwrap().contains("backup"), "{kept}");
    frames(&dir.join("backup/A001"), &dir.join("frames"));
    h.state_mut().forget_media(&there);
    all_of(&mut h, "its original gone", blue);

    // Another card at the same place: neither before nor after it is looked at.
    for f in std::fs::read_dir(dir.join("card2/A001")).unwrap().flatten().filter(|f| f.path().is_file()) {
        std::fs::copy(f.path(), dir.join("backup/A001").join(f.file_name())).unwrap();
    }
    h.state_mut().forget_media(&there);
    all_of(&mut h, "another card in its place", is_red);
    said_in_both(&mut h, "The attached proxy A001_000001.mp4 was made for another file");
    assert!(theirs.is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A card relinked from its folder: the interface reads none of its files, and every clip keeps its
/// film, also those in a closed bin, which nothing shows.
#[test]
fn a_card_relinked_with_its_films_is_not_read_by_the_interface() {
    let _one = serial();
    let dir = common::scratch("raw-attached-card");
    let n = 6;
    let card = dir.join("card");
    let mut media = Vec::new();
    for i in 0..n {
        let file = sequence(&card, &format!("A00{i}"), &DngSpec { iso: Some(100 + i), ..spec() });
        media.push(json!({"id": format!("r{i}"), "name": format!("A00{i}"), "src": file.to_string_lossy(),
            "type": "video", "duration": 0.5, "raw": true, "rawFormat": "cinemadng", "fps": 24, "width": 480,
            "height": 320, "bin": if i > 0 { "Card" } else { "" }}));
        let own = card.join(format!("A00{i}/Proxy/A00{i}_000001.mp4"));
        match i {
            0 => drop(film(&own, "240x160", "24", 12)),
            _ => {
                std::fs::create_dir_all(own.parent().unwrap()).unwrap();
                std::fs::copy(card.join("A000/Proxy/A000_000001.mp4"), &own).unwrap();
            }
        }
    }
    let v = json!({"name": "raw", "width": 480, "height": 320, "fps": 24, "media": media,
        "clips": [{"id": "c0", "mediaId": "r0", "type": "video", "track": 1, "start": 0, "duration": 0.5, "in": 0}]});
    let project = dir.join("raw.splice");
    std::fs::write(&project, v.to_string()).unwrap();
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.prefs.use_proxies = true;
    app.run(Command::Open(project)).unwrap();
    common::settle(&mut app);
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    settle(&mut h);
    let all = (0..n).map(|i| {
        let film = card.join(format!("A00{i}/Proxy/A00{i}_000001.mp4"));
        (MediaId::from(format!("r{i}").as_str()), film)
    });
    run(&mut h, Command::Proxies(Do::Attach(all.collect())));
    step_until(&mut h, "the films are looked at", |a| a.offers.ready());
    all_of(&mut h, "attached", blue);

    run(&mut h, Command::Proxies(Do::Show(false)));
    moved(&mut h, &card, &dir.join("there"));
    let read = splice_app::raw_attached::printed_here();
    let depth = h.state().doc.editor.undo_depth();
    let files: Vec<PathBuf> = (0..n).map(|i| dir.join(format!("there/A00{i}/A00{i}_000001.dng"))).collect();
    // (As the command does once the folder is listed; it asks which are offline.)
    let gone = |a: &SpliceApp| a.doc.project().media.iter().all(|m| !a.resolve_media(m).is_some_and(|f| !f.proxy));
    h.state_mut().media_files.refresh();
    step_until(&mut h, "the card is gone", gone);
    h.state_mut().relink_from(&files);
    let known = |a: &SpliceApp| {
        let there = |m: &splice_model::schema::Media| {
            let kept = &m.extra["spliceAttachedProxy"];
            kept["of"].as_str() == Some(&m.src)
                && kept["path"].as_str().unwrap().starts_with(dir.join("there").to_str().unwrap())
        };
        a.doc.project().media.iter().all(|m| there(m))
    };
    step_until(&mut h, "each goes by its name there", known);
    run(&mut h, Command::Proxies(Do::Show(true)));
    all_of(&mut h, "the film at the new place", blue);
    assert_eq!(splice_app::raw_attached::printed_here(), read, "read by the interface's thread");
    // The steps are the relinks; undone they are as they were, and done again as they are now.
    assert_eq!(h.state().doc.editor.undo_depth(), depth + n as usize);
    (0..n).for_each(|_| run(&mut h, Command::Action(Action::Undo)));
    let first = h.state().doc.project().media_by_id("r0").unwrap().extra["spliceAttachedProxy"].clone();
    assert!(first["of"].as_str().unwrap().starts_with(card.to_str().unwrap()), "{first}");
    (0..n).for_each(|_| run(&mut h, Command::Action(Action::Redo)));
    assert!(known(h.state()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The source monitor follows what is attached to its clip, and lets go of a film as the program does.
#[test]
fn the_source_monitor_follows_what_is_attached() {
    let _one = serial();
    let dir = common::scratch("raw-attached-source");
    let file = sequence(&dir, "A001", &spec());
    let own = film(&dir.join("A001/Proxy/A001_000001.mp4"), "240x160", "24", 12);
    let Some(mut h) = opened(&dir, &file, &[json!({})], |a| a.prefs.use_proxies = true) else { return };
    let r = || MediaId::from("r");
    run(&mut h, Command::OpenSource(r()));
    let at = Time::from_secs_f64(0.25).unwrap();
    run(&mut h, Command::SourceSeek(at));
    let source = |h: &mut App, what: &str, film: bool| {
        let t = Instant::now();
        loop {
            h.step();
            let a = h.state();
            if a.source.engine.as_ref().unwrap().last == Drawn::Picture && a.source.shown == Some(6) {
                let got = read_view(h, true);
                if got.iter().all(blue) == film {
                    return;
                }
            }
            assert!(t.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    source(&mut h, "the original", false);
    assert_eq!(attach(&mut h, &own), "");
    source(&mut h, "attached", true);
    run(&mut h, Command::Proxies(Do::Show(false)));
    source(&mut h, "originals", false);
    closed(&mut h, &dir.join("A001/Proxy"), "originals");
    run(&mut h, Command::Proxies(Do::Show(true)));
    source(&mut h, "proxies", true);
    run(&mut h, Command::Proxies(Do::Detach(vec![r()])));
    source(&mut h, "detached", false);
    closed(&mut h, &dir.join("A001/Proxy"), "detached");
    run(&mut h, Command::Action(Action::Undo));
    source(&mut h, "undone", true);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A film that was replaced or is gone is not shown, in this session or the next; what attaching
/// refuses it refuses again.
#[test]
fn an_attached_film_that_was_replaced_is_not_shown() {
    let _one = serial();
    let dir = common::scratch("raw-attached-replaced");
    let file = sequence(&dir, "A001", &spec());
    let own = film(&dir.join("A001/Proxy/A001_000001.mp4"), "240x160", "24", 12);
    let Some(mut h) = opened(&dir, &file, &[json!({})], |a| a.prefs.use_proxies = true) else { return };
    let whole = patches(&mut h, 0);
    assert_eq!(attach(&mut h, &own), "");
    all_of(&mut h, "the film", blue);
    let replace = |rate: &str, n: u32| {
        let new = coloured("0x10d020", &dir.join("new.mp4"), "240x160", rate, n);
        // (On Windows as soon as the old one is closed.)
        let t = Instant::now();
        while let Err(e) = std::fs::copy(&new, &own) {
            assert!(t.elapsed() < Duration::from_secs(10), "{e}");
        }
    };
    // One that cannot be the clip's.
    replace("50", 60);
    shows(&mut h, 0, &whole, 0, "the original");
    section(&mut h);
    said_in_both(&mut h, "Another file lies where the attached proxy A001_000001.mp4 was: it is not shown.");
    shoot(&mut h, "raw-attached-replaced");
    h.get_by_label("Attach A001_000001.mp4").click();
    (0..2).for_each(|_| h.step());
    step_until(&mut h, "it is looked at", |a| a.offers.ready());
    h.step();
    let text = h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    assert!(text.contains("50.000 pictures a second"), "{text}");
    // One that can: nobody knows whether it is, until the user says so. Opened again it is the same.
    replace("24", 12);
    let project = dir.join("saved.splice");
    run(&mut h, Command::SaveAs(project.clone()));
    common::settle(h.state_mut());
    drop(h);
    let (mut app, rs) = gpu_app(&dir).unwrap();
    app.prefs.use_proxies = true;
    app.run(Command::Open(project)).unwrap();
    common::settle(&mut app);
    app.show_tab(Tab::Inspector);
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        assert!(far(&patches(&mut h, 0), &whole) == 0, "the original");
    }
    section(&mut h);
    said_in_both(&mut h, "Another file lies where");
    shoot(&mut h, "raw-attached-reopened");
    h.get_by_label("Attach A001_000001.mp4").click();
    all_of(&mut h, "attached again", green);
    // Gone: said, with the original in its place.
    let t = Instant::now();
    while let Err(e) = std::fs::remove_file(&own) {
        assert!(t.elapsed() < Duration::from_secs(10), "{e}");
    }
    shows(&mut h, 0, &whole, 0, "the original again");
    said_in_both(&mut h, "The attached proxy A001_000001.mp4 is not where it was.");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A project moved with its media, as to another computer, with other times: the film is the clip's
/// there, though it lies where no camera puts one. Attached while the original was away it is not known
/// whose it is once that is back.
#[test]
fn an_attached_film_moves_with_the_project() {
    let _one = serial();
    let dir = common::scratch("raw-attached-moved");
    let job = dir.join("job");
    let file = sequence(&job.join("media"), "A001", &spec());
    let own = film(&job.join("small/one.mp4"), "240x160", "24", 12);
    let v = json!({"name": "raw", "width": 480, "height": 320, "fps": 24,
        "clips": [{"id": "c0", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 0.5, "in": 0}],
        "media": [{"id": "r", "name": "A001", "src": "media/A001/A001_000001.dng", "type": "video", "duration": 0.5,
            "raw": true, "rawFormat": "cinemadng", "fps": 24, "width": 480, "height": 320}]});
    let open = |project: PathBuf| -> Option<App> {
        let (mut app, rs) = gpu_app(&dir)?;
        app.prefs.use_proxies = true;
        app.run(Command::Open(project)).unwrap();
        common::settle(&mut app);
        app.show_tab(Tab::Inspector);
        Some(harness(app, Some(rs), [1366.0, 768.0]))
    };
    std::fs::write(job.join("a.splice"), v.to_string()).unwrap();
    let Some(mut h) = open(job.join("a.splice")) else { return };
    let whole = patches(&mut h, 0);
    // Without the original.
    std::fs::rename(job.join("media"), job.join("away")).unwrap();
    h.state_mut().forget_media(&file);
    (0..3).for_each(|_| h.step());
    assert_eq!(attach(&mut h, &own), "");
    all_of(&mut h, "the film for want of the original", blue);
    std::fs::rename(job.join("away"), job.join("media")).unwrap();
    h.state_mut().forget_media(&file);
    shows(&mut h, 0, &whole, 0, "the original is back");
    section(&mut h);
    said_in_both(&mut h, "The proxy one.mp4 was attached while the original was not here");
    // With it.
    h.get_by_label("Attach one.mp4").click();
    all_of(&mut h, "attached", blue);
    run(&mut h, Command::SaveAs(job.join("b.splice")));
    common::settle(h.state_mut());
    drop(h);
    let there = dir.join("elsewhere");
    let t = Instant::now();
    while let Err(e) = std::fs::rename(&job, &there) {
        assert!(t.elapsed() < Duration::from_secs(10), "{e}");
    }
    let times = std::fs::read_dir(there.join("media/A001")).unwrap().flatten().map(|e| e.path());
    for f in times.chain([there.join("small/one.mp4")]) {
        let f = std::fs::File::options().write(true).open(f).unwrap();
        f.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)).unwrap();
    }
    let mut h = open(there.join("b.splice")).unwrap();
    all_of(&mut h, "at another place", blue);
    assert_eq!(said(&h, "attached proxy one.mp4"), 0);
    // Saved in another folder its files go by other names, and the film is still that of the same one.
    std::fs::create_dir_all(there.join("versions")).unwrap();
    run(&mut h, Command::SaveAs(there.join("versions/c.splice")));
    common::settle(h.state_mut());
    drop(h);
    let t = Instant::now();
    while let Err(e) = std::fs::rename(there.join("media"), there.join("away")) {
        assert!(t.elapsed() < Duration::from_secs(10), "{e}");
    }
    let mut h = open(there.join("versions/c.splice")).unwrap();
    all_of(&mut h, "saved elsewhere, without the original", blue);
    assert_eq!(said(&h, "for another file"), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A film a thousandth slower or faster is of another clip: pictures would run apart.
#[test]
fn a_film_of_24_is_no_proxy_of_a_clip_of_23_976() {
    let dir = common::scratch("raw-attached-rate");
    let file = sequence(&dir, "A001", &DngSpec { fps: (24000, 1001), ..spec() });
    let m = json!({"id": "r", "name": "A001", "src": file.to_string_lossy(), "type": "video", "duration": "1/2",
        "raw": true, "rawFormat": "cinemadng", "fps": 23.976, "width": 480, "height": 320});
    let m: splice_model::schema::Media = serde_json::from_value(m).unwrap();
    let fits = |rate: &str| {
        let film = film(&dir.join(format!("{}.mp4", rate.replace('/', "-"))), "240x160", rate, 12);
        splice_app::raw_proxies::fits(&m, Some(&file), &film, &Default::default())
    };
    assert_eq!(fits("24000/1001"), Ok(()));
    let why = fits("24").unwrap_err();
    assert!(why.contains("24.000 pictures a second") && why.contains("23.976"), "{why}");
    // Nor is one that stands upright, as RAW is shown as it lies: not even one of the same shape.
    let (lies, stands) = (dir.join("24000-1001.mp4"), dir.join("stands.mp4"));
    let of = ["-display_rotation", "180", "-i", lies.to_str().unwrap(), "-c", "copy", stands.to_str().unwrap()];
    splice_testmedia::ffmpeg(&of);
    let why = splice_app::raw_proxies::fits(&m, Some(&file), &stands, &Default::default()).unwrap_err();
    assert!(why.contains("is to be turned upright"), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A clip's file is replaced: with its next proxy those of the old file go, whatever their settings.
#[test]
fn proxies_of_a_replaced_file_are_deleted_in_all_settings() {
    let _one = serial();
    let dir = common::scratch("raw-proxies-old");
    let file = sequence(&dir, "A001", &spec());
    let Some(mut h) = opened(&dir, &file, &[json!({}), bright()], |_| {}) else { return };
    run(&mut h, Command::Proxies(Do::Make(vec![MediaId::from("r")])));
    made(&mut h, 2);
    let all = || -> Vec<PathBuf> {
        let list = std::fs::read_dir(dir.join("config/proxies")).unwrap().flatten().map(|e| e.path());
        list.filter(|p| p.extension().is_some_and(|e| e == "mov")).collect()
    };
    let old = all();
    assert_eq!(old.len(), 2);
    h.state_mut().open_proxies();
    (0..3).for_each(|_| h.step());
    shoot(&mut h, "raw-proxies-two-looks");
    for look in ["the camera's own look", "+1.5 EV, BMD Wide Gamut Gen 5, BMD Film Gen 5"] {
        assert!(said(&h, look) > 0, "{look}");
    }
    h.state_mut().proxies.open = false;
    sequence(&dir, "A001", &DngSpec { reel: "B".into(), ..spec() });
    h.state_mut().forget_media(&file);
    run(&mut h, Command::Proxies(Do::MakeFor(vec![ClipId::from("c0")])));
    let new = proxy_of(&h, &file, "c0");
    step_until(&mut h, "the new proxy", |a| new.is_file() && states(a).iter().all(|s| *s == State::Done));
    assert_eq!(all(), [new]);
    assert!(!old.contains(&all()[0]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every thumbnail asked for is there.
fn thumbs(h: &mut App) {
    let mut still = 0;
    step_until(h, "the thumbnails", |a| {
        still = if a.strips.pending() == 0 && a.raw.ready() { still + 1 } else { 0 };
        still > 5
    });
}

/// Where clip `i` is on the screen.
fn clip_rect(h: &App, i: usize) -> egui::Rect {
    let t = &h.state().timeline;
    let rows = splice_app::timeline::rows(h.state().doc.project());
    let v1 = rows.iter().position(|l| *l == splice_model::schema::TrackRef::video(1).unwrap()).unwrap();
    let tops = t.row_tops(&rows);
    let x = |s: f64| t.rect.min.x + t.x_of(Time::from_secs_f64(s).unwrap());
    let y = |i: usize| tops.get(i).map_or(t.rect.max.y, |y| t.rect.min.y + y);
    let (from, to) = (0.5 * i as f64, 0.5 * (i + 1) as f64);
    egui::Rect::from_min_max(egui::pos2(x(from), y(v1)), egui::pos2(x(to), y(v1 + 1)))
}

/// The timeline's pictures of clip `i` (of 2, side by side), as on the screen: their mean colour.
fn strip(h: &mut App, i: usize) -> [f64; 3] {
    thumbs(h);
    let r = clip_rect(h, i);
    let img = h.render().unwrap();
    let mut all = Vec::new();
    // (The upper three patches of its first picture.)
    for x in r.min.x as u32 + 4..r.min.x as u32 + 44 {
        for y in r.center().y as u32 - 3..r.center().y as u32 + 5 {
            all.push(img.get_pixel(x, y).0);
        }
    }
    [0, 1, 2].map(|c| all.iter().map(|p| f64::from(p[c])).sum::<f64>() / all.len() as f64)
}

#[test]
fn thumbnails_have_the_clips_settings_wait_for_playback_and_are_kept() {
    let _one = serial();
    let dir = common::scratch("raw-thumbs-ui");
    let file = sequence(&dir, "A001", &spec());
    let Some(mut h) = opened(&dir, &file, &[json!({}), bright()], |_| {}) else { return };
    h.get_by_label("Thumbnails").click();
    let (plain, light) = (strip(&mut h, 0), strip(&mut h, 1));
    assert!((0..3).all(|c| light[c] > plain[c] + 20.0), "{plain:?} {light:?}");
    assert!(h.state().thumbs.contains_key(&MediaId::from("r")), "the bin has one");
    shoot(&mut h, "raw-thumbnails");
    let kept = || -> Vec<PathBuf> {
        let list = std::fs::read_dir(dir.join("config/raw-thumbnails")).unwrap();
        list.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "thumb")).collect()
    };
    let before = kept();
    assert!(before.len() >= 3, "{before:?}");

    // None is made while something plays; what was asked for is made afterwards.
    h.state_mut().transport.rate = 1.0;
    h.step();
    run(&mut h, Command::Raw(vec!["c0".into()], Change::Exposure(-2.0)));
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(700) {
        h.state_mut().transport.rate = 1.0;
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(h.state().strips.pending() > 0 && kept().len() == before.len(), "made during playback");
    h.state_mut().transport.rate = 0.0;
    h.step();
    run(&mut h, Command::Seek(Time::from_secs_f64(0.25).unwrap()));
    settle(&mut h);
    let dark = strip(&mut h, 0);
    assert!((0..3).all(|c| dark[c] + 10.0 < plain[c]), "{plain:?} {dark:?}");
    run(&mut h, Command::Action(Action::Undo));
    drop(h);

    // The next time they come from the disk: here with the bright pictures under the plain names.
    let looks: Vec<String> = {
        let mut l: Vec<_> = before
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().split('-').nth(2).unwrap().to_owned())
            .collect();
        l.sort();
        l.dedup();
        l
    };
    assert_eq!(looks.len(), 2, "{before:?}");
    let bytes: Vec<Vec<u8>> = before.iter().map(|p| std::fs::read(p).unwrap()).collect();
    for (p, b) in before.iter().zip(&bytes) {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        let other = if name.contains(&looks[0]) {
            name.replace(&looks[0], &looks[1])
        } else {
            name.replace(&looks[1], &looks[0])
        };
        std::fs::write(p.with_file_name(other), b).unwrap();
    }
    let Some(mut h) = opened(&dir, &file, &[json!({}), bright()], |_| {}) else { return };
    let (first, second) = (strip(&mut h, 0), strip(&mut h, 1));
    let off = |a: [f64; 3], b: [f64; 3]| (0..3).map(|c| (a[c] - b[c]).abs()).sum::<f64>();
    assert!(off(first, plain) > 40.0 && off(second, light) > 40.0, "read from the disk: {first:?} {second:?}");

    // Another take under the same name has its own.
    std::fs::remove_dir_all(dir.join("A001")).unwrap();
    let mut other = spec();
    other.patches.iter_mut().for_each(|p| *p = [0.01, 0.01, 0.6]);
    sequence(&dir, "A001", &other);
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let now = strip(&mut h, 0);
        if now[2] > now[0] + 60.0 {
            break;
        }
        assert!(Instant::now() < until, "still the old take's: {now:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn proxies_are_made_on_import_after_a_restart_and_never_of_half_a_file() {
    let _one = serial();
    let dir = common::scratch("raw-proxies-left");
    let file = sequence(&dir, "A001", &DngSpec { width: 1984, height: 1120, ..spec() });
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.prefs.proxies_on_import = OnImport::AboveHd;
    app.run(Command::Proxies(Do::Pause(true))).unwrap();
    app.run(Command::Import(vec![file.clone()])).unwrap();
    common::wait_probes(&mut app);
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    step_until(&mut h, "it is on the list", |a| states(a) == [State::Waiting]);
    h.step();
    drop(h);
    let folder = dir.join("config/proxies");
    let count = |part: bool| {
        let list = std::fs::read_dir(&folder).map(|l| l.flatten().collect::<Vec<_>>()).unwrap_or_default();
        let names = list.iter().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| proxy::is_ours(n));
        names.filter(|n| proxy::writer(n).is_some() == part).count()
    };
    assert_eq!(count(false), 0);

    let Some((app, rs)) = gpu_app(&dir) else { return };
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    step_until(&mut h, "the list is taken over", |a| states(a) == [State::Waiting]);
    let id = h.state().proxies.jobs()[0].id;
    run(&mut h, Command::Proxies(Do::Pause(false)));
    // Cancelled at its first pictures: nothing is left of it; again, it is made.
    step_until(&mut h, "the first pictures", |a| a.proxies.jobs()[0].progress.0 > 0);
    run(&mut h, Command::Proxies(Do::Cancel(id)));
    step_until(&mut h, "it is given up", |a| states(a) == [State::Cancelled]);
    let t = Instant::now();
    while count(true) > 0 {
        assert!(t.elapsed() < Duration::from_secs(20), "a half file stays");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(count(false), 0);
    run(&mut h, Command::Proxies(Do::Retry(id)));
    made(&mut h, 1);
    assert_eq!((count(false), count(true)), (1, 0));

    // A file that changes while its proxy is made gives none, and the list says why.
    let look = "The clip's file changed while its proxy was made.";
    let first = std::fs::read(&file).unwrap();
    let mut other = first.clone();
    other.push(0);
    std::fs::write(&file, &other).unwrap();
    let id = h.state().proxies.jobs()[0].id;
    run(&mut h, Command::Proxies(Do::Retry(id)));
    step_until(&mut h, "at work", |a| a.proxies.jobs()[0].progress.0 > 0);
    other.push(0);
    std::fs::write(&file, &other).unwrap();
    step_until(&mut h, "it is told", |a| matches!(&states(a)[..], [State::Failed(why)] if why == look));
    h.state_mut().open_proxies();
    (0..3).for_each(|_| h.step());
    shoot(&mut h, "raw-proxies-list");
    assert_eq!(count(true), 0);
    let id = h.state().proxies.jobs()[0].id;
    run(&mut h, Command::Proxies(Do::Retry(id)));
    made(&mut h, 1);
    assert_eq!(count(false), 1, "that of the earlier file is gone");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Three hundred clips of 6K imported at once, with proxies made of all: the interface stays free, the
/// list is right, thumbnails wait for playback, and closing Splice in the middle takes no time.
/// (Release: `cargo test --release -p splice-app --test raw_proxies -- --ignored --nocapture`.)
#[test]
#[ignore = "a measurement"]
fn three_hundred_clips_of_6k() {
    let _one = serial();
    let dir = common::scratch("raw-300");
    let first = sequence(&dir, "A000", &DngSpec { width: 6144, height: 3456, ..spec() });
    let mut files = vec![first.clone()];
    for i in 1..300 {
        let d = dir.join(format!("A{i:03}"));
        std::fs::create_dir(&d).unwrap();
        for k in 1..=12 {
            let from = dir.join(format!("A000/A000_{k:06}.dng"));
            std::fs::hard_link(from, d.join(format!("A{i:03}_{k:06}.dng"))).unwrap();
        }
        files.push(d.join(format!("A{i:03}_000001.dng")));
    }
    let memory = || -> u64 {
        let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let peak = s.lines().find_map(|l| l.strip_prefix("VmHWM:")).unwrap_or("0 kB");
        peak.trim().trim_end_matches(" kB").trim().parse().unwrap_or(0) / 1024
    };
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.prefs.proxies_on_import = OnImport::AboveHd;
    app.prefs.bin_thumbnails = true;
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    let mut slowest = Duration::ZERO;
    let mut go = |h: &mut App, what: &str, done: &mut dyn FnMut(&SpliceApp) -> bool| {
        let t = Instant::now();
        let mut worst = Duration::ZERO;
        while !done(h.state()) {
            let s = Instant::now();
            h.step();
            worst = worst.max(s.elapsed());
            assert!(t.elapsed() < Duration::from_secs(120), "{what}");
            std::thread::sleep(Duration::from_millis(3));
        }
        println!("{what}: {:.2?}, slowest frame of the interface {worst:.0?}, {} MB at most", t.elapsed(), memory());
        slowest = slowest.max(worst);
    };
    h.state_mut().run(Command::Import(files)).unwrap();
    go(&mut h, "300 clips imported", &mut |a| a.doc.project().media.len() == 300 && a.prober.pending() == 0);
    go(&mut h, "all on the list", &mut |a| a.proxies.jobs().len() == 300);
    go(&mut h, "the bin's thumbnails in view", &mut |a| a.thumbs.len() >= 6 && a.strips.pending() == 0);
    go(&mut h, "the first proxy (12 pictures)", &mut |a| states(a).contains(&State::Done));
    let made = |a: &SpliceApp| states(a).iter().filter(|s| **s == State::Done).count();
    // Something plays: proxies and thumbnails wait.
    let id = h.state().doc.project().media[0].id.clone();
    run(&mut h, Command::OpenSource(id));
    run(&mut h, Command::Place(splice_model::edit::ops::PlaceMode::Append));
    h.state_mut().transport.rate = 1.0;
    let (n, t) = (made(h.state()), Instant::now());
    go(&mut h, "two seconds of playing", &mut |_| t.elapsed() > Duration::from_secs(2));
    assert!(made(h.state()) <= n + 1, "proxies wait for playback");
    h.state_mut().transport.rate = 0.0;
    let t = Instant::now();
    drop(h);
    println!("closed in {:.0?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_secs(2));
    // The next start: the list goes on where it was, nothing half made is taken for whole.
    let Some((app, rs)) = gpu_app(&dir) else { return };
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    go(&mut h, "the next start", &mut |a| a.proxies.jobs().len() >= 299 - n - 1);
    let jobs = h.state().proxies.jobs().len();
    println!("{jobs} left to make, {n} were made");
    drop(h);
    assert!(slowest < Duration::from_millis(400), "{slowest:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A queued proxy of a RAW clip that has a camera's proxy attached still has the clip's own RAW
/// settings (the look asked for was dropped: the attachment changed the key it was looked up by).
#[test]
fn a_queued_proxy_keeps_the_clips_raw_settings_when_a_proxy_is_attached() {
    use splice_app::proxies::Do as ProxiesDo;
    let _one = serial();
    let dir = common::scratch("raw-looks-attached");
    let raw_file = dir.join("A001.braw");
    let cam_proxy = dir.join("A001_proxy.mov");
    std::fs::write(&raw_file, b"fake braw").unwrap();
    std::fs::write(&cam_proxy, b"fake proxy").unwrap();
    let v = json!({
        "name": "RawShow", "width": 1920, "height": 1080, "fps": 24,
        "media": [{
            "id": "m1", "name": "A001.braw",
            "src": raw_file.to_string_lossy(), "path": raw_file.to_string_lossy(),
            "type": "video", "duration": 2.0, "raw": true,
            "spliceAttachedProxy": {
                "path": cam_proxy.to_string_lossy(),
                "of": "A001.braw", "original": "9-0-00", "film": "10-0-00"
            }
        }],
        "clips": [{
            "id": "c1", "mediaId": "m1", "type": "video", "track": 1,
            "start": 0.0, "duration": 2.0, "in": 0.0,
            "rawSettings": {"iso": 1600}
        }]
    });
    let project =
        splice_model::ValidProject::check(splice_model::migrate::open_any(&v.to_string()).unwrap().project).unwrap();
    let file = dir.join("raw.splice");
    splice_app::document::write_project(&file, &project).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(file)).unwrap();
    app.run(Command::Proxies(ProxiesDo::Pause(true))).unwrap();
    app.run(Command::Proxies(ProxiesDo::Make(vec![MediaId::from("m1")]))).unwrap();
    // Dropping the app writes the paused queue beside the settings.
    drop(app);
    let mut queued = String::new();
    for entry in std::fs::read_dir(dir.join("config")).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("proxies") && name.ends_with(".json") {
            queued += &std::fs::read_to_string(entry.path()).unwrap();
        }
    }
    assert!(queued.contains("A001.braw"), "a job is queued: {queued}");
    assert!(queued.contains("spliceAttachedProxy"), "the proxy is attached to the item: {queued}");
    assert!(queued.contains("1600"), "with the clip's own ISO: {queued}");
}
