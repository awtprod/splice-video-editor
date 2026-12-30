//! The tools that make video files and folders of pictures: an export with everything the export
//! dialog sets, and the render queue it goes to.

use std::path::PathBuf;
use std::sync::mpsc::channel;

use std::path::Path;

use serde_json::{Value, json};
use splice_model::edit::captions::CaptionFile;

use super::files::{path_of, shown};
use super::schema::{choice, flag, list, number, object, or_null, text, whole};
use super::tools::{Did, Kind, Tool, one_line};
use crate::app::SpliceApp;
use crate::export::{Colour, ExportSettings, Mixdown, Span};
use crate::queue::{Job, State};
use crate::recipe::{self, VideoRate};

/// The exports by a short name, in the order of [`recipe::PRESETS`].
const PRESETS: [&str; 4] = ["youtube_1080p", "youtube_4k", "review_copy", "prores_master"];
const COLOURS: [(&str, Colour); 6] = [
    ("as_sources", Colour::Source),
    ("rec709", Colour::Rec709),
    ("rec709_full", Colour::Rec709Full),
    ("rec601", Colour::Rec601),
    ("hdr_pq", Colour::Pq),
    ("hdr_hlg", Colour::Hlg),
];
const SOUNDS: [(&str, Mixdown); 5] = [
    ("stereo", Mixdown::Stereo),
    ("5.1", Mixdown::Surround51),
    ("5.1_to_stereo", Mixdown::Downmix51),
    ("mono", Mixdown::Mono),
    ("none", Mixdown::None),
];

/// What a word of a list stands for.
fn meant<T: Copy>(list: &[(&str, T)], v: &Value) -> Option<T> {
    list.iter().find(|(name, _)| *v == *name).map(|(_, t)| *t)
}

pub fn tools() -> Vec<Tool> {
    let formats: Vec<&str> = crate::export::PRESETS.iter().map(|f| f.0).collect();
    vec![
        Tool {
            name: "export_video",
            kind: Kind::Files,
            about: "Exports the sequence to a new video file, or a new folder of pictures (png, png_alpha: see-through where nothing is, tiff, dpx, exr; Rec. 709, no sound), in the render queue; it goes on in the background, and get_project says how far it is. Begin with a preset, or a format, and give what is to be different. An encoder that is missing on this computer is said, with how to get one.",
            schema: object(
                &[
                    (
                        "preset",
                        choice(
                            &PRESETS,
                            "youtube_1080p and youtube_4k are H.264 for online video, review_copy is small, prores_master is for further work.",
                        ),
                    ),
                    ("format", choice(&formats, "Instead of a preset, or in place of its own.")),
                    (
                        "path",
                        text(
                            "The new file, or the pictures' new folder, its whole path. Its ending follows the format. Beside the project if not given.",
                        ),
                    ),
                    ("width", whole(16, 8192, "As the sequence or the preset if not given; even.")),
                    ("height", whole(16, 8192, "The same.")),
                    ("fps", number(1.0, 240.0, "Another frame rate than the sequence's.")),
                    (
                        "quality",
                        choice(&["high", "standard", "small"], "H.264, HEVC and AV1: how good, whatever the size."),
                    ),
                    ("mbit", number(0.5, 400.0, "Instead of quality: megabits a second.")),
                    (
                        "color",
                        choice(
                            &COLOURS.map(|c| c.0),
                            "as_sources unless given. HDR needs 10-bit HEVC or AV1, or a 10-bit master.",
                        ),
                    ),
                    ("sound", choice(&SOUNDS.map(|s| s.0), "stereo unless given.")),
                    ("sound_kbit", whole(128, 320, "The same formats: 128, 192, 256 or 320.")),
                    (
                        "range",
                        choice(
                            &["whole", "marks", "selection"],
                            "All of it (unless given), from the In to the Out mark, or the selected clips.",
                        ),
                    ),
                    (
                        "loudness",
                        or_null(number(
                            -36.0,
                            -8.0,
                            "Bring the sound to this, LUFS; -14 for online video. As mixed if not given.",
                        )),
                    ),
                    ("true_peak", number(-9.0, 0.0, "Its peaks' limit, dBTP; -1 unless given.")),
                    ("burn_captions", flag("Make the captions part of the picture.")),
                    (
                        "lost_agreed",
                        flag("Asked about something that was lost or is not where it was put, the user agreed."),
                    ),
                    (
                        "as_recorded",
                        flag(
                            "Clips whose separated sound is not worked out are heard as recorded. Only if the user wants that.",
                        ),
                    ),
                    (
                        "caption_files",
                        list(choice(&["srt", "vtt"], "A kind."), 1, 2, "Caption files beside the video."),
                    ),
                ],
                &[],
            ),
            run: export_video,
            says: |_, a| {
                let what = match a["range"].as_str() {
                    Some("marks") => "the marked part",
                    Some("selection") => "the selected clips",
                    _ => "the sequence",
                };
                format!("Export {what} as {}", named(a))
            },
        },
        Tool {
            name: "render_queue",
            kind: Kind::Beside,
            about: "Changes the render queue (get_project lists its exports with their ids): cancels one that runs or waits, tries one again that failed or was cancelled, starts one left from last time (of its project as it was then), works out the separated sound that one lacks before it is started, takes one off the list. They run in the order they were added.",
            schema: object(
                &[
                    ("action", choice(&["cancel", "retry", "start", "separate", "remove"], "What to do.")),
                    (
                        "export",
                        whole(
                            1,
                            i64::MAX,
                            "The export's id; if not given all that action fits, but only what is made or cancelled is removed.",
                        ),
                    ),
                    ("as_recorded", flag("As in export_video.")),
                    ("lost_agreed", flag("As in export_video.")),
                ],
                &["action"],
            ),
            run: render_queue,
            says: |_, a| {
                let which = a["export"].as_u64().map_or("the exports".into(), |i| format!("export {i}"));
                match a["action"].as_str() {
                    Some("cancel") => format!("Cancel {which}"),
                    Some("retry") => format!("Try {which} again"),
                    Some("start") => format!("Make {which} left from last time"),
                    Some("separate") => format!("Work out the separated sound of {which}"),
                    _ => format!("Take {which} off the render queue's list"),
                }
            },
        },
    ]
}

