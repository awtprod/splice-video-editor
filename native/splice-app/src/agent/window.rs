//! The tools for the window itself: how it shows things, which sequence is open, the
//! preferences, and the recording of a voice-over (which begins and ends with the user's yes).

use serde_json::{Value, json};
use splice_model::edit::Edge;
use splice_model::edit::project_ops::track_count;
use splice_model::schema::TrackKind;

use super::schema::{choice, flag, number, object, or_null, seconds, text, whole};
use super::tools::{Did, Kind, Tool, at, clip_of, media_of, secs, time_of, track_of};
use crate::app::{SpliceApp, Tab};
use crate::commands::Command;
use crate::keymap::{Action, Keymap};
use crate::resolution::Resolution;
use crate::voice::{Do as Voice, MAX_COUNT_IN};

/// The panels by a short name, in the order of [`Tab::ALL`].
const PANELS: [&str; 16] = [
    "bins",
    "source",
    "program",
    "timeline",
    "inspector",
    "colour",
    "scopes",
    "markers",
    "captions",
    "mixer",
    "multicam",
    "effects",
    "sound_effects",
    "render_queue",
    "assistant",
    "text",
];

pub fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "show",
            kind: Kind::Place,
            about: "How the window shows things: brings a panel to the front, zooms the timeline, opens a clip in the source monitor, sets snapping, ripple mode, linked selection, how finely playback is drawn, full screen. Nothing of the edit changes.",
            schema: object(
                &[
                    ("panel", choice(&PANELS, "Bring it to the front; none can be closed.")),
                    (
                        "workspace",
                        choice(
                            &["assistant", "classic"],
                            "Lay all panels out anew: with this chat in a column, or without.",
                        ),
                    ),
                    ("zoom", choice(&["in", "out", "fit"], "The timeline.")),
                    ("source", text("A media item's id: open it in the source monitor.")),
                    ("source_in", seconds("Its In mark there.")),
                    ("source_out", seconds("Its Out mark.")),
                    ("match_frame", text("A timeline clip's id: open its source on the frame at the playhead.")),
                    ("snapping", flag("Snap while dragging.")),
                    ("ripple", flag("The user's trims and deletes close gaps.")),
                    ("linked_selection", flag("A click selects linked clips together.")),
                    ("tool", choice(&["select", "razor"], "What the mouse does on the timeline.")),
                    ("playback", choice(&["full", "half", "quarter", "automatic"], "Resolution while playing.")),
                    ("paused", choice(&["full", "half", "quarter"], "Resolution standing still.")),
                    ("dropped_frames", flag("Say how many frames were dropped.")),
                    ("full_screen", flag("The program picture on a whole screen.")),
                    ("screen", whole(1, 16, "On this one of the computer's screens.")),
                    ("safe_areas", flag("Lines for titles in the program monitor.")),
                ],
                &[],
            ),
            run: show,
            says: |p, a| {
                let of = |k: &str, v: &Value| match (k, v.as_str()) {
                    ("workspace", w) => format!(
                        "lay all panels out anew, {} (Window menu, as it was before, brings yours back)",
                        if w == Some("classic") { "without this chat" } else { "with this chat in a column" }
                    ),
                    ("panel", Some(t)) => format!("{} to the front", t.replace('_', " ")),
                    ("source", Some(_)) => format!("source monitor on {}", super::craft::items(p, v)),
                    ("match_frame", _) => "source monitor on a clip's own frame".into(),
                    (k, _) => format!("{} {}", k.replace('_', " "), word(v)),
                };
                let set: Vec<String> = a.as_object().into_iter().flatten().map(|(k, v)| of(k, v)).collect();
                format!("Set how the window shows things: {}", set.join(", "))
            },
        },
        Tool {
            name: "open_sequence",
            kind: Kind::Place,
            about: "Steps into a nested sequence (a media item) to edit what is in it, or with none back out to the one around it. Every id from before is gone then: list_clips again.",
            schema: object(&[("nested", text("The nested item's id."))], &[]),
            run: |app, a| {
                match a["nested"].is_string() {
                    true => {
                        let id = media_of(app.doc.project(), &a["nested"])?.pop().ok_or("Name a nested item.")?;
                        app.run(Command::EnterNest(id))?;
                    }
                    false if app.doc.nests.is_empty() => return Err("The main sequence is open.".into()),
                    false => app.run(Command::ExitNest(app.doc.nests.len() - 1))?,
                }
                let p = app.doc.project();
                Ok(Did::Said(
                    json!({ "open": p.name, "clips": p.clips.len(), "nestedInside": app.doc.nests.len() }).to_string(),
                ))
            },
            says: |p, a| match a["nested"].is_string() {
                true => format!("Open {}", super::craft::items(p, &a["nested"])),
                false => "Go back to the sequence around this one".into(),
            },
        },
        Tool {
            name: "set_preferences",
            kind: Kind::Beside,
            about: "Splice's preferences on this computer; the answer says how they are. Nothing given: only says.",
            schema: object(
                &[
                    ("autosave_seconds", whole(0, 3600, "How often unsaved work is kept; 0 never.")),
                    ("cache_mb", whole(128, 16384, "Memory for playback.")),
                    ("play_sound", flag("Play sound at all.")),
                    ("sound_device", or_null(text("The output's name; null for the usual one."))),
                    ("bin_thumbnails", flag("The bins show pictures instead of a list.")),
                    (
                        "default_transition",
                        choice(&super::change::default_kinds(), "What the default transition's key adds."),
                    ),
                    ("shortcut_for", text("An action, to give it keys; one that is not there gets you the list.")),
                    (
                        "keys",
                        text(
                            "Its keys, like Ctrl+Shift+E; several with commas, empty for none. Not given: only says them.",
                        ),
                    ),
                ],
                &[],
            ),
            run: set_preferences,
            says: |_, a| {
                let of = |(k, v): (&String, &Value)| match (k.as_str(), v.as_u64()) {
                    ("autosave_seconds", Some(0)) => "no autosaving any more".into(),
                    ("autosave_seconds", Some(s)) => format!("autosave every {s} s"),
                    ("keys", _) if v == "" => "keys none".into(),
                    _ => format!("{} {}", k.replace('_', " "), word(v)),
                };
                let set: Vec<String> = a.as_object().into_iter().flatten().map(of).collect();
                match set.is_empty() {
                    true => "Look at the preferences".into(),
                    false => format!("Set preferences: {}", set.join(", ")),
                }
            },
        },
        Tool {
            name: "voice_over",
            kind: Kind::Files,
            about: "Records the user's voice while the sequence plays. prepare sets the microphone, the track and the count-in and says which microphones there are; start and stop are always the user's yes. Tell them to wear headphones. While it records do nothing else.",
            schema: object(
                &[
                    ("action", choice(&["prepare", "start", "stop"], "What to do.")),
                    ("at", seconds("Where it begins (the playhead if not given).")),
                    ("track", text("The sound track, like A2; a new one where it has clips already or none is given.")),
                    ("count_in", number(0.0, MAX_COUNT_IN, "Seconds before it begins; 3 unless set.")),
                    ("folder", or_null(text("Where the recordings go, a whole path; null for beside the project."))),
                    ("microphone", or_null(text("The input's name; null for the usual one."))),
                ],
                &["action"],
            ),
            run: voice_over,
            says: |p, a| {
                let mut said = match a["action"].as_str() {
                    Some("start") => format!("Record your voice from {}", at(p, &a["at"])),
                    Some("stop") => return "Stop recording your voice".into(),
                    _ => "Prepare a voice-over".into(),
                };
                if a["microphone"].is_string() {
                    said += &format!(" with the microphone {}", super::files::shown(&a["microphone"]));
                }
                if a["folder"].is_string() {
                    said += &format!("; recordings go to {} from now on", super::files::shown(&a["folder"]));
                }
                said
            },
        },
    ]
}

