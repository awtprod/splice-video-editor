//! A shared project when it ends, or the line to it does: nobody's work is lost by it, nothing
//! comes back that was taken away, and nobody acts on what is not so any more.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::pipe::Client;
use common::room::{
    Minimised, agent, agent_by_wire, broken_timeline, count, get_stuck, joined, joined_by_wire, lost, meanwhile,
    open_what_can_get_stuck, parts, root, said, same, sharing, split, together, unheard, until,
};
use common::stand::{Form, Says, Stand, call, clips, talk_to, told, with_clips};
use serde_json::{Value, json};
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::dialogs::{Dialog, Then};
use splice_app::document::{Document, find_recoveries, relative_to};
use splice_app::keymap::Action;
use splice_app::together::{Do, find};
use splice_model::edit::project_ops::ClipLook;
use splice_model::{ClipId, Time, ValidProject};
use splice_together::session::share;
use splice_together::words::{Ask, HOST, Tell};

fn clips_on_v1(p: &ValidProject) -> usize {
    p.clips.iter().filter(|c| c.track.to_string() == "V1").count()
}

fn asked_to_save(app: &SpliceApp) -> Option<Then> {
    match &app.dialog {
        Some(Dialog::Unsaved(then)) => Some(then.clone()),
        _ => None,
    }
}

#[test]
fn what_others_did_last_is_kept_however_the_sharing_ends() {
    let dir = common::scratch("together-last");
    let (film, other) = (dir.join("film.splice"), dir.join("other.splice"));
    Document::new("Other", 1920, 1080, splice_model::FrameRate::new(25, 1).unwrap()).save(Some(&other)).expect("saved");
    let mut host = with_clips(&dir);
    let cuts = |a: &SpliceApp| clips(a, "V1").len();
    let first = cuts(&host);
    host.run(Command::SaveAs(film.clone())).expect("saved");
    common::settle(&mut host);

    // It is shared no more.
    together(&mut host, Do::Share);
    let mut guest = joined(&dir, &mut host);
    unheard(&mut guest, |g| split(g, 0.5));
    assert_eq!((cuts(&host), cuts(&guest)), (first, first + 1), "the host has not looked yet");
    together(&mut host, Do::Leave);
    assert_eq!(cuts(&host), first + 1);
    assert!(host.doc.dirty() && host.together.at.is_none());
    until(&mut [&mut host, &mut guest], "being told", |a| a[1].together.at.is_none());
    host.run(Command::Save).expect("saved");
    common::settle(&mut host);

    // Splice is closed, with everything saved until then: it asks about what has come in.
    together(&mut host, Do::Share);
    let mut guest = joined(&dir, &mut host);
    unheard(&mut guest, |g| split(g, 1.0));
    assert!(!host.doc.dirty());
    host.request_quit();
    assert_eq!(asked_to_save(&host), Some(Then::Quit));
    assert_eq!(cuts(&host), first + 2);

    // It is not closed after all, so that they go on.
    host.dialog = None;
    split(&mut guest, 1.25);
    until(&mut [&mut host, &mut guest], "their work", |a| cuts(a[0]) == first + 3);

    // Saved, and another project opened: what came in until then is in the file, and what comes
    // while it is written does not count.
    unheard(&mut guest, |g| split(g, 1.5));
    host.leave_for(Then::Open(other.clone()));
    assert_eq!(asked_to_save(&host), Some(Then::Open(other.clone())));
    host.dialog = None;
    unheard(&mut guest, |g| split(g, 0.25));
    host.start_save(None, Some(Then::Open(other.clone()))).expect("being saved");
    split(&mut guest, 1.75);
    until(&mut [&mut host, &mut guest], "the other project", |a| a[0].doc.path.as_ref() == Some(&other));
    until(&mut [&mut host, &mut guest], "being told", |a| a[1].together.at.is_none());
    // (That one never counted, and they know: it is only in what they have now.)
    let on_disk = Document::open(&film).expect("it opens");
    assert_eq!(clips_on_v1(on_disk.project()), first + 5);
    assert_eq!(cuts(&guest), first + 6);

    // Closed by something that asks nothing: it is offered at the next start.
    host.run(Command::Open(film.clone())).expect("opened");
    together(&mut host, Do::Share);
    let mut guest = joined(&dir, &mut host);
    unheard(&mut guest, |g| split(g, 0.75));
    // (Also where the user has said not to save what was there until then.)
    host.discard_on_exit = true;
    assert!(!host.doc.dirty());
    host.on_exit();
    let kept = find_recoveries(&dir.join("config/autosave"));
    let kept = if kept.is_empty() { find_recoveries(&host.config_dir.join("autosave")) } else { kept };
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(Document::recover(&kept[0]).expect("it opens").project().to_project(), root(&guest).to_project());
}

/// Another project that cannot be opened, a question that is not answered, a file that cannot be
/// written: the project stays, and so does everybody in it.
#[test]
fn a_project_that_stays_after_all_goes_on_being_shared() {
    let dir = common::scratch("together-stays");
    let mut host = with_clips(&dir);
    let film = dir.join("films/film.splice");
    std::fs::create_dir_all(film.parent().unwrap()).unwrap();
    host.run(Command::SaveAs(film.clone())).expect("saved");
    common::settle(&mut host);
    together(&mut host, Do::Share);
    let mut guest = joined(&dir, &mut host);
    let broken = dir.join("broken.splice");
    std::fs::write(&broken, "{").unwrap();
    let goes_on = |host: &mut SpliceApp, guest: &mut SpliceApp, what: &str, at: f64| {
        split(guest, at);
        let all = clips(guest, "V1").len();
        until(&mut [host, guest], what, |a| clips(a[0], "V1").len() == all && count(a[0]) == count(a[1]));
        let here = host.together.at.as_ref().map(|at| at.members.len());
        assert_eq!((here, host.doc.path.as_ref()), (Some(2), Some(&film)), "{what}");
        host.run(Command::Save).expect("saved");
        until(&mut [host, guest], "it", |a| a[0].writer.pending == 0);
    };
    for (n, path) in [dir.join("nowhere.splice"), broken].into_iter().enumerate() {
        host.request_open(Some(path));
        // (Meanwhile: the word that it counts comes when it does.)
        split(&mut guest, 0.25 + 0.25 * n as f64);
        until(&mut [&mut host, &mut guest], "being said", |a| said(a[0]).contains("Could not open the project"));
        goes_on(&mut host, &mut guest, "work after a project that does not open", 0.75 + 0.25 * n as f64);
    }
    assert_eq!(count(&host), 4);
    // Asked, and called off. A save that somebody wanted just then is done.
    unheard(&mut guest, |g| split(g, 1.25));
    guest.run(Command::Save).expect("asked for");
    std::thread::sleep(Duration::from_millis(200));
    host.request_quit();
    assert_eq!(asked_to_save(&host), Some(Then::Quit));
    host.dialog = None;
    until(&mut [&mut host, &mut guest], "being saved", |a| !a[0].doc.dirty());
    goes_on(&mut host, &mut guest, "work after a question", 1.5);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let may = |mode| {
            std::fs::set_permissions(film.parent().unwrap(), std::fs::Permissions::from_mode(mode)).unwrap();
        };
        split(&mut host, 1.75);
        until(&mut [&mut host, &mut guest], "it", |a| count(a[1]) == 7);
        may(0o555);
        host.start_save(None, Some(Then::Open(film.clone()))).expect("begun");
        split(&mut guest, 1.875);
        until(&mut [&mut host, &mut guest], "being refused", |a| !matches!(a[0].dialog, Some(Dialog::Saving(_))));
        may(0o755);
        assert!(host.doc.dirty());
        goes_on(&mut host, &mut guest, "work after a file that cannot be written", 2.25);
        assert_eq!(count(&host), 9);
    }
    same(&mut [&mut host, &mut guest]);
}

