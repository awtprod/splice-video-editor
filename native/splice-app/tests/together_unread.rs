//! What an AI agent in a shared project has not read, where it is not in plain sight: inside a nested
//! sequence, or in more places than one.

mod common;

use common::pipe::Client;
use common::room::{agent, count, meanwhile, parts, root, sharing, until};
use common::stand::{call, clips};
use serde_json::{Value, json};
use splice_app::app::SpliceApp;
use splice_model::MediaId;
use splice_together::words::showing;

/// A shared project whose second clip is in a nested sequence, and that.
fn with_a_nest(name: &str) -> (SpliceApp, MediaId) {
    let mut host = sharing(&common::scratch(name));
    let second = clips(&host, "V1")[1].as_str().into();
    host.selection = [second].into_iter().collect();
    host.nest_selection("Inside").expect("a nest");
    let nest = root(&host).media.iter().find(|m| m.nested_project.is_some()).expect("a nest").id.clone();
    (host, nest)
}

fn reads(c: &mut Client) {
    for list in ["get_project", "list_clips", "list_media", "list_markers_and_captions"] {
        parts(c.call(list, json!({})));
    }
}

/// Does something in the window, and waits until it counts.
fn also(host: &mut SpliceApp, name: &str, args: Value) {
    let before = count(host);
    call(host, name, args);
    host.doc.editor.end_joined();
    until(&mut [host], "the host's work", |a| count(a[0]) > before);
}