/// A setting as the user reads it.
fn word(v: &Value) -> String {
    match v {
        Value::Bool(on) => if *on { "on" } else { "off" }.into(),
        Value::Null => "the usual one".into(),
        Value::String(s) => super::change::short(s),
        v => v.to_string(),
    }
}

fn resolution(v: &Value) -> Option<Resolution> {
    Some(match v.as_str()? {
        "half" => Resolution::Half,
        "quarter" => Resolution::Quarter,
        "automatic" => Resolution::Automatic,
        _ => Resolution::Full,
    })
}

fn show(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p = app.doc.project().clone();
    // (What cannot be is refused before anything is changed.)
    let source = match a["source"].is_string() {
        true => Some(media_of(&p, &a["source"])?.pop().ok_or("Name a media item.")?),
        false => None,
    };
    let frame_of = if a["match_frame"].is_string() { Some(clip_of(&p, &a["match_frame"])?) } else { None };
    if frame_of.as_ref().and_then(|id| p.clip(id)).is_some_and(|c| c.media_id.is_none()) {
        return Err("Titles have no source.".into());
    }
    let marks = !a["source_in"].is_null() || !a["source_out"].is_null();
    if marks && source.is_none() && app.source.media.is_none() {
        return Err("Name the clip in source too: none is open in the source monitor.".into());
    }
    // (What can still be refused comes first.)
    if let Some(id) = source {
        app.run(Command::OpenSource(id))?;
    }
    for (edge, k) in [(Edge::Start, "source_in"), (Edge::End, "source_out")] {
        if let Some(t) = time_of(&p, &a[k])? {
            // (The monitor shows a subclip in its file's own time.)
            let t = t + app.source.shift;
            app.run(Command::SourceMark(edge, Some(t)))?;
        }
    }
    if let Some(id) = frame_of {
        app.run(Command::MatchFrameOf(id))?;
    }
    let set = |now: bool, v: &Value| v.as_bool().is_some_and(|on| on != now);
    let act = |app: &mut SpliceApp, action: Action| app.run(Command::Action(action));
    if set(app.prefs.snapping, &a["snapping"]) {
        act(app, Action::ToggleSnap)?;
    }
    if set(app.prefs.ripple, &a["ripple"]) {
        act(app, Action::ToggleRipple)?;
    }
    if set(app.prefs.linked_selection, &a["linked_selection"]) {
        act(app, Action::ToggleLinkedSelection)?;
    }
    if let Some(r) = resolution(&a["playback"]) {
        app.run(Command::PlaybackResolution(r))?;
    }
    if let Some(r) = resolution(&a["paused"]) {
        app.run(Command::PausedResolution(r))?;
    }
    if let Some(on) = a["dropped_frames"].as_bool() {
        app.run(Command::ShowDropped(on))?;
    }
    if let Some(on) = a["safe_areas"].as_bool() {
        app.safe_areas = on;
    }
    if set(app.full_screen.is_open(), &a["full_screen"]) {
        act(app, Action::FullScreen)?;
    }
    if let Some(n) = a["screen"].as_u64() {
        app.run(Command::FullScreenOn(n as usize - 1))?;
    }
    match a["tool"].as_str() {
        Some("razor") => act(app, Action::ToolRazor)?,
        Some(_) => act(app, Action::ToolSelect)?,
        None => {}
    }
    match a["zoom"].as_str() {
        Some("in") => act(app, Action::ZoomIn)?,
        Some("out") => act(app, Action::ZoomOut)?,
        Some(_) => act(app, Action::ZoomFit)?,
        None => {}
    }
    if let Some(w) = a["workspace"].as_str() {
        app.lay_out(w == "classic");
        // (The answer is to be seen.)
        app.show_tab(Tab::Assistant);
    }
    if let Some(i) = PANELS.iter().position(|t| a["panel"] == *t) {
        app.show_tab(Tab::ALL[i]);
    }
    app.save_prefs();
    Ok(Did::Said("Done.".into()))
}

