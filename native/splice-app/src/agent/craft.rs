//! The tools for what surrounds the cut: following something in the picture, a camera's own
//! settings and colours, stand-in files, clips put in another's place, and the program's clip
//! clipboard, which outlives a sequence and a project.

use std::sync::mpsc::channel;

use serde_json::{Value, json};
use splice_engine::camera_raw::{self as engine, Decoder};
use splice_engine::track::Way;
use splice_model::camera_raw::{Change as Raw, EXPOSURE, ISO, KELVIN, TINT};
use splice_model::edit::clipboard::PasteMode;
use splice_model::input_color::SPACES;
use splice_model::track::Target;
use splice_model::{ClipId, MediaId, ValidProject};

use super::change::short;
use super::files::{path_of, shown};
use super::schema::{choice, flag, list, number, object, or_null, seconds, text, whole};
use super::tools::{Did, Kind, Measure, Tool, at, clip_of, clips_of, media_of, these, time_of};
use crate::app::SpliceApp;
use crate::clipboard::ClipEdit;
use crate::commands::Command;
use crate::input_colour::InputChoice;
use crate::proxies::{Do as Proxy, OnImport};
use crate::tracking::TrackEdit;

/// The most clips whose camera RAW settings are read at once: a decoder may be started for each.
const RAW_CLIPS: usize = 16;

