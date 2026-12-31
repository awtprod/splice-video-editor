//! Working together as it is seen and clicked: the window, the members, and the others' marks on
//! the timeline.

mod common;

use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, screens, shoot, step_until};
use common::pipe::Client;
use common::stand::{clips, with_clips};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::json;
use splice_app::app::{SpliceApp, Startup};
use splice_app::commands::Command;
use splice_app::dialogs::{Dialog, Then};
use splice_app::mcp::alone;
use splice_app::together::tools::{AsAgent, Want};
use splice_app::together::{Do, find};
use splice_model::Time;

fn both(
    h: &mut Harness<'_, SpliceApp>,
    guest: &mut SpliceApp,
    what: &str,
    done: impl Fn(&SpliceApp, &SpliceApp) -> bool,
) {
    let late = Instant::now() + Duration::from_secs(60);
    while !done(h.state(), guest) {
        assert!(Instant::now() < late, "{what} did not happen");
        h.step();
        guest.unseen_frame(&egui::Context::default(), false);
        guest.run_pending();
        std::thread::sleep(Duration::from_millis(3));
    }
}

#[track_caller]
fn click(h: &mut Harness<'_, SpliceApp>, label: &str) {
    h.get_by_label(label).click();
    h.step();
    h.step();
}

fn members(a: &SpliceApp) -> usize {
    a.together.at.as_ref().map_or(0, |at| at.members.len())
}

#[test]
fn a_project_is_shared_with_a_click_and_everybody_is_seen() {
    let dir = common::scratch("together-ui");
    let mut maker = with_clips(&dir);
    let film = dir.join("Harbour film.splice");
    maker.doc.save(Some(&film)).expect("saved");
    drop(maker);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.prefs.together.name = "Anna".into();
    app.run(Command::Open(film)).expect("opened");
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "its media", |a| a.prober.pending() == 0);
    click(&mut h, "Window");
    click(&mut h, "Work together…");
    assert!(h.state().together.open);
    h.step();
    shoot(&mut h, "together-1-before");
    click(&mut h, "Share this project");
    step_until(&mut h, "being shared", |a| a.together.at.is_some());
    h.step();
    shoot(&mut h, "together-2-shared");

    // Somebody else joins from another window, and an AI agent.
    let config = h.state().config_dir.clone();
    let mut guest = common::app(&dir);
    guest.prefs.together.name = "Ben".into();
    let to = find::here(&config)[0].invitation.clone();
    guest.run(Command::Together(Do::Join(Box::new(to)))).expect("asked");
    both(&mut h, &mut guest, "joining", |a, g| members(a) == 2 && g.together.at.is_some());
    let v1 = clips(&guest, "V1");
    let (mut agent, input, output) = Client::new();
    let ids = v1.clone();
    let work = std::thread::spawn(move || {
        let startup = Startup { config_dir: Some(config), ..Startup::default() };
        let who = AsAgent::new(Want::Here, Some("Claude Code".into()));
        alone::join(startup, None, false, who, input, output)
    });
    let calls = std::thread::spawn(move || {
        let clip = ids[2].clone();
        agent
            .call("claim_work", json!({ "what": "tighten the last scene", "clips": [clip], "from": 4.0, "to": 6.0 }))
            .expect("taken on");
        agent.call("split", json!({ "at": [5.0], "clips": [clip] })).expect("cut");
        agent
    });
    both(&mut h, &mut guest, "the agent's work", |_, _| calls.is_finished());
    let agent = calls.join().unwrap();
    guest.selection = [v1[0].as_str().into()].into();
    guest.doc.editor.selected = Some(v1[0].as_str().into());
    guest.run(Command::Seek(Time::from_secs_f64(1.0).unwrap())).expect("elsewhere");
    let there = guest.doc.editor.time;
    // (An agent has no playhead: it is where it changed something last.)
    let last = guest.doc.project().clip(&v1[2]).unwrap().start;
    let sees = move |a: &SpliceApp| {
        let at = |t: Time| a.together.at.as_ref().unwrap().members.iter().any(|m| m.place.time == t);
        at(there) && at(last)
    };
    both(&mut h, &mut guest, "their being seen", |a, g| {
        sees(a) && a.doc.project().clips.len() == g.doc.project().clips.len()
    });
    h.step();
    shoot(&mut h, "together-3-others");
    h.get_by_label("Copy the command for Claude Code");
    h.get_by_label("Remove Ben");

    // To where somebody is; and without somebody.
    click(&mut h, "Go to Ben");
    assert_eq!(h.state().doc.editor.time, there);
    click(&mut h, "Close");
    assert!(!h.state().together.open);
    h.step();
    shoot(&mut h, "together-4-timeline");
    // (Every member is a button at the end of the menu bar.)
    click(&mut h, "Claude Code, AI agent");
    assert!(h.state().together.open);
    h.step();
    click(&mut h, "Remove Ben");
    both(&mut h, &mut guest, "being gone", |a, g| members(a) == 2 && g.together.at.is_none());

    click(&mut h, "Stop sharing");
    assert!(h.state().together.at.is_none());
    drop(agent);
    work.join().unwrap().expect("a clean end");
    eprintln!("pictures in {}", screens().display());
}

