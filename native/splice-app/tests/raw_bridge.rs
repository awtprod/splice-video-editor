//! Blackmagic RAW clips in the application, read by a library that stands in for Blackmagic's: this
//! test program is the bridge, too, when it is started as one (which is why it runs its test itself).

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::gui::{harness, shoot, step_until};
use egui_kittest::Harness;
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::keymap::Action;
use splice_app::notices;
use splice_braw_standin::{ClipFile, Release, install};
use splice_model::edit::ops::PlaceMode;
use splice_model::{FrameRate, Time};
use splice_raw::bridge::pool;

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [first, library, more @ ..] = &args[..]
        && first == "--library"
    {
        return splice_braw::serve::serve(Path::new(library), !more.is_empty());
    }
    if args.iter().any(|a| a == "--list") {
        println!(
            "a_clip_recovers_when_its_file_is_good: test\na_clip_being_opened_goes_with_its_project: test\na_clip_that_comes_back_gets_its_thumbnail_and_its_proxy: test"
        );
        return std::process::ExitCode::SUCCESS;
    }
    let dir = common::scratch("raw-bridge");
    // SAFETY: nothing else runs yet.
    unsafe {
        std::env::set_var("SPLICE_DATA_DIR", dir.join("data"));
        std::env::set_var("SPLICE_BRAW_BRIDGE", program(&dir));
        std::env::set_var("SPLICE_BRAW_SDK", install(&dir.join("library"), Release::Six));
        std::env::remove_var("SPLICE_RAW_DECODERS");
    }
    std::fs::create_dir_all(dir.join("data")).unwrap();
    println!("a_clip_recovers_when_its_file_is_good");
    a_clip_recovers_when_its_file_is_good(&dir);
    println!("a_clip_being_opened_goes_with_its_project");
    a_clip_being_opened_goes_with_its_project(&dir);
    println!("a_clip_that_comes_back_gets_its_thumbnail_and_its_proxy");
    a_clip_that_comes_back_gets_its_thumbnail_and_its_proxy(&dir);
    pool().end_all();
    let _ = std::fs::remove_dir_all(&dir);
    println!("test result: ok. 3 passed");
    std::process::ExitCode::SUCCESS
}

/// What starts this program as the bridge. (On Linux a bridge finds its libraries in Blackmagic's
/// folder only, and this one needs FFmpeg's as well.)
fn program(dir: &Path) -> std::path::PathBuf {
    let own = std::env::current_exe().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let script = dir.join("bridge");
        let more = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
        let text =
            format!("#!/bin/sh\nLD_LIBRARY_PATH=\"$LD_LIBRARY_PATH:{more}\" exec \"{}\" \"$@\"\n", own.display());
        std::fs::write(&script, text).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        own
    }
}

fn run(h: &mut Harness<'_, SpliceApp>, c: Command) {
    h.state_mut().run(c).unwrap();
    h.step();
}

/// What the monitors say of a clip without a picture: Source, Program.
fn said(a: &SpliceApp) -> [bool; 2] {
    let source = a.source.engine.as_ref().is_some_and(|e| e.no_picture.is_some());
    [source, notices::no_picture(a.program.renderer.notices()).is_some()]
}

/// The lightest pixel a monitor shows (the words over it aside, which are not white).
fn lightest(h: &mut Harness<'_, SpliceApp>, rect: impl Fn(&SpliceApp) -> egui::Rect) -> u8 {
    let r = rect(h.state()).shrink(4.0);
    let img = h.render().unwrap();
    let across = (r.min.x as u32..r.max.x as u32).step_by(3);
    let all = across.flat_map(|x| (r.min.y as u32..r.max.y as u32).step_by(3).map(move |y| (x, y)));
    all.map(|(x, y)| *img.get_pixel(x, y).0[..3].iter().min().unwrap()).max().unwrap()
}