pub fn tools() -> Vec<Tool> {
    let clip = || text("The clip's id.");
    let clips = || list(text("A clip's id."), 1, 500, "The clips.");
    let media = || list(text("A media item's id."), 1, 1000, "The media items.");
    let spaces: Vec<&str> = std::iter::once("automatic").chain(SPACES.iter().map(|s| s.0)).collect();
    vec![
        Tool {
            name: "track_motion",
            kind: Kind::Change,
            about: "Has a mask, or a secondary correction's window, follow what is under it, so that a blur, a crop or a correction stays on a face, a plate, a sign. First look, then place the mask on the thing at that moment (set_effects masks, or set_color secondaries with a window), then track from there. The answer says how far it held; where it stopped, look, and track on from a later frame. Look at the result.",
            schema: object(
                &[
                    ("clip", clip()),
                    ("mask", whole(0, 31, "Which of its masks, from 0.")),
                    ("window", whole(1, 255, "Or the id of the secondary correction whose window it is.")),
                    ("at", seconds("The moment the mask lies on the thing (the playhead if not given).")),
                    ("way", choice(&["both", "forward", "backward"], "From there; both unless given.")),
                    ("size", flag("It grows and shrinks with the thing (unless false).")),
                    ("turn", flag("It turns with it (unless false).")),
                    ("remove", flag("Take the tracking away instead: it stands still.")),
                ],
                &["clip"],
            ),
            run: track_motion,
            says: |p, a| {
                let what = if a["window"].is_number() { "the window" } else { "the mask" };
                let who = these(p, &a["clip"]);
                match a["remove"] == true {
                    true => format!("Take the tracking off {what} of {who}"),
                    false => format!("Have {what} of {who} follow what is under it at {}", at(p, &a["at"])),
                }
            },
        },
        Tool {
            name: "get_camera_raw",
            kind: Kind::Look,
            about: "Of camera RAW clips: the camera, what reads them here, their settings now, and which values their decoder takes. Before set_camera_raw.",
            schema: object(&[("clips", list(text("A clip's id."), 1, RAW_CLIPS, "The clips."))], &["clips"]),
            run: get_camera_raw,
            says: |_, _| "Look at the camera RAW settings".into(),
        },
        Tool {
            name: "set_camera_raw",
            kind: Kind::Change,
            about: "Develops camera RAW clips anew: this comes before any grade, and is the better place to put exposure and white balance right. Only what is given changes.",
            schema: object(
                &[
                    ("clips", clips()),
                    ("reset", flag("First everything back to what the camera recorded.")),
                    ("iso", number(ISO.0, ISO.1, "ISO.")),
                    ("exposure", number(EXPOSURE.0, EXPOSURE.1, "Stops.")),
                    ("kelvin", number(KELVIN.0, KELVIN.1, "White balance.")),
                    ("tint", number(TINT.0, TINT.1, "Green to magenta.")),
                    ("color_space", text("One that get_camera_raw lists.")),
                    ("gamma", text("One that get_camera_raw lists.")),
                    ("highlight_recovery", flag("Recover clipped highlights.")),
                    ("to_sequence_colors", flag("Turn the picture into the sequence's colours.")),
                    ("monitor_quality", choice(&["full", "half", "quarter"], "How finely the monitor develops.")),
                ],
                &["clips"],
            ),
            run: set_camera_raw,
            says: |p, a| {
                let set: Vec<String> =
                    a.as_object().into_iter().flatten().filter(|(k, _)| *k != "clips").map(value).collect();
                format!("Set the camera RAW of {}: {}", these(p, &a["clips"]), set.join(", "))
            },
        },
        Tool {
            name: "set_input_color",
            kind: Kind::Change,
            about: "Says what media items were recorded in (a camera's log, HLG, PQ), so that they are shown right before any grade. automatic follows what the file says. For a technical .cube use load_look with media.",
            schema: object(
                &[("media", media()), ("color", choice(&spaces, "What it was recorded in."))],
                &["media", "color"],
            ),
            run: |app, a| {
                let ids = media_of(app.doc.project(), &a["media"])?;
                let space = SPACES.iter().find(|s| a["color"] == s.0);
                app.run(Command::SetInput(ids, space.map_or(InputChoice::Automatic, |s| InputChoice::Space(s.0))))?;
                Ok(Did::Said(String::new()))
            },
            says: |p, a| {
                let name = SPACES.iter().find(|s| a["color"] == s.0).map_or("Automatic", |s| s.1);
                format!("Read {} as {name}", items(p, &a["media"]))
            },
        },
        Tool {
            name: "replace_clip",
            kind: Kind::Change,
            about: "Puts another media item in a clip's place: it keeps its position, length, speed, colour, effects and keyframes, and so does its linked partner.",
            schema: object(
                &[
                    ("clip", clip()),
                    ("media", text("The media item's id.")),
                    ("source_in", seconds("Where in it to begin (its In mark, or its start).")),
                ],
                &["clip", "media"],
            ),
            run: |app, a| {
                let p = app.doc.project().clone();
                let id = clip_of(&p, &a["clip"])?;
                let media = media_of(&p, &a["media"])?.pop().ok_or("Name a media item.")?;
                app.run(Command::Clip(ClipEdit::ReplaceWith(id, media, time_of(&p, &a["source_in"])?)))?;
                Ok(Did::Said(String::new()))
            },
            says: |p, a| format!("Put {} in the place of {}", items(p, &a["media"]), these(p, &a["clip"])),
        },
        Tool {
            name: "clipboard",
            kind: Kind::Change,
            about: "Cuts, copies and pastes timeline clips. What is copied stays when another sequence or project is opened: this is the way to bring clips from one to the other. Within a sequence move_clips and duplicate_clips are simpler.",
            schema: object(
                &[
                    (
                        "action",
                        choice(
                            &["copy", "cut", "paste", "paste_insert"],
                            "paste lies over what is there, paste_insert moves it along.",
                        ),
                    ),
                    ("clips", list(text("A clip's id."), 1, 500, "To copy or cut.")),
                    ("at", seconds("Where to paste (the playhead if not given).")),
                ],
                &["action"],
            ),
            run: clipboard,
            says: |p, a| match a["action"].as_str() {
                Some("copy") => format!("Copy {}", these(p, &a["clips"])),
                Some("cut") => format!("Cut {}", these(p, &a["clips"])),
                _ => format!("Paste what is copied at {}", at(p, &a["at"])),
            },
        },
        Tool {
            name: "proxies",
            kind: Kind::Beside,
            about: "Light stand-in files for smooth playback; exports always use the originals. status says what is made and waiting, where they go and how large they are; make makes them of media items, or with their own settings of camera RAW clips; show has the monitors use them.",
            schema: object(
                &[
                    (
                        "action",
                        choice(
                            &[
                                "status",
                                "make",
                                "show",
                                "show_originals",
                                "pause",
                                "resume",
                                "cancel",
                                "retry",
                                "tidy",
                                "detach",
                            ],
                            "retry and cancel are about all that failed or wait; tidy takes what is done off the list; detach takes an attached film off.",
                        ),
                    ),
                    ("media", media()),
                    ("clips", list(text("A clip's id."), 1, 500, "Camera RAW clips, instead of media.")),
                    ("size", choice(&["half", "quarter"], "Of those made from now on.")),
                    ("folder", or_null(text("Where they go from now on, a whole path; null for the usual place."))),
                    (
                        "on_import",
                        choice(&["never", "above_hd", "from_4k"], "Of which new files they are made by themselves."),
                    ),
                ],
                &["action"],
            ),
            run: proxies,
            says: |p, a| {
                let mut said = match a["action"].as_str() {
                    Some("make") if a["clips"].is_array() => format!("Make proxies of {}", these(p, &a["clips"])),
                    Some("make") if a["media"].is_array() => format!("Make proxies of {}", items(p, &a["media"])),
                    Some("make") => "Make proxies of all the footage".into(),
                    Some("show") => "Show proxies in the monitors".into(),
                    Some("show_originals") => "Show the originals in the monitors".into(),
                    Some("status") => "Look at the proxies".into(),
                    Some(w) => {
                        let (first, rest) = w.split_at(1);
                        format!("{}{rest} the proxies", first.to_uppercase())
                    }
                    None => "Set how proxies are made".into(),
                };
                match a.get("folder") {
                    Some(Value::Null) => said += "; from now on they go to the usual folder",
                    Some(f) => said += &format!("; from now on they go to {}", shown(f)),
                    None => {}
                }
                if let Some(s) = a["size"].as_str() {
                    said += &format!("; from now on in {s} size");
                }
                match a["on_import"].as_str() {
                    Some("never") => said += "; none are made by themselves",
                    Some("above_hd") => said += "; they are made by themselves of new files above HD",
                    Some(_) => said += "; they are made by themselves of new files from 4K up",
                    None => {}
                }
                said
            },
        },
        Tool {
            name: "manage_look",
            kind: Kind::Files,
            about: "Renames or deletes one of the user's saved looks, or deletes a title look (get_project lists them). Clips that have it keep it. Deleting cannot be undone.",
            schema: object(
                &[
                    ("name", text("The look.")),
                    ("rename_to", text("Its new name.")),
                    ("delete", flag("Delete it.")),
                    ("title", flag("A title look, not one for colour.")),
                ],
                &["name"],
            ),
            run: |app, a| {
                let name = a["name"].as_str().unwrap_or_default().to_string();
                if a["title"] == true {
                    title_looks(app)?;
                    if a["delete"] != true || a["rename_to"].is_string() {
                        return Err("A title look can only be deleted: save it under another name first.".into());
                    }
                    app.run(Command::DeleteTitleLook(name))?;
                    return Ok(Did::Said("Done.".into()));
                }
                app.read_looks();
                if !app.looks().iter().any(|l| l.name == name) {
                    return Err(format!("There is no saved look “{name}”: get_project lists them."));
                }
                match (a["rename_to"].as_str(), a["delete"] == true) {
                    (Some(to), false) => app.run(Command::RenameLook { from: name, to: to.into() })?,
                    (None, true) => app.run(Command::DeleteLook(name))?,
                    _ => return Err("Give rename_to, or delete.".into()),
                }
                Ok(Did::Said("Done.".into()))
            },
            says: |_, a| {
                let of = |k: &str| short(a[k].as_str().unwrap_or("?"));
                let title = if a["title"] == true { "title " } else { "" };
                match a["delete"] == true {
                    true => format!("Delete the saved {title}look “{}” for good", of("name")),
                    false => format!("Rename the saved look “{}” to “{}”", of("name"), of("rename_to")),
                }
            },
        },
        Tool {
            name: "load_title_text",
            kind: Kind::Files,
            about: "Puts the text of a file (plain text, or a table of credits as .csv) into a title, such as the lines of an end roll.",
            schema: object(&[("clip", clip()), ("path", text("The file. The whole path."))], &["clip", "path"]),
            run: |app, a| {
                let id = clip_of(app.doc.project(), &a["clip"])?;
                app.run(Command::TitleText(id, path_of(&a["path"])?))?;
                Ok(Did::Said("The text is in the title.".into()))
            },
            says: |p, a| format!("Put the text in {} into {}", shown(&a["path"]), these(p, &a["clip"])),
        },
    ]
}