/// What a yes to `lost_agreed` is to.
const LOST_TOO: &str = "as it is, though something in it was lost or is not where it was put";

/// The same with what that is, by the program's own check, in what an export draws: one list, and the user
/// is told of it so. `masks`: with what a magic mask lost, which the export would ask about again.
pub(super) fn lost_too(
    app: &mut SpliceApp,
    drawn: Option<(splice_model::ValidProject, (i64, i64))>,
    base: Option<&Path>,
    masks: bool,
) -> Option<String> {
    let (p, frames) = drawn?;
    // (What is not known in time is not told, and so not agreed to: the export asks.)
    let _ = app.know_upright(&p, base);
    let lost = if masks { splice_engine::subject::told(&app.tell_lost(&p, frames)) } else { String::new() };
    let left = crate::standing::named(app.tell_left(&p, base, frames));
    let all: Vec<_> = [lost, left].into_iter().filter(|s| !s.is_empty()).collect();
    (!all.is_empty()).then(|| format!(", {LOST_TOO}. {}", one_line(&all.join(" "))))
}

/// What the user is told of an export: everything that was chosen, so that a yes is to that.
fn named(a: &Value) -> String {
    let preset = PRESETS.iter().position(|e| a["preset"] == *e).map(|i| recipe::PRESETS[i].name.to_string());
    // (That they get a folder is said with its name.)
    let format = a["format"].as_str().map(|f| crate::export::label(f).replace(" (a folder)", ""));
    let mut parts: Vec<String> = [preset, format].into_iter().flatten().collect();
    if parts.is_empty() {
        parts.push(crate::export::label("h264").into());
    }
    let mut add = |k: &str, unit: &str| {
        if let Some(v) = a.get(k).filter(|v| !v.is_null()) {
            let v = v.as_str().map_or_else(|| v.to_string(), |s| s.replace('_', " "));
            parts.push(format!("{v}{unit}"));
        }
    };
    add("width", " wide");
    add("height", " high");
    add("fps", " fps");
    add("quality", " quality");
    add("mbit", " Mbit/s");
    add("color", "");
    add("sound", " sound");
    add("sound_kbit", " kbit/s sound");
    add("loudness", " LUFS");
    if a["burn_captions"] == true {
        parts.push("captions in the picture".into());
    }
    if a["lost_agreed"] == true {
        parts.push(LOST_TOO.into());
    }
    if a["as_recorded"] == true {
        parts.push("sound that is not separated yet as it was recorded".into());
    }
    if a["lost_agreed"] == true {
        parts.push(LOST_TOO.into());
    }
    let pictures = a["format"].as_str().and_then(crate::export::pictures).is_some();
    let to = match (a["path"].is_string(), pictures) {
        (true, false) => format!("to {}", shown(&a["path"])),
        (true, true) => format!("into the new folder {}", shown(&a["path"])),
        (false, false) => "to a file beside the project".into(),
        (false, true) => "into a new folder beside the project".into(),
    };
    format!("{} {to}", parts.join(", "))
}

