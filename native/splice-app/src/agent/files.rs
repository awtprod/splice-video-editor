//! The tools that read and write files on the computer. The user is asked about each, whatever
//! they said about changes: a file's name in a project could say anything to a model, and none
//! of these can be undone. None writes over a file that is there, but for `save_project` with the
//! project's own.

use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;

use serde_json::{Value, json};
use splice_model::ValidProject;
use splice_model::schema::ClipKind;

use super::change::short;
use super::eyes::Seen;
use super::schema::{flag, list, object, text};
use super::tools::{Did, Kind, Tool, clip_of, clips_of, media_of, one_line, these, unseen};
use crate::app::SpliceApp;
use crate::commands::Command;

fn is_title(p: &ValidProject, a: &Value) -> bool {
    clip_of(p, &a["clip"]).is_ok_and(|id| p.clip(&id).is_some_and(|c| c.kind == ClipKind::Title))
}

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
            schema: object(
                &[
                    ("media", text("The item's id.")),
                    ("path", path("The file.")),
                    ("as_proxy", flag("Keep the original and use this film as its stand-in: camera RAW only.")),
                ],
                &["media", "path"],
            ),
            run: |app, a| {
                let id = media_of(app.doc.project(), &a["media"])?.pop().ok_or("Name a media item.")?;
                let path = path_of(&a["path"])?;
                if a["as_proxy"] == true {
                    if !path.is_file() {
                        return Err(format!("{} is not a file.", path.display()));
                    }
                    app.run(Command::Proxies(crate::proxies::Do::Attach(vec![(id, path)])))?;
                    let said = "It is being looked at whether the film fits; the status line of the window says so.";
                    return Ok(Did::Said(said.into()));
                }
                app.run(Command::Relink(id, path))?;
                Ok(Did::Said("Relinked.".into()))
            },
            says: |p, a| {
                let item = media_of(p, &a["media"]).ok().and_then(|m| Some(&p.media_by_id(m.first()?)?.name));
                let item = item.map_or("a media item".into(), |n| format!("“{}”", short(n)));
                let what = if a["as_proxy"] == true { "as the proxy of" } else { "for" };
                format!("Use the file {} {what} {item}", shown(&a["path"]))
            },
        },
        Tool {
            name: "load_look",
            kind: Kind::Files,
            about: "Puts a look from a .cube LUT file on clips. set_color's lutIntensity sets how strong it is, and takes it down to nothing. Or, with media, uses a technical .cube as those items' input colour, before any grade.",
            schema: object(
                &[
                    ("clips", list(text("A clip's id."), 1, 500, "The clips.")),
                    ("media", list(text("A media item's id."), 1, 500, "Or media items.")),
                    ("path", path("The .cube file.")),
                ],
                &["path"],
            ),
            run: |app, a| {
                let path = path_of(&a["path"])?;
                if a["media"].is_array() == a["clips"].is_array() {
                    return Err("Give clips, or media.".into());
                }
                if a["media"].is_array() {
                    let ids = media_of(app.doc.project(), &a["media"])?;
                    app.run(Command::SetInput(ids, crate::input_colour::InputChoice::Lut(path)))?;
                    return Ok(Did::Said("Their pictures go through it now.".into()));
                }
                for id in clips_of(app.doc.project(), &a["clips"])? {
                    app.run(Command::LoadLut(id, path.clone()))?;
                }
                Ok(Did::Said("The look is on.".into()))
            },
            says: |p, a| match a["media"].is_array() {
                true => format!("Read {} through the LUT {}", super::craft::items(p, &a["media"]), shown(&a["path"])),
                false => format!("Put the look in {} on {}", shown(&a["path"]), these(p, &a["clips"])),
            },
        },
        Tool {
            name: "save_look",
            kind: Kind::Files,
            about: "Keeps a clip's colour, or a title's look, under a name in the user's own looks, for every project. They are asked first.",
            schema: object(
                &[("clip", text("The clip's id.")), ("name", text("A new name, up to 60 letters."))],
                &["clip", "name"],
            ),
            run: |app, a| {
                let clip = clip_of(app.doc.project(), &a["clip"])?;
                let name = a["name"].as_str().unwrap_or_default().trim().to_string();
                if is_title(app.doc.project(), a) {
                    super::craft::title_looks(app)?;
                    if app.prefs.title_looks.iter().any(|l| l.name == crate::title_looks::tidy(&name)) {
                        return Err(format!("There is a title look “{name}” already: take another name."));
                    }
                    app.run(Command::SaveTitleLook(clip, name))?;
                    return Ok(Did::Said("The title look is kept.".into()));
                }
                app.run(Command::SaveLook { clip, name, replace: false })?;
                Ok(Did::Said("The look is kept.".into()))
            },
            says: |p, a| {
                let name = short(a["name"].as_str().unwrap_or("?"));
                let what = if is_title(p, a) { "look" } else { "colour" };
                format!("Keep the {what} of {} as the look “{name}” in Splice's settings", these(p, &a["clip"]))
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

pub(super) fn shown(v: &Value) -> String {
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
pub(super) fn path_of(v: &Value) -> Result<PathBuf, String> {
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
pub(super) fn new_file(v: &Value, endings: &[&str]) -> Result<PathBuf, String> {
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
        // (How the save itself went: other work ends in this time too, and may fail or change the project.)
        if app.writer.pending > 0 {
            return Err("The project is not saved yet: writing it takes long. Save again to see how it went.".into());
        }
        if let Some(why) = app.unsaved.take() {
            return Err(format!("The project was not saved. {why}"));
        }
        return Ok(Did::Said("Saved.".into()));
    }
    Ok(Did::Said("Saving it.".into()))
}
