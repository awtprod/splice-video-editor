//! Proxies, through scripted interface sessions: made in the background, shown by the monitors
//! when asked for, and never read by an export, an exchange file or an analysis. The proxies here
//! are swapped for ones of a clip in other colours, so that whoever reads one shows it.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::gui::{browse_to, gpu_app, harness, shoot, step_until};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::Command;
use splice_app::effects::StabiliseState;
use splice_app::export::ExportSettings;
use splice_app::prefs::Prefs;
use splice_app::program::Drawn;
use splice_app::proxies::{Do, OnImport, State};
use splice_media::proxy;
use splice_model::edit::ops::PlaceMode;
use splice_model::{FrameRate, Time};

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A shaking pattern with a tone, 24 pictures; `filter` changes its look.
fn clip(path: &Path, filter: &str) -> PathBuf {
    let looks = format!("crop=600:330:20+12*sin(t*7):15+10*cos(t*9),scale=640:360,{filter}");
    splice_testmedia::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=640x360:r=24000/1001",
        "-f",
        "lavfi",
        "-i",
        "sine=r=48000:f=440",
        "-frames:v",
        "24",
        "-t",
        "1",
        "-vf",
        &looks,
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "12",
        path.to_str().unwrap(),
    ]);
    path.to_path_buf()
}

fn place(app: &mut SpliceApp, media: &Path) {
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "A film".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::Import(vec![media.to_path_buf()])).unwrap();
    common::wait_probes(app);
    let id = common::media_id(app, media);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
}

/// The paused monitor's picture, once it is the one asked for now.
fn monitor(h: &mut Harness<'_, SpliceApp>) -> Vec<u8> {
    for _ in 0..3 {
        h.step();
    }
    step_until(h, "the paused picture", |a| {
        a.program.last == Drawn::Picture && a.program.renderer.shown() == Some((a.doc.editor.time, false))
    });
    let a = h.state();
    a.program.view.read_display(a.gpu.as_ref().unwrap()).unwrap().2
}

fn apart(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(a, b)| f64::from(a.abs_diff(*b))).sum::<f64>() / a.len() as f64
}