/// Waits until the agent has heard of all that was done.
fn hears(host: &mut SpliceApp, mut c: Client) -> Client {
    let n = count(host);
    meanwhile(&mut [host], move || {
        let done = |c: &mut Client| parts(c.call("work_together", json!({}))).0["doneLast"].as_array().unwrap().len();
        while done(&mut c) < n {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        c
    })
}

/// A person works in a nested sequence while an agent cuts the one around it: what they have just done is
/// not taken out of the film, nor the sequence deleted, by who does not know of it.
#[test]
fn an_agent_does_not_cut_away_what_was_just_done_inside_a_nest() {
    let (mut host, nest) = with_a_nest("together-unread-nest");
    let (mut c, t) = agent(&host.config_dir, "Claude");
    let c = meanwhile(&mut [&mut host], move || (reads(&mut c), c).1);
    host.enter_nest(&nest).expect("into it");
    also(&mut host, "add_title", json!({ "text": "ANNA", "at": 0.5, "length": 0.5 }));
    let mut c = hears(&mut host, c);

    let around = root(&host);
    let shows = showing(&around, &nest)[0].clone();
    let media = around.media[0].id.to_string();
    let (at, long, clip, id) =
        (shows.start.as_secs_f64(), shows.duration.as_secs_f64(), shows.id.to_string(), nest.to_string());
    let deletes = json!({ "clips": [clip], "ripple": true });
    let last = deletes.clone();
    let mut c = meanwhile(&mut [&mut host], move || {
        let cut = |from: f64, to: f64| json!({ "ranges": [{ "from": from, "to": to }], "ripple": true });
        let over = json!({ "media": media, "mode": "overwrite", "at": at - 0.1, "track": "V1", "without_sound": true });
        for (tool, args) in [
            ("remove_ranges", cut(at - 0.1, at + long + 0.1)),
            ("remove_ranges", cut(at + 0.4, at + 0.8)),
            ("add_clip", over),
            ("delete_clips", deletes),
        ] {
            let e = c.call(tool, args).expect_err("it is stopped");
            let way = format!(
                "list_clips (of all tracks; from and to are enough where it is about a time) in the nested sequence “Inside” (you get there by open_sequence with nested “{id}”"
            );
            assert!(e.contains("Nothing was done") && e.contains("ANNA") && e.contains(&way), "{tool}: {e}");
        }
        c
    });
    assert!(root(&host) == around, "nothing of it is there");

    // What leaves it in the film is not stopped by it: to divide its clip, or to take out what is before.
    let id = nest.to_string();
    let c = meanwhile(&mut [&mut host], move || {
        parts(c.call("split", json!({ "at": [at + 0.7] })));
        parts(c.call("undo", json!({ "what": "undo" })));
        parts(c.call("remove_ranges", json!({ "ranges": [{ "from": 0.2, "to": 0.4 }], "ripple": true })));
        // And once it has read what is there, as it was told to, it does as it wants.
        parts(c.call("open_sequence", json!({ "nested": id })));
        let (list, _) = parts(c.call("list_clips", json!({})));
        assert!(list.to_string().contains("ANNA"), "{list}");
        parts(c.call("open_sequence", json!({})));
        parts(c.call("delete_clips", last));
        c
    });
    let p = root(&host);
    assert!(showing(&p, &nest).is_empty() && p.media_by_id(&nest).is_some());
    drop(c);
    meanwhile(&mut [&mut host], move || t.join().unwrap()).expect("a clean end");
}

/// Nor is it by a step that the agent had taken back, and does again: there is more in the sequence by now.
#[test]
fn an_agent_does_not_do_again_what_would_take_away_what_was_just_done() {
    let (mut host, nest) = with_a_nest("together-unread-redo");
    let shows = showing(&root(&host), &nest)[0].id.to_string();
    let (mut c, t) = agent(&host.config_dir, "Claude");
    let undo = |what: &str| ("undo", json!({ "what": what }));
    let c = meanwhile(&mut [&mut host], move || {
        reads(&mut c);
        for (tool, args) in
            [("delete_clips", json!({ "clips": [shows], "ripple": false })), undo("undo"), undo("redo"), undo("undo")]
        {
            parts(c.call(tool, args));
        }
        c
    });
    host.enter_nest(&nest).expect("into it");
    also(&mut host, "add_title", json!({ "text": "ANNA", "at": 0.5, "length": 0.5 }));
    let mut c = hears(&mut host, c);
    let before = root(&host);
    let c = meanwhile(&mut [&mut host], move || {
        let e = c.call("undo", undo("redo").1).expect_err("it is stopped");
        assert!(e.contains("Nothing was done") && e.contains("ANNA") && e.contains("cannot be redone any more"), "{e}");
        c.call("undo", undo("redo").1).expect_err("it has gone");
        c
    });
    assert!(root(&host) == before);
    drop(c);
    meanwhile(&mut [&mut host], move || t.join().unwrap()).expect("a clean end");
}

/// The colour of a file is changed wherever the file is, also in nested sequences. Who has read of it where
/// they ask for it has read enough.
#[test]
fn an_agent_reads_once_what_was_done_to_a_file_that_is_in_a_nest_too() {
    let (mut host, nest) = with_a_nest("together-unread-file");
    let (mut c, t) = agent(&host.config_dir, "Claude");
    let c = meanwhile(&mut [&mut host], move || (reads(&mut c), c).1);
    let inner = root(&host).media_by_id(&nest).unwrap().nested_project.as_ref().unwrap().media[0].clone();
    let file = root(&host).media.iter().find(|m| m.src == inner.src).expect("the same file").id.to_string();
    let colour = |color: &str| json!({ "media": [file], "color": color });
    also(&mut host, "set_input_color", colour("sony-slog3"));
    let mut c = hears(&mut host, c);
    let another = colour("sony-slog3-cine");
    let c = meanwhile(&mut [&mut host], move || {
        let e = c.call("set_input_color", another.clone()).expect_err("it is stopped");
        assert!(e.contains("Read it again with list_media, then"), "{e}");
        parts(c.call("list_media", json!({})));
        parts(c.call("set_input_color", another));
        c
    });

    // What was done to it only in there is something else.
    host.enter_nest(&nest).expect("into it");
    let before = root(&host);
    let id = inner.id.to_string();
    also(&mut host, "set_input_color", json!({ "media": [id], "color": "sony-slog3" }));
    assert!(root(&host).media_by_id(&file) == before.media_by_id(&file));
    let mut c = hears(&mut host, c);
    let (back, id) = (colour("rec709"), nest.to_string());
    let c = meanwhile(&mut [&mut host], move || {
        parts(c.call("list_media", json!({})));
        let e = c.call("set_input_color", back.clone()).expect_err("it is stopped");
        assert!(e.contains("list_media in the nested sequence “Inside”"), "{e}");
        parts(c.call("open_sequence", json!({ "nested": id })));
        parts(c.call("list_media", json!({})));
        parts(c.call("open_sequence", json!({})));
        parts(c.call("set_input_color", back));
        c
    });
    drop(c);
    meanwhile(&mut [&mut host], move || t.join().unwrap()).expect("a clean end");
}