/// The host's window may be minimised when it is clear that the project stays.
#[test]
fn others_go_on_when_the_project_stays_in_a_window_nobody_sees() {
    let dir = common::scratch("together-unseen");
    let mut host = with_clips(&dir);
    host.run(Command::SaveAs(dir.join("film.splice"))).expect("saved");
    common::settle(&mut host);
    together(&mut host, Do::Share);
    let mut guest = joined(&dir, &mut host);
    let mut window = Minimised::new();
    let mut goes_on = |host: &mut SpliceApp, guest: &mut SpliceApp, at: f64, still: bool| {
        assert!(host.doc.editor.edit_block.is_some());
        window.hide(host);
        assert!(!still || host.doc.editor.edit_block.is_some(), "it was over before the window was minimised");
        let before = count(guest);
        split(guest, at);
        let late = Instant::now() + Duration::from_secs(20);
        // (It counts, as they know, and is there.)
        while count(guest) == before || clips(host, "V1").len() < clips(guest, "V1").len() {
            assert!(Instant::now() < late, "they are still held up at {at}: {:?}", host.doc.editor.edit_block);
            window.turn(host);
            guest.unseen_frame(&egui::Context::default(), false);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(host.together.at.is_some() && host.doc.editor.edit_block.is_none());
    };
    // Saved, and then the other project is not there.
    split(&mut host, 0.5);
    same(&mut [&mut host, &mut guest]);
    host.start_save(None, Some(Then::Open(dir.join("nowhere.splice")))).expect("begun");
    goes_on(&mut host, &mut guest, 1.0, false);
    // A timeline that cannot be read.
    let broken = broken_timeline(&dir);
    host.run(Command::Save).expect("saved");
    common::settle(&mut host);
    host.leave_for(Then::ImportTimeline(broken));
    host.run_pending();
    goes_on(&mut host, &mut guest, 1.5, true);
}

/// The same where it is the assistant that opens the other project.
#[test]
fn others_go_on_when_what_the_assistant_opens_cannot_be_read_and_nobody_sees_the_window() {
    let dir = common::scratch("together-unseen-assistant");
    let mut host = with_clips(&dir);
    host.run(Command::SaveAs(dir.join("film.splice"))).expect("saved");
    common::settle(&mut host);
    together(&mut host, Do::Share);
    let mut guest = joined(&dir, &mut host);
    let broken = broken_timeline(&dir);
    let opens = Says::Answer("", vec![("open_project", json!({ "path": broken }))]);
    let service = Stand::start(Form::Claude, vec![opens, Says::Answer("No.", vec![])]);
    talk_to(&mut host, &service, Form::Claude);
    host.prefs.assistant.at_once = true;
    host.take_assistant(None, false);
    host.tell_assistant("Open the timeline", false).expect("sent");
    let late = Instant::now() + Duration::from_secs(30);
    while host.doc.editor.edit_block.is_none() {
        assert!(Instant::now() < late, "it opens nothing: {}", said(&host));
        // (That it may read that file is asked first.)
        if !host.agent.asked().is_empty() {
            host.answer_assistant(true, false);
        }
        host.take_assistant(None, false);
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut window = Minimised::new();
    window.hide(&mut host);
    assert!(host.doc.editor.edit_block.is_some(), "it was over before the window was minimised");
    let before = count(&guest);
    split(&mut guest, 1.0);
    until(&mut [&mut guest], "their going on", |a| {
        window.turn(&mut host);
        count(a[0]) > before
    });
    same(&mut [&mut host, &mut guest]);
    assert!(host.doc.editor.edit_block.is_none());
}

/// What somebody did in another's project while nothing could reach it is asked about like unsaved work
/// before they open something else.
#[test]
fn who_goes_elsewhere_is_asked_about_what_has_not_arrived() {
    let dir = common::scratch("together-elsewhere");
    let other = dir.join("other.splice");
    Document::new("Other", 1920, 1080, splice_model::FrameRate::new(25, 1).unwrap()).save(Some(&other)).expect("saved");
    let mut host = with_clips(&dir);
    host.run(Command::SaveAs(dir.join("film.splice"))).expect("saved");
    common::settle(&mut host);
    together(&mut host, Do::Share);
    let is_open = |a: &SpliceApp| a.doc.path.as_ref() == Some(&other);

    // It has arrived, though the word of that has not: a moment does.
    let mut guest = joined(&dir, &mut host);
    split(&mut guest, 0.5);
    guest.request_open(Some(other.clone()));
    assert_eq!(asked_to_save(&guest), None);
    guest.run_pending();
    assert!(is_open(&guest) && guest.together.at.is_none());
    until(&mut [&mut host], "their work", |a| count(a[0]) == 1);

    // The host is about to open something else, which takes a while.
    let mut guest = joined(&dir, &mut host);
    split(&mut host, 1.0);
    same(&mut [&mut host, &mut guest]);
    host.start_save(None, Some(Then::Open(dir.join("nowhere.splice")))).expect("begun");
    split(&mut guest, 1.5);
    let mine = root(&guest);
    guest.request_open(Some(other.clone()));
    assert_eq!(asked_to_save(&guest), Some(Then::Open(other.clone())));
    guest.run_pending();
    assert!(root(&guest) == mine && guest.doc.dirty() && guest.together.at.is_none());
    assert!(said(&guest).contains("had not reached the shared project"), "{}", said(&guest));
    // They keep it, and go where they wanted to.
    guest.dialog = None;
    let copy = dir.join("copy.splice");
    guest.start_save(Some(copy.clone()), Some(Then::Open(other.clone()))).expect("begun");
    common::settle(&mut guest);
    guest.run_pending();
    assert!(is_open(&guest));
    assert_eq!(clips_on_v1(Document::open(&copy).expect("it opens").project()), clips_on_v1(&mine));
    until(&mut [&mut host], "their being gone", |a| a[0].together.at.as_ref().unwrap().members.len() == 1);
    assert_eq!(clips(&host, "V1").len() + 1, clips_on_v1(&mine));
}

/// The host is held up with something else, and stops sharing in the very moment that is waited for a
/// word from there.
#[test]
fn who_goes_elsewhere_is_asked_too_when_the_sharing_ends_just_then() {
    let dir = common::scratch("together-just-then");
    let other = dir.join("other.splice");
    Document::new("Other", 1920, 1080, splice_model::FrameRate::new(25, 1).unwrap()).save(Some(&other)).expect("saved");
    let film = root(&with_clips(&dir));
    let (sharing, way, _seat) = share(&film, "Host", None, std::sync::Arc::new(|| {})).expect("shared");
    let mut guest = common::app(&dir);
    together(&mut guest, Do::Join(Box::new(sharing.invitation())));
    until(&mut [&mut guest], "joining", |a| a[0].together.at.is_some());
    way.say(Ask::Hold(true));
    let late = Instant::now() + Duration::from_secs(30);
    while !matches!(way.next(), Ok(Some(Tell::Held))) {
        assert!(Instant::now() < late, "it is not held up");
        std::thread::sleep(Duration::from_millis(1));
    }
    split(&mut guest, 0.5);
    let mine = root(&guest);
    let ends = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        drop((way, sharing));
    });
    guest.request_open(Some(other.clone()));
    ends.join().unwrap();
    assert!(guest.together.at.is_none(), "it has ended meanwhile");
    assert_eq!(asked_to_save(&guest), Some(Then::Open(other)));
    guest.run_pending();
    assert!(root(&guest) == mine && guest.doc.dirty());
}