pub(super) fn settings(app: &SpliceApp, a: &Value) -> Result<ExportSettings, String> {
    let p = app.doc.project();
    let folder = match (app.doc.base_dir(), a["path"].is_string()) {
        (Some(d), _) => d.to_path_buf(),
        (None, true) => PathBuf::new(),
        (None, false) => return Err("The project has no folder yet: give a path for the video.".into()),
    };
    let mut s = ExportSettings::new(&p.name, &folder);
    if a["path"].is_string() {
        // (A folder may be given with a stroke at its end.)
        s.path = path_of(&a["path"])?.components().collect();
    }
    s.rate = match a["fps"].as_f64() {
        Some(f) => {
            let r = super::projects::rate_of(f).ok_or("There is no such frame rate.")?;
            Some(r).filter(|r| *r != p.frame_rate)
        }
        None => None,
    };
    if let Some(i) = PRESETS.iter().position(|e| a["preset"] == *e) {
        recipe::PRESETS[i].apply(&mut s, p);
    } else {
        s.preset = "h264".into();
        s.quality = VideoRate::High;
    }
    if let Some(f) = a["format"].as_str() {
        s.preset = f.into();
    }
    s.with_extension();
    if crate::export::pictures(&s.preset).is_some() {
        let sound = ["sound_kbit", "loudness", "true_peak"].iter().any(|k| a[k].is_number());
        if sound || a["sound"].is_string() && a["sound"] != "none" {
            return Err(
                "Pictures have no sound: leave what is about sound out, and export that as a file besides.".into()
            );
        }
        if a["color"].is_string() && a["color"] != "as_sources" && a["color"] != "rec709" {
            return Err("Pictures are made in Rec. 709: leave the color out.".into());
        }
        // (By the name the folder will get, which is never one that is there.)
        let mut folder = splice_media::pictures::free(&s.makes()).into_os_string();
        folder.push(format!(".{}", crate::export::extension(&s.preset)));
        s.path = folder.into();
    }
    let own = s.size.unwrap_or((p.width, p.height));
    let side = |k: &str| a[k].as_u64().map(|n| n as u32);
    // (One side alone: the other goes with it.)
    let even = |n: f64| ((n / 2.0).round() as u32) * 2;
    s.size = match (side("width"), side("height")) {
        (None, None) => s.size,
        (Some(w), Some(h)) => Some((w, h)),
        (Some(w), None) => Some((w, even(f64::from(w) * f64::from(own.1) / f64::from(own.0)))),
        (None, Some(h)) => Some((even(f64::from(h) * f64::from(own.0) / f64::from(own.1)), h)),
    }
    .filter(|s| *s != (p.width, p.height));
    if (a["mbit"].is_number() || a["quality"].is_string() || a["sound_kbit"].is_number())
        && !recipe::uses_rate(&s.preset)
    {
        return Err(format!(
            "{} has a rate of its own: quality, mbit and sound_kbit are for H.264, HEVC and AV1.",
            crate::export::label(&s.preset)
        ));
    }
    match (a["mbit"].as_f64(), a["quality"].as_str()) {
        (Some(m), _) => s.quality = VideoRate::Bits((m * 1_000_000.0).round() as u64),
        (None, Some("high")) => s.quality = VideoRate::High,
        (None, Some("standard")) => s.quality = VideoRate::Standard,
        (None, Some(_)) => s.quality = VideoRate::Small,
        (None, None) => {}
    }
    if let Some(k) = a["sound_kbit"].as_u64() {
        let rate = (k * 1000) as u32;
        if !recipe::SOUND_RATES.contains(&rate) {
            return Err("sound_kbit is 128, 192, 256 or 320.".into());
        }
        s.sound_rate = rate;
    }
    s.colour = meant(&COLOURS, &a["color"]).unwrap_or(s.colour);
    s.mixdown = meant(&SOUNDS, &a["sound"]).unwrap_or(s.mixdown);
    s.span = match a["range"].as_str() {
        Some("marks") => Span::InOut,
        Some("selection") => Span::Selection,
        _ => Span::Whole,
    };
    s.loudness = a["loudness"].as_f64();
    s.ceiling = a["true_peak"].as_f64().or(s.ceiling);
    s.burn_captions = a["burn_captions"] == true;
    s.lost = a["lost_agreed"] == true;
    let kind = |k: &Value| if k == "vtt" { CaptionFile::Vtt } else { CaptionFile::Srt };
    s.caption_files = a["caption_files"].as_array().into_iter().flatten().map(kind).collect();
    Ok(s)
}