/// The title looks are in the preferences, which are left alone where there is no window.
pub(super) fn title_looks(app: &SpliceApp) -> Result<(), String> {
    match app.agent.outside.alone {
        None => Ok(()),
        Some(_) => {
            Err("Title looks are among the user's preferences: only in Splice's window can they be changed.".into())
        }
    }
}

/// A field and its value in words.
fn value((k, v): (&String, &Value)) -> String {
    let v = v.as_str().map_or_else(|| v.to_string(), short);
    match (k.as_str(), v.as_str()) {
        ("reset", _) => "as the camera recorded it".into(),
        (k, "true") => k.replace('_', " "),
        (k, v) => format!("{} {v}", k.replace('_', " ")),
    }
}

/// The media items of an argument in words: a name, or how many.
pub(super) fn items(p: &ValidProject, v: &Value) -> String {
    match media_of(p, v).unwrap_or_default().as_slice() {
        [id] => p.media_by_id(id).map_or("a media item".into(), |m| format!("“{}”", short(&m.name))),
        ids => format!("{} media items", ids.len()),
    }
}

fn track_motion(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p = app.doc.project().clone();
    let clip = clip_of(&p, &a["clip"])?;
    let c = p.clip(&clip).expect("looked up");
    let target = match (a["mask"].as_u64(), a["window"].as_u64()) {
        (_, Some(id)) => Target::Window(id as u8),
        (n, None) => Target::Mask(n.unwrap_or(0) as usize),
    };
    let had = target.of(c).ok_or(
        "The clip has no such mask or window. Place one on the thing first: set_effects with masks, or set_color with a secondary that has a window; get_clips shows them.",
    )?;
    if a["remove"] == true {
        if had.track.is_none() {
            return Err("Nothing is tracked there.".into());
        }
        app.run(Command::Track(TrackEdit::Delete(clip, target)))?;
        return Ok(Did::Said(String::new()));
    }
    let (size, turn) = (a["size"] != false, a["turn"] != false);
    if let Some(t) = time_of(&p, &a["at"])? {
        app.doc.editor.time = t;
    }
    if had.track.is_some() && (a["size"].is_boolean() || a["turn"].is_boolean()) {
        let clip = clip.clone();
        app.run(Command::Track(TrackEdit::Use { clip, target, scale: size, rotation: turn }))?;
    }
    app.track_along(size, turn);
    let way = match a["way"].as_str() {
        Some("forward") => Way::Forward,
        Some("backward") => Way::Backward,
        _ => Way::Both,
    };
    app.run(Command::Track(TrackEdit::Start(clip, target, way)))?;
    Ok(Did::Measuring(Measure::Track))
}

