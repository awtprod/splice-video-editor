//! One project that several windows and AI agents work in at the same time.

mod common;

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::pipe::Client;
use common::stand::{clips, with_clips};
use serde_json::{Value, json};
use splice_app::app::{SpliceApp, Startup};
use splice_app::commands::Command;
use splice_app::keymap::Action;
use splice_app::mcp::alone;
use splice_app::together::tools::{AsAgent, Want};
use splice_app::together::{Do, find};
use splice_model::{Time, ValidProject};
use splice_together::line::Invitation;

const SOON: Duration = Duration::from_secs(30);

/// Lets every window work until `done`.
#[track_caller]
fn until(apps: &mut [&mut SpliceApp], what: &str, mut done: impl FnMut(&mut [&mut SpliceApp]) -> bool) {
    let late = Instant::now() + SOON;
    while !done(apps) {
        let said: Vec<_> = apps.iter().map(|a| a.status.as_ref().map(|s| s.text.clone())).collect();
        assert!(Instant::now() < late, "{what} did not happen: {said:?}");
        for app in apps.iter_mut() {
            app.unseen_frame(&egui::Context::default(), false);
            app.run_pending();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The whole project as `app` has it.
fn root(app: &SpliceApp) -> ValidProject {
    app.doc.root_project().expect("it writes back")
}

/// Until all have the same project, with nothing under way.
#[track_caller]
fn same(apps: &mut [&mut SpliceApp]) {
    let mut still = 0;
    until(apps, "all having the same", |apps| {
        let first = root(apps[0]);
        let level = apps.iter().all(|a| splice_model::edit::same_project(&first, &root(a)));
        still = if level { still + 1 } else { 0 };
        still > 20
    });
}

fn together(app: &mut SpliceApp, what: Do) {
    app.run(Command::Together(what)).expect("it is done");
}

/// Another window that has joined the project `host` shares.
fn joined(dir: &Path, host: &mut SpliceApp) -> SpliceApp {
    let mut app = common::app(dir);
    app.prefs.together.name = "Guest".into();
    let all = find::here(&app.config_dir);
    assert_eq!(all.len(), 1, "{all:?}");
    together(&mut app, Do::Join(Box::new(all[0].invitation.clone())));
    until(&mut [host, &mut app], "joining", |apps| apps[1].together.at.is_some());
    app
}

fn sharing(dir: &Path) -> SpliceApp {
    let mut app = with_clips(dir);
    app.prefs.together.name = "Host".into();
    together(&mut app, Do::Share);
    app
}

fn start(app: &SpliceApp, clip: &str) -> f64 {
    app.doc.project().clip(clip).unwrap_or_else(|| panic!("no clip {clip}")).start.as_secs_f64()
}

fn said(app: &SpliceApp) -> String {
    app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
}

fn split(app: &mut SpliceApp, at: f64) {
    app.doc.editor.time = app.doc.project().frame_rate.snap(Time::from_secs_f64(at).unwrap());
    app.selection.clear();
    app.run(Command::Action(Action::AddEditAll)).expect("split");
}

#[test]
fn two_windows_edit_one_project_and_each_undoes_its_own() {
    let dir = common::scratch("together-two");
    let mut host = sharing(&dir);
    assert_eq!(find::here(&host.config_dir)[0].name, "Untitled");
    let mut guest = joined(&dir, &mut host);
    let names =
        |a: &SpliceApp| a.together.at.as_ref().unwrap().members.iter().map(|m| m.name.clone()).collect::<Vec<_>>();
    until(&mut [&mut host, &mut guest], "knowing one another", |a| names(a[0]) == ["Host", "Guest"]);
    assert_eq!(names(&guest), ["Host", "Guest"]);
    let v1 = clips(&host, "V1");
    assert_eq!(clips(&guest, "V1"), v1);
    assert!(!guest.doc.dirty() && guest.doc.path.is_none(), "it is kept elsewhere");
    common::wait_probes(&mut guest);
    assert!(guest.probed.len() >= 3, "its media is known here too");

    // Both cut at the same moment: what they make has names of its own in both.
    split(&mut host, 0.5);
    let at = start(&guest, &v1[2]) + 0.5;
    split(&mut guest, at);
    same(&mut [&mut host, &mut guest]);
    assert_eq!(clips(&host, "V1").len(), v1.len() + 2);

    // Undo takes back one's own, wherever the other has been since.
    host.run(Command::Action(Action::Undo)).expect("undo");
    same(&mut [&mut host, &mut guest]);
    let left = clips(&guest, "V1");
    assert_eq!(left.len(), v1.len() + 1);
    assert_eq!(guest.doc.editor.undo_depth(), 1);
    guest.run(Command::Action(Action::Undo)).expect("undo");
    same(&mut [&mut host, &mut guest]);
    assert_eq!(clips(&host, "V1"), v1);
    let _ = guest.run(Command::Action(Action::Undo));
    same(&mut [&mut host, &mut guest]);
    assert_eq!(clips(&host, "V1"), v1, "the host's clips are not the guest's to undo");

    // The last to change the same thing at the same moment is told, and has what the first made of it.
    let id: splice_model::ClipId = v1[0].as_str().into();
    let volume = |v: f64| Command::Action(if v > 0.0 { Action::ToggleEnabled } else { Action::Delete });
    for app in [&mut host, &mut guest] {
        app.selection = [id.clone()].into();
        app.doc.editor.selected = Some(id.clone());
    }
    host.run(volume(0.0)).expect("deleted");
    guest.run(volume(1.0)).expect("switched off");
    same(&mut [&mut host, &mut guest]);
    assert!(guest.doc.project().clip(&id).is_none());
    assert!(said(&guest).contains("was not kept"), "{}", said(&guest));

    // Who leaves has a copy of their own; who shares it goes on.
    together(&mut guest, Do::Leave);
    assert!(guest.doc.dirty() && guest.together.at.is_none());
    until(&mut [&mut host, &mut guest], "being gone", |a| names(a[0]) == ["Host"]);
    let kept = root(&guest);
    let done = |a: &SpliceApp| a.together.at.as_ref().unwrap().did.len();
    let before = done(&host);
    let at = start(&host, &v1[1]) + 0.5;
    split(&mut host, at);
    until(&mut [&mut host, &mut guest], "the host's work", |a| done(a[0]) > before);
    assert_eq!(root(&guest), kept);
    together(&mut host, Do::Leave);
    assert!(find::here(&host.config_dir).is_empty(), "nobody is invited any more");
}

#[test]
fn a_save_is_made_where_the_project_is_kept() {
    let dir = common::scratch("together-save");
    let mut host = sharing(&dir);
    let mut guest = joined(&dir, &mut host);
    split(&mut guest, 0.5);
    same(&mut [&mut host, &mut guest]);
    // It has no file yet: that is for the host to say.
    guest.run(Command::Save).expect("asked");
    until(&mut [&mut host, &mut guest], "an answer", |a| said(a[1]).contains("not saved"));
    assert!(said(&host).contains("Guest wants to save"), "{}", said(&host));
    let file = dir.join("film.splice");
    host.run(Command::SaveAs(file.clone())).expect("saved");
    until(&mut [&mut host, &mut guest], "the file's name", |a| a[1].doc.source_path.as_ref() == Some(&file));
    assert_eq!(guest.doc.title(), "film (shared)");
    assert_eq!(find::here(&host.config_dir)[0].name, "film");

    split(&mut guest, 1.0);
    same(&mut [&mut host, &mut guest]);
    assert!(host.doc.dirty() && !guest.doc.dirty());
    guest.run(Command::Save).expect("asked");
    until(&mut [&mut host, &mut guest], "being saved", |a| said(a[1]).contains("The project is saved"));
    assert!(!host.doc.dirty());
    let on_disk = splice_app::document::Document::open(&file).expect("it opens");
    assert_eq!(on_disk.project().to_project(), root(&guest).to_project());

    // Nobody else writes it.
    let refused = guest.run(Command::SaveAs(dir.join("mine.splice"))).unwrap_err();
    assert!(refused.contains("leave it first"), "{refused}");
    together(&mut guest, Do::Leave);
    let refused = guest.run(Command::SaveAs(file)).unwrap_err();
    assert!(refused.contains("this is a copy of"), "{refused}");
    guest.run(Command::SaveAs(dir.join("mine.splice"))).expect("their own");
    common::settle(&mut guest);
    assert!(dir.join("mine.splice").is_file() && !guest.doc.dirty());
}

#[test]
fn others_work_in_and_around_a_nest_that_is_open() {
    let dir = common::scratch("together-nests");
    let mut host = with_clips(&dir);
    let v1 = clips(&host, "V1");
    host.selection = v1[1..].iter().map(|c| c.as_str().into()).collect();
    host.nest_selection("Inside").expect("a nest");
    let nest = host.doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    host.prefs.together.name = "Host".into();
    together(&mut host, Do::Share);
    let mut guest = joined(&dir, &mut host);
    let count = |a: &SpliceApp| a.together.at.as_ref().unwrap().did.len();

    // To look into a nest changes nothing for anybody.
    guest.enter_nest(&nest).expect("into it");
    let inside = clips(&guest, "V1");
    same(&mut [&mut host, &mut guest]);
    assert_eq!(count(&host), 0);

    // Both work in it, the host from inside as well, and somebody around it.
    split(&mut guest, 0.5);
    same(&mut [&mut host, &mut guest]);
    host.enter_nest(&nest).expect("into it");
    assert_eq!(clips(&host, "V1").len(), inside.len() + 1);
    split(&mut host, 1.5);
    same(&mut [&mut host, &mut guest]);
    assert_eq!(clips(&guest, "V1"), clips(&host, "V1"));
    host.exit_nest().expect("out of it");
    split(&mut host, 0.25);
    same(&mut [&mut host, &mut guest]);
    let done = count(&host);

    // Leaving it writes back what was done here, and no step takes back what the other did.
    assert_eq!(guest.doc.nests.len(), 1);
    guest.exit_nest().expect("out of it");
    same(&mut [&mut host, &mut guest]);
    assert_eq!(count(&host), done, "all of it had been sent");
    assert_eq!(guest.doc.editor.undo_depth(), 1);
    guest.run(Command::Action(Action::Undo)).expect("undo");
    same(&mut [&mut host, &mut guest]);
    let nested =
        |a: &SpliceApp| a.doc.project().media_by_id(&nest).unwrap().nested_project.as_ref().unwrap().clips.len();
    host.enter_nest(&nest).expect("into it");
    host.exit_nest().expect("out of it");
    let was = nested(&host);
    assert_eq!(was, nested(&guest));
    assert_eq!(clips(&guest, "V1").len(), 3, "the cut around it is the host's");

    // A nest that others only worked in leaves no step behind.
    guest.enter_nest(&nest).expect("into it");
    host.enter_nest(&nest).expect("into it");
    split(&mut host, 0.75);
    same(&mut [&mut host, &mut guest]);
    let depth = guest.doc.nests[0].parent.undo_depth();
    guest.exit_nest().expect("out of it");
    assert_eq!(guest.doc.editor.undo_depth(), depth);
    host.exit_nest().expect("out of it");
    same(&mut [&mut host, &mut guest]);

    // It is deleted while the guest is in it, with something done there a moment ago.
    guest.enter_nest(&nest).expect("into it");
    split(&mut guest, 0.4);
    same(&mut [&mut host, &mut guest]);
    let all: Vec<splice_model::ClipId> =
        clips(&host, "V1").iter().chain(&clips(&host, "A1")).map(|c| c.as_str().into()).collect();
    host.selection = all.into_iter().collect();
    host.run(Command::Action(Action::Delete)).expect("deleted");
    host.run(Command::RemoveMedia(vec![nest.clone()])).expect("its item too");
    until(&mut [&mut host, &mut guest], "being out of it", |a| a[1].doc.nests.is_empty());
    same(&mut [&mut host, &mut guest]);
    assert!(said(&guest).contains("“Inside”"), "{}", said(&guest));
    assert!(guest.doc.project().media_by_id(&nest).is_none());
}

/// Passes on what goes between a guest and a host, until it is cut.
struct Wire {
    port: u16,
    ends: Arc<Mutex<Vec<TcpStream>>>,
}

impl Wire {
    fn to(port: u16) -> Wire {
        let door = TcpListener::bind("127.0.0.1:0").unwrap();
        let wire = Wire { port: door.local_addr().unwrap().port(), ends: Arc::default() };
        let ends = wire.ends.clone();
        std::thread::spawn(move || {
            for one in door.incoming().flatten() {
                let Ok(other) = TcpStream::connect(("127.0.0.1", port)) else { continue };
                for (mut from, mut to) in [(one.try_clone().unwrap(), other.try_clone().unwrap()), (other, one)] {
                    ends.lock().unwrap().push(from.try_clone().unwrap());
                    std::thread::spawn(move || {
                        let mut some = [0; 4096];
                        while let Ok(n @ 1..) = from.read(&mut some) {
                            if to.write_all(&some[..n]).is_err() {
                                break;
                            }
                        }
                        let _ = to.shutdown(Shutdown::Both);
                    });
                }
            }
        });
        wire
    }

    fn cut(&self) {
        self.ends.lock().unwrap().drain(..).for_each(|s| drop(s.shutdown(Shutdown::Both)));
    }
}

#[test]
fn a_lost_line_is_found_again_and_what_was_done_meanwhile_is_kept() {
    let dir = common::scratch("together-lost");
    let mut host = sharing(&dir);
    let mut invitation: Invitation = find::here(&host.config_dir)[0].invitation.clone();
    let wire = Wire::to(invitation.port);
    invitation.port = wire.port;
    let mut guest = common::app(&dir);
    together(&mut guest, Do::Join(Box::new(invitation)));
    until(&mut [&mut host, &mut guest], "joining", |a| a[1].together.at.is_some());
    let v1 = clips(&host, "V1");
    split(&mut guest, 0.5);
    same(&mut [&mut host, &mut guest]);

    wire.cut();
    until(&mut [&mut host, &mut guest], "being noticed", |a| a[1].together.at.as_ref().unwrap().is_lost());
    assert!(guest.doc.dirty(), "nobody else has what is done now");
    split(&mut guest, 1.0);
    let at = start(&host, &v1[2]) + 0.5;
    split(&mut host, at);
    until(&mut [&mut host, &mut guest], "being back", |a| !a[1].together.at.as_ref().unwrap().is_lost());
    same(&mut [&mut host, &mut guest]);
    assert_eq!(clips(&host, "V1").len(), v1.len() + 3);
    assert!(!guest.doc.dirty());
    // Its new things still have names that nobody else gives.
    split(&mut guest, 1.25);
    split(&mut host, 0.25);
    same(&mut [&mut host, &mut guest]);
    assert_eq!(clips(&host, "V1").len(), v1.len() + 5);

    // The host stops: the guest is told, and what they have is theirs.
    together(&mut host, Do::Leave);
    until(&mut [&mut host, &mut guest], "being told", |a| a[1].together.at.is_none());
    assert!(guest.doc.dirty() && said(&guest).contains("not shared any more"), "{}", said(&guest));
}

#[test]
fn another_project_opened_ends_it_and_closing_leaves_nothing_behind() {
    let dir = common::scratch("together-ends");
    let mut host = sharing(&dir);
    let mut guest = joined(&dir, &mut host);
    split(&mut guest, 0.5);
    // Closed at once: what was just done still gets there, and there is nothing to recover.
    guest.on_exit();
    drop(guest);
    until(&mut [&mut host], "the last word", |a| a[0].together.at.as_ref().unwrap().did.len() == 1);
    assert!(splice_app::document::find_recoveries(&host.config_dir.join("autosave")).is_empty());

    let mut guest = joined(&dir, &mut host);
    host.replace_document(splice_app::document::Document::from_valid(root(&guest)));
    assert!(host.together.at.is_none() && find::here(&host.config_dir).is_empty());
    until(&mut [&mut host, &mut guest], "being told", |a| a[1].together.at.is_none());

    // An invitation that holds no more says so, and nothing that is open is touched.
    together(&mut host, Do::Share);
    let old = find::here(&host.config_dir)[0].invitation.clone();
    together(&mut host, Do::Leave);
    let before = root(&guest);
    guest.doc.saved_as(&dir.join("x.splice"), before.clone(), u64::MAX, String::new());
    together(&mut guest, Do::Join(Box::new(old)));
    until(&mut [&mut host, &mut guest], "being refused", |a| a[1].dialog.is_some());
    assert_eq!(root(&guest), before);
    assert_eq!(guest.doc.editor.edit_block, None);
}

/// Three windows at once, in and out of nested sequences, doing whatever comes to mind.
#[test]
fn whatever_three_do_they_end_with_the_same_project() {
    let seeds = std::env::var("SPLICE_TOGETHER_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(6u64);
    let from = std::env::var("SPLICE_TOGETHER_FROM").ok().and_then(|s| s.parse().ok()).unwrap_or(1u64);
    let dir = common::scratch("together-random");
    let media = common::media(&dir);
    for seed in from..from + seeds {
        let mut host = common::app(&dir);
        host.run(Command::Import(vec![media.prores.clone(), media.tone.clone()])).expect("import");
        common::wait_probes(&mut host);
        let id = common::media_id(&host, &media.prores);
        for _ in 0..3 {
            common::stand::call(&mut host, "add_clip", json!({ "media": id.as_str(), "mode": "append" }));
        }
        together(&mut host, Do::Share);
        let (one, two) = (joined(&dir, &mut host), joined(&dir, &mut host));
        let mut all = [host, one, two];
        let mut n = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut dice = move |of: usize| {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            (n % of.max(1) as u64) as usize
        };
        let mut log = Vec::new();
        for _ in 0..90 {
            let (i, what) = (dice(3), dice(13));
            let app = &mut all[i];
            let ids: Vec<splice_model::ClipId> = app.doc.project().clips.iter().map(|c| c.id.clone()).collect();
            let some: Vec<_> = (0..1 + dice(2)).filter_map(|_| ids.get(dice(ids.len())).cloned()).collect();
            let end = app.doc.project().timeline_end().as_secs_f64();
            let at = Time::from_secs_f64(end * dice(1000) as f64 / 1000.0).unwrap();
            app.selection = some.iter().cloned().collect();
            app.doc.editor.selected = some.first().cloned();
            app.doc.editor.time = app.doc.project().frame_rate.snap(at);
            let nests: Vec<_> =
                app.doc.project().media.iter().filter(|m| m.nested_project.is_some()).map(|m| m.id.clone()).collect();
            let action = |a: Action| Command::Action(a);
            let did = match what {
                0..=2 => app.run(action(Action::AddEditAll)),
                3 => app.run(Command::Delete { ids: some, ripple: dice(2) == 0 }),
                4 => app.run(action(Action::ToggleEnabled)),
                5 | 6 => app.run(action(Action::Undo)),
                7 => app.run(action(Action::Redo)),
                8 => app.nest_selection("In"),
                9 | 10 => nests.get(dice(nests.len())).cloned().map_or(Ok(()), |m| app.enter_nest(&m)),
                11 => app.exit_nest().map(|_| ()),
                _ => app.run(action(Action::Duplicate)),
            };
            log.push(format!("{i}: {what} {:?}", did.err()));
            // (Some of what is done crosses on the way.)
            for app in &mut all {
                if dice(3) > 0 {
                    app.unseen_frame(&egui::Context::default(), false);
                }
            }
        }
        let [a, b, c] = &mut all;
        let ends = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| same(&mut [a, b, c])));
        assert!(ends.is_ok(), "seed {seed}: {log:#?}");
        for app in &mut all {
            let was = root(app);
            app.exit_to_depth(0).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            let left = splice_model::change::Change::between(&was, &root(app));
            assert!(left.is_empty(), "seed {seed}: leaving a nest changed {left:?}\n{log:#?}");
        }
    }
}

/// An AI agent that has joined what is shared with these settings.
fn agent(config: &Path, name: &str) -> (Client, std::thread::JoinHandle<Result<(), String>>) {
    let (c, input, output) = Client::new();
    let config = config.to_path_buf();
    let who = AsAgent::new(Want::Here, Some(name.into()));
    let work = move || {
        let startup = Startup { config_dir: Some(config), ..Startup::default() };
        alone::join(startup, None, false, who, input, output)
    };
    (c, std::thread::spawn(work))
}

/// Has the windows run while agents work.
fn meanwhile<T: Send + 'static>(apps: &mut [&mut SpliceApp], work: impl FnOnce() -> T + Send + 'static) -> T {
    let t = std::thread::spawn(work);
    until(apps, "the agents' work", |_| t.is_finished());
    t.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
}

/// What a tool answered, and what others did since.
fn parts(got: Result<Value, String>) -> (Value, String) {
    match got.expect("it is done") {
        Value::String(s) => match s.split_once("\n\nSince your last call") {
            Some((a, b)) => (serde_json::from_str(a).unwrap_or(json!(a)), b.into()),
            None => (json!(s), String::new()),
        },
        v => (v, String::new()),
    }
}

#[test]
fn agents_and_people_work_in_one_project() {
    let dir = common::scratch("together-agents");
    let mut host = sharing(&dir);
    let config = host.config_dir.clone();
    let mut guest = joined(&dir, &mut host);
    let v1 = clips(&host, "V1");
    let (mut one, ta) = agent(&config, "Cutter");
    let (mut two, tb) = agent(&config, "Titler");

    let ids = v1.clone();
    let (mut one, mut two) = meanwhile(&mut [&mut host, &mut guest], move || {
        let names = one.ask("tools/list", json!({}))["result"]["tools"].clone();
        let has = |n: &str| names.as_array().unwrap().iter().filter(|t| t["name"] == n).count();
        assert_eq!(
            (has("work_together"), has("claim_work"), has("save_project"), has("wait_for_exports")),
            (1, 1, 1, 1)
        );
        assert_eq!((has("open_project"), has("save_to_premiere"), has("show")), (0, 0, 0));
        let about = one.ask("initialize", json!({ "protocolVersion": "2025-06-18", "clientInfo": { "name": "x" } }));
        assert!(about["result"]["instructions"].as_str().unwrap().contains("work_together first"));

        let (v, _) = parts(two.call("work_together", json!({})));
        let there: Vec<&str> = v["members"].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap()).collect();
        assert!(["Host", "Guest", "Titler"].iter().all(|n| there.contains(n)), "{v}");

        // One takes something on; the other is kept off it, and told by whom.
        let (v, _) = parts(
            one.call("claim_work", json!({ "what": "tighten the start", "clips": [ids[0]], "from": 0, "to": 1.5 })),
        );
        let claim = v["claim"].as_u64().expect("a number");
        let e = two.call("claim_work", json!({ "what": "titles", "from": 1.0, "to": 3.0 })).unwrap_err();
        assert!(e.contains("Cutter") && e.contains("tighten the start"), "{e}");
        let e = two.call("delete_clips", json!({ "clips": [ids[0]], "ripple": false })).unwrap_err();
        assert!(e.contains("Cutter") && e.contains("not kept"), "{e}");
        assert!(e.contains("belongs to work"), "{e}");

        // Both work on, each on their own.
        parts(one.call("split", json!({ "at": [0.5], "clips": [ids[0]] })));
        let (_, news) = parts(two.call("list_clips", json!({})));
        assert!(news.contains("Cutter (AI)"), "{news}");
        parts(one.call("release_work", json!({ "claim": claim })));
        (one, two)
    });
    same(&mut [&mut host, &mut guest]);
    assert_eq!(clips(&host, "V1").len(), v1.len() + 1);
    let who = |a: &SpliceApp| a.together.at.as_ref().unwrap().did.back().map(|d| (d.name.clone(), d.agent)).unwrap();
    assert_eq!(who(&guest), ("Cutter".into(), true));

    // A person moves a clip an agent knows from before: a cut meant for it is not made elsewhere.
    let last = v1[2].clone();
    let was = start(&host, &last);
    host.run(Command::Action(Action::GoStart)).expect("to the start");
    guest.selection = [last.as_str().into()].into();
    guest.doc.editor.selected = Some(last.as_str().into());
    guest.run(Command::Action(Action::Delete)).expect("deleted");
    same(&mut [&mut host, &mut guest]);
    let before = root(&host);
    let id = last.clone();
    let (mut one, mut two) = meanwhile(&mut [&mut host, &mut guest], move || {
        let e = one
            .call("remove_ranges", json!({ "ranges": [{ "from": was + 0.2, "to": was + 0.4 }], "ripple": true }))
            .unwrap_err();
        assert!(e.contains("Nothing was done") && e.contains("Guest: removed"), "{e}");
        assert!(e.contains("Since your last call"), "{e}");
        // Where nothing has changed it goes on, and is told all the same.
        let (_, news) = parts(two.call("add_marker", json!({ "at": 0.2, "name": "Here" })));
        assert!(news.contains("Guest"), "{news}");
        let e = two.call("delete_clips", json!({ "clips": [id], "ripple": false })).unwrap_err();
        assert!(!e.contains("Since your last call"), "told once: {e}");
        (one, two)
    });
    same(&mut [&mut host, &mut guest]);
    assert_eq!(root(&host).clips.len(), before.clips.len(), "nobody cut anything");
    assert_eq!(root(&host).markers.as_ref().unwrap().len(), 1);

    // An agent takes back its own and nobody else's; and has the project saved.
    // (The first save is still being written when the agent asks for one.)
    let held = Arc::new(AtomicBool::new(true));
    let hold = held.clone();
    host.set_write_hook(Arc::new(move |_, _| {
        while hold.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }));
    host.run(Command::SaveAs(dir.join("film.splice"))).expect("saved");
    let (one, two) = meanwhile(&mut [&mut host, &mut guest], move || {
        parts(two.call("undo", json!({ "what": "undo" })));
        let e = two.call("undo", json!({ "what": "undo" })).unwrap_err();
        assert!(e.to_lowercase().contains("nothing"), "{e}");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            held.store(false, Ordering::Release);
        });
        assert_eq!(parts(one.call("save_project", json!({}))).0, json!("Saved."));
        (one, two)
    });
    same(&mut [&mut host, &mut guest]);
    assert!(root(&host).markers.as_ref().is_none_or(|m| m.is_empty()));
    let on_disk = splice_app::document::Document::open(&dir.join("film.splice")).expect("it opens");
    assert_eq!(on_disk.project().to_project(), root(&host).to_project());

    // They are sent away, and are told; whoever stays has the project.
    together(&mut host, Do::Agents(false));
    until(&mut [&mut host, &mut guest], "their leaving", |a| a[0].together.at.as_ref().unwrap().members.len() == 2);
    let (one, two) = meanwhile(&mut [&mut host, &mut guest], move || {
        let (mut one, two) = (one, two);
        let e = one.call("list_clips", json!({})).unwrap_err();
        assert!(e.contains("does not let AI agents"), "{e}");
        let e = one.call("list_clips", json!({})).expect_err("kept out");
        assert!(e.contains("not let in"), "{e}");
        (one, two)
    });
    // Let in again, the next call finds its own way back.
    together(&mut host, Do::Agents(true));
    let still = v1[1].clone();
    let one = meanwhile(&mut [&mut host, &mut guest], move || {
        let mut one = one;
        let (v, _) = parts(one.call("list_clips", json!({})));
        assert!(v.to_string().contains(&still), "{v}");
        one
    });
    // Sent away by name, it stays away.
    let who = host.together.at.as_ref().unwrap().members.iter().find(|m| m.agent).expect("it is in").id;
    together(&mut host, Do::Remove(who));
    until(&mut [&mut host, &mut guest], "its leaving", |a| a[0].together.at.as_ref().unwrap().members.len() == 2);
    let one = meanwhile(&mut [&mut host, &mut guest], move || {
        let mut one = one;
        for _ in 0..2 {
            let e = one.call("list_clips", json!({})).expect_err("sent away");
            assert!(e.contains("has sent you away"), "{e}");
        }
        one
    });
    assert_eq!(host.together.at.as_ref().unwrap().members.len(), 2);
    drop((one, two));
    let ended = meanwhile(&mut [&mut host, &mut guest], move || (ta.join().unwrap(), tb.join().unwrap()));
    assert_eq!(ended, (Ok(()), Ok(())));
    let kept = splice_app::document::find_recoveries(&config.join("autosave"));
    assert!(kept.is_empty(), "an agent's copy is nobody's work: {kept:?}");
}

#[test]
fn an_agent_waits_for_a_project_to_be_shared() {
    let dir = common::scratch("together-none");
    let mut host = with_clips(&dir);
    let config = host.config_dir.clone();
    let (mut c, t) = agent(&config, "Early");
    let e = c.call("get_project", json!({})).unwrap_err();
    assert!(e.contains("Ask the user to share"), "{e}");
    together(&mut host, Do::Share);
    let c = meanwhile(&mut [&mut host], move || {
        parts(c.call("get_project", json!({})));
        c
    });
    drop(c);
    meanwhile(&mut [&mut host], move || t.join().unwrap()).expect("a clean end");
}