/// A window that shares a saved project of three clips, and somebody else in it.
fn shared(name: &str) -> Option<(Harness<'static, SpliceApp>, SpliceApp)> {
    let dir = common::scratch(name);
    let (mut app, rs) = gpu_app(&dir)?;
    let mut maker = with_clips(&dir);
    maker.doc.save(Some(&dir.join("film.splice"))).expect("saved");
    app.run(Command::Open(dir.join("film.splice"))).expect("opened");
    app.run(Command::Together(Do::Share)).expect("shared");
    let mut h = harness(app, Some(rs), [1280.0, 800.0]);
    let mut guest = common::app(&dir);
    let to = find::here(&h.state().config_dir)[0].invitation.clone();
    guest.run(Command::Together(Do::Join(Box::new(to)))).expect("asked");
    both(&mut h, &mut guest, "joining", |a, g| members(a) == 2 && g.together.at.is_some());
    Some((h, guest))
}

fn delete_the_first(app: &mut SpliceApp) {
    let clip = clips(app, "V1")[0].as_str().into();
    app.run(Command::Delete { ids: vec![clip], ripple: false }).expect("deleted");
}

/// What others do while a dialog asks what comes next is asked about too.
#[test]
fn a_new_project_waits_for_what_others_have_done_meanwhile() {
    let Some((mut h, mut guest)) = shared("together-new") else { return };
    h.state_mut().ask_new_project();
    h.step();
    delete_the_first(&mut guest);
    both(&mut h, &mut guest, "the other's work", |a, _| a.doc.dirty());
    click(&mut h, "Create");
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(_))), "it is not gone without a question");
    assert_eq!(clips(h.state(), "V1").len(), 2);
    h.step();
    click(&mut h, "Don't save");
    step_until(&mut h, "the new one", |a| a.doc.project().clips.is_empty());
    assert!(h.state().together.at.is_none());
    both(&mut h, &mut guest, "being told", |_, g| g.together.at.is_none());
    assert_eq!(clips(&guest, "V1").len(), 2);
}

/// The question about unsaved work was answered before a timeline of another program is looked into:
/// that was before the others went on.
#[test]
fn a_project_of_another_program_waits_for_it_too() {
    let Some((mut h, mut guest)) = shared("together-foreign") else { return };
    let path = std::path::PathBuf::from("/none/timeline.prproj");
    let (kind, name) = (splice_app::interchange::Kind::Premiere, "timeline".into());
    let found = splice_app::interchange::Inspected {
        path: path.clone(),
        kind,
        name,
        sequences: vec!["One".into()],
        warnings: vec![],
    };
    let a = h.state_mut();
    (a.open_settled, a.dialog) = (Some(path), Some(Dialog::ForeignPick(Box::new(found), 0)));
    h.step();
    delete_the_first(&mut guest);
    both(&mut h, &mut guest, "the other's work", |a, _| a.doc.dirty());
    click(&mut h, "Open");
    assert!(
        matches!(h.state().dialog, Some(Dialog::Unsaved(Then::OpenForeign(..)))),
        "it is not gone without a question"
    );
    assert_eq!(clips(h.state(), "V1").len(), 2);
}

/// The window is closed while the pointer is held down, so that nothing has come in for a moment.
#[test]
fn a_window_that_is_closed_asks_about_what_others_did_last() {
    let Some((mut h, mut guest)) = shared("together-close") else { return };
    let pos = egui::pos2(640.0, 790.0);
    let button = egui::PointerButton::Primary;
    let pointer = |pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() };
    h.input_mut().events.extend([egui::Event::PointerMoved(pos), pointer(true)]);
    h.step();
    let did = |a: &SpliceApp| a.together.at.as_ref().map_or(0, |at| at.did.len());
    delete_the_first(&mut guest);
    both(&mut h, &mut guest, "the word that it counts", |_, g| did(g) == 1);
    assert!(did(h.state()) == 0 && !h.state().doc.dirty());
    h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.push(egui::ViewportEvent::Close);
    h.step();
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(Then::Quit))), "it is not gone without a question");
    assert!(!h.state().allow_close);
    assert_eq!(clips(h.state(), "V1").len(), 2);
}