/// The same with what was done in a nested sequence that cannot be written back into the project.
#[test]
fn who_goes_elsewhere_from_a_nest_that_does_not_write_back_is_asked_too() {
    let dir = common::scratch("together-stuck-elsewhere");
    let mut host = common::app(&dir);
    open_what_can_get_stuck(&mut host, &dir);
    together(&mut host, Do::Share);
    let other = dir.join("other.splice");
    Document::new("Other", 1920, 1080, splice_model::FrameRate::new(25, 1).unwrap()).save(Some(&other)).expect("saved");
    let open = ("open_project", json!({ "path": other }));
    // (Also when they have the assistant open it.)
    for by_the_assistant in [false, true] {
        let mut guest = joined(&dir, &mut host);
        get_stuck(&mut guest);
        let mine = guest.doc.project().to_project();
        let service = Stand::start(Form::Claude, vec![Says::Answer("", vec![open.clone()])]);
        if by_the_assistant {
            talk_to(&mut guest, &service, Form::Claude);
            guest.prefs.assistant.at_once = true;
            // (It sees that another project is open.)
            guest.take_assistant(None, false);
            guest.tell_assistant("Open the other one", false).expect("sent");
            until(&mut [&mut guest], "its asking to open that file", |a| {
                a[0].wait_assistant(Duration::from_millis(5));
                !a[0].agent.asked().is_empty()
            });
            guest.answer_assistant(true, false);
        } else {
            guest.request_open(Some(other.clone()));
        }
        until(&mut [&mut guest], "the question", |a| {
            a[0].wait_assistant(Duration::from_millis(5));
            asked_to_save(a[0]) == Some(Then::Open(other.clone()))
        });
        assert!(guest.doc.dirty() && guest.doc.project().to_project() == mine && guest.together.at.is_none());
    }
}