fn get_camera_raw(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p = app.doc.project().clone();
    let ids = clips_of(&p, &a["clips"])?;
    let mut files = Vec::new();
    for id in &ids {
        let m = crate::raw_ui::original(&p, p.clip(id).expect("looked up"));
        let m = m.ok_or_else(|| format!("The clip {id} is no camera RAW."))?;
        let file = app.raw_file(m).and_then(|f| f.original().map(|f| f.to_path_buf()));
        let file = file.ok_or_else(|| format!("{} is offline: relink it first.", m.name))?;
        if app.raw.facts(&file).is_none() && !files.iter().any(|(_, f)| *f == file) {
            files.push((m.clone(), file));
        }
    }
    let found = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let ((tx, rx), wake, into) = (channel(), app.agent.wake(), found.clone());
    let over = splice_raw::bridge::pool().until_ended();
    // (A decoder may have to be started.)
    let spawned = std::thread::Builder::new().name("splice-assistant-raw".into()).spawn(move || {
        for (m, path) in files {
            let stamp = splice_raw::sequence::stamp(&path);
            let facts = engine::facts(&m, &path, &over);
            into.lock().unwrap_or_else(|e| e.into_inner()).push((path, facts, stamp));
        }
        let _ = tx.send(Ok(()));
        wake();
    });
    spawned.map_err(|e| e.to_string())?;
    Ok(Did::Once(
        rx,
        Box::new(move |app| {
            for (path, facts, stamp) in found.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
                app.raw.learn(path, facts, stamp);
            }
            let p = app.doc.project().clone();
            let rows: Vec<Value> = ids.iter().filter_map(|id| raw_row(app, &p, id)).collect();
            Ok(Value::Array(rows).to_string())
        }),
    ))
}

