//! The tools that read and write files on the computer. The user is asked about each, whatever
//! they said about changes: a file's name in a project could say anything to a model, and none
//! of these can be undone. None writes over a file that is there.

use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;

use serde_json::{Value, json};
use splice_model::ValidProject;

use super::change::short;
use super::eyes::Seen;
use super::schema::{choice, flag, list, number, object, or_null, text};
use super::tools::{Did, Kind, Tool, clip_of, clips_of, media_of, one_line, these, unseen};
use crate::app::SpliceApp;
use crate::commands::Command;
use crate::export::{ExportSettings, Span};

/// The exports by a short name, in the order of [`crate::recipe::PRESETS`].
const EXPORTS: [&str; 4] = ["youtube_1080p", "youtube_4k", "review_copy", "prores_master"];
/// The most files named to the user before the rest are counted (their folders are all named).
const NAMED: usize = 8;
/// The most files listed.
const LISTED: usize = 300;

pub fn tools() -> Vec<Tool> {
    let path = |about: &str| text(&format!("{about} The whole path."));
    vec![
        Tool {
            name: "find_files",
            kind: Kind::Files,
            about: "Lists the media files, and the .cube looks, in a folder of the user's computer and its subfolders. Only folders the user named.",
            schema: object(&[("folder", path("The folder."))], &["folder"]),
            run: find_files,
            says: |_, a| format!("List the media files in {}", shown(&a["folder"])),
        },
        Tool {
            name: "import_files",
            kind: Kind::Files,
            about: "Brings media files into the project's bins. They can then be placed with add_clip.",
            schema: object(&[("paths", list(path("A file."), 1, 500, "The files."))], &["paths"]),
            run: import_files,
            says: imports,
        },
        Tool {
            name: "relink_media",
            kind: Kind::Files,
            about: "Points a media item whose file is missing (or has moved) to another file.",
            schema: object(&[("media", text("The item's id.")), ("path", path("The file."))], &["media", "path"]),
            run: |app, a| {
                let id = media_of(app.doc.project(), &a["media"])?.pop().ok_or("Name a media item.")?;
                app.run(Command::Relink(id, path_of(&a["path"])?))?;
                Ok(Did::Said("Relinked.".into()))
            },
            says: |p, a| {
                let item = media_of(p, &a["media"]).ok().and_then(|m| Some(&p.media_by_id(m.first()?)?.name));
                let item = item.map_or("a media item".into(), |n| format!("“{}”", short(n)));
                format!("Use the file {} for {item}", shown(&a["path"]))
            },
        },
        Tool {
            name: "load_look",
            kind: Kind::Files,
            about: "Puts a look from a .cube LUT file on clips. set_color's lutIntensity sets how strong it is, and takes it down to nothing.",
            schema: object(
                &[("clips", list(text("A clip's id."), 1, 500, "The clips.")), ("path", path("The .cube file."))],
                &["clips", "path"],
            ),
            run: |app, a| {
                let path = path_of(&a["path"])?;
                for id in clips_of(app.doc.project(), &a["clips"])? {
                    app.run(Command::LoadLut(id, path.clone()))?;
                }
                Ok(Did::Said("The look is on.".into()))
            },
            says: |p, a| format!("Put the look in {} on {}", shown(&a["path"]), these(p, &a["clips"])),
        },
        Tool {
            name: "save_look",
            kind: Kind::Files,
            about: "Keeps a clip's colour under a name in the user's own looks, for every project. They are asked first.",
            schema: object(
                &[("clip", text("The clip's id.")), ("name", text("A new name, up to 60 letters."))],
                &["clip", "name"],
            ),
            run: |app, a| {
                let clip = clip_of(app.doc.project(), &a["clip"])?;
                let name = a["name"].as_str().unwrap_or_default().trim().to_string();
                app.run(Command::SaveLook { clip, name, replace: false })?;
                Ok(Did::Said("The look is kept.".into()))
            },
            says: |p, a| {
                let name = short(a["name"].as_str().unwrap_or("?"));
                format!("Keep the colour of {} as the look “{name}”", these(p, &a["clip"]))
            },
        },
        Tool {
            name: "export_look",
            kind: Kind::Files,
            about: "Writes a clip's colour, as it is at the playhead, as a .cube LUT for other programs. The answer says what a cube cannot hold.",
            schema: object(
                &[("clip", text("The clip's id.")), ("path", path("Where: a new file ending in .cube."))],
                &["clip", "path"],
            ),
            run: |app, a| {
                let clip = clip_of(app.doc.project(), &a["clip"])?;
                app.run(Command::ExportCube(clip, new_file(&a["path"], &["cube"])?, None))?;
                Ok(Did::Said(app.status.as_ref().map_or_else(|| "Written.".into(), |s| s.text.clone())))
            },
            says: |p, a| format!("Write the colour of {} to {}", these(p, &a["clip"]), shown(&a["path"])),
        },
        Tool {
            name: "import_captions",
            kind: Kind::Files,
            about: "Adds the captions of a SubRip (.srt) file to the timeline.",
            schema: object(&[("path", path("The .srt file."))], &["path"]),
            run: |app, a| {
                let n = app.import_captions(&path_of(&a["path"])?)?;
                Ok(Did::Said(format!("{n} captions came in.")))
            },
            says: |_, a| format!("Import the captions in {}", shown(&a["path"])),
        },
        Tool {
            name: "export_captions",
            kind: Kind::Files,
            about: "Writes the captions to a new .srt or .vtt file.",
            schema: object(&[("path", path("The new file."))], &["path"]),
            run: |app, a| {
                let to = app.export_captions(&new_file(&a["path"], &["srt", "vtt"])?, None)?;
                Ok(Did::Said(format!("Wrote {}.", to.display())))
            },
            says: |_, a| format!("Write the captions to {}", shown(&a["path"])),
        },
        Tool {
            name: "export_markers",
            kind: Kind::Files,
            about: "Writes the list of markers to a new .csv or .txt file.",
            schema: object(&[("path", path("The new file."))], &["path"]),
            run: |app, a| {
                let to = app.export_markers(&new_file(&a["path"], &["csv", "txt"])?, None)?;
                Ok(Did::Said(format!("Wrote {}.", to.display())))
            },
            says: |_, a| format!("Write the markers to {}", shown(&a["path"])),
        },
        Tool {
            name: "export_video",
            kind: Kind::Files,
            about: "Exports the sequence to a new video file, in the render queue; it goes on in the background, and get_project says how far it is. Without a path it goes beside the project.",
            schema: object(
                &[
                    (
                        "preset",
                        choice(
                            &EXPORTS,
                            "youtube_1080p and youtube_4k are H.264 for online video, review_copy is small, prores_master is for further work.",
                        ),
                    ),
                    (
                        "format",
                        or_null(choice(
                            &FORMATS,
                            "Instead of the preset's format. png, png_alpha (transparent), tiff, dpx and exr make a new folder of pictures, without sound.",
                        )),
                    ),
                    ("path", or_null(path("The new file. Its ending follows the format."))),
                    ("range", choice(&["whole", "marks"], "All of it (unless given), or from the In to the Out mark.")),
                    (
                        "loudness",
                        or_null(number(
                            -36.0,
                            -8.0,
                            "Bring the sound to this loudness, LUFS; -14 for online video. As mixed if not given.",
                        )),
                    ),
                    ("burn_captions", flag("Make the captions part of the picture.")),
                ],
                &["preset"],
            ),
            run: export_video,
            says: |_, a| {
                let i = EXPORTS.iter().position(|e| a["preset"] == *e).unwrap_or(0);
                let to = if a["path"].is_string() { format!(" to {}", shown(&a["path"])) } else { String::new() };
                let what = if a["range"] == "marks" { "the marked part" } else { "the sequence" };
                let preset = crate::recipe::PRESETS[i].name;
                match a["format"].as_str() {
                    // (The master is as the sequence is; the others have a size of their own.)
                    Some(f) if i == EXPORTS.len() - 1 => format!("Export {what} as {}{to}", crate::export::label(f)),
                    Some(f) => format!("Export {what} as {}, sized for {preset}{to}", crate::export::label(f)),
                    None => format!("Export {what} as {preset}{to}"),
                }
            },
        },
        Tool {
            name: "save_project",
            kind: Kind::Files,
            about: "Saves the project. A project that has not been saved yet needs a path for its file.",
            schema: object(&[("path", path("A new file for the project; not needed when it has one."))], &[]),
            run: save_project,
            says: |_, a| match a["path"].as_str() {
                Some(_) => format!("Save the project as {}", shown(&a["path"])),
                None => "Save the project".into(),
            },
        },
    ]
}