/// While the pointer is down, or something is recorded, nothing changes under it: also not when the
/// line is back.
#[test]
fn nothing_comes_in_with_the_line_while_the_users_hands_are_on_it() {
    let dir = common::scratch("together-hands");
    let mut host = sharing(&dir);
    let (mut guest, wire) = joined_by_wire(&dir, &mut host);
    wire.deaf.store(true, Ordering::Release);
    wire.cut();
    until(&mut [&mut host, &mut guest], "being noticed", |a| lost(a[1]));
    split(&mut host, 0.5);
    until(&mut [&mut host], "it", |a| count(a[0]) == 1);
    wire.deaf.store(false, Ordering::Release);
    let was = root(&guest);
    let ctx = egui::Context::default();
    let held = Instant::now() + Duration::from_secs(3);
    let mut again = false;
    while Instant::now() < held {
        host.unseen_frame(&ctx, false);
        guest.unseen_frame(&ctx, true);
        again |= host.together.at.as_ref().unwrap().members.len() == 2;
        assert!(root(&guest) == was, "it changed under the pointer");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(again && lost(&guest), "the line is back, and what comes with it waits");
    until(&mut [&mut host, &mut guest], "being back", |a| !lost(a[1]));
    same(&mut [&mut host, &mut guest]);
    assert_ne!(root(&guest), was);
}

#[test]
fn who_stays_comes_back_after_somebody_else_was_sent_away() {
    let dir = common::scratch("together-removed");
    let mut host = sharing(&dir);
    let v1 = clips(&host, "V1").len();
    let (mut guest, wire) = joined_by_wire(&dir, &mut host);
    let mut other = joined(&dir, &mut host);
    let who = other.together.at.as_ref().unwrap().me();
    together(&mut host, Do::Remove(who));
    until(&mut [&mut host, &mut guest, &mut other], "being gone", |a| a[2].together.at.is_none());
    for n in 1..3 {
        wire.cut();
        until(&mut [&mut host, &mut guest], "being noticed", |a| lost(a[1]));
        split(&mut guest, 0.5 * f64::from(n));
        until(&mut [&mut host, &mut guest], "being back", |a| !lost(a[1]));
        same(&mut [&mut host, &mut guest]);
        assert_eq!(clips(&host, "V1").len(), v1 + n as usize);
    }
    let names: Vec<_> = host.together.at.as_ref().unwrap().members.iter().map(|m| m.name.clone()).collect();
    assert_eq!(names, ["Host", "Guest"], "nobody twice");
}

#[test]
fn what_was_removed_meanwhile_does_not_come_back_with_the_line() {
    let dir = common::scratch("together-again");
    let mut host = sharing(&dir);
    let v1 = clips(&host, "V1");
    let (mut guest, wire) = joined_by_wire(&dir, &mut host);
    // A cut of the guest's arrives, and no word of it comes back.
    wire.deaf.store(true, Ordering::Release);
    split(&mut guest, 0.5);
    until(&mut [&mut host, &mut guest], "the cut", |a| count(a[0]) == 1);
    let new: Vec<ClipId> = clips(&host, "V1").iter().filter(|c| !v1.contains(c)).map(|c| c.as_str().into()).collect();
    host.run(Command::Delete { ids: new, ripple: false }).expect("deleted");
    until(&mut [&mut host], "its being gone", |a| count(a[0]) == 2);
    let as_it_is = root(&host);
    wire.cut();
    wire.deaf.store(false, Ordering::Release);
    until(&mut [&mut host, &mut guest], "being noticed", |a| lost(a[1]));
    until(&mut [&mut host, &mut guest], "being back", |a| !lost(a[1]));
    same(&mut [&mut host, &mut guest]);
    assert_eq!(root(&host).to_project(), as_it_is.to_project());
}

/// What the line's coming back has cost is no step to undo, also around a nest that was entered with
/// the step after it still being typed, and where others were in the nest too.
#[test]
fn what_was_not_kept_is_no_step_around_an_open_nest() {
    let dir = common::scratch("together-around");
    let mut host = with_clips(&dir);
    // (Titles, which have no sound that goes with them.)
    let titles: Vec<ClipId> = (1..4)
        .map(|n| {
            host.new_title(Time::from_secs(10 * n)).expect("a title");
            host.selection.iter().next().expect("it is selected").clone()
        })
        .collect();
    host.selection = [clips(&host, "V1")[2].as_str().into()].into();
    host.nest_selection("Inside").expect("a nest");
    let nest = host.doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    let opacity = |clip: &ClipId, v: f64| {
        let look = ClipLook { opacity: Some(v), ..Default::default() };
        Command::SetLook(clip.clone(), look)
    };
    host.prefs.together.name = "Host".into();
    together(&mut host, Do::Share);
    let (mut guest, wire) = joined_by_wire(&dir, &mut host);
    let before = guest.doc.editor.undo_depth();

    // What the host does does not get to the guest, who deletes two clips, of which the host has deleted one as
    // well and changed the other, and types something into a third.
    wire.deaf.store(true, Ordering::Release);
    let done = count(&host);
    host.run(Command::Delete { ids: titles[..1].to_vec(), ripple: false }).expect("deleted");
    host.run(opacity(&titles[1], 70.0)).expect("the host's");
    host.enter_nest(&nest).expect("into it");
    split(&mut host, 0.5);
    host.exit_nest().expect("out of it");
    until(&mut [&mut host], "its counting", |a| count(a[0]) > done);
    let done = count(&host);
    guest.run(Command::Delete { ids: titles[..2].to_vec(), ripple: false }).expect("deleted");
    // (That goes out by itself.)
    guest.unseen_frame(&eframe::egui::Context::default(), false);
    guest.doc.editor.typing(Some("opacity".into()));
    guest.run(opacity(&titles[2], 20.0)).expect("typed");
    guest.doc.editor.typing(None);
    guest.enter_nest(&nest).expect("into it");
    assert_eq!(guest.doc.nests[0].parent.undo_depth(), before + 2);
    until(&mut [&mut host, &mut guest], "the third", |a| count(a[0]) > done);
    wire.cut();
    wire.deaf.store(false, Ordering::Release);
    until(&mut [&mut host, &mut guest], "being noticed", |a| lost(a[1]));
    until(&mut [&mut host, &mut guest], "being back", |a| !lost(a[1]));
    same(&mut [&mut host, &mut guest]);
    assert!(said(&guest).contains("not kept"), "{}", said(&guest));
    assert_eq!(guest.doc.nests[0].parent.undo_depth(), before + 1);
    guest.exit_nest().expect("out of it");
    guest.run(Command::Action(Action::Undo)).expect("undo");
    same(&mut [&mut host, &mut guest]);
    let look = |c: &ClipId| root(&host).clip(c).map(|c| c.opacity);
    assert_eq!([look(&titles[0]), look(&titles[1]), look(&titles[2])], [None, Some(Some(70.0)), Some(None)]);
}

/// The files a project names from its own folder.
fn names(p: &ValidProject) -> Vec<String> {
    p.media.iter().map(|m| m.src.clone()).collect()
}

/// The project of `maker` opened from a file that names all media from the folder `dir` it is in.
fn from_its_folder(dir: &Path, mut maker: SpliceApp) -> (SpliceApp, PathBuf) {
    maker.doc.save(Some(&dir.join("made.splice"))).expect("saved");
    let mut text = std::fs::read_to_string(dir.join("made.splice")).expect("read");
    for m in &maker.doc.project().media {
        let short = relative_to(dir, m.src.as_ref()).expect("beside it").to_string_lossy().replace('\\', "/");
        let quoted = |s: &str| serde_json::to_string(s).unwrap();
        // (Written as somebody by hand might.)
        text = text.replace(&quoted(&m.src), &quoted(&format!("./{short}")));
    }
    let film = dir.join("film.splice");
    std::fs::write(&film, text).expect("written");
    let mut app = common::app(dir);
    app.run(Command::Open(film.clone())).expect("opened");
    (app, film)
}

#[test]
fn a_copy_saved_while_the_line_is_lost_leaves_the_names_of_files_alone() {
    let dir = common::scratch("together-copy");
    let (mut host, film) = from_its_folder(&dir, with_clips(&dir));
    let before = names(host.doc.project());
    assert!(before.iter().all(|n| n.starts_with("./")), "{before:?}");
    together(&mut host, Do::Share);
    let (mut guest, wire) = joined_by_wire(&dir, &mut host);
    common::wait_probes(&mut guest);
    assert_eq!(guest.probed.len(), before.len(), "its media is found from where the project is");

    wire.deaf.store(true, Ordering::Release);
    wire.cut();
    until(&mut [&mut host, &mut guest], "being noticed", |a| lost(a[1]));
    split(&mut guest, 0.5);
    let copy = dir.join("elsewhere/copy.splice");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    guest.run(Command::SaveAs(copy.clone())).expect("a copy");
    common::settle(&mut guest);
    assert_ne!(names(guest.doc.project()), before, "the copy names them from its own folder");
    let mut other = common::app(&dir);
    let mut elsewhere = || {
        other.run(Command::Open(copy.clone())).expect("opened");
        said(&other).contains("open in another window")
    };
    assert!(elsewhere());
    split(&mut guest, 1.0);
    wire.deaf.store(false, Ordering::Release);
    until(&mut [&mut host, &mut guest], "being back", |a| !lost(a[1]));
    same(&mut [&mut host, &mut guest]);
    for a in [&host, &guest] {
        assert_eq!(names(a.doc.project()), before);
    }
    assert_eq!((guest.doc.path.clone(), guest.doc.source_path.clone()), (None, Some(film)));
    assert_eq!(guest.doc.title(), "film (shared)");
    assert!(!elsewhere(), "no window has the copy open any more");
    // Also where undo leads; and the copy is a project of its own.
    guest.run(Command::Action(Action::Undo)).expect("undo");
    guest.run(Command::Action(Action::Undo)).expect("undo");
    same(&mut [&mut host, &mut guest]);
    assert_eq!(names(host.doc.project()), before);
    // Once more; but this copy is still being written when the line is back, and by then the project
    // is in another file.
    wire.deaf.store(true, Ordering::Release);
    wire.cut();
    until(&mut [&mut host, &mut guest], "being noticed", |a| lost(a[1]));
    let moved = dir.join("moved.splice");
    host.run(Command::SaveAs(moved.clone())).expect("moved");
    common::settle(&mut host);
    until(&mut [&mut host, &mut guest], "their being gone", |a| a[0].together.at.as_ref().unwrap().members.len() == 1);
    wire.deaf.store(false, Ordering::Release);
    until(&mut [&mut host], "their being let in", |a| a[0].together.at.as_ref().unwrap().members.len() == 2);
    std::thread::sleep(Duration::from_millis(300));
    guest.run(Command::SaveAs(copy.with_file_name("late.splice"))).expect("another copy");
    until(&mut [&mut host, &mut guest], "being back", |a| !lost(a[1]));
    common::settle(&mut guest);
    same(&mut [&mut host, &mut guest]);
    assert_eq!(names(guest.doc.project()), before);
    assert_eq!((guest.doc.path.clone(), guest.doc.source_path.clone()), (None, Some(moved)));

    let copy = Document::open(&copy).expect("it opens");
    assert!(copy.project().media.iter().all(|m| splice_app::document::resolve_media(m, copy.base_dir()).is_some()));
}

/// Each thing done without the line is a step of its own when it is back: what is in somebody's way goes,
/// all else stays. Also around a copy saved meanwhile, whose names for files nobody hears of.
#[test]
fn what_is_done_without_the_line_goes_step_by_step() {
    let dir = common::scratch("together-steps");
    let (mut host, _) = from_its_folder(&dir, with_clips(&dir));
    let title = |a: &mut SpliceApp, at: i64| {
        a.new_title(Time::from_secs(at)).expect("a title");
        a.selection.iter().next().expect("it is selected").clone()
    };
    let titles = [20, 30, 40].map(|at| title(&mut host, at));
    let before = names(host.doc.project());
    together(&mut host, Do::Share);
    let (mut guest, wire) = joined_by_wire(&dir, &mut host);
    common::wait_probes(&mut guest);
    same(&mut [&mut host, &mut guest]);
    let (steps, done) = (guest.doc.editor.undo_depth(), count(&host));

    wire.deaf.store(true, Ordering::Release);
    wire.cut();
    until(&mut [&mut host, &mut guest], "being noticed", |a| lost(a[1]));
    let opacity = |clip: &ClipId, v: f64| {
        let look = ClipLook { opacity: Some(v), ..Default::default() };
        Command::SetLook(clip.clone(), look)
    };
    let step = |guest: &mut SpliceApp, what: Command| {
        guest.pending.push(what);
        guest.run_pending();
    };
    step(&mut guest, opacity(&titles[0], 20.0));
    title(&mut guest, 60);
    std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
    step(&mut guest, Command::SaveAs(dir.join("elsewhere/copy.splice")));
    common::settle(&mut guest);
    assert_ne!(names(guest.doc.project()), before);
    step(&mut guest, opacity(&titles[1], 20.0));
    step(&mut guest, opacity(&titles[2], 20.0));
    let theirs = title(&mut host, 60);
    host.run_pending();
    until(&mut [&mut host], "its counting", |a| count(a[0]) > done);
    step(&mut host, opacity(&titles[2], 90.0));
    until(&mut [&mut host], "its counting", |a| count(a[0]) == done + 2);

    wire.deaf.store(false, Ordering::Release);
    until(&mut [&mut host, &mut guest], "being back", |a| !lost(a[1]));
    assert!(said(&guest).contains("not kept") && said(&guest).contains("1 more"), "{}", said(&guest));
    same(&mut [&mut host, &mut guest]);
    let p = root(&host);
    let looks = titles.each_ref().map(|t| p.clip(t).and_then(|c| c.opacity));
    assert_eq!(looks, [Some(20.0), Some(20.0), Some(90.0)]);
    let others = p.clips.iter().filter(|c| c.title.as_ref().is_some_and(|t| !t.is_empty()) && !titles.contains(&c.id));
    let there: Vec<&ClipId> = others.map(|c| &c.id).collect();
    assert_eq!(there, [&theirs]);
    assert_eq!((names(&p), names(guest.doc.project())), (before.clone(), before));
    assert_eq!(count(&host), done + 4, "the two that stay, and no word of the names");
    assert_eq!(guest.doc.editor.undo_depth(), steps + 2);
}

/// Cameras call their files alike. What a file is called from one copy's folder, another one is called
/// from the next copy's.
#[test]
fn files_of_one_name_are_not_mixed_up_by_two_copies() {
    let dir = common::scratch("together-cards");
    let cards = ["card1", "card2"].map(|card| dir.join(card));
    let mut maker = common::app(&dir);
    for (card, of) in cards.iter().zip([common::media(&dir).prores, common::media(&dir).h264]) {
        std::fs::create_dir_all(card).unwrap();
        std::fs::copy(of, card.join("C0001.mov")).unwrap();
    }
    for card in &cards {
        // (One after the other: which of two is read first is anybody's guess.)
        maker.run(Command::Import(vec![card.join("C0001.mov")])).expect("import");
        common::wait_probes(&mut maker);
    }
    let first = maker.doc.project().media[0].id.to_string();
    call(&mut maker, "add_clip", json!({ "media": first, "mode": "append" }));
    let (mut host, _) = from_its_folder(&dir, maker);
    let before = names(host.doc.project());
    assert_eq!(before, ["./card1/C0001.mov", "./card2/C0001.mov"]);
    together(&mut host, Do::Share);
    let (mut guest, wire) = joined_by_wire(&dir, &mut host);
    wire.deaf.store(true, Ordering::Release);
    wire.cut();
    until(&mut [&mut host, &mut guest], "being noticed", |a| lost(a[1]));
    split(&mut guest, 0.5);
    for card in cards.iter().rev() {
        guest.run(Command::SaveAs(card.join("copy.splice"))).expect("a copy");
        common::settle(&mut guest);
        assert!(names(guest.doc.project()).contains(&"C0001.mov".to_string()));
    }
    wire.deaf.store(false, Ordering::Release);
    until(&mut [&mut host, &mut guest], "being back", |a| !lost(a[1]));
    same(&mut [&mut host, &mut guest]);
    guest.run(Command::Action(Action::Undo)).expect("undo");
    same(&mut [&mut host, &mut guest]);
    for a in [&host, &guest] {
        assert_eq!(names(a.doc.project()), before);
    }
}

/// Waits until an agent has heard of the first `n` things done.
fn knows(c: &mut Client, n: usize) {
    let late = Instant::now() + Duration::from_secs(30);
    while parts(c.call("work_together", json!({}))).0["doneLast"].as_array().map_or(0, Vec::len) < n {
        assert!(Instant::now() < late, "it does not hear of it");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn an_agent_whose_line_was_lost_goes_on_with_what_it_has_taken_on() {
    let dir = common::scratch("together-claims");
    let mut host = sharing(&dir);
    let v1 = clips(&host, "V1");
    let claims = |a: &SpliceApp| a.together.at.as_ref().unwrap().claims.len();
    let (mut one, ta, wire) = agent_by_wire(&host, "Cutter");
    let (mut two, tb) = agent(&host.config_dir, "Titler");
    let ids = v1.clone();
    let line = wire.clone();
    let mut one = meanwhile(&mut [&mut host], move || {
        parts(one.call("claim_work", json!({ "what": "the first", "clips": [ids[0]] })));
        // The line goes before the word on the next one comes: it is said, and it can go on.
        line.deaf.store(true, Ordering::Release);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            line.cut();
            line.deaf.store(false, Ordering::Release);
        });
        let e = one.call("claim_work", json!({ "what": "the second", "clips": [ids[1]] })).unwrap_err();
        assert!(e.contains("lost before there was an answer"), "{e}");
        one
    });
    until(&mut [&mut host], "what it does not know it has being free", |a| claims(a[0]) == 1);
    let ids = v1.clone();
    let (one, mut two) = meanwhile(&mut [&mut host], move || {
        // What it was told it has, it has.
        let e = two.call("delete_clips", json!({ "clips": [ids[0]], "ripple": false })).unwrap_err();
        assert!(e.contains("Cutter") && e.contains("the first"), "{e}");
        parts(two.call("claim_work", json!({ "what": "the second", "clips": [ids[1]] })));
        parts(two.call("release_work", json!({})));
        // A call that is given up takes no other's answer, and nothing stays behind for it.
        let ask = |id: u64, clip: &str| {
            let args = json!({ "what": clip, "clips": [clip] });
            json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": "claim_work", "arguments": args } })
        };
        one.say(&ask(1000, &ids[1]));
        one.say(&json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 1000 } }));
        let (v, _) = parts(one.call("claim_work", json!({ "what": "the third", "clips": [ids[2]] })));
        let all = parts(one.call("work_together", json!({}))).0["takenOn"].clone();
        let mine = all.as_array().unwrap().iter().find(|c| c["claim"] == v["claim"]).cloned();
        assert_eq!(mine.expect("it is listed")["what"], "the third", "{all}");
        (one, two)
    });
    until(&mut [&mut host], "what was given up being free", |a| claims(a[0]) == 2);
    let said = |a: &SpliceApp| {
        a.together.at.as_ref().unwrap().claims.iter().map(|c| c.what.clone()).collect::<Vec<_>>().join(", ")
    };
    assert_eq!(said(&host), "the first, the third");
    // Nor do the others go on seeing it at that.
    let doing = |a: &SpliceApp| a.together.at.as_ref().unwrap().members.iter().any(|m| !m.place.doing.is_empty());
    wire.deaf.store(true, Ordering::Release);
    let mut one = one;
    let args = json!({ "what": "the second", "clips": [v1[1]] });
    let params = json!({ "name": "claim_work", "arguments": args });
    one.say(&json!({ "jsonrpc": "2.0", "id": 1001, "method": "tools/call", "params": params }));
    until(&mut [&mut host], "it being seen at it", |a| doing(a[0]));
    one.say(&json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 1001 } }));
    until(&mut [&mut host], "it not being seen at it any more", |a| !doing(a[0]));
    wire.deaf.store(false, Ordering::Release);
    until(&mut [&mut host], "that being free as well", |a| said(a[0]) == "the first, the third");
    drop(one);
    meanwhile(&mut [&mut host], move || ta.join().unwrap()).expect("a clean end");
    until(&mut [&mut host], "all being free", |a| claims(a[0]) == 0);
    let id = v1[0].clone();
    let two = meanwhile(&mut [&mut host], move || {
        parts(two.call("claim_work", json!({ "what": "the first", "clips": [id] })));
        two
    });
    drop(two);
    meanwhile(&mut [&mut host], move || tb.join().unwrap()).expect("a clean end");
}