fn raw_row(app: &SpliceApp, p: &ValidProject, id: &ClipId) -> Option<Value> {
    let c = p.clip(id)?;
    let m = crate::raw_ui::original(p, c)?;
    let format = app.raw_format(m);
    let facts = app.raw_facts(m);
    let names = |list: &'static [(&'static str, &'static str)]| list.iter().map(|s| s.0).collect::<Vec<_>>();
    let mut v = json!({
        "clip": id.as_str(),
        "name": m.name,
        "format": format.label(),
        "now": engine::effective(Some(c), m, format),
        "asRecorded": engine::effective(None, m, format),
        "color_space": names(crate::raw_ui::spaces(format)),
        "gamma": names(crate::raw_ui::gammas(format)),
    });
    let Some(f) = facts else { return Some(v) };
    v["readBy"] = match &f.decoder {
        Decoder::Splice | Decoder::ProresRaw => "Splice".into(),
        Decoder::Program(t) => t.name().into(),
        Decoder::Library(n) => format!("Blackmagic RAW {n}").into(),
        Decoder::Missing(why) => json!({ "missing": why }),
        Decoder::Failing(why) => json!({ "cannotReadIt": super::tools::without_folders(why) }),
    };
    if let Some(camera) = &f.camera {
        v["camera"] = camera.as_str().into();
    }
    if !f.estimated.is_empty() {
        v["notRecordedInTheFile"] = json!(f.estimated);
    }
    let keys = ["iso", "exposure", "kelvin", "tint", "highlightRecovery"];
    let off: Vec<String> = keys.iter().filter_map(|k| f.off(k)).collect();
    if !off.is_empty() {
        v["notPossible"] = json!(off);
    }
    Some(v)
}

fn set_camera_raw(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let ids = clips_of(app.doc.project(), &a["clips"])?;
    let num = |k: &str| a[k].as_f64();
    let word = |k: &str| a[k].as_str().map(str::to_string);
    let mut all = Vec::new();
    if a["reset"] == true {
        all.push(Raw::Reset);
    }
    match (word("color_space"), word("gamma")) {
        (Some(s), Some(g)) => all.push(Raw::Colour(s, g)),
        (s, g) => all.extend([s.map(Raw::ColorSpace), g.map(Raw::Gamma)].into_iter().flatten()),
    }
    let rest = [
        num("iso").map(Raw::Iso),
        num("exposure").map(Raw::Exposure),
        num("kelvin").map(Raw::Kelvin),
        num("tint").map(Raw::Tint),
        a["highlight_recovery"].as_bool().map(Raw::HighlightRecovery),
        a["to_sequence_colors"].as_bool().map(Raw::Transform),
        word("monitor_quality").map(Raw::Debayer),
    ];
    all.extend(rest.into_iter().flatten());
    if all.is_empty() {
        return Err("Say what to set.".into());
    }
    for change in all {
        app.run(Command::Raw(ids.clone(), change))?;
    }
    Ok(Did::Said(String::new()))
}