fn set_preferences(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    // All of it is looked at before anything is changed: a call that is refused has done nothing.
    let mut shortcut = None;
    let mut keys_too = None;
    if let Some(name) = a["shortcut_for"].as_str() {
        let action = Action::ALL.iter().find(|x| x.name().eq_ignore_ascii_case(&name.trim().replace([' ', '_'], "-")));
        let action = action.ok_or_else(|| {
            let all: Vec<&str> = Action::ALL.iter().map(|x| x.name()).collect();
            format!("There is no action \"{name}\". There are: {}.", all.join(", "))
        })?;
        if let Some(keys) = a["keys"].as_str().map(str::trim) {
            if keys.contains(['\n', '\r', '=', '#']) {
                return Err("Those are no keys.".into());
            }
            // (One line per action; the others stay as the user wrote them.)
            let is = |l: &str| l.split('=').next().is_some_and(|n| n.trim() == action.name());
            let mut lines: Vec<String> = app
                .keymap_text
                .lines()
                .filter(|l| l.trim_start().starts_with('#') || !is(l))
                .map(str::to_string)
                .collect();
            lines.push(format!("{} = {keys}", action.name()));
            let text = lines.join("\n") + "\n";
            keys_too = Some((Keymap::parse(&text)?, text));
        }
        shortcut = Some(*action);
    }
    let mut p = app.prefs.clone();
    if let Some(s) = a["autosave_seconds"].as_u64() {
        p.autosave_seconds = s as u32;
    }
    if let Some(m) = a["cache_mb"].as_u64() {
        p.cache_mib = m as usize;
    }
    if let Some(on) = a["play_sound"].as_bool() {
        p.audio = on;
    }
    if let Some(on) = a["bin_thumbnails"].as_bool() {
        p.bin_thumbnails = on;
    }
    let devices = app.audio_devices.get_or_insert_with(crate::sound::devices).clone();
    if a.get("sound_device").is_some() {
        p.audio_device = match a["sound_device"].as_str() {
            None => None,
            Some(n) => match devices.iter().find(|(name, about)| name == n || about == n) {
                Some((name, _)) => Some(name.clone()),
                None => {
                    let all: Vec<&str> = devices.iter().map(|d| d.1.as_str()).collect();
                    return Err(format!("There is no sound output \"{n}\". There are: {}.", all.join(", ")));
                }
            },
        };
    }
    if let Some((map, text)) = keys_too {
        app.use_keymap(map, text)?;
    }
    if let Some(name) = a["default_transition"].as_str() {
        let (kind, style) = super::change::plain(name);
        app.run(Command::SetDefaultTransition(kind, style))?;
        p.default_transition = app.prefs.default_transition.clone();
    }
    if p != app.prefs {
        app.use_prefs(p);
    }
    let p = &app.prefs;
    let mut v = json!({
        "autosave_seconds": p.autosave_seconds,
        "cache_mb": p.cache_mib,
        "play_sound": p.audio,
        "sound_device": p.audio_device,
        "sound_devices": devices.iter().map(|d| &d.1).collect::<Vec<_>>(),
        "bin_thumbnails": p.bin_thumbnails,
        "default_transition": p.default_transition.name(),
        "snapping": p.snapping,
        "ripple": p.ripple,
        "linked_selection": p.linked_selection,
    });
    if let Some(s) = shortcut {
        v["shortcut"] = json!({ "action": s.name(), "keys": app.keymap.keys_of(s) });
    }
    Ok(Did::Said(v.to_string()))
}