/// The formats an export can have instead of its preset's ([`crate::export::PRESETS`]).
const FORMATS: [&str; 14] = [
    "h264",
    "hevc",
    "hevc_10bit",
    "av1",
    "av1_10bit",
    "prores",
    "prores_4444",
    "dnxhr_hq",
    "ffv1",
    "png",
    "png_alpha",
    "tiff",
    "dpx",
    "exr",
];

fn shown(v: &Value) -> String {
    one_line(v.as_str().unwrap_or("?"))
}

fn imports(_: &ValidProject, a: &Value) -> String {
    let paths: Vec<PathBuf> = a["paths"].as_array().into_iter().flatten().map(|p| shown(p).into()).collect();
    let mut folders: Vec<&Path> = Vec::new();
    for f in paths.iter().filter_map(|p| p.parent()) {
        if !folders.contains(&f) {
            folders.push(f);
        }
    }
    let one = if let [f] = folders[..] { Some(f) } else { None };
    let name = |p: &PathBuf| one.map_or(&**p, |f| p.strip_prefix(f).unwrap_or(p)).display().to_string();
    let mut says = format!("Import {}", paths.iter().take(NAMED).map(name).collect::<Vec<_>>().join(", "));
    let rest = &paths[NAMED.min(paths.len())..];
    if !rest.is_empty() {
        says.push_str(&format!(" and {} more", rest.len()));
    }
    // (Of the ones that are not named, where they are.)
    folders.retain(|f| one.is_some() || rest.iter().any(|p| p.parent() == Some(f)));
    if one.is_some() || !rest.is_empty() {
        let list = folders.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ");
        says.push_str(&format!(" from {list}"));
    }
    says
}