#[test]
fn an_agent_looks_again_before_it_changes_what_others_have_changed() {
    let dir = common::scratch("together-news");
    let mut host = sharing(&dir);
    call(
        &mut host,
        "add_captions",
        json!({ "captions": [
        { "text": "First", "start": 0.0, "end": 1.0 }, { "text": "Second", "start": 2.0, "end": 3.0 }] }),
    );
    call(&mut host, "add_marker", json!({ "at": 1.0, "name": "Here" }));
    // (Before the agent is there: else it would be news to it.)
    until(&mut [&mut host], "the host's work", |a| count(a[0]) > 0);
    let v1 = clips(&host, "V1");
    let p = root(&host);
    let caption = |i: usize| p.captions.as_ref().unwrap()[i].id.clone().unwrap();
    let marker = p.markers.as_ref().unwrap()[0].id.as_ref().unwrap().to_string();
    let (first, second) = (caption(0), caption(1));
    let (mut c, t, wire) = agent_by_wire(&host, "Claude");
    until(&mut [&mut host], "its joining", |a| a[0].together.at.as_ref().unwrap().members.len() == 2);
    let stopped = |r: &Result<Value, String>| r.as_ref().is_err_and(|e| e.contains("Nothing was done"));
    let look = |c: &mut Client| drop(parts(c.call("list_clips", json!({}))));
    let own = |a: &SpliceApp| a.together.at.as_ref().unwrap().did.iter().filter(|d| d.who == HOST).count();
    // Does something here, and says how much was done in all once it counts.
    let also = |host: &mut SpliceApp, name: &str, args: Value| {
        let before = own(host);
        call(host, name, args);
        until(&mut [host], "the host's work", |a| own(a[0]) > before);
        count(host)
    };

    // Two calls thought of at once: the word that the first gets is not known to the second.
    let mut c = meanwhile(&mut [&mut host], move || (look(&mut c), c).1);
    let n = also(&mut host, "delete_clips", json!({ "clips": [v1[2]], "ripple": false }));
    let mut c = meanwhile(&mut [&mut host], move || {
        knows(&mut c, n);
        let cut = |a: f64| ("remove_ranges", json!({ "ranges": [{ "from": a, "to": a + 0.2 }], "ripple": true }));
        for _ in 0..2 {
            assert!(c.call_all(&[cut(4.5), cut(5.0)]).iter().all(stopped));
        }
        // Nor what a look shows that was asked for with it.
        let got = c.call_all(&[("list_clips", json!({})), cut(4.5)]);
        assert!(got[0].is_ok() && stopped(&got[1]), "{got:?}");
        // What is about something else goes on, and is told of it once.
        assert!(c.call("add_marker", json!({ "at": 0.2, "name": "A" })).is_ok());
        look(&mut c);
        c.call("remove_ranges", cut(0.5).1).expect("done, now that it has looked");
        c
    });

    // Words, markers and tracks are as much somebody's work as clips are.
    also(&mut host, "change_caption", json!({ "caption": first, "text": "First, corrected" }));
    also(&mut host, "change_marker", json!({ "marker": marker, "name": "There" }));
    let n = also(&mut host, "set_track", json!({ "track": "A1", "gain": 50 }));
    let (one, two, mark) = (first.clone(), second.clone(), marker.clone());
    let mut c = meanwhile(&mut [&mut host], move || {
        knows(&mut c, n);
        let caption = |id: &str| json!({ "caption": id, "text": "Old words" });
        assert!(stopped(&c.call("set_track", json!({ "track": "A1", "gain": 20 }))));
        // (Neither a look at something else, nor one at a time when they are not there, shows them.)
        for (name, args) in [
            ("list_clips", json!({})),
            ("get_project", json!({})),
            ("wait_for_exports", json!({})),
            ("list_markers_and_captions", json!({ "from": 1.5 })),
        ] {
            parts(c.call(name, args));
            assert!(stopped(&c.call("change_caption", caption(&one))), "{name}");
        }
        assert!(stopped(&c.call("change_marker", json!({ "marker": mark, "remove": true }))));
        assert!(c.call("change_caption", caption(&two)).is_ok(), "nobody touched that one");
        assert!(c.call("set_track", json!({ "track": "A2", "gain": 20 })).is_ok());
        let (shown, _) = parts(c.call("list_markers_and_captions", json!({ "to": 1.5 })));
        assert!(shown.to_string().contains("First, corrected"), "{shown}");
        assert!(c.call("change_marker", json!({ "marker": mark, "remove": true })).is_ok());
        c
    });
    let p = root(&host);
    let words: Vec<_> = p.captions.as_ref().unwrap().iter().map(|c| c.text.as_str()).collect();
    assert_eq!(words, ["First, corrected", "Old words"]);

    // Nor is what a look shows known to a call that came in one list with it: they are done one after another.
    let n = also(&mut host, "set_track", json!({ "track": "V1", "locked": true }));
    let mut c = meanwhile(&mut [&mut host], move || {
        knows(&mut c, n);
        let one = |id: u32, name: &str, args: Value| {
            let params = json!({ "name": name, "arguments": args });
            json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params })
        };
        let unlock = json!({ "track": "V1", "locked": false });
        c.say(&json!([one(9001, "get_project", json!({})), one(9002, "set_track", unlock.clone())]));
        let got = c.hear();
        assert!(got[1]["id"] == 9002 && got[1].to_string().contains("Nothing was done"), "{got}");
        assert!(c.call("set_track", unlock).is_ok());
        c
    });

    // Nor to one that came right after such a list, before that was answered.
    let n = also(&mut host, "set_track", json!({ "track": "V1", "locked": true }));
    let mut c = meanwhile(&mut [&mut host], move || {
        knows(&mut c, n);
        let one = |id: u32, name: &str, args: Value| {
            let params = json!({ "name": name, "arguments": args });
            json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params })
        };
        c.say(&json!([one(9003, "get_project", json!({})), one(9004, "list_clips", json!({}))]));
        c.say(&one(9005, "set_track", json!({ "track": "V1", "locked": false })));
        let (first, then) = (c.hear(), c.hear());
        assert!(first[0]["id"] == 9003 && then["id"] == 9005, "{first} {then}");
        assert!(then.to_string().contains("Nothing was done"), "{then}");
        assert!(c.call("set_track", json!({ "track": "V1", "locked": false })).is_ok());
        c
    });

    // What was done while the line was lost is news too.
    wire.deaf.store(true, Ordering::Release);
    wire.cut();
    also(&mut host, "delete_clips", json!({ "clips": [v1[1]], "ripple": false }));
    wire.deaf.store(false, Ordering::Release);
    let c = meanwhile(&mut [&mut host], move || {
        let args = json!({ "ranges": [{ "from": 3.0, "to": 3.2 }], "ripple": true });
        let late = Instant::now() + Duration::from_secs(30);
        loop {
            let e = c.call("remove_ranges", args.clone()).unwrap_err();
            if !e.contains("is lost just now") {
                assert!(e.contains("Nothing was done") && e.contains("While the connection was lost"), "{e}");
                return c;
            }
            assert!(Instant::now() < late, "{e}");
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    drop(c);
    meanwhile(&mut [&mut host], move || t.join().unwrap()).expect("a clean end");
}

/// What a call does can be about more than what it names: what it hits is what counts.
#[test]
fn an_agent_does_not_hit_what_it_has_not_read_either() {
    let dir = common::scratch("together-hits");
    let mut host = sharing(&dir);
    let caption = json!({ "captions": [{ "text": "Late", "start": 5.0, "end": 5.5 }] });
    call(&mut host, "add_captions", caption);
    let v1 = clips(&host, "V1");
    let media = host.doc.project().clip(&v1[0]).unwrap().media_id.as_ref().unwrap().to_string();
    let title = |a: &SpliceApp, text: &str| {
        a.doc.project().clips.iter().find(|c| c.title.as_deref() == Some(text)).map(|c| c.id.to_string())
    };
    let (mut c, t) = agent(&host.config_dir, "Claude");
    let me = |a: &SpliceApp| a.together.at.as_ref().unwrap().did.iter().filter(|d| d.who == HOST).count();
    // Does something here, and says how much was done in all once it counts.
    let also = |host: &mut SpliceApp, name: &str, args: Value| {
        let before = me(host);
        call(host, name, args);
        host.doc.editor.end_joined();
        until(&mut [host], "the host's work", |a| me(a[0]) > before);
        count(host)
    };
    let stopped = |r: Result<Value, String>, by: &str| {
        let e = r.expect_err("it is stopped");
        assert!(e.contains("Nothing was done") && e.contains(by) && e.contains("list_clips"), "{e}");
    };
    // Somebody puts a title where a long clip would come to lie that is put down before it.
    let mut c = meanwhile(&mut [&mut host], move || (parts(c.call("list_clips", json!({}))), c).1);
    let n = also(&mut host, "add_title", json!({ "text": "ANNA", "at": 1.0, "length": 0.5 }));
    let anna = title(&host, "ANNA").expect("there");
    let on = host.doc.project().clip(&anna).unwrap().track.to_string();
    let over = json!({ "media": media, "mode": "overwrite", "at": 0.4, "track": on, "without_sound": true });
    let before = root(&host);
    let long = over.clone();
    let mut c = meanwhile(&mut [&mut host], move || {
        knows(&mut c, n);
        stopped(c.call("add_clip", long.clone()), "ANNA");
        stopped(c.call("add_clip", long), "ANNA");
        c
    });
    assert!(root(&host) == before, "nothing of it is there");

    // Its words are changed: no time names it, and a range taken out goes through it.
    let mut c = meanwhile(&mut [&mut host], move || (parts(c.call("list_clips", json!({}))), c).1);
    let n = also(&mut host, "set_title", json!({ "clip": anna, "text": "ANNA B" }));
    let before = root(&host);
    let cut = |a: f64, b: f64| json!({ "ranges": [{ "from": a, "to": b }], "ripple": true });
    let mut c = meanwhile(&mut [&mut host], move || {
        knows(&mut c, n);
        stopped(c.call("remove_ranges", cut(0.9, 1.6)), "Host");
        stopped(c.call("split", json!({ "at": [1.2] })), "Host");
        // (That was not there for long enough to be undone, or done again.)
        for what in ["undo", "redo"] {
            let e = c.call("undo", json!({ "what": what })).expect_err("nothing to do");
            assert!(e.starts_with(&format!("Nothing to {what}")), "{e}");
        }
        c
    });
    assert!(root(&host) == before, "nothing of it is there");

    // What only comes earlier with that is not hit: neither the title nor the words said there.
    let late = root(&host).captions.as_ref().unwrap()[0].id.clone().unwrap();
    let n = also(&mut host, "change_caption", json!({ "caption": late, "text": "Later" }));
    let mut c = meanwhile(&mut [&mut host], move || {
        knows(&mut c, n);
        parts(c.call("remove_ranges", cut(0.2, 0.4)));
        c
    });
    let p = root(&host);
    let now = p.clip(&anna).expect("there");
    let near = |t: Time, s: f64| (t.as_secs_f64() - s).abs() < 0.05;
    assert!(now.title.as_deref() == Some("ANNA B") && near(now.start, 0.8), "{now:?}");
    let words = &p.captions.as_ref().unwrap()[0];
    assert!(words.text == "Later" && near(words.start, 4.8), "{words:?}");

    // Once it has read that, it does what it wants to; and takes that back as its own.
    let c = meanwhile(&mut [&mut host], move || {
        parts(c.call("list_clips", json!({})));
        parts(c.call("add_clip", over));
        parts(c.call("undo", json!({ "what": "undo" })));
        c
    });
    assert!(root(&host).clip(&anna).is_some());
    drop(c);
    meanwhile(&mut [&mut host], move || t.join().unwrap()).expect("a clean end");
}

/// What an agent has to listen to for long is not begun again for anything that somebody does with it
/// meanwhile; but what it comes to is stopped like all else by what the agent has not read.
#[test]
fn what_an_agent_finds_after_listening_goes_with_what_others_did_meanwhile() {
    let dir = common::scratch("together-listens");
    let long = dir.join("long.wav");
    let sound = ["-f", "lavfi", "-i", "sine=frequency=300:duration=30", "-ar", "48000", long.to_str().unwrap()];
    splice_testmedia::ffmpeg(&sound);
    let mut host = with_clips(&dir);
    host.run(Command::Import(vec![long.clone()])).expect("import");
    common::wait_probes(&mut host);
    let media = common::media_id(&host, &long).to_string();
    call(&mut host, "add_clip", json!({ "media": media, "mode": "overwrite", "at": 0.0, "track": "A2" }));
    host.doc.editor.end_joined();
    together(&mut host, Do::Share);
    let id = clips(&host, "A2")[0].clone();
    let (mut c, t) = agent(&host.config_dir, "Claude");
    let busy = |a: &SpliceApp| a.together.at.as_ref().unwrap().others().any(|m| !m.place.doing.is_empty());
    // (As often as it takes: it may have listened to the end before the other change is there.)
    let mut met = false;
    for n in 0..10 {
        c = meanwhile(&mut [&mut host], move || (parts(c.call("list_clips", json!({}))), c).1);
        until(&mut [&mut host], "its being done", |a| !busy(a[0]));
        let (before, volume, clip) = (count(&host), root(&host).clip(&id).unwrap().volume, id.clone());
        let work = std::thread::spawn(move || {
            let got = c.call("normalize_sound", json!({ "clips": [clip], "loudness": -30 + n }));
            (c, got)
        });
        until(&mut [&mut host], "its listening", |a| busy(a[0]) || work.is_finished());
        call(&mut host, "move_clips", json!({ "moves": [{ "clip": id, "start": 1 + n }] }));
        until(&mut [&mut host], "the answer", |_| work.is_finished());
        let got;
        (c, got) = work.join().unwrap();
        parts(got);
        until(&mut [&mut host], "both", |a| count(a[0]) == before + 2);
        let p = root(&host);
        let now = p.clip(&id).unwrap();
        assert!(now.volume != volume && (now.start.as_secs_f64() - f64::from(1 + n)).abs() < 0.05, "{now:?}");
        met = host.together.at.as_ref().unwrap().did[before].who == HOST;
        if met {
            break;
        }
    }
    assert!(met, "it has always listened to the end already");

    // It names the tracks, but not that it changes the mix of one.
    let before = count(&host);
    call(&mut host, "set_track", json!({ "track": "A2", "gain": 50 }));
    until(&mut [&mut host], "the host's work", |a| count(a[0]) > before);
    let (n, was) = (count(&host), root(&host));
    let c = meanwhile(&mut [&mut host], move || {
        knows(&mut c, n);
        let duck = json!({ "music": "A2", "speech": "A1" });
        let e = c.call("duck_music", duck.clone()).expect_err("it is stopped");
        assert!(e.contains("Nothing was done") && e.contains("get_project"), "{e}");
        parts(c.call("get_project", json!({})));
        let (did, _) = parts(c.call("duck_music", duck));
        assert_eq!(did["done"], true, "{did}");
        c
    });
    until(&mut [&mut host], "the ducking", |a| count(a[0]) > n);
    let mix = |p: &ValidProject| serde_json::to_value(&p.track_mix.as_ref().unwrap()["-2"]).unwrap();
    let (was, now) = (mix(&was), mix(&root(&host)));
    assert!(was["gain"] == now["gain"] && was != now, "{was} {now}");
    drop(c);
    meanwhile(&mut [&mut host], move || t.join().unwrap()).expect("a clean end");
}

#[test]
fn an_agent_is_told_when_the_nest_it_works_in_is_gone() {
    let dir = common::scratch("together-nest-gone");
    let mut host = with_clips(&dir);
    host.selection = clips(&host, "V1")[1..].iter().map(|c| c.as_str().into()).collect();
    host.nest_selection("Inside").expect("a nest");
    let nest = host.doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    host.prefs.together.name = "Host".into();
    together(&mut host, Do::Share);
    let (mut c, t) = agent(&host.config_dir, "Claude");
    let id = nest.to_string();
    let mut c = meanwhile(&mut [&mut host], move || {
        parts(c.call("open_sequence", json!({ "nested": id })));
        parts(c.call("list_clips", json!({})));
        c
    });
    let around: Vec<ClipId> = {
        let p = host.doc.project();
        p.clips.iter().filter(|c| c.media_id.as_ref() == Some(&nest)).map(|c| c.id.clone()).collect()
    };
    host.run(Command::Delete { ids: around, ripple: false }).expect("deleted");
    host.run(Command::RemoveMedia(vec![nest])).expect("its item too");
    until(&mut [&mut host], "the host's work", |a| count(a[0]) == 1);
    let c = meanwhile(&mut [&mut host], move || {
        knows(&mut c, 1);
        let title = json!({ "text": "Inside only", "at": 0.5, "length": 2.0 });
        for (name, args) in [
            ("add_title", title.clone()),
            ("claim_work", json!({ "what": "the inside", "from": 0.0, "to": 2.0 })),
            ("add_title", title.clone()),
        ] {
            let e = c.call(name, args).unwrap_err();
            assert!(e.contains("“Inside” that you had open is gone"), "{name}: {e}");
        }
        parts(c.call("list_clips", json!({})));
        parts(c.call("add_title", title));
        c
    });
    drop(c);
    meanwhile(&mut [&mut host], move || t.join().unwrap()).expect("a clean end");
}

#[test]
fn the_assistant_is_told_when_what_it_did_was_not_kept() {
    let dir = common::scratch("together-chat");
    let mut host = sharing(&dir);
    let v1 = clips(&host, "V1");
    let set = |i: usize, on: bool| ("set_enabled", json!({ "clips": [v1[i]], "on": on }));
    let script = vec![
        Says::Answer("That one.", vec![set(0, false)]),
        Says::Answer("Done.", vec![]),
        Says::Answer("Both.", vec![set(1, false), set(0, true)]),
        Says::Answer("So it is.", vec![]),
    ];
    let service = Stand::start(Form::Claude, script);
    talk_to(&mut host, &service, Form::Claude);
    host.prefs.assistant.at_once = true;
    let mut guest = joined(&dir, &mut host);
    let delete = |g: &mut SpliceApp, id: &ClipId| {
        g.run(Command::Delete { ids: vec![id.clone()], ripple: false }).expect("deleted");
    };

    // The user's own change is refused, which is not about what the assistant does next.
    let other: ClipId = v1[2].as_str().into();
    unheard(&mut guest, |g| delete(g, &other));
    host.run(Command::SetEnabled(other.clone(), false)).expect("done here");
    until(&mut [&mut host], "being refused", |a| said(a[0]).contains("not kept"));
    host.tell_assistant("Switch the first one off", false).expect("sent");
    until(&mut [&mut host, &mut guest], "the answer", |a| {
        a[0].wait_assistant(Duration::from_millis(5));
        !a[0].agent.busy()
    });
    let (text, failed) = told(&service, 0, 0);
    assert!(!failed, "{text}");

    let gone: ClipId = v1[1].as_str().into();
    unheard(&mut guest, |g| delete(g, &gone));
    host.tell_assistant("Switch the second off, and that one on again", false).expect("sent");
    let off = |a: &SpliceApp, i: usize| a.doc.project().clip(&v1[i]).is_some_and(|c| c.enabled == Some(false));
    let late = Instant::now() + Duration::from_secs(30);
    while !off(&host, 1) {
        assert!(Instant::now() < late, "it does nothing");
        host.wait_assistant(Duration::from_millis(5));
    }
    until(&mut [&mut host, &mut guest], "the answer", |a| {
        a[0].wait_assistant(Duration::from_millis(5));
        !a[0].agent.busy()
    });
    let (text, failed) = told(&service, 2, 0);
    assert!(failed && text.contains("not kept"), "{text}");
    let (text, failed) = told(&service, 2, 1);
    assert!(!failed, "{text}");
    same(&mut [&mut host, &mut guest]);
    assert!(!off(&guest, 0) && guest.doc.project().clip(&gone).is_none(), "{}", said(&host));
}

/// While the open nests do not write back, nothing done in them can reach the others. That is said to
/// the user; the assistant is not kept waiting for it.
#[test]
fn the_assistant_goes_on_in_a_nest_that_does_not_write_back() {
    let dir = common::scratch("together-stuck");
    let mut host = common::app(&dir);
    open_what_can_get_stuck(&mut host, &dir);
    let script = vec![
        Says::Answer("So.", vec![("add_marker", json!({ "at": 1.0, "name": "Here" }))]),
        Says::Answer("Done.", vec![]),
    ];
    let service = Stand::start(Form::Claude, script);
    talk_to(&mut host, &service, Form::Claude);
    host.prefs.assistant.at_once = true;
    together(&mut host, Do::Share);
    get_stuck(&mut host);
    // (It sees that another project is open.)
    host.take_assistant(None, false);
    host.tell_assistant("Put a marker at 1 second", false).expect("sent");
    until(&mut [&mut host], "the answer", |a| {
        a[0].wait_assistant(Duration::from_millis(5));
        !a[0].agent.busy()
    });
    let (text, failed) = told(&service, 0, 0);
    assert!(!failed, "{text}");
    assert_eq!(host.doc.project().markers.as_ref().map(Vec::len), Some(1));
}

#[test]
fn a_shared_project_is_found_among_the_marks_of_many_runs() {
    let dir = common::scratch("together-marks");
    let mut host = with_clips(&dir);
    let folder = host.config_dir.join("together");
    std::fs::create_dir_all(&folder).unwrap();
    let mark = |i: usize| folder.join(format!("live-{i:08}.lock"));
    let old = std::time::SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
    for i in 0..300 {
        let f = std::fs::File::create(mark(i)).unwrap();
        if i < 200 {
            f.set_modified(old).unwrap();
        }
    }
    together(&mut host, Do::Share);
    assert_eq!(find::here(&host.config_dir).len(), 1);
    assert!((0..200).all(|i| !mark(i).exists()) && (200..300).all(|i| mark(i).exists()));
}