fn export_video(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let s = settings(app, a)?;
    // (Where the project is on the computer, the model was not told.)
    let to = match a["path"].is_string() {
        true => s.makes().display().to_string(),
        false => format!("{}, beside the project", s.makes().file_name().unwrap_or_default().to_string_lossy()),
    };
    let as_recorded = a["as_recorded"] == true;
    if !crate::encoders::may_be_missing(&s.preset) {
        return Ok(Did::Said(queue(app, s, &to, as_recorded, None)?));
    }
    // (Finding an encoder opens it, which can take seconds.)
    let ((tx, rx), wake) = (channel(), app.agent.wake());
    let (format, ffmpeg) = (s.preset.clone(), app.prefs.ffmpeg.clone());
    let with = std::sync::Arc::new(std::sync::Mutex::new(None));
    let found = with.clone();
    let spawned = std::thread::Builder::new().name("splice-assistant-encoder".into()).spawn(move || {
        crate::encoders::forget_stale();
        let answer = crate::encoders::find(&format, ffmpeg.as_deref()).map(|f| {
            *found.lock().unwrap_or_else(|e| e.into_inner()) = Some(f.what);
        });
        let label = crate::export::label(&format).to_string();
        let _ = tx.send(answer.map_err(|e| format!("This computer has no encoder for {label}. {e}")));
        wake();
    });
    spawned.map_err(|e| e.to_string())?;
    Ok(Did::Once(
        rx,
        Box::new(move |app| {
            let with = with.lock().unwrap_or_else(|e| e.into_inner()).take();
            queue(app, s, &to, as_recorded, with)
        }),
    ))
}

/// Refuses an export that would hear clips as they were recorded although their levels were set. (It would
/// run before their parts are worked out: that waits for exports.)
fn not_separated(app: &mut SpliceApp, s: &ExportSettings) -> Result<(), String> {
    let lacking = app.separated_not_ready(s);
    let Some((first, _)) = lacking.first() else { return Ok(()) };
    let p = app.doc.project();
    let mut ids: Vec<String> = Vec::new();
    let mut nested = false;
    for id in lacking.iter().flat_map(|(h, _)| &h.clips) {
        match p.clip(id) {
            Some(_) if ids.contains(&id.to_string()) => {}
            Some(_) => ids.push(id.to_string()),
            None => nested = true,
        }
    }
    let mut what = format!(
        "Nothing was exported: separated sound is not worked out yet, of “{}” among others, and would be heard as it was recorded.",
        first.media.name
    );
    if lacking.iter().all(|(h, _)| h.media.name == first.media.name) {
        what = what.replace(" among others", "");
    }
    if !ids.is_empty() {
        let more = if ids.len() > 100 { format!(" and {} more", ids.len() - 100) } else { String::new() };
        what +=
            &format!(" First call separate_sound with these clips: {}{more}.", ids[..ids.len().min(100)].join(", "));
    }
    if nested {
        what += " Clips in a nested sequence lack theirs: open that, and call separate_sound for them there.";
    }
    Err(what + " Then export again. Only if the user wants those clips as they were recorded: as_recorded.")
}

/// Why an export is not begun, with what its masks lack.
fn and_maps(why: String, maps: Result<(), String>) -> String {
    match maps {
        Ok(()) => why,
        Err(map) => format!("{why} It lacks something else too, which as_recorded does not change: {map}"),
    }
}