/// Imported while it was still being copied, and on the timeline already: once its file is good, the
/// item has its length and rate, both monitors its picture and no words, without anybody doing
/// anything.
fn a_clip_recovers_when_its_file_is_good(dir: &Path) {
    let Some((app, rs)) = common::gui::gpu_app(&dir.join("app")) else { return };
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    let file = dir.join("A001.braw");
    let good = ClipFile { iso: 60000, ..ClipFile::default() };
    good.write(&file);
    let whole = std::fs::read(&file).unwrap();
    std::fs::write(&file, &whole[..whole.len() / 2]).unwrap();
    run(&mut h, Command::Import(vec![file.clone()]));
    common::wait_probes(h.state_mut());
    let id = common::media_id(h.state(), &file);
    let item = |a: &SpliceApp| a.doc.project().media_by_id(&id).cloned().unwrap();
    assert_eq!((item(h.state()).fps, item(h.state()).duration), (None, Time::ZERO));
    h.state_mut().open_source(&id, None).unwrap();
    run(&mut h, Command::Place(PlaceMode::Append));
    run(&mut h, Command::Seek(Time::ZERO));
    step_until(&mut h, "both monitors say why", |a| said(a) == [true, true]);
    for _ in 0..4 {
        h.step();
    }
    shoot(&mut h, "raw-unreadable");
    // Left as it is, it is not read again and again.
    let t = Instant::now();
    step_until(&mut h, "the first looks", |_| t.elapsed() > Duration::from_secs(5));
    let before = pool().started();
    step_until(&mut h, "three more", |_| t.elapsed() > Duration::from_secs(12));
    assert_eq!(pool().started(), before);

    let steps = h.state().doc.editor.undo_depth();
    std::fs::write(&file, &whole).unwrap();
    step_until(&mut h, "its length and its picture come", |a| {
        item(a).fps.is_some() && said(a) == [false, false] && a.program.last == splice_app::program::Drawn::Picture
    });
    assert_eq!((item(h.state()).fps, item(h.state()).duration), (Some(24.0), Time::from_secs(2)));
    assert_eq!(item(h.state()).extra.get("width").and_then(|v| v.as_u64()), Some(640));
    assert_eq!((h.state().source.duration, h.state().source.status.as_str()), (Time::from_secs(2), ""));
    assert_eq!(h.state().doc.project().media.len(), 1);
    // Both say so in light: frame 47 has its number in white.
    let at = FrameRate::whole(24).unwrap().frames(47);
    h.state_mut().source.seek(at);
    run(&mut h, Command::Seek(at));
    step_until(&mut h, "frame 47", |a| {
        a.source.shown == Some(47) && a.program.last == splice_app::program::Drawn::Picture
    });
    for _ in 0..4 {
        h.step();
    }
    assert!(lightest(&mut h, |a| a.source_rect.unwrap()) > 200, "the Source monitor shows it");
    assert!(lightest(&mut h, |a| a.program_rect.unwrap()) > 200, "the Program monitor shows it");
    shoot(&mut h, "raw-recovered");
    // It was no edit: nothing more to undo, and the states before have it, too.
    assert_eq!(h.state().doc.editor.undo_depth(), steps);
    run(&mut h, Command::Action(Action::Undo));
    assert_eq!((h.state().doc.project().clips.len(), item(h.state()).fps), (0, Some(24.0)));
    run(&mut h, Command::Action(Action::Redo));
    assert_eq!((h.state().doc.project().clips.len(), item(h.state()).fps), (1, Some(24.0)));

    // A monitor that stands still on a clip that was good, was not, and is again.
    std::fs::write(&file, &whole[..whole.len() / 2]).unwrap();
    run(&mut h, Command::Seek(FrameRate::whole(24).unwrap().frames(5)));
    step_until(&mut h, "it is gone", |a| said(a)[1]);
    std::fs::write(&file, &whole).unwrap();
    step_until(&mut h, "it is back", |a| said(a) == [false, false]);
}

