//! The tools that read the project, and those that move the playhead and the selection.

use serde_json::{Value, json};
use splice_model::edit::project_ops::track_count;
use splice_model::schema::{TrackKind, TrackRef};
use splice_model::{Time, ValidProject};

use super::eyes::{self, Look};
use super::fields;
use super::schema::{choice, flag, list, number, object, seconds, text, whole};
use super::tools::{Did, Kind, Tool, clip_of, clip_row, clips_of, media_kind, media_of, secs, time_of, track_of};
use crate::app::SpliceApp;
use crate::commands::{Command, SelectMode};

/// How many rows a list has at once.
const ROWS: usize = 100;
/// The most frames looked at in one go.
const FRAMES: usize = 16;

pub fn tools() -> Vec<Tool> {
    let paged = || whole(0, 1_000_000, "Rows to leave out from the start: to go on in a long list.");
    vec![
        Tool {
            name: "get_project",
            kind: Kind::Look,
            about: "The open sequence: size, frame rate, length, tracks and their settings, In and Out marks, playhead, selection, and what is exporting. Start here. Also turns timecodes into seconds.",
            schema: object(
                &[(
                    "timecodes",
                    list(text("As the timeline shows it, like 01:00:12:08."), 0, 50, "Timecodes to turn into seconds."),
                )],
                &[],
            ),
            run: get_project,
            says: |_, _| "Look at the project".into(),
        },
        Tool {
            name: "list_clips",
            kind: Kind::Look,
            about: "The clips on the timeline in order: id, track, name, start and end in seconds, where they begin in their source, links, and what has been done to them. At most 100 at a time.",
            schema: object(
                &[
                    ("track", text("Only this track, like V1 or A2.")),
                    ("from", seconds("Only clips that end after this.")),
                    ("to", seconds("Only clips that start before this.")),
                    ("skip", paged()),
                ],
                &[],
            ),
            run: list_clips,
            says: |_, _| "Look at the clips".into(),
        },
        Tool {
            name: "get_clips",
            kind: Kind::Look,
            about: "Everything about up to 8 clips: colour, effects, keyframes (times from the clip's start), sound, title style.",
            schema: object(&[("clips", list(text("A clip's id."), 1, 8, "Their ids."))], &["clips"]),
            run: get_clips,
            says: |_, _| "Look at a clip's settings".into(),
        },
        Tool {
            name: "list_media",
            kind: Kind::Look,
            about: "The project's media (its bins): id, name, kind, length, whether its file is missing, whether it is used on the timeline. At most 100 at a time.",
            schema: object(
                &[
                    ("search", text("Only items with this in their name.")),
                    ("bin", text("Only items in this bin.")),
                    ("unused", flag("Only items that are not on the timeline.")),
                    ("skip", paged()),
                ],
                &[],
            ),
            run: list_media,
            says: |_, _| "Look at the media".into(),
        },
        Tool {
            name: "list_markers_and_captions",
            kind: Kind::Look,
            about: "The timeline's markers and captions with their ids, times and text. At most 200 of each at a time.",
            schema: object(
                &[
                    ("from", seconds("Only what is after this.")),
                    ("to", seconds("Only what is before this.")),
                    ("skip", paged()),
                ],
                &[],
            ),
            run: list_marks,
            says: |_, _| "Look at the markers and captions".into(),
        },
        Tool {
            name: "look",
            kind: Kind::Picture,
            about: "Shows you the picture. Give times on the timeline, or clips (one frame from the middle of each), or a media item that need not be on the timeline (with times in it, or 9 frames across it). Several frames come as one sheet. Use it to know what is in the footage and to check a grade, a title or an effect after you changed it.",
            schema: object(
                &[
                    ("times", list(seconds("Seconds."), 1, FRAMES, "Which moments.")),
                    ("clips", list(text("A clip's id."), 1, FRAMES, "Which clips.")),
                    ("media", text("A media item's id.")),
                    ("large", flag("Larger, to see details: for one or two frames.")),
                ],
                &[],
            ),
            run: look,
            says: |_, _| "See the picture".into(),
        },
        Tool {
            name: "measure_picture",
            kind: Kind::Look,
            about: "What the scopes say of a frame, in percent of the signal: how dark and bright it is (luma, red, green, blue), its saturation, its colour cast, what is clipped. Measure before and after a colour change, and to match one shot to another. A usual exposure has its darkest 1% at 2 to 8, its brightest 1% at 80 to 95. A neutral picture's red, green and blue means are near one another.",
            schema: object(
                &[
                    ("time", seconds("The moment (the playhead if not given).")),
                    ("clip", text("Only this clip, without titles and other tracks; the time may be left out.")),
                ],
                &[],
            ),
            run: measure_picture,
            says: |_, _| "Measure the picture".into(),
        },
        Tool {
            name: "listen",
            kind: Kind::Look,
            about: "Measures the sound: loudness (LUFS), true peak, and the stretches that are quieter than a level, which is how to find pauses to cut. Of the timeline's mix from one time to another, of one clip by itself, or of a media item. No words are recognised. Online video is usually delivered at -14 LUFS, television at -23 or -24, with true peaks under -1 dBTP.",
            schema: object(
                &[
                    ("from", seconds("From here (the start if not given).")),
                    ("to", seconds("To here (the end if not given).")),
                    ("clip", text("Only this clip's own sound; the answer's times are the timeline's.")),
                    ("media", text("Only this media item; times are in it.")),
                    (
                        "quieter_than",
                        number(-90.0, 0.0, "dBFS. -40 unless given: right for clean speech; -30 with noise behind it."),
                    ),
                    ("at_least", number(0.05, 60.0, "Seconds a quiet stretch lasts to be listed; 0.5 unless given.")),
                ],
                &[],
            ),
            run: listen,
            says: |_, _| "Measure the sound".into(),
        },
        Tool {
            name: "go_to",
            kind: Kind::Place,
            about: "Moves the user's playhead, to show them something; it can start playing from there.",
            schema: object(&[("time", seconds("Where to.")), ("play", flag("Play from there."))], &["time"]),
            run: go_to,
            says: |p, a| format!("Go to {}", super::tools::at(p, &a["time"])),
        },
        Tool {
            name: "select_clips",
            kind: Kind::Place,
            about: "Selects clips for the user, to show which ones are meant. An empty list selects nothing.",
            schema: object(&[("clips", list(text("A clip's id."), 0, 500, "Their ids."))], &["clips"]),
            run: select_clips,
            says: |p, a| format!("Select {}", super::tools::these(p, &a["clips"])),
        },
        Tool {
            name: "undo",
            kind: Kind::Place,
            about: "Takes back the last steps, or makes them again, when the user asks for it.",
            schema: object(
                &[("what", choice(&["undo", "redo"], "Which.")), ("steps", whole(1, 20, "How many; 1 unless given."))],
                &["what"],
            ),
            run: undo,
            says: |_, a| {
                let what = if a["what"] == "redo" { "Redo" } else { "Undo" };
                match a["steps"].as_u64() {
                    Some(n) if n > 1 => format!("{what} the last {n} steps, your own among them"),
                    _ => format!("{what} the last step"),
                }
            },
        },
    ]
}