fn clipboard(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p = app.doc.project().clone();
    let ids = clips_of(&p, &a["clips"])?;
    let edit = match a["action"].as_str() {
        Some("copy" | "cut") if ids.is_empty() => return Err("Name the clips.".into()),
        Some("copy") => ClipEdit::Copy(ids),
        Some("cut") => ClipEdit::Cut(ids),
        w => {
            if let Some(t) = time_of(&p, &a["at"])? {
                app.doc.editor.time = t;
            }
            ClipEdit::Paste(if w == Some("paste_insert") { PasteMode::Insert } else { PasteMode::Overwrite })
        }
    };
    app.run(Command::Clip(edit))?;
    Ok(Did::Said(String::new()))
}

fn proxies(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    use crate::proxies::State;
    let p = app.doc.project().clone();
    let run = |app: &mut SpliceApp, what: Proxy| app.run(Command::Proxies(what));
    match a["size"].as_str() {
        Some("half") => run(app, Proxy::Size(1))?,
        Some(_) => run(app, Proxy::Size(2))?,
        None => {}
    }
    if a.get("folder").is_some() {
        let to = if a["folder"].is_string() { Some(path_of(&a["folder"])?) } else { None };
        if let Some(f) = to.as_ref().filter(|f| !f.is_dir()) {
            return Err(format!("There is no folder {}.", f.display()));
        }
        run(app, Proxy::Folder(to))?;
    }
    match a["on_import"].as_str() {
        Some("never") => run(app, Proxy::OnImport(OnImport::Never))?,
        Some("above_hd") => run(app, Proxy::OnImport(OnImport::AboveHd))?,
        Some(_) => run(app, Proxy::OnImport(OnImport::From4k))?,
        None => {}
    }
    let of = |app: &SpliceApp, wanted: fn(&State) -> bool| -> Vec<u64> {
        app.proxies.jobs().iter().filter(|j| wanted(&j.state)).map(|j| j.id).collect()
    };
    let mut said = None;
    match a["action"].as_str() {
        Some("make") if a["clips"].is_array() => run(app, Proxy::MakeFor(clips_of(&p, &a["clips"])?))?,
        Some("make") => {
            let ids: Vec<MediaId> = match a["media"].is_array() {
                true => media_of(&p, &a["media"])?,
                false => p.media.iter().map(|m| m.id.clone()).collect(),
            };
            run(app, Proxy::Make(ids))?;
            said = app.status.as_ref().map(|s| s.text.clone());
        }
        Some("show") => run(app, Proxy::Show(true))?,
        Some("show_originals") => run(app, Proxy::Show(false))?,
        Some("pause") => run(app, Proxy::Pause(true))?,
        Some("resume") => run(app, Proxy::Pause(false))?,
        Some("cancel") => {
            for id in of(app, |s| matches!(s, State::Waiting | State::Working)) {
                run(app, Proxy::Cancel(id))?;
            }
        }
        Some("retry") => {
            for id in of(app, |s| matches!(s, State::Failed(_) | State::Cancelled)) {
                run(app, Proxy::Retry(id))?;
            }
        }
        Some("tidy") => run(app, Proxy::Tidy)?,
        Some("detach") => run(app, Proxy::Detach(media_of(&p, &a["media"])?))?,
        _ => {}
    }
    let jobs = app.proxies.jobs();
    let count = |f: fn(&State) -> bool| jobs.iter().filter(|j| f(&j.state)).count();
    let failed: Vec<Value> = (jobs.iter())
        .filter_map(|j| match &j.state {
            State::Failed(why) => Some(json!({ "name": j.name, "why": super::tools::without_folders(why) })),
            _ => None,
        })
        .take(20)
        .collect();
    let with = (p.media.iter()).filter(|m| app.resolve_media(m).is_some_and(|f| f.made.is_some())).count();
    let mut v = json!({
        "monitorsShow": if app.prefs.use_proxies { "proxies where there are some" } else { "the originals" },
        "itemsWithProxies": with,
        "waiting": count(|s| *s == State::Waiting),
        "working": count(|s| *s == State::Working),
        "size": if app.prefs.proxy_halvings == 2 { "quarter" } else { "half" },
        "onImport": app.prefs.proxies_on_import.label(),
    });
    if !failed.is_empty() {
        v["failed"] = failed.into();
    }
    if let Some(s) = said {
        v["note"] = s.into();
    }
    Ok(Did::Said(v.to_string()))
}