fn voice_over(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    if a["action"] == "stop" {
        if !app.voice.recording() {
            return Err("Nothing is being recorded.".into());
        }
        app.run(Command::Voice(Voice::Stop))?;
        return Ok(Did::Said(
            "It ends. The recording comes onto the timeline in a moment: list_clips shows it then.".into(),
        ));
    }
    app.voice_lets_go()?;
    let p = app.doc.project().clone();
    app.run(Command::Voice(Voice::Show(true)))?;
    if a.get("microphone").is_some() {
        let name = a["microphone"].as_str().map(str::to_string);
        let all = app.voice.input_names();
        if name.as_ref().is_some_and(|n| !all.contains(n)) {
            return Err(format!("There is no microphone of that name. There are: {}.", all.join(", ")));
        }
        app.run(Command::Voice(Voice::Input(name)))?;
    }
    if a.get("folder").is_some() {
        let to = if a["folder"].is_string() { Some(super::files::path_of(&a["folder"])?) } else { None };
        if let Some(f) = to.as_ref().filter(|f| !f.is_dir()) {
            return Err(format!("There is no folder {}.", f.display()));
        }
        app.run(Command::Voice(Voice::Folder(to)))?;
    }
    let track = match track_of(&a["track"])? {
        Some(t) if !t.is_audio() => return Err("A voice goes on a sound track, like A2.".into()),
        // (One that is not there yet is a new one, as the recording makes it.)
        t => t.map(|t| t.index()).filter(|n| i64::from(*n) <= track_count(&p, TrackKind::Audio) as i64),
    };
    app.voice.prepare(track, a["count_in"].as_f64());
    if let Some(t) = time_of(&p, &a["at"])? {
        app.seek(t);
    }
    let (track, count_in) = app.voice.prepared();
    if a["action"] == "start" {
        app.run(Command::Voice(Voice::Record { count_in, track }))?;
        let s = format!(
            "It records from {} s on, after {count_in} s to count in, until the user presses Stop, says so here, or the playback is stopped.",
            secs(app.doc.editor.time)
        );
        return Ok(Did::Said(s));
    }
    let v = json!({
        "microphones": app.voice.input_names(),
        "microphone": app.prefs.voice_input.as_deref().unwrap_or("the usual one"),
        "track": track.map_or("a new one".into(), |n| format!("A{n}")),
        "countIn": count_in,
        "from": secs(app.doc.editor.time),
        "filesGo": if app.voice_folder().is_some() { "beside the project, or where the user said" } else { "nowhere yet: save the project first" },
    });
    Ok(Did::Said(v.to_string()))
}