/// A clip whose opening hangs: a new project ends its process at once, and nothing starts it again.
fn a_clip_being_opened_goes_with_its_project(dir: &Path) {
    let Some((app, rs)) = common::gui::gpu_app(&dir.join("app2")) else { return };
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    let file = dir.join("hangs.braw");
    ClipFile::default().write(&file);
    run(&mut h, Command::Import(vec![file.clone()]));
    common::wait_probes(h.state_mut());
    let id = common::media_id(h.state(), &file);
    run(&mut h, Command::Place(PlaceMode::Append));
    ClipFile { open: "hang", ..ClipFile::default() }.write(&file);
    let before = pool().started();
    // The monitors open it, and so does reading it again.
    h.state_mut().open_source(&id, None).unwrap();
    h.state_mut().prober.probe(file.clone(), Some(id));
    run(&mut h, Command::Seek(FrameRate::whole(24).unwrap().frames(7)));
    step_until(&mut h, "it is being opened", |_| pool().started() > before && !pool().running().is_empty());
    let t = Instant::now();
    step_until(&mut h, "a moment", |_| t.elapsed() > Duration::from_millis(400));
    let started = pool().started();
    let rate = FrameRate::whole(24).unwrap();
    run(&mut h, Command::NewProject { name: "Next".into(), width: 1920, height: 1080, rate });
    assert_eq!(pool().running(), []);
    let t = Instant::now();
    step_until(&mut h, "the new project is free", |a| {
        a.prober.pending() == 0 && a.program.last != splice_app::program::Drawn::Waiting
    });
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    let t = Instant::now();
    step_until(&mut h, "two seconds", |_| t.elapsed() > Duration::from_secs(2));
    assert_eq!((pool().running(), pool().started()), (vec![], started));
}