/// The question about unsaved work may stay open while the others go on: what it asks about is said.
#[test]
fn the_question_about_unsaved_work_says_what_others_have_done_since() {
    let Some((mut h, mut guest)) = shared("together-asks") else { return };
    delete_the_first(h.state_mut());
    both(&mut h, &mut guest, "the host's work", |a, g| clips(a, "V1") == clips(g, "V1"));
    h.state_mut().request_quit();
    h.step();
    let since = |h: &Harness<'_, SpliceApp>, times: &str| {
        let line = format!("Others have changed it {times} since this was asked. That is lost too if you do not save.");
        h.query_by_label(&line).is_some()
    };
    assert!(h.query_by_label_contains("since this was asked").is_none());
    for (n, times) in [(1, "once"), (2, "2 times")] {
        delete_the_first(&mut guest);
        both(&mut h, &mut guest, "the other's work", |a, g| {
            clips(a, "V1").len() == 2 - n && clips(g, "V1").len() == 2 - n
        });
        h.step();
        assert!(since(&h, times), "{times}");
    }
    shoot(&mut h, "together-unsaved-question");
    // Asked anew, it is about all of it.
    click(&mut h, "Cancel");
    h.state_mut().request_quit();
    h.step();
    assert!(h.query_by_label_contains("since this was asked").is_none());
}

/// Exports that are not finished are asked about last, and that question may stay open for long:
/// what others do meanwhile is not lost with it, also when the work until then was not to be saved.
#[test]
fn what_others_do_while_exports_are_asked_about_is_asked_about_again() {
    let Some((mut h, mut guest)) = shared("together-exports") else { return };
    let dir = h.state().doc.base_dir().expect("saved").to_path_buf();
    // (Long enough that it is not made before all is asked.)
    let long = dir.join("long.mov");
    let short = common::media(&dir).h264;
    let args = ["-stream_loop", "119", "-i", short.to_str().unwrap(), "-c", "copy", long.to_str().unwrap()];
    splice_testmedia::ffmpeg(&args);
    let app = h.state_mut();
    app.run(Command::Import(vec![long.clone()])).expect("import");
    common::wait_probes(app);
    app.run(Command::OpenSource(common::media_id(app, &long))).expect("opened");
    app.run(Command::Place(splice_model::edit::ops::PlaceMode::Append)).expect("placed");
    let mut settings = splice_app::export::ExportSettings::new("a", &dir);
    settings.preset = "prores_proxy".into();
    app.queue_export(settings).expect("queued");
    delete_the_first(app);
    both(&mut h, &mut guest, "the host's work", |a, g| clips(a, "V1") == clips(g, "V1"));
    h.state_mut().request_quit();
    h.step();
    h.step();
    click(&mut h, "Don't save");
    assert!(matches!(h.state().dialog, Some(Dialog::QueueQuit)), "{:?}", h.state().queue.jobs[0].state);
    delete_the_first(&mut guest);
    both(&mut h, &mut guest, "the other's work", |a, g| clips(a, "V1").len() == 2 && clips(g, "V1").len() == 2);
    let pause = |h: &mut Harness<'_, SpliceApp>| (0..9).for_each(|_| h.step());
    pause(&mut h);
    click(&mut h, "Quit and keep them");
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(Then::Quit))), "it is not gone without a question");
    assert!(!h.state().allow_close && !h.state().discard_on_exit);
    h.step();
    // Now that is not to be saved either, and nobody does anything more.
    click(&mut h, "Don't save");
    pause(&mut h);
    click(&mut h, "Quit and keep them");
    assert!(h.state().allow_close, "it closes");
    both(&mut h, &mut guest, "being told", |_, g| g.together.at.is_none());
    assert_eq!(clips(&guest, "V1").len(), 2);
}

#[test]
fn a_shared_project_is_joined_from_the_list() {
    let dir = common::scratch("together-list");
    let mut host = with_clips(&dir);
    host.prefs.together.name = "Anna".into();
    host.run(Command::SaveAs(dir.join("Harbour film.splice"))).expect("saved");
    common::settle(&mut host);
    host.run(Command::Together(Do::Share)).expect("shared");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.prefs.together.name = "Ben".into();
    app.run(Command::Together(Do::Show)).expect("shown");
    let mut h = harness(app, Some(rs), [1280.0, 800.0]);
    h.step();
    shoot(&mut h, "together-5-list");
    click(&mut h, "Join Harbour film");
    both(&mut h, &mut host, "joining", |a, _| a.together.at.is_some());
    h.step();
    shoot(&mut h, "together-6-guest");
    assert_eq!(h.state().doc.project().clips.len(), host.doc.project().clips.len());
    // Nothing is asked when it is left, and the copy is the user's own.
    click(&mut h, "Leave the project");
    assert!(h.state().together.at.is_none() && h.state().doc.dirty());
    both(&mut h, &mut host, "being gone", |_, host| members(host) == 1);
}