fn get_project(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p = app.doc.project().clone();
    let tc = p.timecode();
    let mut tracks = Vec::new();
    for kind in [TrackKind::Video, TrackKind::Audio] {
        for n in 1..=track_count(&p, kind) {
            let Some(t) = TrackRef::new(kind, i64::from(n)) else { continue };
            tracks.push(track_row(&p, t));
        }
    }
    let marks = p.marks.clone().unwrap_or_default();
    app.read_looks();
    let looks: Vec<String> = app.looks().iter().map(|l| l.name.clone()).collect();
    let mut v = json!({
        "sequence": p.name,
        "width": p.width,
        "height": p.height,
        "framesPerSecond": (p.frame_rate.as_f64() * 1000.0).round() / 1000.0,
        "length": secs(p.timeline_end()),
        "timecodeOfTheStart": tc.label(Time::ZERO),
        "playhead": secs(app.doc.editor.time),
        "selectedClips": app.selection.iter().take(50).map(|c| c.as_str()).collect::<Vec<_>>(),
        "clips": p.clips.len(),
        "mediaItems": p.media.len(),
        "captions": p.captions.iter().flatten().count(),
        "markers": p.markers.iter().flatten().count(),
        "bins": p.bins.iter().flatten().take(100).collect::<Vec<_>>(),
        "tracks": tracks,
        "savedLooks": looks,
        "savedTitleLooks": app.prefs.title_looks.iter().map(|l| &l.name).collect::<Vec<_>>(),
        "savedOnDisk": app.doc.path.is_some(),
        "unsavedChanges": app.doc.dirty(),
    });
    if marks.mark_in.is_some() || marks.mark_out.is_some() {
        v["marks"] = json!({ "in": marks.mark_in.map(secs), "out": marks.mark_out.map(secs) });
    }
    if let Some(fx) = &p.master_fx {
        v["masterSoundEffects"] = serde_json::to_value(fx).unwrap_or_default();
    }
    if !app.doc.nests.is_empty() {
        v["inside"] = json!("a nested sequence: edits are made in it");
    }
    if let Some(f) = &app.doc.foreign {
        let name = f.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        v["openedFrom"] = json!({ "program": f.kind.name(), "file": name });
    }
    app.find_recoveries();
    let now = crate::document::unix_now();
    let kept = |r: &crate::document::RecoveryEntry| json!({ "project": r.info.name, "kept": crate::document::ago(now, r.info.saved_at) });
    let kept: Vec<Value> = app.recoveries.iter().take(20).map(kept).collect();
    if !kept.is_empty() {
        v["autosaves"] = json!(kept);
    }
    let exports = exports(app);
    if !exports.is_empty() {
        v["exports"] = exports.into();
    }
    let times = a["timecodes"].as_array().into_iter().flatten().filter_map(Value::as_str);
    let turned: Vec<Value> = times
        .map(|t| match tc.parse_position(t, Time::ZERO) {
            Ok(at) => json!({ "timecode": t, "seconds": secs(at) }),
            Err(e) => json!({ "timecode": t, "error": e.to_string() }),
        })
        .collect();
    if !turned.is_empty() {
        v["timecodes"] = turned.into();
    }
    Ok(Did::Said(v.to_string()))
}