/// Puts an export into the queue; what the model is told of it.
fn queue(
    app: &mut SpliceApp,
    s: ExportSettings,
    to: &str,
    as_recorded: bool,
    encoder: Option<String>,
) -> Result<String, String> {
    let p = app.doc.project();
    let (w, h) = s.size.unwrap_or((p.width, p.height));
    let pictures = crate::export::pictures(&s.preset).is_some();
    let mut v = json!({
        (if pictures { "newFolderInTheRenderQueue" } else { "inTheRenderQueue" }): to,
        "format": crate::export::label(&s.preset),
        "size": format!("{w}x{h}"),
        "fps": (s.rate.unwrap_or(p.frame_rate).as_f64() * 1000.0).round() / 1000.0,
    });
    if let Some(e) = encoder {
        v["encoder"] = e.into();
    }
    let selection: Vec<_> = app.selection.iter().cloned().collect();
    let long = crate::export::seconds(p, &selection, &s);
    if let Some(mb) = long.and_then(|l| recipe::estimated_bytes(&s, l)) {
        v["aboutMegabytes"] = json!(mb / 1_000_000);
    }
    v["note"] = if app.agent.outside.alone.is_some() {
        "It is made only while you are here: call wait_for_exports until it is done.".into()
    } else {
        "It goes on by itself.".into()
    };
    // (Both are said at once: working the parts out takes minutes.)
    let parts = if as_recorded { Ok(()) } else { not_separated(app, &s) };
    parts.map_err(|why| and_maps(why, app.export_maps_ready(&s)))?;
    app.queue_export(s)?;
    v["id"] = json!(app.queue.jobs.last().map(|j| j.id));
    Ok(v.to_string())
}

/// The most exports one call is about: each is named in the question.
const AT_ONCE: usize = 20;

/// Whether an export is in a state for `action`; `named`: it was asked for by itself.
fn fits(action: &str, state: &State, named: bool) -> bool {
    match (action, state) {
        ("cancel", State::Running | State::Waiting) => true,
        ("retry", State::Failed(..) | State::Cancelled) | ("start", State::Kept) => true,
        ("separate", State::Failed(..) | State::Cancelled | State::Kept) => true,
        // (Which of the two words it is for one export makes no difference.)
        ("retry", State::Kept) | ("start", State::Failed(..) | State::Cancelled) => named,
        ("remove", State::Done(..) | State::Cancelled) => true,
        // (What is not made is gone with it: that is said of one by one.)
        ("remove", State::Waiting | State::Failed(..) | State::Kept) => named,
        _ => false,
    }
}

/// The exports a call to render_queue is about, by their ids.
fn meant_of(app: &SpliceApp, a: &Value) -> Vec<u64> {
    let (id, action) = (a["export"].as_u64(), a["action"].as_str().unwrap_or_default());
    let jobs = app.queue.jobs.iter().filter(|j| id.is_none_or(|i| i == j.id));
    jobs.filter(|j| fits(action, &j.state, id.is_some())).take(AT_ONCE).map(|j| j.id).collect()
}

/// The exports a call is about and, of one it takes off the list, whether it is not made then: what
/// the question says of them.
pub(super) fn exports_named(app: &SpliceApp, a: &Value) -> Vec<(u64, bool)> {
    let lost = |s: &State| a["action"] == "remove" && matches!(s, State::Waiting | State::Failed(..) | State::Kept);
    let state = |id: u64| app.queue.jobs.iter().find(|j| j.id == id).map(|j| (id, lost(&j.state)));
    meant_of(app, a).into_iter().filter_map(state).collect()
}

/// Whether a call is about an export left from last time, which nobody has asked for since: the
/// user is asked, whatever they said about changes.
pub(crate) fn about_kept(app: &SpliceApp, a: &Value) -> bool {
    let meant = meant_of(app, a);
    app.queue.jobs.iter().any(|j| j.state == State::Kept && meant.contains(&j.id))
}