/// A path written out in full (what a relative one is relative to, nobody here can know).
fn path_of(v: &Value) -> Result<PathBuf, String> {
    let text = v.as_str().unwrap_or_default().trim();
    let path = PathBuf::from(text);
    if !path.is_absolute() {
        return Err(format!("\"{text}\" is not a whole path."));
    }
    // (It is not what the user was shown.)
    if text.chars().any(|c| c.is_control() || unseen(c)) {
        return Err("There are line breaks or invisible characters in that path. Ask the user to rename it, or to do this from the File menu.".into());
    }
    Ok(path)
}

/// Where a new file goes, of one of these kinds only: with what the project says in it, a file
/// of another name could be something the computer runs.
fn new_file(v: &Value, endings: &[&str]) -> Result<PathBuf, String> {
    let path = path_of(v)?;
    if !path.extension().is_some_and(|e| endings.iter().any(|w| e.eq_ignore_ascii_case(w))) {
        return Err(format!("The file's name has to end in .{}.", endings.join(" or .")));
    }
    Ok(path)
}

fn find_files(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let folder = path_of(&a["folder"])?;
    let ((tx, rx), wake) = (channel(), app.agent.wake());
    splice_media::redact::remember_folder(&folder);
    let spawned = std::thread::Builder::new().name("splice-assistant-files".into()).spawn(move || {
        let _ = tx.send(listing(&folder).map(|text| Seen { text, picture: None }));
        wake();
    });
    spawned.map_err(|e| e.to_string())?;
    Ok(Did::Soon(rx))
}