/// The exports and how far they are, those that are not made first, the newest before the others.
pub(crate) fn exports(app: &SpliceApp) -> Vec<Value> {
    let (left, over): (Vec<_>, Vec<_>) = app.queue.jobs.iter().rev().partition(|j| j.remains());
    left.into_iter().chain(over).take(20).map(|j| export_row(app, j)).collect()
}

fn export_row(app: &SpliceApp, j: &crate::queue::Job) -> Value {
    use crate::queue::State;
    let mut v = json!({ "id": j.id, "file": j.settings.makes().file_name().unwrap_or_default().to_string_lossy() });
    let (state, more) = match &j.state {
        State::Kept => match j.why() {
            Some(why) => ("left from last time, not made", Some(("why", json!(super::tools::without_folders(why))))),
            None => ("left from last time, not started", None),
        },
        State::Waiting => ("waiting", None),
        State::Running => {
            let (done, all) = app.export.as_ref().map_or((0, 1), |e| e.progress());
            ("running", Some(("percent", json!(done * 100 / all.max(1)))))
        }
        State::Done(_, warnings) => ("done", Some(("warnings", json!(warnings)))),
        State::Failed(why, _) => ("failed", Some(("why", json!(super::tools::without_folders(why))))),
        State::Cancelled => ("cancelled", None),
    };
    v["state"] = state.into();
    if j.state == State::Kept && j.project().name != app.doc.project().name {
        v["project"] = j.project().name.as_str().into();
    }
    if let Some((k, x)) = more.filter(|m| m.1 != json!([])) {
        v[k] = x;
    }
    v
}