/// The question for a call to render_queue: every file or folder it is about, and what becomes of it.
pub(super) fn queue_question(app: &mut SpliceApp, a: &Value) -> Option<String> {
    let meant = meant_of(app, a);
    // (What was agreed to when they were added is said again: that may be a while ago.)
    let starts = matches!(a["action"].as_str(), Some("start" | "retry"));
    let jobs = app.queue.jobs.iter().filter(|j| starts && meant.contains(&j.id));
    let drawn: Vec<_> = jobs.map(|j| (j.drawn(), j.base().map(Path::to_path_buf))).collect();
    let masks = a["lost_agreed"] == true;
    let lost: String = drawn.into_iter().filter_map(|(d, base)| lost_too(app, d, base.as_deref(), masks)).collect();
    let app = &*app;
    let at = |j: &Job| {
        let of = one_line(&j.project().name);
        let left = if j.state == State::Kept {
            format!(" (left from last time, of “{of}” as it was then)")
        } else {
            String::new()
        };
        format!("{}{left}", one_line(&j.settings.makes().display().to_string()))
    };
    let list = |of: &dyn Fn(&Job) -> bool| {
        let jobs = app.queue.jobs.iter().filter(|j| meant.contains(&j.id) && of(j));
        jobs.map(at).collect::<Vec<_>>().join(", ")
    };
    let all = list(&|_| true);
    if all.is_empty() {
        return None;
    }
    Some(match a["action"].as_str()? {
        "cancel" => format!("Cancel the export of {all}"),
        "remove" => {
            let lost = list(&|j| matches!(j.state, State::Waiting | State::Failed(..) | State::Kept));
            match lost.is_empty() {
                true => format!("Take off the render queue's list: {all}. The files stay"),
                false => format!("Take off the render queue, not made: {all}"),
            }
        }
        "separate" => format!("Work out the separated sound of the export of {all}"),
        _ if a["as_recorded"] == true => {
            format!("Export {all}, with sound that is not separated yet as it was recorded{lost}")
        }
        _ => format!("Export {all}{lost}"),
    })
}

const LACKS_PARTS: &str = "Not started: separated sound is not worked out yet, and would be heard as it was recorded. \
    First call render_queue with separate for this export, then start it. Only if the user wants it as it was \
    recorded: as_recorded.";

/// Works out what these exports hear of separated clips, each of its own project.
fn separate_queued(app: &mut SpliceApp, asked: &[u64]) -> Result<Did, String> {
    let jobs = app.queue.jobs.iter().filter(|j| asked.contains(&j.id));
    let lacking: Vec<_> = jobs.flat_map(|j| app.job_not_ready(j)).collect();
    lacking.iter().try_for_each(|(h, _)| app.needs_pack(crate::separate::pack(h.into)))?;
    let answer = |app: &SpliceApp| json!({ "separated": true, "exports": super::look::exports(app) }).to_string();
    if lacking.is_empty() {
        return Ok(Did::Said(answer(app)));
    }
    let (over, waits) = app.work_out_for_tool(&lacking)?;
    let then = move |app: &mut SpliceApp| {
        drop(waits);
        Ok(answer(app))
    };
    Ok(Did::Once(over, Box::new(then)))
}

fn render_queue(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let id = a["export"].as_u64();
    if id.is_some_and(|id| !app.queue.jobs.iter().any(|j| j.id == id)) {
        return Err("There is no such export: get_project lists them.".into());
    }
    let asked = meant_of(app, a);
    if asked.is_empty() {
        return Err(
            "No export is in a state for that: get_project says how they are. What is not made is removed by its id."
                .into(),
        );
    }
    if a["action"] == "separate" {
        return separate_queued(app, &asked);
    }
    let mut not: Vec<(u64, String)> = Vec::new();
    for id in &asked {
        let Some(i) = app.queue.jobs.iter().position(|j| j.id == *id) else { continue };
        match (a["action"].as_str(), &app.queue.jobs[i].state) {
            (Some("cancel"), State::Running) => {
                if let Some(e) = &app.export {
                    e.cancel();
                }
            }
            (Some("cancel"), _) => app.queue.jobs[i].state = State::Cancelled,
            (Some("remove"), _) => drop(app.queue.jobs.remove(i)),
            (_, State::Failed(_, there)) if !there.is_empty() => {
                not.push((*id, "Files are there that it would replace, which is the user's to say in the Render queue panel. Or export again under another name.".to_string()));
            }
            _ => {
                let lacks = a["as_recorded"] != true && !app.job_not_ready(&app.queue.jobs[i]).is_empty();
                let maps = app.job_maps_ready(i, a["lost_agreed"] == true);
                let done = match lacks {
                    true => Err(and_maps(LACKS_PARTS.into(), maps)),
                    false => maps.map_err(|e| format!("Not started: {e}")).and_then(|()| app.retry(i, false)),
                };
                if let Err(e) = done {
                    not.push((*id, e));
                }
            }
        }
    }
    if not.len() == asked.len() {
        return Err(not.swap_remove(0).1);
    }
    let mut out = json!({ "done": asked.len() - not.len(), "exports": super::look::exports(app) });
    if !not.is_empty() {
        out["notDone"] = not.into_iter().map(|(id, why)| json!({ "export": id, "why": why })).collect();
    }
    Ok(Did::Said(out.to_string()))
}