/// The monitor shows `want` (it draws again when the file worker or the queue says so).
fn shows(h: &mut Harness<'_, SpliceApp>, want: &[u8], what: &str) {
    let mut last = f64::MAX;
    for _ in 0..200 {
        last = apart(&monitor(h), want);
        if last < 8.0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the monitor does not show {what}: {last} away");
}

fn made(h: &mut Harness<'_, SpliceApp>) {
    step_until(h, "the proxies", |a| {
        let jobs = a.proxies.jobs();
        !jobs.is_empty() && jobs.iter().all(|j| j.state == State::Done)
    });
    h.step();
    h.step();
}

/// Exports the sequence, picture and sound; the reason when it is refused.
fn exported(h: &mut Harness<'_, SpliceApp>, name: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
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
    if let Some(why) = failed {
        assert!(!out.exists(), "a refused export leaves no file");
        return Err(why);
    }
    let out = out.to_str().unwrap();
    let picture = splice_testmedia::ffmpeg_output(&["-i", out, "-an", "-f", "rawvideo", "-"]);
    let sound = splice_testmedia::ffmpeg_output(&["-i", out, "-vn", "-f", "f32le", "-"]);
    assert!(!picture.is_empty() && !sound.is_empty());
    Ok((picture, sound))
}

/// Puts another clip's pictures under the name of `original`'s proxy.
fn swap(app: &SpliceApp, original: &Path, other: &Path) -> PathBuf {
    let name = proxy::name(original, 1).unwrap();
    let dest = app.config_dir.join("proxies").join(name);
    assert!(dest.is_file(), "the proxy is where it is looked for");
    assert!(proxy::make(other, &dest, 1, 1, &mut |_, _| true).unwrap());
    dest
}

/// The loudest sample of the first half second.
fn loudest(sound: &dyn splice_audio::source::SourceProvider, m: &splice_model::schema::Media) -> f32 {
    let mut r = sound.open(m, None, 48_000).unwrap().expect("sound");
    let mut out = vec![0.0; 24_000 * r.channels()];
    r.read(&mut out).unwrap();
    out.iter().fold(0.0, |a, b| a.max(b.abs()))
}

#[test]
fn monitors_show_proxies_and_nothing_else_reads_them() {
    let _one = serial();
    let dir = common::scratch("proxies");
    let original = clip(&dir.join("holiday.mp4"), "null");
    let negative = clip(&dir.join("negative.mp4"), "negate");
    let other = dir.join("other.mp4");
    splice_testmedia::ffmpeg(&[
        "-i",
        negative.to_str().unwrap(),
        "-c:v",
        "copy",
        "-af",
        "volume=0",
        other.to_str().unwrap(),
    ]);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    place(&mut app, &original);
    let clip_id =
        app.doc.project().clips.iter().find(|c| c.kind == splice_model::schema::ClipKind::Video).unwrap().id.clone();
    let mut h = harness(app, Some(rs), [1600.0, 1200.0]);
    let whole = monitor(&mut h);
    let export = exported(&mut h, "before.mov").unwrap();
    let (project, depth) = (h.state().doc.project().clone(), h.state().doc.editor.undo_depth());

    // Made from the bin's menu.
    h.get_by_label("video holiday.mp4").click_secondary();
    h.step();
    h.step();
    h.get_by_label("Create proxies").click();
    h.step();
    h.step();
    made(&mut h);
    assert!(monitor(&mut h) == whole, "the monitor stays on originals until asked");

    // The switch.
    h.get_by_label("Proxies").click();
    h.step();
    h.step();
    assert!(Prefs::load(&h.state().config_dir).use_proxies, "kept");
    let small = monitor(&mut h);
    let d = apart(&small, &whole);
    assert!(d > 0.0 && d < 12.0, "the same picture, less sharp: {d}");
    let proxy_file = swap(h.state(), &original, &other);
    h.state_mut().forget_media(&proxy_file);
    let swapped = monitor(&mut h);
    assert!(apart(&swapped, &whole) > 60.0, "the monitor reads the proxy");
    step_until(&mut h, "the clip's label", |a| {
        let m = a.doc.project().media[0].clone();
        a.plays_proxy(&a.doc.project().clips[0], &m, false, &mut Default::default())
    });
    assert!(h.query_by_label("holiday.mp4 (proxy)").is_some(), "the source monitor says so");
    shoot(&mut h, "proxies-shown");
    assert!(splice_model::ValidProject::ptr_eq(&project, h.state().doc.project()), "the project knows nothing of it");
    assert_eq!(h.state().doc.editor.undo_depth(), depth);

    // Playing, the scopes measure what is shown, and say that this is the proxies.
    let note = |h: &Harness<'_, SpliceApp>| h.query_by_label_contains("Of the proxies").is_some();
    h.state_mut().show_tab(Tab::Scopes);
    monitor(&mut h);
    assert!(!note(&h), "paused they measure the original");
    h.state_mut().play_program(1.0);
    step_until(&mut h, "a played picture", |a| a.transport.shown > 0);
    if h.state().transport.rate != 0.0 {
        h.step();
        assert!(note(&h) || h.state().transport.rate == 0.0, "whose picture the scopes measure");
        shoot(&mut h, "proxies-scopes");
    }
    h.state_mut().stop_program();
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    h.state_mut().show_tab(Tab::Source);
    monitor(&mut h);

    // The monitors' sound is the original's: the swapped proxy is silent.
    let item = h.state().doc.project().media[0].clone();
    let heard = |file: &Path| {
        let provider = splice_audio::source::MediaProvider::new({
            let file = file.to_path_buf();
            move |_| Some(file.clone())
        });
        loudest(&provider, &item)
    };
    assert!(heard(&original) > 0.05 && heard(&proxy_file) < 0.001, "the files differ in sound");
    let monitors = h.state().proxies.view().sound(Default::default());
    assert!(loudest(&*monitors, &item) > 0.05, "the monitors play the proxy's sound");

    // An export, an exchange file and an analysis read the original.
    assert!(exported(&mut h, "with-proxies.mov").unwrap() == export, "a proxy reached the export");
    let json = splice_app::interchange::reference_json(h.state().doc.project(), None);
    assert_eq!(json["media"][0]["path"].as_str(), original.to_str());
    h.state_mut().select(vec![clip_id.clone()], splice_app::commands::SelectMode::Replace);
    h.state_mut().show_tab(Tab::Effects);
    for _ in 0..4 {
        h.step();
    }
    h.get_all_by_label_contains("Stabilization").next().expect("the group").click();
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label("Analyze").click();
    h.step();
    let state = |a: &mut SpliceApp| {
        let c = a.doc.project().clip(&clip_id).cloned().unwrap();
        a.stabilise_state(&c)
    };
    let started = std::time::Instant::now();
    while !matches!(state(h.state_mut()), StabiliseState::Done(_)) {
        assert!(!matches!(state(h.state_mut()), StabiliseState::Stale(_)), "the analysis is of another file");
        assert!(started.elapsed() < Duration::from_secs(300), "the analysis: {:?}", state(h.state_mut()));
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    let store = h.state().stabilize_store();
    let motion = std::fs::read_dir(&store).unwrap().flatten().map(|d| d.path().join("native-motion.json"));
    let motion = std::fs::read_to_string(motion.into_iter().find(|p| p.is_file()).unwrap()).unwrap();
    assert!(motion.contains("holiday.mp4") && !motion.contains(".mov"), "the analysis is of the original");
    // And the proxy on the monitor is steadied by it.
    monitor(&mut h);
    step_until(&mut h, "the stabilised picture", |a| {
        a.program.last == Drawn::Picture
            && !a.program.renderer.notices().iter().any(|n| n.to_string().to_lowercase().contains("stabili"))
    });
    assert!(apart(&monitor(&mut h), &whole) > 60.0, "still the proxy");
    h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();

    // The scopes read the original.
    h.state_mut().show_tab(Tab::Scopes);
    shows(&mut h, &whole, "the original for the scopes");
    h.state_mut().show_tab(Tab::Source);
    shows(&mut h, &swapped, "the proxy again");

    // A changed original: its proxy is not of it any more.
    clip(&original, "hue=h=90");
    let changed = SystemTime::now() + Duration::from_secs(5);
    std::fs::File::options().write(true).open(&original).unwrap().set_modified(changed).unwrap();
    // (Nobody tells the editor: it finds out.)
    let started = std::time::Instant::now();
    let now = loop {
        let now = monitor(&mut h);
        let (from_proxy, from_before) = (apart(&now, &swapped), apart(&now, &whole));
        if from_proxy > 20.0 && from_before > 5.0 {
            break now;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "not the changed original: {from_proxy}, {from_before}");
        std::thread::sleep(Duration::from_millis(50));
    };
    step_until(&mut h, "the source monitor", |a| {
        !a.source.made && a.source.file.as_deref() == Some(original.as_path())
    });
    h.state_mut().run(Command::Proxies(Do::Show(false))).unwrap();
    assert!(monitor(&mut h) == now, "with the switch either way");
}

#[test]
fn a_missing_original_plays_from_its_proxy_and_stops_an_export() {
    let _one = serial();
    let dir = common::scratch("proxies-missing");
    let original = clip(&dir.join("holiday.mp4"), "null");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    place(&mut app, &original);
    let id = app.doc.project().media[0].id.clone();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let whole = monitor(&mut h);
    h.state_mut().run(Command::Proxies(Do::Make(vec![id.clone()]))).unwrap();
    made(&mut h);

    let away = dir.join("elsewhere.mp4");
    std::fs::rename(&original, &away).unwrap();
    h.state_mut().forget_media(&original);
    shows(&mut h, &whole, "the proxy of the missing original");
    let m = h.state().doc.project().media[0].clone();
    let file = h.state().resolve_media(&m).unwrap();
    assert!(
        file.proxy && file.original().is_none() && proxy::is_ours(&file.path.file_name().unwrap().to_string_lossy())
    );
    step_until(&mut h, "the clip's label", |a| {
        a.plays_proxy(&a.doc.project().clips[0], &m, true, &mut Default::default())
    });
    shoot(&mut h, "proxies-original-missing");

    let why = exported(&mut h, "refused.mov").map(drop).expect_err("refused: its original is missing");
    assert!(why.contains("holiday.mp4") && why.contains("Relink"), "{why}");
    let json = splice_app::interchange::reference_json(h.state().doc.project(), None);
    assert_eq!(json["media"][0]["path"].as_str(), original.to_str(), "the original's own place");

    // Nor is a grade found by its proxy's colours.
    let clip = h.state().doc.project().clips[0].id.clone();
    let depth = h.state().doc.editor.undo_depth();
    h.state_mut().run(Command::AutoColour(clip)).unwrap();
    step_until(&mut h, "the search", |a| !a.colour.balance.busy());
    let said = h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    assert!(said.contains("cannot be measured") && h.state().doc.editor.undo_depth() == depth, "{said}");

    // A search for lost originals finds it, though its proxy plays.
    let found = dir.join("found");
    std::fs::create_dir(&found).unwrap();
    std::fs::rename(&away, found.join("holiday.mp4")).unwrap();
    h.state_mut().run(Command::RelinkFolder(found.clone())).unwrap();
    common::settle(h.state_mut());
    let m = h.state().doc.project().media[0].clone();
    assert_eq!(h.state().resolve_media(&m).unwrap().original(), Some(found.join("holiday.mp4").as_path()));
    exported(&mut h, "relinked.mov").unwrap();
}

#[test]
fn proxies_left_to_make_are_made_after_a_restart_and_half_a_file_is_never_used() {
    let _one = serial();
    let dir = common::scratch("proxies-restart");
    let original = clip(&dir.join("holiday.mp4"), "null");
    let second = clip(&dir.join("second.mp4"), "null");
    let mut app = common::app(&dir);
    place(&mut app, &original);
    app.run(Command::Import(vec![second.clone()])).unwrap();
    common::wait_probes(&mut app);
    let ids: Vec<_> = app.doc.project().media.iter().map(|m| m.id.clone()).collect();
    let folder = app.config_dir.join("proxies");
    std::fs::create_dir_all(&folder).unwrap();
    let mut h = harness(app, None, [1600.0, 960.0]);

    // Nothing is made while something plays.
    h.state_mut().play_program(1.0);
    h.step();
    h.state_mut().run(Command::Proxies(Do::Make(ids.clone()))).unwrap();
    for _ in 0..10 {
        h.step();
        assert!(h.state().transport.rate != 0.0, "still playing");
        assert!(h.state().proxies.jobs().iter().all(|j| j.state == State::Waiting && j.progress.0 == 0));
        std::thread::sleep(Duration::from_millis(10));
    }
    // Paused before playback stops: still nothing. Then the program closes.
    h.state_mut().run(Command::Proxies(Do::Pause(true))).unwrap();
    h.state_mut().stop_program();
    for _ in 0..10 {
        h.step();
        assert!(h.state().proxies.jobs().iter().all(|j| j.state == State::Waiting));
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(h);

    // What a run killed in the middle leaves: half a file, a long time ago and just now.
    let whole = folder.join(proxy::name(&original, 1).unwrap());
    let part = |pid: u32| folder.join(format!("{}.{pid}.{}", whole.file_name().unwrap().display(), proxy::PART));
    for (pid, age) in [(999_999_991u32, 3600u64), (999_999_992, 0)] {
        std::fs::write(part(pid), vec![7; 5000]).unwrap();
        let t = SystemTime::now() - Duration::from_secs(age);
        std::fs::File::options().write(true).open(part(pid)).unwrap().set_modified(t).unwrap();
    }
    std::fs::write(folder.join("notes.txt"), "mine").unwrap();
    // And an entry in the list no version of Splice wrote.
    let list = dir.join("config").join("proxies.json");
    let text = std::fs::read_to_string(&list).unwrap();
    assert!(text.contains("holiday.mp4") && text.contains("second.mp4"), "{text}");

    let mut app = common::app(&dir);
    app.run(Command::NewProject {
        name: "Another".into(),
        width: 640,
        height: 360,
        rate: FrameRate::whole(25).unwrap(),
    })
    .unwrap();
    app.run(Command::Import(vec![original.clone()])).unwrap();
    common::wait_probes(&mut app);
    let m = app.doc.project().media[0].clone();
    let mut h = harness(app, None, [1600.0, 960.0]);
    step_until(&mut h, "the list", |a| a.proxies.jobs().len() == 2);
    step_until(&mut h, "the old half file to go", |_| !part(999_999_991).exists());
    assert!(part(999_999_992).exists(), "another copy of the program may be writing it");
    assert_eq!(h.state().resolve_media(&m).unwrap().made, None, "half a proxy is none");
    assert!(h.state().proxies.jobs().iter().all(|j| j.state == State::Waiting), "still paused");
    h.state_mut().run(Command::Proxies(Do::Pause(false))).unwrap();
    made(&mut h);
    assert_eq!(h.state().resolve_media(&m).unwrap().made.as_deref(), Some(whole.as_path()));
    step_until(&mut h, "the list to be empty", |_| !list.exists());

    // Cleared from the window: the proxies, and nothing else.
    h.state_mut().open_proxies();
    step_until(&mut h, "the folder's size", |a| a.proxies.usage().is_some_and(|u| u.0 == 2));
    // (A window's first frame only measures it.)
    for _ in 0..3 {
        h.step();
    }
    shoot(&mut h, "proxies-window");
    h.get_by_label("Clear…").click();
    h.step();
    h.step();
    assert!(whole.exists(), "asked first");
    h.get_by_label("Delete the proxies").click();
    h.step();
    step_until(&mut h, "the proxies to go", |_| !whole.exists());
    assert!(folder.join("notes.txt").exists() && part(999_999_992).exists());
    assert_eq!(h.state().resolve_media(&m).unwrap().made, None);

    // A list that is not one: no harm, and the queue still works.
    drop(h);
    std::fs::write(&list, r#"{"paused":true,"jobs":[{"name":4}]}"#).unwrap();
    let mut app = common::app(&dir);
    place(&mut app, &original);
    let id = app.doc.project().media[0].id.clone();
    let mut h = harness(app, None, [1600.0, 960.0]);
    h.state_mut().run(Command::Proxies(Do::Make(vec![id]))).unwrap();
    made(&mut h);
}

#[test]
fn proxies_on_import_their_folder_and_what_has_none() {
    let _one = serial();
    let dir = common::scratch("proxies-import");
    let small = clip(&dir.join("small.mp4"), "null");
    let large = clip(&dir.join("large.mp4"), "scale=2048:1152");
    let still = dir.join("still.png");
    splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=2560x1440", "-frames:v", "1", still.to_str().unwrap()]);
    let app = common::app(&dir);
    let mut h = harness(app, None, [1600.0, 960.0]);

    // The folder and the size are chosen in the window.
    let elsewhere = dir.join("fast drive");
    std::fs::create_dir(&elsewhere).unwrap();
    h.state_mut().open_proxies();
    h.step();
    h.step();
    h.get_by_label("Quarter").click();
    h.step();
    h.get_by_label("Change…").click();
    browse_to(&mut h, &elsewhere);
    h.get_by_label("Use this folder").click();
    h.step();
    h.step();
    h.state_mut().run(Command::Proxies(Do::OnImport(OnImport::AboveHd))).unwrap();
    let kept = Prefs::load(&h.state().config_dir);
    assert_eq!(
        (kept.proxy_folder.as_deref(), kept.proxy_halvings, kept.proxies_on_import),
        (Some(elsewhere.as_path()), 2, OnImport::AboveHd)
    );

    h.state_mut().run(Command::Import(vec![small.clone(), large.clone(), still.clone()])).unwrap();
    common::wait_probes(h.state_mut());
    h.step();
    let names: Vec<String> = h.state().proxies.jobs().into_iter().map(|j| j.name).collect();
    assert_eq!(names, ["large.mp4"], "only the large video");
    made(&mut h);
    let found = elsewhere.join(proxy::name(&large, 2).unwrap());
    assert!(found.is_file());
    let of = |h: &Harness<'_, SpliceApp>, p: &Path| {
        let id = common::media_id(h.state(), p);
        h.state().resolve_media(h.state().doc.project().media_by_id(&id).unwrap()).unwrap().made
    };
    assert_eq!(of(&h, &large).as_deref(), Some(found.as_path()));

    // One that cannot be made says why, and can be tried again; the rest of the list goes on.
    let still_id = common::media_id(h.state(), &still);
    h.state_mut().run(Command::Proxies(Do::Make(vec![still_id]))).unwrap();
    assert!(h.state().status.as_ref().unwrap().text.contains("1 item has none"), "{:?}", h.state().status);
    let ids = vec![common::media_id(h.state(), &small), common::media_id(h.state(), &large)];
    std::fs::rename(&small, dir.join("gone.mp4")).unwrap();
    h.state_mut().run(Command::Proxies(Do::Size(1))).unwrap();
    h.state_mut().run(Command::Proxies(Do::Make(ids))).unwrap();
    let ended = |a: &SpliceApp| a.proxies.jobs().iter().all(|j| !matches!(j.state, State::Waiting | State::Working));
    step_until(&mut h, "both to end", ended);
    let jobs = h.state().proxies.jobs();
    assert!(matches!(&jobs[0].state, State::Failed(why) if why.contains("missing")), "{:?}", jobs[0]);
    assert_eq!((jobs[1].name.as_str(), &jobs[1].state), ("large.mp4", &State::Done));
    assert!(!found.exists(), "the quarter-size one is replaced by the half-size one");
    assert_eq!(of(&h, &large), Some(elsewhere.join(proxy::name(&large, 1).unwrap())));
    std::fs::rename(dir.join("gone.mp4"), &small).unwrap();
    h.step();
    h.get_by_label("Try again").click();
    h.step();
    h.step();
    step_until(&mut h, "the second try", ended);
    assert!(of(&h, &small).is_some());

    // A folder that is not there means no proxies, and nothing worse.
    std::fs::rename(&elsewhere, dir.join("unplugged")).unwrap();
    assert_eq!(of(&h, &large), None);
    std::fs::rename(dir.join("unplugged"), &elsewhere).unwrap();
    // Footage folders do not import the proxies in them.
    assert_eq!(splice_app::probe::media_in_folder(&dir).len(), 3);
}

/// Whether a file or folder is for its owner alone. (The tests that ask set the usual umask, or
/// every file would be.)
fn private(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    path.exists()
}

#[test]
fn no_proxies_are_made_while_an_export_runs() {
    let _one = serial();
    let dir = common::scratch("proxies-export");
    let original = clip(&dir.join("holiday.mp4"), "null");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    place(&mut app, &original);
    let id = app.doc.project().media[0].id.clone();
    app.run(Command::OpenSource(id.clone())).unwrap();
    for _ in 0..7 {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    h.step();
    let mut s = ExportSettings::new("out.mov", &dir);
    s.path = dir.join("out.mov");
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(&mut h, "the export to start", |a| a.export.is_some());
    h.step();
    h.state_mut().run(Command::Proxies(Do::Make(vec![id]))).unwrap();
    let mut looked = 0;
    while h.state().export.is_some() {
        let jobs = h.state().proxies.jobs();
        assert!(jobs.len() == 1 && jobs[0].state == State::Waiting, "{jobs:?}");
        looked += 1;
        std::thread::sleep(Duration::from_millis(5));
        h.step();
    }
    assert!(looked > 3, "the export was over before anything could be seen: {looked}");
    made(&mut h);
}

#[test]
fn copies_of_splice_take_turns_at_making_proxies() {
    let _one = serial();
    splice_testmedia::usual_umask();
    let dir = common::scratch("proxies-turns");
    std::fs::write(dir.join("notes.txt"), "mine").unwrap();
    assert!(!private(&dir.join("notes.txt")) || cfg!(windows), "others can read what is not made private");
    let (a, b) = (clip(&dir.join("a.mp4"), "null"), clip(&dir.join("b.mp4"), "null"));
    let config = dir.join("config");
    let open = |files: &[&PathBuf]| {
        let mut app = common::app(&dir);
        place(&mut app, files[0]);
        app.run(Command::Import(files[1..].iter().map(|f| f.to_path_buf()).collect())).unwrap();
        common::wait_probes(&mut app);
        let ids = files.iter().map(|f| common::media_id(&app, f)).collect::<Vec<_>>();
        (harness(app, None, [1600.0, 960.0]), ids)
    };
    let (mut first, ids) = open(&[&a]);
    first.state_mut().run(Command::Proxies(Do::Pause(true))).unwrap();
    first.state_mut().run(Command::Proxies(Do::Make(ids))).unwrap();
    let list = config.join("proxies.json");
    let holds = |f: &Path, name: &str| std::fs::read_to_string(f).is_ok_and(|t| t.contains(name));
    step_until(&mut first, "the first one's list", |_| holds(&list, "a.mp4"));
    assert!(private(&list));

    // A second one, asked for the same proxy and another: it waits, and says why.
    let (mut second, ids) = open(&[&b, &a]);
    second.state_mut().run(Command::Proxies(Do::Make(ids))).unwrap();
    second.state_mut().open_proxies();
    let own = config.join(format!("proxies-{}.json", splice_app::document::session_id()));
    step_until(&mut second, "the second one's list", |_| holds(&own, "b.mp4"));
    assert!(private(&own));
    for _ in 0..200 {
        second.step();
        if second.query_by_label("Waiting for another Splice to make its proxies").is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(second.query_by_label("Waiting for another Splice to make its proxies").is_some());
    assert!(second.state().proxies.jobs().iter().all(|j| j.state == State::Waiting));
    assert!(holds(&list, "a.mp4") && !holds(&list, "b.mp4"), "the first one's list is its own");

    // The first ends its work: then it is the second one's turn, and what is made is not made again.
    first.state_mut().run(Command::Proxies(Do::Pause(false))).unwrap();
    made(&mut first);
    let folder = config.join("proxies");
    let proxy_a = folder.join(proxy::name(&a, 1).unwrap());
    let when = std::fs::metadata(&proxy_a).unwrap().modified().unwrap();
    assert!(private(&folder) && private(&proxy_a));
    made(&mut second);
    assert_eq!(std::fs::metadata(&proxy_a).unwrap().modified().unwrap(), when, "made twice");
    assert!(folder.join(proxy::name(&b, 1).unwrap()).is_file());
    step_until(&mut second, "the lists to go", |_| !list.exists() && !own.exists());

    // One that closes while it waits leaves its list to the next.
    clip(&a, "hue=h=90");
    clip(&b, "hue=h=90");
    let id = |h: &Harness<'_, SpliceApp>, f: &Path| common::media_id(h.state(), f);
    first.state_mut().run(Command::Proxies(Do::Pause(true))).unwrap();
    let ids = vec![id(&first, &a)];
    first.state_mut().run(Command::Proxies(Do::Make(ids))).unwrap();
    step_until(&mut first, "the first one's turn", |_| holds(&list, "a.mp4"));
    let ids = vec![id(&second, &b)];
    second.state_mut().run(Command::Proxies(Do::Make(ids))).unwrap();
    step_until(&mut second, "the second one's list", |_| holds(&own, "b.mp4"));
    drop(second);
    drop(first);
    let mut third = harness(common::app(&dir), None, [1600.0, 960.0]);
    step_until(&mut third, "both lists", |a| a.proxies.jobs().len() == 2);
    third.state_mut().run(Command::Proxies(Do::Pause(false))).unwrap();
    made(&mut third);
}

/// Why a proxy was not made can be read to the end in the window.
#[test]
fn the_reason_a_proxy_was_not_made_is_shown_in_full() {
    let _one = serial();
    let dir = common::scratch("proxies-reason");
    let original = clip(&dir.join("holiday.mp4"), "null");
    let mut app = common::app(&dir);
    place(&mut app, &original);
    let id = app.doc.project().media[0].id.clone();
    // A folder that cannot be: below a file, and with a long name.
    let folder = original.join("a drive that is not here any more").join("footage of a long summer").join("proxies");
    app.run(Command::Proxies(Do::Folder(Some(folder.clone())))).unwrap();
    app.run(Command::Proxies(Do::Make(vec![id]))).unwrap();
    app.open_proxies();
    let mut h = harness(app, None, [1600.0, 960.0]);
    step_until(&mut h, "it to fail", |a| matches!(a.proxies.jobs()[0].state, State::Failed(_)));
    for _ in 0..4 {
        h.step();
    }
    shoot(&mut h, "proxies-reason");
    let State::Failed(why) = h.state().proxies.jobs()[0].state.clone() else { panic!() };
    assert!(why.contains("proxies") && why.len() > 100, "{why}");
    // Its lines, from the top; those of other panels are not of it.
    let row = h.get_by_label("Not made:").rect().center().y;
    let squeezed = |s: &str| s.split_whitespace().collect::<String>();
    let mut lines: Vec<(f32, String)> = h
        .query_all_by_label_contains("")
        .filter_map(|n| Some((n.rect().top(), squeezed(&n.accesskit_node().value().or(n.accesskit_node().label())?))))
        .filter(|(y, l)| *y > row && l.len() > 4 && l != "holiday.mp4" && squeezed(&why).contains(l))
        .collect();
    lines.sort_by(|a, b| a.0.total_cmp(&b.0));
    lines.dedup();
    assert!(lines.len() > 1, "{lines:?}");
    assert_eq!(lines.iter().map(|l| l.1.as_str()).collect::<String>(), squeezed(&why));
}

/// Angles are never put in step by the sound of a stand-in.
#[test]
fn a_missing_original_is_not_synced_by_its_proxy() {
    let _one = serial();
    let dir = common::scratch("proxies-multicam");
    let (a, b) = (clip(&dir.join("a.mp4"), "null"), clip(&dir.join("b.mp4"), "null"));
    let mut app = common::app(&dir);
    place(&mut app, &a);
    app.run(Command::Import(vec![b.clone()])).unwrap();
    common::wait_probes(&mut app);
    let media: Vec<_> = app.doc.project().media.iter().map(|m| m.id.clone()).collect();
    // As a project of the reference application has it: `src` is a proxy, the original elsewhere.
    let mut p = app.doc.project().to_project();
    let item = std::sync::Arc::make_mut(&mut p.media[1]);
    item.original_src = Some(dir.join("gone.mp4").to_string_lossy().into_owned());
    item.src = item.path.take().expect("imported");
    let file = dir.join("film.splice");
    let p = splice_model::ValidProject::check(p).unwrap();
    std::fs::write(&file, splice_model::migrate::save_native(&p)).unwrap();
    app.run(Command::Open(file)).unwrap();
    common::settle(&mut app);
    let m = app.doc.project().media[1].clone();
    assert!(app.resolve_media(&m).unwrap().proxy, "it plays from the stand-in");
    let why = app.run(Command::CreateMulticam {
        media,
        sync: splice_app::multicam::SyncBy::Sound,
        audio: splice_model::schema::AudioMode::Follow,
        name: None,
    });
    assert!(why.as_ref().is_err_and(|w| w.contains("b.mp4") && w.contains("offline")), "{why:?}");
}
