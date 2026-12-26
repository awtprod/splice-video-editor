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
            "a_clip_recovers_when_its_file_is_good: test\na_clip_inside_an_open_nest_recovers_around_it_too: test\na_clip_being_opened_goes_with_its_project: test"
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
    println!("a_clip_inside_an_open_nest_recovers_around_it_too");
    a_clip_inside_an_open_nest_recovers_around_it_too(&dir);
    println!("a_clip_being_opened_goes_with_its_project");
    a_clip_being_opened_goes_with_its_project(&dir);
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
    // What an item says already stays, whatever the file says when it is read again.
    ClipFile { frames: 24, rate: 12.0, ..good }.write(&file);
    let had = item(h.state());
    h.state_mut().prober.probe(file, Some(id.clone()));
    common::wait_probes(h.state_mut());
    assert!(item(h.state()) == had);
}

/// Good again while the sequence with the clip is stepped into: the sequences around it learn its
/// length as well, and stepping out is no edit.
fn a_clip_inside_an_open_nest_recovers_around_it_too(dir: &Path) {
    let Some((app, rs)) = common::gui::gpu_app(&dir.join("app3")) else { return };
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    let file = dir.join("B001.braw");
    ClipFile { open: "fail", ..ClipFile::default() }.write(&file);
    run(&mut h, Command::Import(vec![file.clone()]));
    common::wait_probes(h.state_mut());
    let id = common::media_id(h.state(), &file);
    h.state_mut().open_source(&id, None).unwrap();
    run(&mut h, Command::Place(PlaceMode::Append));
    run(&mut h, Command::Action(Action::SelectAll));
    run(&mut h, Command::Nest("Inner".into()));
    let nest = h.state().doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    run(&mut h, Command::EnterNest(nest.clone()));
    assert_eq!(h.state().doc.nests.len(), 1);
    ClipFile::default().write(&file);
    let rate = |p: &splice_model::schema::Project| p.media.iter().find(|m| m.id == id).map(|m| m.fps);
    step_until(&mut h, "its rate comes", |a| rate(a.doc.project()) == Some(Some(24.0)));
    let around = h.state().doc.nests[0].parent.project().clone();
    assert_eq!(rate(&around), Some(Some(24.0)), "the item in the bins");
    let inner = around.media_by_id(&nest).and_then(|m| m.nested_project.clone()).unwrap();
    assert_eq!(rate(&inner), Some(Some(24.0)), "the item in the nest");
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