/// (Windows keeps a library's file for a moment after the process that used it has ended.)
fn moved(from: &Path, to: &Path) {
    let t = Instant::now();
    while let Err(e) = std::fs::rename(from, to) {
        assert!(t.elapsed() < Duration::from_secs(20), "{e}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What a clip gets when it is imported, one gets that could not be read then: once it can. Its proxy
/// is what the monitor shows when the library is gone.
fn a_clip_that_comes_back_gets_its_thumbnail_and_its_proxy(dir: &Path) {
    use splice_app::proxies::{Do, State};
    let Some((mut app, rs)) = common::gui::gpu_app(&dir.join("app3")) else { return };
    app.prefs.proxies_on_import = splice_app::proxies::OnImport::AboveHd;
    app.prefs.bin_thumbnails = true;
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    let file = dir.join("C001.braw");
    ClipFile { width: 2048, height: 1152, iso: 60000, ..ClipFile::default() }.write(&file);
    let whole = std::fs::read(&file).unwrap();
    std::fs::write(&file, &whole[..whole.len() / 2]).unwrap();
    run(&mut h, Command::Import(vec![file.clone()]));
    common::wait_probes(h.state_mut());
    let id = common::media_id(h.state(), &file);
    run(&mut h, Command::Place(PlaceMode::Append));
    let t = Instant::now();
    step_until(&mut h, "a moment", |a| t.elapsed() > Duration::from_secs(1) && a.strips.pending() == 0);
    assert!(h.state().proxies.jobs().is_empty() && !h.state().thumbs.contains_key(&id));

    std::fs::write(&file, &whole).unwrap();
    step_until(&mut h, "its thumbnail and its proxy", |a| {
        a.thumbs.contains_key(&id) && a.proxies.jobs().iter().any(|j| j.state == State::Done)
    });
    assert_eq!(h.state().proxies.jobs().len(), 1);
    step_until(&mut h, "nothing is left to do", |a| a.strips.pending() == 0 && a.prober.pending() == 0);
    shoot(&mut h, "raw-came-back");

    // The library is taken away: with proxies off, too, there is a picture, and no words.
    let at = FrameRate::whole(24).unwrap().frames(47);
    run(&mut h, Command::Proxies(Do::Show(false)));
    run(&mut h, Command::Seek(at));
    step_until(&mut h, "the original", |a| a.program.last == splice_app::program::Drawn::Picture);
    let library = std::env::var_os("SPLICE_BRAW_SDK").map(std::path::PathBuf::from).unwrap();
    let folder = if library.is_file() { library.parent().unwrap().to_path_buf() } else { library };
    let away = folder.with_file_name("away");
    pool().end_all();
    moved(&folder, &away);
    h.state_mut().forget_media(&file);
    run(&mut h, Command::Seek(FrameRate::whole(24).unwrap().frames(46)));
    run(&mut h, Command::Seek(at));
    step_until(&mut h, "the proxy", |a| {
        a.program.last == splice_app::program::Drawn::Picture && a.program.renderer.notices().is_empty()
    });
    (0..4).for_each(|_| h.step());
    assert!(lightest(&mut h, |a| a.program_rect.unwrap()) > 200, "frame 47 has its number in white");
    assert_eq!(pool().running(), []);

    // One imported without the library gets its thumbnail when that is there, though its file is the same
    // (and no proxy is made and no clip is selected that would bring it along).
    run(&mut h, Command::Select(Vec::new(), splice_app::commands::SelectMode::Replace));
    h.state_mut().prefs.proxies_on_import = splice_app::proxies::OnImport::Never;
    let next = dir.join("D001.braw");
    ClipFile { width: 2048, height: 1152, ..ClipFile::default() }.write(&next);
    run(&mut h, Command::Import(vec![next.clone()]));
    common::wait_probes(h.state_mut());
    let id = common::media_id(h.state(), &next);
    let t = Instant::now();
    step_until(&mut h, "a moment", |a| t.elapsed() > Duration::from_secs(1) && a.strips.pending() == 0);
    assert!(!h.state().thumbs.contains_key(&id));
    moved(&away, &folder);
    step_until(&mut h, "its thumbnail", |a| a.thumbs.contains_key(&id));
    assert_eq!(h.state().proxies.jobs().len(), 1);
    // A project opened without the library: the pictures kept from before; without those none, until the
    // library is there.
    let project = dir.join("app3/saved.splice");
    run(&mut h, Command::SaveAs(project.clone()));
    common::settle(h.state_mut());
    let reopened = |h: &mut Harness<'_, SpliceApp>| {
        moved(&folder, &away);
        run(h, Command::Open(project.clone()));
        common::settle(h.state_mut());
        assert!(!h.state().thumbs.contains_key(&id));
        let t = Instant::now();
        step_until(h, "a moment", |a| t.elapsed() > Duration::from_secs(1) && a.strips.pending() == 0);
    };
    reopened(&mut h);
    assert!(h.state().thumbs.contains_key(&id), "kept");
    moved(&away, &folder);
    let rate = FrameRate::whole(24).unwrap();
    run(&mut h, Command::NewProject { name: "N".into(), width: 1920, height: 1080, rate });
    std::fs::remove_dir_all(dir.join("app3/config/raw-thumbnails")).unwrap();
    h.state_mut().forget_media(&next);
    reopened(&mut h);
    assert!(!h.state().thumbs.contains_key(&id));
    moved(&away, &folder);
    step_until(&mut h, "its thumbnail once more", |a| a.thumbs.contains_key(&id));
    h.state_mut().prefs.proxies_on_import = splice_app::proxies::OnImport::AboveHd;

    // One the library hangs at is given up when it is cancelled, and the next is made.
    let (hangs, last) = (dir.join("E001.braw"), dir.join("F001.braw"));
    let slow = (5, splice_braw_standin::Fault::Hang);
    ClipFile { faults: vec![slow], width: 2048, height: 1152, ..ClipFile::default() }.write(&hangs);
    ClipFile { width: 2048, height: 1152, frames: 6, ..ClipFile::default() }.write(&last);
    run(&mut h, Command::Import(vec![hangs]));
    common::wait_probes(h.state_mut());
    let job = |a: &SpliceApp, name: &str| a.proxies.jobs().into_iter().find(|j| j.name == name);
    step_until(&mut h, "it hangs", |a| job(a, "E001.braw").is_some_and(|j| j.state == State::Working));
    let (mut at, mut t) = (0, Instant::now());
    step_until(&mut h, "it gets no further", |a| {
        let now = job(a, "E001.braw").map_or(0, |j| j.progress.0);
        if std::mem::replace(&mut at, now) != now {
            t = Instant::now();
        }
        now > 0 && t.elapsed() > Duration::from_millis(1500)
    });
    let id = job(h.state(), "E001.braw").filter(|j| j.state == State::Working).expect("at work").id;
    run(&mut h, Command::Import(vec![last]));
    common::wait_probes(h.state_mut());
    run(&mut h, Command::Proxies(Do::Cancel(id)));
    let t = Instant::now();
    step_until(&mut h, "the last one", |a| job(a, "F001.braw").is_some_and(|j| j.state == State::Done));
    assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
}