fn listing(folder: &Path) -> Result<String, String> {
    if !folder.is_dir() {
        return Err(format!("There is no folder {}.", folder.display()));
    }
    let mut files = crate::probe::media_in_folder(folder);
    let looks = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path());
    files.extend(looks.filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cube"))));
    let all = files.len();
    let names: Vec<String> =
        files.iter().take(LISTED).map(|f| f.strip_prefix(folder).unwrap_or(f).display().to_string()).collect();
    Ok(json!({ "folder": folder.display().to_string(), "inAll": all, "files": names }).to_string())
}

fn import_files(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let paths: Vec<PathBuf> = a["paths"].as_array().into_iter().flatten().map(path_of).collect::<Result<_, _>>()?;
    if let Some(p) = paths.iter().find(|p| !p.is_file()) {
        return Err(format!("{} is not a file.", p.display()));
    }
    app.agent.coming.paths.extend(paths.iter().cloned());
    app.run(Command::Import(paths))?;
    Ok(Did::Importing)
}

fn export_video(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p: ValidProject = app.doc.project().clone();
    let i = EXPORTS.iter().position(|e| a["preset"] == *e).ok_or("There is no such preset.")?;
    let folder = match (app.doc.base_dir(), a["path"].is_string()) {
        (Some(d), _) => d.to_path_buf(),
        (None, true) => PathBuf::new(),
        (None, false) => return Err("The project has no folder yet: give a path for the video.".into()),
    };
    let mut s = ExportSettings::new(&p.name, &folder);
    if a["path"].is_string() {
        s.path = path_of(&a["path"])?;
    }
    crate::recipe::PRESETS[i].apply(&mut s, &p);
    if let Some(f) = a["format"].as_str().filter(|f| FORMATS.contains(f)) {
        s.preset = f.into();
        s.with_extension();
    }
    s.span = if a["range"] == "marks" { Span::InOut } else { Span::Whole };
    s.loudness = a["loudness"].as_f64();
    s.burn_captions = a["burn_captions"] == true;
    // (Where the project is on the computer, the model was not told.)
    let to = match a["path"].is_string() {
        true => s.makes().display().to_string(),
        false => format!("{}, beside the project", s.makes().file_name().unwrap_or_default().to_string_lossy()),
    };
    let to = if crate::export::pictures(&s.preset).is_some() { format!("a folder of pictures, {to}") } else { to };
    app.queue_export(s)?;
    let then = if app.agent.outside.alone.is_some() {
        "It is made only while you are here: call wait_for_exports until it is done."
    } else {
        "It goes on by itself."
    };
    Ok(Did::Said(format!("In the render queue: {to}. {then}")))
}

fn save_project(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    if a["path"].is_string() {
        let to = app.doc.save_target(Some(&path_of(&a["path"])?))?;
        let to = new_file(&json!(to.to_string_lossy()), &[crate::document::EXTENSION])?;
        if to.exists() {
            return Err(format!("{} is there already: choose another name.", to.display()));
        }
        app.run(Command::SaveAs(to))?;
    } else if app.doc.path.is_some() {
        app.run(Command::Save)?;
    } else {
        return Err("The project has no file yet: ask the user where to save it.".into());
    }
    if app.agent.outside.alone.is_some() {
        // (No window shows how it went, or waits for it.)
        app.wait_background(std::time::Duration::from_secs(60));
        if app.doc.dirty() {
            let why = app.status.as_ref().map_or_else(String::new, |s| s.text.clone());
            return Err(format!("The project was not saved. {why}"));
        }
        return Ok(Did::Said("Saved.".into()));
    }
    Ok(Did::Said("Saving it.".into()))
}