fn track_row(p: &ValidProject, t: TrackRef) -> Value {
    let kind = if t.is_audio() { splice_model::schema::ClipKind::Audio } else { splice_model::schema::ClipKind::Video };
    let state = p.track_state_of(&kind, t);
    let mut v = json!({ "track": t.to_string(), "clips": p.clips.iter().filter(|c| c.track == t).count() });
    for (name, on) in [("locked", state.locked == Some(true)), ("hidden", state.hidden == Some(true))] {
        if on {
            v[name] = json!(true);
        }
    }
    if state.sync_locked == Some(false) {
        v["staysWhenOthersRipple"] = json!(true);
    }
    let mix = p.track_mix.as_ref().filter(|_| t.is_audio()).and_then(|m| m.get(&t.signed().to_string()));
    if let Some(m) = mix {
        let set = [("muted", m.mute == Some(true)), ("solo", m.solo == Some(true))];
        set.into_iter().filter(|s| s.1).for_each(|(k, _)| v[k] = json!(true));
        for (k, n) in [("gainPercent", m.gain), ("pan", m.pan)] {
            if let Some(n) = n {
                v[k] = json!(n);
            }
        }
        if let Some(fx) = &m.fx {
            v["soundEffects"] = serde_json::to_value(fx).unwrap_or_default();
        }
        let points = |l: &Option<Vec<splice_model::schema::AutomationPoint>>| {
            let l = l.iter().flatten().take(100);
            l.map(|k| json!({ "time": secs(k.time), "value": k.value })).collect::<Vec<_>>()
        };
        if let Some(k) = &m.keyframes {
            let k = serde_json::from_value::<Points>(serde_json::to_value(k).unwrap_or_default()).unwrap_or_default();
            v["automation"] = json!({ "volume": points(&k.volume), "pan": points(&k.pan) });
        }
    }
    v
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct Points {
    volume: Option<Vec<splice_model::schema::AutomationPoint>>,
    pan: Option<Vec<splice_model::schema::AutomationPoint>>,
}

fn skip(a: &Value) -> usize {
    a["skip"].as_u64().unwrap_or(0) as usize
}

/// A list's rows from `skip` on, and how many there are in all.
fn page(rows: Vec<Value>, skip: usize, most: usize, name: &str) -> Value {
    let all = rows.len();
    let shown: Vec<Value> = rows.into_iter().skip(skip).take(most).collect();
    let next = skip + shown.len();
    let mut v = json!({ "inAll": all });
    v[name] = shown.into();
    if next < all {
        v["goOnWith"] = json!({ "skip": next });
    }
    v
}

fn list_clips(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p = app.doc.project().clone();
    let track = track_of(&a["track"])?;
    let (from, to) = (time_of(&p, &a["from"])?, time_of(&p, &a["to"])?);
    let mut clips: Vec<_> = p
        .clips
        .iter()
        .filter(|c| track.is_none_or(|t| c.track == t))
        .filter(|c| from.is_none_or(|t| c.end() > t) && to.is_none_or(|t| c.start < t))
        .collect();
    clips.sort_by_key(|c| (c.start, c.track));
    let rows = clips.into_iter().map(|c| clip_row(&p, c)).collect();
    Ok(Did::Said(page(rows, skip(a), ROWS, "clips").to_string()))
}

fn get_clips(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p = app.doc.project().clone();
    let mut out = Vec::new();
    for id in clips_of(&p, &a["clips"])? {
        let c = p.clip(&id).expect("looked up");
        let mut row = clip_row(&p, c);
        // (Without a look's samples: they are a hundred thousand numbers.)
        let mut c = (**c).clone();
        let look = c.color.as_mut().and_then(|c| c.lut.take()).map(|l| crate::grade::lut_title(&l));
        let mut v = serde_json::to_value(&c).map_err(|e| e.to_string())?;
        fields::readable(&mut v);
        for k in [
            "volume",
            "pan",
            "opacity",
            "transform",
            "color",
            "effects",
            "finish",
            "denoise",
            "cornerPin",
            "follow",
            "audioFx",
            "separate",
            "titleStyle",
            "channelMap",
            "rawSettings",
            "multicamAngle",
        ] {
            if let Some(v) = v.get(k).filter(|v| !v.is_null()) {
                row[k] = v.clone();
            }
        }
        super::camera::row(&c, &mut row);
        if let Some(l) = look {
            row["color"]["look"] = l.into();
        }
        if c.kind == splice_model::schema::ClipKind::Title {
            row["text"] = json!(c.title);
        }
        for (k, t) in [("fadeIn", c.fade_in), ("fadeOut", c.fade_out), ("transitionSeconds", c.transition_duration)] {
            if let Some(t) = t {
                row[k] = json!(secs(t));
            }
        }
        if let Some(keys) = &c.keyframes {
            for (prop, list) in keys {
                let list: Vec<Value> = list
                    .iter()
                    .take(100)
                    .map(|k| {
                        let mut v = json!({ "time": secs(k.time), "value": k.value });
                        if let Some(e) = &k.interp {
                            v["easing"] = e.as_str().into();
                        }
                        v
                    })
                    .collect();
                row["keyframes"][prop] = list.into();
            }
        }
        out.push(row);
    }
    Ok(Did::Said(Value::Array(out).to_string()))
}

fn list_media(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p = app.doc.project().clone();
    let search = a["search"].as_str().map(str::to_lowercase);
    let bin = a["bin"].as_str();
    let used = splice_model::edit::uses::needed_in_all(&p);
    let rows = p
        .media
        .iter()
        .filter(|m| search.as_ref().is_none_or(|s| m.name.to_lowercase().contains(s)))
        .filter(|m| bin.is_none_or(|b| m.bin.as_deref() == Some(b)))
        .filter(|m| a["unused"] != true || !used.contains(&m.id))
        .map(|m| {
            let mut v = media_row(app, m);
            v["used"] = json!(used.contains(&m.id));
            v
        })
        .collect();
    Ok(Did::Said(page(rows, skip(a), ROWS, "media").to_string()))
}

/// A media item in a line.
pub fn media_row(app: &SpliceApp, m: &splice_model::schema::Media) -> Value {
    let mut v = json!({ "id": m.id.as_str(), "name": m.name, "kind": media_kind(m) });
    if m.duration > Time::ZERO && m.still != Some(true) {
        v["length"] = json!(secs(m.duration));
    }
    super::gaps::subclip_row(app.doc.project(), m, &mut v);
    if let Some(b) = &m.bin {
        v["bin"] = b.as_str().into();
    }
    if m.audio_channels.unwrap_or(0) == 0 && media_kind(m) == "video" {
        v["sound"] = json!(false);
    }
    if let Some(i) = app.probed.get(&m.id).filter(|i| i.video) {
        v["size"] = json!(format!("{}x{}", i.width, i.height));
        v["framesPerSecond"] = json!(i.fps());
    }
    let file = matches!(media_kind(m), "video" | "sound" | "still");
    if file && app.resolve_media(m).is_none() {
        v["fileIsMissing"] = json!(true);
    }
    v
}

fn list_marks(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p = app.doc.project().clone();
    let (from, to) = (time_of(&p, &a["from"])?, time_of(&p, &a["to"])?);
    let inside = |t: Time| from.is_none_or(|f| t >= f) && to.is_none_or(|e| t <= e);
    let markers: Vec<Value> = crate::markers::rows(&p)
        .into_iter()
        .filter(|m| inside(m.at))
        .map(|m| {
            json!({ "id": m.id, "time": secs(m.at), "name": m.name, "color": m.color, "note": m.note,
                    "length": m.duration.map(secs), "onClip": m.clip.map(|c| c.to_string()) })
        })
        .collect();
    let mut captions: Vec<_> = p.captions.iter().flatten().filter(|c| inside(c.start)).collect();
    captions.sort_by_key(|c| c.start);
    let rows = captions
        .into_iter()
        .map(|c| json!({ "id": c.id, "start": secs(c.start), "end": secs(c.start + c.duration), "text": c.text }))
        .collect();
    let mut v = page(rows, skip(a), 200, "captions");
    let mut more = page(markers, skip(a), 200, "markers");
    v["markers"] = more["markers"].take();
    if let Some(next) = more.get("goOnWith").filter(|_| v.get("goOnWith").is_none()) {
        v["goOnWith"] = next.clone();
    }
    if p.captions.is_some() {
        v["captionStyle"] = splice_model::edit::caption_style::caption_style(&p).into();
    }
    Ok(Did::Said(v.to_string()))
}

fn start(app: &mut SpliceApp, p: ValidProject, look: Look) -> Result<Did, String> {
    let (setting, wake) = (app.look_setting(), app.agent.wake());
    Ok(Did::Soon(eyes::look(p, look, setting, wake)))
}

/// `n` moments spread over a length, none at its very ends.
fn spread(length: Time, n: usize) -> Vec<Time> {
    let s = length.as_secs_f64();
    (0..n).filter_map(|i| Time::from_secs_f64(s * (i as f64 + 0.5) / n as f64)).collect()
}

fn look(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    if app.gpu.is_none() {
        return Err("There is no graphics processor to draw the picture with.".into());
    }
    let p = app.doc.project().clone();
    let given: Vec<f64> = a["times"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
    let time = |t: &f64| Time::from_secs_f64(*t).ok_or_else(|| format!("{t} s is no time on the timeline."));
    let mut times: Vec<Time> = given.iter().map(time).collect::<Result<_, _>>()?;
    let mut on = p.clone();
    if !a["media"].is_null() {
        let id = media_of(&p, &a["media"])?.pop().ok_or("Name a media item.")?;
        on = eyes::only_media(&p, &id)?;
        if times.is_empty() {
            let still = p.media_by_id(&id).is_some_and(|m| m.still == Some(true));
            times = spread(on.timeline_end(), if still { 1 } else { 9 });
        }
    } else if !a["clips"].is_null() {
        for id in clips_of(&p, &a["clips"])? {
            let c = p.clip(&id).expect("looked up");
            times.push(c.start + Time::from_ticks(c.duration.ticks() / 2));
        }
    }
    times.truncate(FRAMES);
    if times.is_empty() {
        times.push(app.doc.editor.time);
    }
    let end = on.timeline_end();
    if let Some(t) = times.iter().find(|t| **t >= end && end > Time::ZERO) {
        return Err(format!("{} s is after the end ({} s).", secs(*t), secs(end)));
    }
    let width = match (times.len(), a["large"] == true) {
        (1 | 2, true) => 1280,
        (1, _) => 768,
        (2..=4, _) => 512,
        _ => 384,
    };
    start(app, on, Look::Frames { times, width })
}

fn measure_picture(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    if app.gpu.is_none() {
        return Err("There is no graphics processor to draw the picture with.".into());
    }
    let p = app.doc.project().clone();
    let mut time = time_of(&p, &a["time"])?;
    let mut on = p.clone();
    if !a["clip"].is_null() {
        let id = clip_of(&p, &a["clip"])?;
        let c = p.clip(&id).expect("looked up");
        let middle = c.start + Time::from_ticks(c.duration.ticks() / 2);
        time = Some(time.filter(|t| *t >= c.start && *t < c.end()).unwrap_or(middle));
        on = eyes::only_clip(&p, &id)?;
    }
    let time = time.unwrap_or(app.doc.editor.time);
    start(app, on, Look::Measure { time })
}

fn listen(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p = app.doc.project().clone();
    let (mut from, mut to) = (time_of(&p, &a["from"])?, time_of(&p, &a["to"])?);
    let on = if !a["media"].is_null() {
        let id = media_of(&p, &a["media"])?.pop().ok_or("Name a media item.")?;
        eyes::only_media(&p, &id)?
    } else if !a["clip"].is_null() {
        let id = clip_of(&p, &a["clip"])?;
        let c = p.clip(&id).expect("looked up");
        from = Some(from.unwrap_or(c.start).max(c.start));
        to = Some(to.unwrap_or(c.end()).min(c.end()));
        eyes::only_clip(&p, &id)?
    } else {
        p
    };
    let end = on.timeline_end();
    let (from, to) = (from.unwrap_or(Time::ZERO), to.unwrap_or(end).min(end));
    if to <= from {
        return Err("There is nothing to listen to there.".into());
    }
    let quiet = a["quieter_than"].as_f64().unwrap_or(-40.0);
    let least = Time::from_secs_f64(a["at_least"].as_f64().unwrap_or(0.5)).unwrap_or(Time::ZERO);
    start(app, on, Look::Listen { from, to, quiet, least })
}

fn go_to(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p = app.doc.project().clone();
    app.run(Command::Seek(time_of(&p, &a["time"])?.unwrap_or(Time::ZERO)))?;
    if a["play"] == true {
        app.play_program(1.0);
    }
    Ok(Did::Said(json!({ "playhead": secs(app.doc.editor.time) }).to_string()))
}

fn select_clips(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let ids = clips_of(app.doc.project(), &a["clips"])?;
    app.run(Command::Select(ids, SelectMode::Replace))?;
    Ok(Did::Said(json!({ "selected": app.selection.len() }).to_string()))
}

fn undo(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let action = if a["what"] == "redo" { crate::keymap::Action::Redo } else { crate::keymap::Action::Undo };
    app.doc.editor.end_joined();
    let mut done = 0;
    for _ in 0..a["steps"].as_u64().unwrap_or(1) {
        match app.run(Command::Action(action)) {
            Ok(()) => done += 1,
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        }
    }
    Ok(Did::Said(json!({ "steps": done, "timelineEnd": secs(app.doc.project().timeline_end()) }).to_string()))
}
