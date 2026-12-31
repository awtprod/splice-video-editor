//! The tools that change the project. Each runs the interface's own commands; what the interface
//! gives by pointing (a playhead, a selection) is given here by name and put back by
//! [`super::tools::run`].

use serde_json::Value;
use splice_audio::duck::{BOUNDS, Ducking};
use splice_audio::level::Target;
use splice_model::edit::Edge;
use splice_model::edit::attributes::Attributes;
use splice_model::edit::captions::{self, CaptionPatch};
use splice_model::edit::curves::Point;
use splice_model::edit::ops::{self, Ctx, MarkerPatch, Move, PlaceMode, Placement};
use splice_model::edit::project_ops::{self as po, ClipLook, ClipSound};
use splice_model::edit::sequence::SequenceSettings;
use splice_model::edit::titles::TitlePatch;
use splice_model::schema::{
    AudioFx, AudioMode, AudioTransition, AutomationPoint, ChannelMap, Clip, ClipColor, ClipKind, MARKER_COLORS,
    MediaKind, SourceMarks, TrackKind, Transition,
};
use splice_model::transition::{MIXES, MOTIONS, TransitionStyle};
use splice_model::{ClipId, FrameRate, Time, ValidProject, timecode};

use super::fields;
use super::schema::{choice, flag, list, merge, number, object, or_null, seconds, text, whole};
use super::tools::{
    Did, Kind, Measure, Tool, at, clip_name, clip_of, clips_of, media_of, one_line, secs, these, time_of, track_of,
};
use crate::app::SpliceApp;
use crate::clipboard::ClipEdit;
use crate::commands::{Command, SelectMode};
use crate::effects::ClipFx;
use crate::grade::{Group, Prop, prop_named, static_value};
use crate::sound_fx::FxTarget;
use crate::sound_jobs::Do;
use crate::transitions::TransitionEdit;

type Run = Result<Did, String>;

fn done() -> Run {
    Ok(Did::Said(String::new()))
}

const SECONDS: &str = "Seconds on the timeline.";
const EASINGS: [&str; 5] = ["linear", "hold", "easeIn", "easeOut", "easeInOut"];
const LABELS: usize = 500;

pub fn tools() -> Vec<Tool> {
    let clip = || text("The clip's id.");
    let clips = || list(text("A clip's id."), 1, LABELS, "Their ids.");
    let track = |about: &str| text(&format!("{about} Like V1 or A1."));
    let ripple = "Close the gap: everything after moves earlier. False leaves the gap.";
    let tool = |name, about, schema, run, says| Tool { name, kind: Kind::Change, about, schema, run, says };
    vec![
        tool(
            "add_clip",
            "Places a media item on the timeline, a video with its sound. \"insert\" moves what is there later, \"overwrite\" replaces it, \"append\" puts it after the last clip on its track.",
            object(
                &[
                    ("media", text("The media item's id.")),
                    ("mode", choice(&["insert", "overwrite", "append"], "How.")),
                    ("at", seconds("Where it starts, seconds; not for append.")),
                    ("source_in", seconds("The first moment used, seconds in the source; its start if not given.")),
                    ("source_out", seconds("Where the part used ends, seconds in the source; its end if not given.")),
                    ("track", track("The picture's track (for a sound file its sound track); V1 or A1 if not given.")),
                    (
                        "sound_track",
                        or_null(track("Where a video's sound goes: the track with the picture's number if not given.")),
                    ),
                    ("without_sound", flag("Only the picture.")),
                ],
                &["media", "mode"],
            ),
            add_clip,
            |p, a| {
                let name =
                    a["media"].as_str().and_then(|m| p.media_by_id(m)).map_or("media".into(), |m| m.name.clone());
                match a["mode"].as_str() {
                    Some("append") => format!("Put “{name}” at the end"),
                    Some("insert") => format!("Insert “{name}” at {}", at(p, &a["at"])),
                    _ => format!("Put “{name}” at {}", at(p, &a["at"])),
                }
            },
        ),
        tool(
            "move_clips",
            "Moves clips to other times or tracks (what they land on is overwritten). Linked sound and picture go along.",
            object(
                &[(
                    "moves",
                    list(
                        object(
                            &[
                                ("clip", clip()),
                                ("start", seconds("Its new start.")),
                                ("track", track("Its new track.")),
                            ],
                            &["clip"],
                        ),
                        1,
                        LABELS,
                        "Which, and where to.",
                    ),
                )],
                &["moves"],
            ),
            move_clips,
            |p, a| {
                let moves = a["moves"].as_array().cloned().unwrap_or_default();
                match moves.as_slice() {
                    [m] => {
                        let to = m["track"].as_str().map(|t| format!(" on {t}")).unwrap_or_default();
                        let when =
                            if m["start"].is_number() { format!(" to {}", at(p, &m["start"])) } else { String::new() };
                        format!("Move {}{when}{to}", these(p, &m["clip"]))
                    }
                    all => format!("Move {} clips", all.len()),
                }
            },
        ),
        tool(
            "trim_clip",
            "Moves a clip's start or end to a time. Its linked sound or picture is trimmed with it.",
            object(
                &[
                    ("clip", clip()),
                    ("edge", choice(&["start", "end"], "Which end.")),
                    ("to", seconds("Where that edge goes, seconds on the timeline.")),
                    ("ripple", flag(ripple)),
                    ("alone", flag("Without its linked clips: for a sound that runs under the next picture.")),
                ],
                &["clip", "edge", "to"],
            ),
            |app, a| {
                let p = app.doc.project().clone();
                let (id, to) = (clip_of(&p, &a["clip"])?, time_of(&p, &a["to"])?.unwrap_or(Time::ZERO));
                let edge = if a["edge"] == "start" { Edge::Start } else { Edge::End };
                let (ripple, linked) = (a["ripple"] == true, a["alone"] != true);
                app.run(Command::Trim { id, edge, at: to, ripple, linked })?;
                done()
            },
            |p, a| {
                format!(
                    "Trim the {} of {} to {}",
                    a["edge"].as_str().unwrap_or("end"),
                    these(p, &a["clip"]),
                    at(p, &a["to"])
                )
            },
        ),
        tool(
            "roll_cut",
            "Moves the cut between two clips that touch: one gets longer as the other gets shorter, and nothing else moves.",
            object(
                &[("left", clip()), ("right", clip()), ("to", seconds("Where the cut goes."))],
                &["left", "right", "to"],
            ),
            |app, a| {
                let p = app.doc.project().clone();
                let (left, right) = (clip_of(&p, &a["left"])?, clip_of(&p, &a["right"])?);
                app.run(Command::Roll { left, right, at: time_of(&p, &a["to"])?.unwrap_or(Time::ZERO) })?;
                done()
            },
            |p, a| format!("Move the cut before {} to {}", these(p, &a["right"]), at(p, &a["to"])),
        ),
        tool(
            "slip_clip",
            "\"slip\" shows a later (or, below 0, an earlier) part of the source in the same place on the timeline. \"slide\" moves the clip itself, its neighbours giving way.",
            object(
                &[
                    ("clip", clip()),
                    ("how", choice(&["slip", "slide"], "Which.")),
                    ("by", number(-86_400.0, 86_400.0, "Seconds.")),
                ],
                &["clip", "how", "by"],
            ),
            |app, a| {
                let p = app.doc.project().clone();
                let id = clip_of(&p, &a["clip"])?;
                let delta = Time::from_secs_f64(a["by"].as_f64().unwrap_or(0.0)).ok_or("That is too far.")?;
                app.run(if a["how"] == "slide" {
                    Command::Slide { id, delta: p.frame_rate.snap(delta) }
                } else {
                    Command::Slip { id, delta }
                })?;
                done()
            },
            |p, a| {
                format!(
                    "{} {} by {} s",
                    if a["how"] == "slide" { "Slide" } else { "Slip" },
                    these(p, &a["clip"]),
                    a["by"]
                )
            },
        ),
        tool(
            "split",
            "Cuts at one or more times: the clips named (and what is linked to them), or without any every clip there on all unlocked tracks. The part before the cut keeps its id.",
            object(&[("at", list(seconds(SECONDS), 1, 500, "Where.")), ("clips", clips())], &["at"]),
            split,
            |p, a| {
                let times = a["at"].as_array().cloned().unwrap_or_default();
                let what = if a["clips"].is_array() { these(p, &a["clips"]) } else { "every track".into() };
                match times.as_slice() {
                    [t] => format!("Cut {what} at {}", at(p, t)),
                    all => format!("Cut {what} in {} places", all.len()),
                }
            },
        ),
        tool(
            "delete_clips",
            "Removes clips, with what is linked to them.",
            object(&[("clips", clips()), ("ripple", flag(ripple))], &["clips", "ripple"]),
            |app, a| {
                let ids = clips_of(app.doc.project(), &a["clips"])?;
                app.run(Command::Delete { ids, ripple: a["ripple"] == true })?;
                done()
            },
            |p, a| {
                let gap = if a["ripple"] == true { " and close the gap" } else { "" };
                format!("Delete {}{gap}", these(p, &a["clips"]))
            },
        ),
        tool(
            "remove_ranges",
            "Cuts stretches of time out of every unlocked track at once, for pauses, mistakes and sections. Give all of them in one call, in the times of the timeline as it is now. When cutting pauses, leave 0.1 to 0.2 s of quiet at either side so that no word is clipped.",
            object(
                &[
                    (
                        "ranges",
                        list(
                            object(&[("from", seconds(SECONDS)), ("to", seconds(SECONDS))], &["from", "to"]),
                            1,
                            1000,
                            "The stretches.",
                        ),
                    ),
                    ("ripple", flag(ripple)),
                ],
                &["ranges", "ripple"],
            ),
            remove_ranges,
            |p, a| {
                let r = a["ranges"].as_array().cloned().unwrap_or_default();
                let all: f64 =
                    r.iter().map(|r| r["to"].as_f64().unwrap_or(0.0) - r["from"].as_f64().unwrap_or(0.0)).sum();
                let gap = if a["ripple"] == true { " and close the gaps" } else { "" };
                match r.as_slice() {
                    [r] => format!("Cut out {} to {}{gap}", at(p, &r["from"]), at(p, &r["to"])),
                    r => format!("Cut out {} stretches, {all:.1} s in all{gap}", r.len()),
                }
            },
        ),
        tool(
            "duplicate_clips",
            "Copies clips to right after them.",
            object(&[("clips", clips())], &["clips"]),
            |app, a| {
                let ids = clips_of(app.doc.project(), &a["clips"])?;
                app.run(Command::Clip(ClipEdit::Duplicate(ids)))?;
                done()
            },
            |p, a| format!("Duplicate {}", these(p, &a["clips"])),
        ),
        tool(
            "link_clips",
            "Links clips so that they are moved and trimmed together, or takes the links away.",
            object(&[("clips", clips()), ("linked", flag("Linked, or not."))], &["clips", "linked"]),
            |app, a| {
                let p = app.doc.project().clone();
                let ids = clips_of(&p, &a["clips"])?;
                let group = |id: &ClipId| p.clip(id).and_then(|c| c.link_group.clone());
                let first = group(&ids[0]);
                let linked = ids.len() > 1 && first.is_some() && ids.iter().all(|i| group(i) == first);
                let any = ids.iter().any(|i| group(i).is_some());
                if a["linked"] == true && !linked || a["linked"] == false && any {
                    app.edit(|p, c, i| ops::toggle_link(p, &ids, c, i).map(|r| r.map(|(p, _)| p)))?;
                }
                done()
            },
            |p, a| format!("{} {}", if a["linked"] == true { "Link" } else { "Unlink" }, these(p, &a["clips"])),
        ),
        tool(
            "set_enabled",
            "Switches clips off (they stay on the timeline and play nothing) or on again.",
            object(&[("clips", clips()), ("on", flag("On, or off."))], &["clips", "on"]),
            |app, a| {
                for id in clips_of(app.doc.project(), &a["clips"])? {
                    app.run(Command::SetEnabled(id, a["on"] == true))?;
                }
                done()
            },
            |p, a| format!("Switch {} {}", these(p, &a["clips"]), if a["on"] == true { "on" } else { "off" }),
        ),
        tool(
            "set_speed",
            "Plays a clip at a constant speed, forwards or backwards (as it is, unless reverse is given). Its length changes with it.",
            object(
                &[
                    ("clip", clip()),
                    ("speed", number(0.1, 16.0, "1 is normal, 0.5 half speed, 2 double.")),
                    ("reverse", flag("Backwards, or false for forwards.")),
                ],
                &["clip", "speed"],
            ),
            |app, a| {
                let p = app.doc.project();
                let id = clip_of(p, &a["clip"])?;
                let speed = a["speed"].as_f64().unwrap_or(1.0);
                let back = a["reverse"].as_bool().unwrap_or(p.clip(&id).is_some_and(|c| c.is_reverse()));
                app.run(Command::Clip(ClipEdit::Speed(id, speed, back)))?;
                done()
            },
            |p, a| {
                let back = match a["reverse"].as_bool() {
                    Some(true) => ", backwards",
                    Some(false) => ", forwards",
                    None => "",
                };
                format!("Play {} at {}×{back}", these(p, &a["clip"]), a["speed"])
            },
        ),
        tool(
            "set_speed_ramp",
            "Changes a clip's speed over its length, from key to key. No keys takes the ramp away.",
            object(
                &[
                    ("clip", clip()),
                    (
                        "keys",
                        list(
                            object(
                                &[
                                    ("time", seconds("Seconds from the clip's start.")),
                                    ("speed", number(0.0, 16.0, "1 is normal.")),
                                    ("easing", choice(&EASINGS, "How it goes on to the next key.")),
                                ],
                                &["time", "speed"],
                            ),
                            0,
                            100,
                            "In order of time.",
                        ),
                    ),
                    (
                        "sound",
                        choice(
                            &["pitch", "varispeed", "mute"],
                            "The sound keeps its pitch, changes with the speed, or is silent.",
                        ),
                    ),
                ],
                &["clip", "keys"],
            ),
            speed_ramp,
            |p, a| format!("Ramp the speed of {}", these(p, &a["clip"])),
        ),
        tool(
            "freeze_frame",
            "Holds the frame shown at a time: from there to the clip's end, or as two seconds put in, the rest moving later.",
            object(
                &[
                    ("clip", clip()),
                    ("at", seconds(SECONDS)),
                    ("how", choice(&["to_the_end", "insert_2_seconds"], "Which.")),
                ],
                &["clip", "at", "how"],
            ),
            |app, a| {
                let p = app.doc.project().clone();
                let id = clip_of(&p, &a["clip"])?;
                app.doc.editor.time = time_of(&p, &a["at"])?.unwrap_or(Time::ZERO);
                app.run(Command::Clip(if a["how"] == "to_the_end" {
                    ClipEdit::Freeze(id)
                } else {
                    ClipEdit::InsertFreeze(id)
                }))?;
                done()
            },
            |p, a| format!("Freeze {} at {}", these(p, &a["clip"]), at(p, &a["at"])),
        ),
        tool(
            "set_transition",
            "Sets how a clip begins: a dissolve, wipe, push (both clips move) or slide (it moves in over the other) from the clip before it on the same track, a fade (a dip to black or another colour; from it where nothing is before the clip), or a plain cut. To fade a last clip out, use set_keyframes on its opacity. Sound clips crossfade the same way.",
            object(
                &[
                    ("clip", text("The id of the clip that comes in.")),
                    (
                        "type",
                        choice(
                            &KINDS,
                            "Which; film mixes light, luma is a wipe by a picture, leak a light leak, whip a whip pan; cut takes the transition away.",
                        ),
                    ),
                    (
                        "direction",
                        choice(
                            &WAYS,
                            "right, left, down or up for wipe, push, slide, whip and leak; out or in for iris and box; (anti)clockwise for clock; which parts of the picture go first for luma. The first unless given.",
                        ),
                    ),
                    (
                        "softness",
                        number(
                            0.0,
                            splice_model::transition::MAX_SOFTNESS,
                            "How soft the edge of a wipe, iris, box, clock or luma is, percent of the frame's height; hard unless given.",
                        ),
                    ),
                    (
                        "border",
                        number(
                            0.0,
                            splice_model::transition::MAX_BORDER,
                            "A line along that edge, same percent; none unless given.",
                        ),
                    ),
                    (
                        "color",
                        text("What a fade goes through, like #ffffff; black unless given. Or a border's or a leak's."),
                    ),
                    ("amount", number(0.0, 100.0, "How strong a blur, zoom, whip or leak is; 50 unless given.")),
                    (
                        "ease",
                        choice(
                            &splice_model::transition::EASES,
                            "Starts slowly, ends slowly or both; even unless given.",
                        ),
                    ),
                    ("picture", text("For luma: the media id of a still; its dark parts change over first.")),
                    ("length", seconds("Seconds; 1 if not given, less where the clips have little unused footage.")),
                    (
                        "place",
                        choice(&["center", "start", "end"], "Around the cut (unless given), from it on, or up to it."),
                    ),
                    (
                        "sound",
                        choice(
                            &["auto", "cut", "crossfade", "dip"],
                            "How the sound changes over: as the picture does (auto), or by itself.",
                        ),
                    ),
                ],
                &["clip", "type"],
            ),
            transition,
            |p, a| match a["type"].as_str() {
                Some("cut") => format!("Take the transition off {}", these(p, &a["clip"])),
                t => {
                    let t = t.unwrap_or("dissolve");
                    let name = match crate::transition_look::looks().iter().find(|l| l.motion == Some(t)) {
                        Some(l) => l.label.to_lowercase(),
                        None => t.to_string(),
                    };
                    format!("Begin {} with a {name}", these(p, &a["clip"]))
                }
            },
        ),
        tool(
            "set_picture",
            "Places clips and titles in the frame, sets how see-through they are, or renames them. Only what is given changes.",
            object(
                &[
                    ("clips", clips()),
                    ("scale", number(10.0, 400.0, "Percent; 100 fits the frame.")),
                    ("x", number(-100.0, 100.0, "Percent of the frame's width to the right of the middle.")),
                    ("y", number(-100.0, 100.0, "Percent of the frame's height below the middle.")),
                    ("rotation", number(-180.0, 180.0, "Degrees.")),
                    ("opacity", number(0.0, 100.0, "Percent.")),
                    ("name", text("The clip's own name on the timeline.")),
                ],
                &["clips"],
            ),
            |app, a| {
                let n = |k: &str| a[k].as_f64();
                let look = ClipLook {
                    name: a["name"].as_str().map(Into::into),
                    opacity: n("opacity"),
                    scale: n("scale"),
                    x: n("x"),
                    y: n("y"),
                    rotation: n("rotation"),
                };
                let p = app.doc.project().clone();
                for id in clips_of(&p, &a["clips"])? {
                    app.run(Command::SetLook(id.clone(), look.clone()))?;
                    stands_still(app, p.clip(&id).expect("looked up"), a)?;
                }
                done()
            },
            |p, a| format!("Set {} of {}", changed(a, &["clips"]), these(p, &a["clips"])),
        ),
        tool(
            "set_color",
            "Changes clips' colour. Only the fields given change, and null puts one back to nothing done; get_clips shows what a clip has. Order of work: white balance and exposure, contrast, then saturation, then the wheels and curves. Measure and look before and after, and keep changes modest.",
            object(&[("clips", clips()), ("changes", fields::colour())], &["clips", "changes"]),
            set_color,
            |p, a| format!("Change the colour of {} ({})", these(p, &a["clips"]), changed(&a["changes"], &[])),
        ),
        tool(
            "copy_attributes",
            "Gives clips what another clip has been given: its whole colour and look unless `what` says otherwise.",
            object(
                &[
                    ("from", clip()),
                    ("to", clips()),
                    ("what", list(choice(&ATTRIBUTES, "One of them."), 1, 8, "What to copy.")),
                ],
                &["from", "to"],
            ),
            copy_attributes,
            |p, a| {
                let what: Vec<&str> = a["what"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let what = if what.is_empty() { "color".into() } else { what.join(", ").replace('_', " ") };
                format!("Copy the {what} of {} to {}", these(p, &a["from"]), these(p, &a["to"]))
            },
        ),
        tool(
            "balance_color",
            "Measures a clip and sets its exposure, contrast, whites, blacks, temperature and tint: so that it reaches from black to white and greys are grey, or, with like, so that it comes near to another clip's look. A good first step before set_color. Say so when the answer says the clips still differ, and look at the result.",
            object(
                &[("clip", clip()), ("like", text("The id of the clip it is to match; none for a neutral balance."))],
                &["clip"],
            ),
            |app, a| {
                if app.colour.balance.busy() {
                    return Err("Another clip is being balanced for the user. Try again in a moment.".into());
                }
                let p = app.doc.project();
                let clip = clip_of(p, &a["clip"])?;
                let what = match a["like"].is_string() {
                    true => Command::MatchColour { clip, to: clip_of(p, &a["like"])? },
                    false => Command::AutoColour(clip),
                };
                app.run(what)?;
                Ok(Did::Measuring(Measure::Colour))
            },
            |p, a| match a["like"].is_string() {
                true => format!("Match the colour of {} to {}", these(p, &a["clip"]), these(p, &a["like"])),
                false => format!("Balance the colour of {}", these(p, &a["clip"])),
            },
        ),
        tool(
            "apply_saved_look",
            "Puts one of the user's saved looks (get_project lists them) on clips, in place of their colour.",
            object(&[("clips", clips()), ("name", text("The look's name."))], &["clips", "name"]),
            |app, a| {
                let ids = clips_of(app.doc.project(), &a["clips"])?;
                app.run(Command::ApplyLook(ids, a["name"].as_str().unwrap_or_default().into()))?;
                done()
            },
            |p, a| format!("Put the look “{}” on {}", said(&a["name"]), these(p, &a["clips"])),
        ),
        tool(
            "add_adjustment",
            "Adds an adjustment clip above the picture: colour and effects on it go to everything beneath it for its length.",
            object(&[("at", seconds(SECONDS)), ("length", seconds("Seconds."))], &["at"]),
            |app, a| {
                let p = app.doc.project().clone();
                let start = time_of(&p, &a["at"])?.unwrap_or(Time::ZERO);
                app.run(Command::NewAdjustment { lane: None, at: start })?;
                made_as_long(app, &p, start, time_of(&p, &a["length"])?)
            },
            |p, a| format!("Add an adjustment clip at {}", at(p, &a["at"])),
        ),
        tool(
            "set_effects",
            "Changes clips' effects. In changes.effects: crop, masks, key (green screen), blend mode. In changes.finish: flip, lens correction, lumaKey, blur, sharpen, mosaic, glow, vignette, grain, shadow. On an adjustment clip flip, lens, lumaKey and shadow do nothing; on a title only mosaic, glow and shadow work. Only the fields given change, and null takes one away.",
            object(&[("clips", clips()), ("changes", fields::effects())], &["clips", "changes"]),
            set_effects,
            |p, a| {
                let part = |k: &str| a["changes"][k].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>());
                let names: Vec<String> = ["effects", "finish"].iter().filter_map(|k| part(k)).flatten().collect();
                format!(
                    "Change {} on {}",
                    if names.is_empty() { "the effects".into() } else { names.join(", ") },
                    these(p, &a["clips"])
                )
            },
        ),
        tool(
            "stabilize",
            "Steadies a shaky clip. Its motion is analysed first, in the background, which takes a while for a long clip.",
            object(
                &[
                    ("clip", clip()),
                    ("on", flag("On, or off again.")),
                    ("smoothing", whole(1, 120, "How many frames are smoothed over; 15 unless set.")),
                    ("tripod", flag("As if the camera had not moved at all.")),
                ],
                &["clip", "on"],
            ),
            stabilize,
            |p, a| {
                format!("{} {}", if a["on"] == true { "Stabilize" } else { "Stop stabilizing" }, these(p, &a["clip"]))
            },
        ),
        tool(
            "reduce_noise",
            "Takes picture noise (from high ISO, low light) out of a clip, or stops. The noise is measured in the background. For noise in the sound use set_sound_effects.",
            object(
                &[
                    ("clip", clip()),
                    ("on", flag("On, or off.")),
                    ("brightness", number(0.0, 300.0, "Percent of what was measured to take out; 100 unless set.")),
                    ("colors", number(0.0, 300.0, "The same of the noise in the colours.")),
                    ("frames", whole(0, 2, "How many before and after are averaged in; 1 unless set.")),
                    ("measure_again", flag("After it was trimmed, or its file replaced.")),
                ],
                &["clip", "on"],
            ),
            reduce_noise,
            |p, a| {
                let mut said = format!(
                    "{} picture noise in {}",
                    if a["on"] == true { "Reduce" } else { "Stop reducing" },
                    these(p, &a["clip"])
                );
                for (k, what) in [("brightness", "% in the brightness"), ("colors", "% in the colours")] {
                    if let Some(n) = a[k].as_f64() {
                        said += &format!(", {n:.0} {what}");
                    }
                }
                if let Some(n) = a["frames"].as_u64() {
                    said += &format!(", with {n} frames before and after");
                }
                if a["measure_again"] == true {
                    said += ", measured again";
                }
                said
            },
        ),
        tool(
            "set_keyframes",
            "Animates one value of a clip: the keys given replace those it had. No keys stops the animation at the value of its first key. Values: opacity, scale, x, y, rotation, volume, exposure, temperature, tint, brightness, contrast, saturation, vibrance, highlights, shadows, whites, blacks, crop.left (right, top, bottom, feather), mask.0.x (y, width, height, rotation, feather, expansion, opacity; masks count from 0), finish.blur.amount, finish.glow.amount, finish.shadow.opacity and set_effects' other numbers likewise, secondary.1.exposure and the like. A volume fade: 0 to 100 on the sound clip.",
            object(
                &[
                    ("clip", clip()),
                    ("value", text("Which value, as named above.")),
                    (
                        "keys",
                        list(
                            object(
                                &[
                                    ("time", seconds("Seconds from the clip's start.")),
                                    ("value", number(-1000.0, 20_000.0, "In the value's own unit.")),
                                    (
                                        "easing",
                                        choice(&EASINGS, "How it goes on to the next key; linear unless given."),
                                    ),
                                ],
                                &["time", "value"],
                            ),
                            0,
                            100,
                            "In any order.",
                        ),
                    ),
                ],
                &["clip", "value", "keys"],
            ),
            set_keyframes,
            |p, a| match a["keys"].as_array().map_or(0, Vec::len) {
                0 => {
                    format!("Stop animating the {} of {}", said(&a["value"]), these(p, &a["clip"]))
                }
                n => format!("Animate the {} of {} with {n} keyframes", said(&a["value"]), these(p, &a["clip"])),
            },
        ),
        tool(
            "set_sound",
            "Sets clips' volume, pan, fades and channels. Only what is given changes.",
            object(
                &[
                    ("clips", clips()),
                    (
                        "volume",
                        number(
                            0.0,
                            200.0,
                            "Percent; 50 is 6 dB quieter, 200 is 6 dB louder. For more use set_sound_effects' boost.",
                        ),
                    ),
                    ("pan", number(-100.0, 100.0, "-100 is left, 0 the middle, 100 right.")),
                    ("fade_in", seconds("Seconds.")),
                    ("fade_out", seconds("Seconds.")),
                    (
                        "channels",
                        choice(
                            &["stereo", "left", "right", "mono", "swap"],
                            "As recorded, or the left or right one on both sides, both mixed, or swapped.",
                        ),
                    ),
                ],
                &["clips"],
            ),
            set_sound,
            |p, a| format!("Set {} of {}", changed(a, &["clips"]), these(p, &a["clips"])),
        ),
        tool(
            "set_sound_effects",
            "Changes the sound effects of a clip, a track (A1) or the whole mix (master): boost, hum removal, noise reduction, gate, pitch, equaliser, de-esser, compressor, echo, reverb, limiter. Only the fields given change, and null takes one away. For clear speech: denoise if there is a steady noise, a highpass at 80 Hz, a peak of +2 to +3 dB near 3500 Hz, a compressor of 3 to 1.",
            object(
                &[("target", text("A clip's id, a track like A1, or master.")), ("changes", fields::sound())],
                &["target", "changes"],
            ),
            sound_effects,
            |p, a| {
                let t = a["target"].as_str().unwrap_or_default();
                let on = if p.clip(t).is_some() {
                    these(p, &a["target"])
                } else if t == "master" {
                    "the whole mix".into()
                } else {
                    format!("track {}", short(t))
                };
                format!("Change the sound of {on} ({})", changed(&a["changes"], &[]))
            },
        ),
        tool(
            "normalize_sound",
            "Listens to clips and brings each by itself to a loudness or a peak, with its volume and boost. For speech that is louder in one clip than in the next. The whole mix is brought to a loudness when it is exported.",
            object(
                &[
                    ("clips", clips()),
                    ("loudness", number(-36.0, -8.0, "LUFS; -16 is usual for speech. Give this or a peak.")),
                    ("peak", number(-40.0, 0.0, "dBFS, for the loudest sample.")),
                ],
                &["clips"],
            ),
            |app, a| {
                let to = match (a["loudness"].as_f64(), a["peak"].as_f64()) {
                    (Some(v), None) => Target::Loudness(v),
                    (None, Some(v)) => Target::Peak(v),
                    _ => return Err("Give either a loudness or a peak.".into()),
                };
                let p = app.doc.project().clone();
                let clips = clips_of(&p, &a["clips"])?;
                if let Some(c) = clips.iter().filter_map(|id| p.clip(id)).find(|c| !app.sounds(c)) {
                    let name = clip_name(&p, c);
                    return Err(format!(
                        "{} (“{name}”) has no sound of its own. Name the sound clips: linkedTo says which.",
                        c.id
                    ));
                }
                app.run(Command::Sound(Do::Normalise { clips, to }))?;
                Ok(Did::Measuring(Measure::Sound))
            },
            |p, a| {
                let to = match a["peak"].as_f64() {
                    Some(v) => format!("a peak of {v} dBFS"),
                    None => format!("{} LUFS", a["loudness"].as_f64().unwrap_or_default()),
                };
                format!("Bring {} to {to}", these(p, &a["clips"]))
            },
        ),
        tool(
            "duck_music",
            "Turns the music on one sound track down while there is speech on another, with volume points of its own. Done again it replaces those and keeps the user's; remove takes them away. The answer says when noise was taken for speech: then raise speech_over.",
            object(
                &[
                    ("music", track("The track with the music.")),
                    ("speech", track("The track with the speech.")),
                    ("by", number(BOUNDS[0].2, BOUNDS[0].3, "How far down, dB; 12 unless given.")),
                    ("fade_down", number(BOUNDS[1].2, BOUNDS[1].3, "Seconds; 0.25 unless given.")),
                    ("fade_up", number(BOUNDS[2].2, BOUNDS[2].3, "Seconds; 0.6 unless given.")),
                    (
                        "speech_over",
                        number(BOUNDS[3].2, BOUNDS[3].3, "Over this there is speech, dBFS; -40 unless given."),
                    ),
                    (
                        "bridge",
                        number(
                            BOUNDS[4].2,
                            BOUNDS[4].3,
                            "It stays down in pauses shorter than this, seconds; 0.8 unless given.",
                        ),
                    ),
                    ("remove", flag("Take the ducking of the music's track away instead.")),
                ],
                &["music"],
            ),
            duck_music,
            |_, a| {
                let of = |k: &str| said(&a[k]);
                match a["remove"] == true {
                    true => format!("Take the ducking of {} away", of("music")),
                    false => format!("Turn {} down under the speech on {}", of("music"), of("speech")),
                }
            },
        ),
        tool(
            "set_automation",
            "Rides a sound track's volume or pan along the timeline: the points given replace those it had (none takes them away). To lower music under speech use duck_music.",
            object(
                &[
                    ("track", track("The sound track.")),
                    ("what", choice(&["volume", "pan"], "Which.")),
                    (
                        "points",
                        list(
                            object(
                                &[
                                    ("time", seconds(SECONDS)),
                                    (
                                        "value",
                                        number(
                                            -100.0,
                                            200.0,
                                            "Volume in percent (0 to 200, 100 changes nothing) or pan (-100 left to 100 right).",
                                        ),
                                    ),
                                ],
                                &["time", "value"],
                            ),
                            0,
                            500,
                            "In order of time.",
                        ),
                    ),
                ],
                &["track", "what", "points"],
            ),
            automation,
            |_, a| format!("Automate the {} of {}", a["what"].as_str().unwrap_or("volume"), said(&a["track"])),
        ),
        tool(
            "set_track",
            "Sets a track's switches and mixer. Only what is given changes.",
            object(
                &[
                    ("track", track("Which.")),
                    ("locked", flag("No edit may change it.")),
                    ("ripples", flag("It moves along when others are inserted into or rippled.")),
                    ("hidden", flag("A picture track that is not shown.")),
                    ("mute", flag("A sound track that is not heard.")),
                    ("solo", flag("Only it, and others that are solo, are heard.")),
                    ("gain", number(0.0, 200.0, "A sound track's fader, percent.")),
                    ("pan", number(-100.0, 100.0, "A sound track's place, left to right.")),
                ],
                &["track"],
            ),
            set_track,
            |_, a| format!("Set {} of track {}", changed(a, &["track"]), said(&a["track"])),
        ),
        tool(
            "set_track_count",
            "Adds empty tracks at the top (video) or bottom (sound), or takes empty ones away there.",
            object(
                &[
                    ("kind", choice(&["video", "audio"], "Which.")),
                    ("count", whole(1, 64, "How many there should be.")),
                ],
                &["kind", "count"],
            ),
            |app, a| {
                let kind = if a["kind"] == "audio" { TrackKind::Audio } else { TrackKind::Video };
                let n = a["count"].as_u64().unwrap_or(1) as u32;
                app.edit(|p, c, _| po::set_track_count(p, kind, n, c))?;
                done()
            },
            |_, a| format!("Have {} {} tracks", a["count"], a["kind"].as_str().unwrap_or("video")),
        ),
        tool(
            "add_title",
            "Puts a title over the picture.",
            object(
                &[
                    ("text", text("Its words; lines end with a newline.")),
                    ("at", seconds(SECONDS)),
                    ("length", seconds("Seconds; 3 or more to be read.")),
                    ("style", fields::title_style()),
                ],
                &["text", "at"],
            ),
            add_title,
            |p, a| format!("Add the title “{}” at {}", said(&a["text"]), at(p, &a["at"])),
        ),
        tool(
            "set_title",
            "Changes a title's words, look or length. Only what is given changes.",
            object(
                &[
                    ("clip", clip()),
                    ("text", text("Its words.")),
                    ("length", seconds("Seconds.")),
                    (
                        "look",
                        text(
                            "A whole look, before `style`: Plain, Lower third, Centre title, Caption, Name and role, Title and subtitle, Place and date, or one of get_project's savedTitleLooks.",
                        ),
                    ),
                    ("style", fields::title_style()),
                ],
                &["clip"],
            ),
            |app, a| {
                let p = app.doc.project().clone();
                let id = clip_of(&p, &a["clip"])?;
                if let Some(name) = a["look"].as_str() {
                    app.run(Command::TitleLook(id.clone(), name.into()))?;
                }
                app.run(Command::SetTitle(id.clone(), Box::new(title(a))))?;
                if let Some(t) = time_of(&p, &a["length"])? {
                    app.run(Command::TitleLength(id, p.frame_rate.frame_round(t).max(1)))?;
                }
                done()
            },
            |p, a| match a["look"].is_string() {
                true => format!("Put the look “{}” on the title {}", said(&a["look"]), these(p, &a["clip"])),
                false => format!("Change the title {}", these(p, &a["clip"])),
            },
        ),
        tool(
            "add_captions",
            "Adds captions (subtitles) with words you give. For what is said use captions_from_speech.",
            object(
                &[(
                    "captions",
                    list(
                        object(
                            &[("text", text("Its words.")), ("start", seconds(SECONDS)), ("end", seconds(SECONDS))],
                            &["text", "start", "end"],
                        ),
                        1,
                        1000,
                        "In order.",
                    ),
                )],
                &["captions"],
            ),
            add_captions,
            |_, a| format!("Add {} captions", a["captions"].as_array().map_or(0, Vec::len)),
        ),
        tool(
            "change_caption",
            "Changes a caption's text or times, or removes it.",
            object(
                &[
                    ("caption", text("Its id, from list_markers_and_captions.")),
                    ("text", text("Its words.")),
                    ("start", seconds(SECONDS)),
                    ("end", seconds(SECONDS)),
                    ("remove", flag("Take it away.")),
                ],
                &["caption"],
            ),
            change_caption,
            |_, a| if a["remove"] == true { "Remove a caption".into() } else { "Change a caption".into() },
        ),
        tool(
            "set_caption_style",
            "Sets how all the captions look; \"plain\" goes back to the usual look first.",
            object(&[("plain", flag("Back to the usual look.")), ("style", fields::caption_style())], &[]),
            |app, a| {
                if a["plain"] == true {
                    app.run(Command::CaptionStyle(None))?;
                }
                if a["style"].is_object() {
                    let more = fields::caption_values(&a["style"]);
                    app.run(Command::CaptionStyle(Some(Box::new(TitlePatch { more, ..Default::default() }))))?;
                }
                done()
            },
            |_, _| "Change how the captions look".into(),
        ),
        tool(
            "add_marker",
            "Puts a marker on the timeline: a note at a time.",
            object(
                &[
                    ("at", seconds(SECONDS)),
                    ("name", text("Short.")),
                    ("note", text("Longer.")),
                    ("color", choice(&MARKER_COLORS, "Its colour.")),
                    ("length", seconds("Seconds, for a stretch.")),
                ],
                &["at", "name"],
            ),
            add_marker,
            |p, a| format!("Add the marker “{}” at {}", said(&a["name"]), at(p, &a["at"])),
        ),
        tool(
            "change_marker",
            "Changes or removes a marker.",
            object(
                &[
                    ("marker", text("Its id, from list_markers_and_captions.")),
                    ("name", text("Short.")),
                    ("note", text("Longer.")),
                    ("color", choice(&MARKER_COLORS, "Its colour.")),
                    ("remove", flag("Take it away.")),
                ],
                &["marker"],
            ),
            |app, a| {
                let id = a["marker"].as_str().unwrap_or_default().to_string();
                let p = app.doc.project().clone();
                if !crate::markers::rows(&p).iter().any(|m| m.id == id) {
                    return Err(format!("There is no marker {id}."));
                }
                let s = |k: &str| a[k].as_str().map(str::to_string);
                let patch = MarkerPatch { name: s("name"), note: s("note"), color: s("color"), ..Default::default() };
                app.run(Command::EditMarker(id, (a["remove"] != true).then(|| Box::new(patch))))?;
                done()
            },
            |_, a| if a["remove"] == true { "Remove a marker".into() } else { "Change a marker".into() },
        ),
        tool(
            "set_marks",
            "Sets the timeline's In and Out marks (for an export of a part). One that is not given stays, null clears it, and with neither both are cleared.",
            object(&[("in", or_null(seconds(SECONDS))), ("out", or_null(seconds(SECONDS)))], &[]),
            |app, a| {
                let p = app.doc.project().clone();
                let (from, to) = (time_of(&p, &a["in"])?, time_of(&p, &a["out"])?);
                let given = |k: &str| a.get(k).is_some();
                if !given("in") && !given("out") {
                    app.edit(|p, c, _| ops::clear_marks(p, c))?;
                    return done();
                }
                // (An Out mark is on the last frame in, and is given here as the end.)
                let last = to.map(|t| (t - p.frame_rate.frame()).max(Time::ZERO));
                for (k, edge, t) in [("in", Edge::Start, from), ("out", Edge::End, last)] {
                    if given(k) {
                        app.edit(|p, c, _| ops::set_mark(p, edge, t, c))?;
                    }
                }
                // (One at or before the other takes that one away.)
                let (was, now) = (p.marks.clone().unwrap_or_default(), app.doc.project().marks.clone());
                let now = now.unwrap_or_default();
                let lost = |k: &str, was: Option<Time>, now: Option<Time>| {
                    now.is_none() && if given(k) { a[k].is_number() } else { was.is_some() }
                };
                if lost("in", was.mark_in, now.mark_in) || lost("out", was.mark_out, now.mark_out) {
                    return Err("The Out mark has to come after the In mark. Give both.".into());
                }
                done()
            },
            |p, a| {
                let one = |k: &str, name: &str| match a.get(k) {
                    None => None,
                    Some(Value::Null) => Some(format!("clear the {name} mark")),
                    Some(t) => Some(format!("set the {name} mark at {}", at(p, t))),
                };
                match (one("in", "In"), one("out", "Out")) {
                    (None, None) => "Clear the In and Out marks".into(),
                    (Some(x), None) | (None, Some(x)) => capital(&x),
                    (Some(x), Some(y)) => capital(&format!("{x} and {y}")),
                }
            },
        ),
        tool(
            "nest_clips",
            "Makes clips one: a sequence of its own in their place.",
            object(&[("clips", clips()), ("name", text("What to call it."))], &["clips", "name"]),
            |app, a| {
                let ids = clips_of(app.doc.project(), &a["clips"])?;
                app.select(ids, SelectMode::Replace);
                app.run(Command::Nest(a["name"].as_str().unwrap_or_default().into()))?;
                done()
            },
            |p, a| format!("Nest {} as “{}”", these(p, &a["clips"]), said(&a["name"])),
        ),
        tool(
            "create_multicam",
            "Makes a multicam item in the bins from 2 to 9 recordings of the same event. Place it with add_clip, then switch_angle.",
            object(
                &[
                    ("media", list(text("A media item's id."), 2, 9, "The cameras, angle 1 first.")),
                    (
                        "sync",
                        choice(
                            &["sound", "timecode", "in_points", "marker"],
                            "What lines them up; sound is right for most.",
                        ),
                    ),
                    (
                        "heard",
                        choice(
                            &["camera1", "follow", "all"],
                            "Whose sound: the first one's, the one on screen's, or all mixed.",
                        ),
                    ),
                    ("name", text("What to call it.")),
                ],
                &["media", "sync"],
            ),
            create_multicam,
            |_, a| format!("Make a multicam item of {} recordings", a["media"].as_array().map_or(0, Vec::len)),
        ),
        tool(
            "switch_angle",
            "Shows another camera of a multicam clip from a time on (a cut there), or in the whole clip that is there; or says which cameras are heard.",
            object(
                &[
                    ("at", seconds(SECONDS)),
                    ("angle", whole(1, 9, "Which camera.")),
                    ("whole_clip", flag("No cut.")),
                    (
                        "sound",
                        choice(
                            &HEARD,
                            "Whose sound, in every clip of this multicam item: the first camera's, the one shown, all, or always angle's.",
                        ),
                    ),
                ],
                &["at"],
            ),
            |app, a| {
                let p = app.doc.project().clone();
                if a["sound"].is_string() {
                    return multicam_sound(app, a);
                }
                if a["angle"].is_null() {
                    return Err("Say which camera: angle.".into());
                }
                app.doc.editor.time = time_of(&p, &a["at"])?.unwrap_or(Time::ZERO);
                app.selection.clear();
                app.doc.editor.selected = None;
                let angle = a["angle"].as_u64().unwrap_or(1) as usize - 1;
                app.run(Command::SwitchAngle { angle, cut: a["whole_clip"] != true })?;
                done()
            },
            |p, a| match a["sound"].as_str() {
                Some(s) => format!("Hear {} in the multicam clip at {}", s.replace('_', " "), at(p, &a["at"])),
                None => format!("Switch to camera {} at {}", a["angle"], at(p, &a["at"])),
            },
        ),
        tool(
            "organize_media",
            "Files media items in a bin (made if it is not there), renames one, or removes an empty bin.",
            object(
                &[
                    ("media", list(text("A media item's id."), 1, 1000, "Which items.")),
                    (
                        "bin",
                        or_null(text("The bin, like Interviews or Day 1/Interviews; null takes them out of theirs.")),
                    ),
                    ("name", text("A new name, for one item.")),
                    ("remove_bin", text("A bin to remove; its items stay.")),
                ],
                &[],
            ),
            organize,
            |p, a| {
                let n = a["media"].as_array().map_or(0, Vec::len);
                let items = if n == 1 { "1 item".to_string() } else { format!("{n} items") };
                let mut parts = Vec::new();
                if a["name"].is_string() {
                    let old = a["media"][0].as_str().and_then(|m| p.media_by_id(m)).map_or("an item", |m| &m.name);
                    parts.push(format!("rename “{}” to “{}”", short(old), said(&a["name"])));
                }
                match a.get("bin") {
                    Some(Value::Null) if n > 0 => parts.push(format!("take {items} out of their bin")),
                    Some(b) if n > 0 => parts.push(format!("file {items} in the bin “{}”", said(b))),
                    Some(b) if b.is_string() => parts.push(format!("make the bin “{}”", said(b))),
                    _ => {}
                }
                if a["remove_bin"].is_string() {
                    parts.push(format!("remove the bin “{}”", said(&a["remove_bin"])));
                }
                if parts.is_empty() { "File media".into() } else { capital(&parts.join(", and ")) }
            },
        ),
        tool(
            "remove_media",
            "Removes items from the project's bins; the files stay on the disk. An item that is on the timeline is refused: delete its clips first.",
            object(&[("media", list(text("A media item's id."), 1, 1000, "Which."))], &["media"]),
            |app, a| {
                let ids = media_of(app.doc.project(), &a["media"])?;
                app.run(Command::RemoveMedia(ids))?;
                done()
            },
            |_, a| {
                let n = a["media"].as_array().map_or(0, Vec::len);
                format!("Remove {n} media item{} from the project", if n == 1 { "" } else { "s" })
            },
        ),
        tool(
            "set_sequence",
            "Changes the sequence's size, frame rate or timecode: 1080 by 1920 for an upright video. Clips are fitted into the new frame; set_picture's scale fills it.",
            object(
                &[
                    ("width", whole(16, 8192, "Pixels, even.")),
                    ("height", whole(16, 8192, "Pixels, even.")),
                    ("frames_per_second", number(1.0, 240.0, "Like 23.976, 25 or 29.97.")),
                    ("start_timecode", text("The first frame's label, like 10:00:00:00.")),
                    ("drop_frame", flag("Drop-frame timecode; at 29.97 and 59.94 only.")),
                ],
                &[],
            ),
            |app, a| {
                let mut s = SequenceSettings::of(app.doc.project());
                if let Some(w) = a["width"].as_u64() {
                    s.width = w as u32;
                }
                if let Some(h) = a["height"].as_u64() {
                    s.height = h as u32;
                }
                if let Some(f) = a["frames_per_second"].as_f64() {
                    let rate = FrameRate::from_fps(f).ok_or("That frame rate cannot be used.")?;
                    if rate != s.rate {
                        // (The first frame keeps its label, as in Sequence settings.)
                        s = s.at_rate(rate);
                    }
                }
                let start = a["start_timecode"].as_str();
                let drop = a["drop_frame"].as_bool();
                let drop = drop.or(start.filter(|t| t.contains(';')).map(|_| true)).unwrap_or(s.drop_frame);
                if start.is_some() || drop != s.drop_frame {
                    // (The same label, counted the other way, unless there is another.)
                    let now = timecode::format(s.start_timecode, s.rate, s.drop_frame);
                    s.drop_frame = drop;
                    if !drop || s.rate.is_drop_frame_rate() {
                        let start = timecode::parse(start.unwrap_or(&now), s.rate, drop);
                        s.start_timecode = start.map_err(|e| e.to_string())?;
                    }
                }
                app.run(Command::Clip(ClipEdit::Sequence(Box::new(s))))?;
                done()
            },
            |p, a| {
                let n = |k: &str, was: u32| a[k].as_u64().unwrap_or(u64::from(was));
                let mut parts = Vec::new();
                if ["width", "height", "frames_per_second"].iter().any(|k| !a[*k].is_null()) {
                    let fps = a["frames_per_second"].as_f64().unwrap_or(p.frame_rate.as_f64());
                    let (w, h) = (n("width", p.width), n("height", p.height));
                    parts.push(format!("make the sequence {w} by {h} at {fps:.3} fps"));
                }
                if a["start_timecode"].is_string() {
                    parts.push(format!("begin its timecode at {}", said(&a["start_timecode"])));
                }
                match a["drop_frame"].as_bool() {
                    Some(true) => parts.push("count it as drop-frame".into()),
                    Some(false) => parts.push("count it as non-drop-frame".into()),
                    None => {}
                }
                if parts.is_empty() { "Leave the sequence as it is".into() } else { capital(&parts.join(", and ")) }
            },
        ),
    ]
}

fn capital(text: &str) -> String {
    let mut c = text.chars();
    c.next().into_iter().flat_map(char::to_uppercase).chain(c).collect()
}

const KINDS: [&str; 15] = [
    "dissolve", "film", "blur", "zoom", "whip", "leak", "wipe", "push", "slide", "iris", "box", "clock", "luma",
    "fade", "cut",
];
const WAYS: [&str; 10] = ["right", "left", "down", "up", "out", "in", "clockwise", "anticlockwise", "dark", "light"];

/// Those that a key can add wherever the playhead is: a cut is none, and a picture is one project's.
pub(super) fn default_kinds() -> Vec<&'static str> {
    KINDS.into_iter().filter(|k| !["luma", "cut"].contains(k)).collect()
}

fn motion_named(name: &str) -> Option<String> {
    MOTIONS[1..].iter().chain(&MIXES).find(|m| **m == name).map(|m| (*m).into())
}

fn kind_named(name: &str) -> Transition {
    Transition::parse(match motion_named(name) {
        Some(_) if MIXES.contains(&name) => "dissolve",
        Some(_) => "wipe",
        None => name,
    })
}

/// The transition that is meant by one of [`KINDS`], as it is unless more is said of it.
pub(super) fn plain(name: &str) -> (Transition, TransitionStyle) {
    let style = TransitionStyle { motion: motion_named(name), ..Default::default() };
    (kind_named(name), style)
}

/// Refuses what is given for a look that a transition of this kind does not have.
fn fits(kind: &Transition, name: &str, style: &TransitionStyle) -> Result<(), String> {
    crate::transition_look::allowed(style)?;
    let kept = style.clone().tidy(kind).unwrap_or_default();
    let first = splice_model::transition::directions(style.motion()).first().is_some_and(|d| *d == style.direction());
    let lost = [
        ("direction", style.direction.is_some() && kept.direction.is_none() && !(first && *kind == Transition::Wipe)),
        ("soft edge", style.softness.is_some_and(|n| n != 0.0) && kept.softness.is_none()),
        ("border", style.border.is_some_and(|n| n != 0.0) && kept.border.is_none()),
        ("amount", style.amount.is_some_and(|n| n != 50.0) && kept.amount.is_none()),
        ("ease", style.ease.is_some() && kept.ease.is_none()),
        ("picture", style.picture.is_some() && kept.picture.is_none()),
        ("colour", style.color.is_some() && kept.color.is_none() && style.color() != kept.color()),
    ];
    match lost.iter().find(|l| l.1) {
        Some((what, _)) => Err(format!("This transition ({name}) has no {what}.")),
        None => Ok(()),
    }
}

/// The names of what a change sets, in words.
fn changed(v: &Value, but: &[&str]) -> String {
    let word = |k: &String| match k.as_str() {
        "lutIntensity" => "look strength".into(),
        "secondaries" => "secondary corrections".into(),
        "grade" => "wheels and curves".into(),
        "comp" => "compressor".into(),
        "eq" => "equaliser".into(),
        "denoise" => "noise reduction".into(),
        "hum" => "hum removal".into(),
        "deess" => "de-esser".into(),
        k => k.replace('_', " "),
    };
    let names: Vec<String> =
        v.as_object().into_iter().flatten().map(|(k, _)| k).filter(|k| !but.contains(&k.as_str())).map(word).collect();
    if names.is_empty() { "nothing".into() } else { names.join(", ") }
}

/// Words of the project's or the model's in a question, which they are not to fill.
pub(super) fn short(text: &str) -> String {
    let line = one_line(text);
    if line.chars().count() > 60 { line.chars().take(59).chain(['…']).collect() } else { line }
}

fn said(v: &Value) -> String {
    short(v.as_str().unwrap_or("?"))
}

/// Which cameras of a multicam clip are heard.
const HEARD: [&str; 4] = ["first_camera", "camera_shown", "all_cameras", "this_camera"];

fn multicam_sound(app: &mut SpliceApp, a: &Value) -> Run {
    use splice_model::schema::AudioMode;
    let p = app.doc.project().clone();
    let t = time_of(&p, &a["at"])?.unwrap_or(Time::ZERO);
    let here = p.clips.iter().filter(|c| c.start <= t && t < c.end());
    let media = here.filter_map(|c| p.media_of(c)).find(|m| m.multicam.is_some());
    let media = media.ok_or("There is no multicam clip at that time.")?.id.clone();
    let angle = a["angle"].as_u64().map(|n| n as u8 - 1);
    let mode = match a["sound"].as_str() {
        Some("camera_shown") => AudioMode::Follow,
        Some("all_cameras") => AudioMode::All,
        Some("this_camera") if angle.is_none() => return Err("Say which camera: angle.".into()),
        Some("this_camera") => AudioMode::Fixed,
        _ => AudioMode::Camera1,
    };
    let angle = angle.filter(|_| mode == AudioMode::Fixed);
    app.run(Command::MulticamAudio { media, mode, angle })?;
    done()
}

/// The parts [`Attributes`] has.
const ATTRIBUTES: [&str; 8] = ["color", "effects", "motion", "opacity", "sound", "speed", "title_style", "camera_raw"];

fn copy_attributes(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let (from, to) = (clip_of(&p, &a["from"])?, clips_of(&p, &a["to"])?);
    let list = a["what"].as_array().cloned().unwrap_or_default();
    let has = |k: &str| list.iter().any(|w| w == k);
    if list.is_empty() || (has("color") && list.len() == 1) {
        let kept = app.colour.clipboard.take();
        let r = app.run(Command::CopyGrade(from)).and_then(|_| app.run(Command::PasteGrade(to)));
        app.colour.clipboard = kept;
        r?;
        return done();
    }
    let what = Attributes {
        colour: has("color"),
        effects: has("effects"),
        motion: has("motion"),
        opacity: has("opacity"),
        sound: has("sound"),
        speed: has("speed"),
        title: has("title_style"),
        raw: has("camera_raw"),
    };
    app.run(Command::Clip(ClipEdit::AttributesOf(from, to, what)))?;
    done()
}

fn add_clip(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let id = media_of(&p, &a["media"])?.pop().ok_or("Name a media item.")?;
    let item = p.media_by_id(&id).expect("looked up");
    let sound = item.kind == MediaKind::Audio;
    let track = track_of(&a["track"])?;
    if track.is_some_and(|t| t.is_audio() != sound) {
        return Err(if sound {
            "A sound file goes on a sound track, like A1."
        } else {
            "A picture goes on a video track, like V1."
        }
        .into());
    }
    let track = track.map_or(if sound { -1 } else { 1 }, |t| i64::from(t.signed()));
    let sound_track = match track_of(&a["sound_track"])? {
        Some(t) if !t.is_audio() => return Err("Sound goes on a sound track, like A1.".into()),
        Some(t) => i64::from(t.signed()),
        None => -track,
    };
    let source =
        |k: &str| a[k].as_f64().map(|s| Time::from_secs_f64(s).ok_or("That time is too far away.")).transpose();
    let marks =
        SourceMarks { mark_in: source("source_in")?, mark_out: source("source_out")?, extra: Default::default() };
    let mode = match a["mode"].as_str() {
        Some("insert") => PlaceMode::Insert,
        Some("append") => PlaceMode::Append,
        _ => PlaceMode::Overwrite,
    };
    let place = if mode == PlaceMode::Append {
        None
    } else {
        Some(time_of(&p, &a["at"])?.ok_or("Say where: \"at\" is missing.")?)
    };
    let how = Placement {
        mode,
        track: Some(track),
        audio_track: (!sound && a["without_sound"] != true).then_some(sound_track),
        marks: Some(marks),
        at: place,
    };
    app.edit(|p, c, i| ops::place_source(p, &id, &how, c, i))?;
    done()
}

fn move_clips(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let mut moves: Vec<Move> = Vec::new();
    let mut along: Vec<Move> = Vec::new();
    for m in a["moves"].as_array().into_iter().flatten() {
        let id = clip_of(&p, &m["clip"])?;
        let c = p.clip(&id).expect("looked up");
        let start = time_of(&p, &m["start"])?.unwrap_or(c.start);
        let track = track_of(&m["track"])?.unwrap_or(c.track);
        if track.is_audio() != c.track.is_audio() {
            return Err(format!("{id} cannot go on {track}: sound and picture have their own tracks."));
        }
        // (What is linked keeps its track and goes as far.)
        for o in c.link_group.iter().flat_map(|g| p.clips.in_group(g)).filter(|o| o.id != id) {
            along.push(Move { id: o.id.clone(), start: o.start + (start - c.start), track: o.track.signed() });
        }
        moves.push(Move { id, start, track: track.signed() });
    }
    for m in along {
        if !moves.iter().any(|o| o.id == m.id) {
            moves.push(m);
        }
    }
    app.run(Command::MoveClips(moves))?;
    done()
}

fn split(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let mut times: Vec<Time> = Vec::new();
    for t in a["at"].as_array().into_iter().flatten() {
        times.extend(time_of(&p, t)?);
    }
    // (Backwards: the part before a cut keeps the clip's id for the next.)
    times.sort();
    times.dedup();
    let ids = clips_of(&p, &a["clips"])?;
    for t in times.iter().rev() {
        if ids.is_empty() {
            app.edit(|p, c, i| ops::add_edit_all(p, Ctx { time: *t, ..c }, i))?;
        }
        for id in &ids {
            let there = app.doc.project().clip(id).is_some_and(|c| c.start < *t && c.end() > *t);
            if there {
                app.run(Command::Razor { id: id.clone(), at: *t, linked: true })?;
            }
        }
    }
    done()
}

fn remove_ranges(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let mut ranges: Vec<(Time, Time)> = Vec::new();
    for r in a["ranges"].as_array().into_iter().flatten() {
        let (Some(from), Some(to)) = (time_of(&p, &r["from"])?, time_of(&p, &r["to"])?) else { continue };
        if to <= from {
            return Err(format!("{} to {} is no stretch of time.", secs(from), secs(to)));
        }
        ranges.push((from, to));
    }
    ranges.sort();
    if let Some(w) = ranges.windows(2).find(|w| w[1].0 < w[0].1) {
        return Err(format!("The stretches at {} s and {} s overlap.", secs(w[0].0), secs(w[1].0)));
    }
    app.edit(|p, c, ids| ops::remove_ranges(p, &ranges, a["ripple"] == true, &[], c, ids))?;
    done()
}

fn speed_ramp(app: &mut SpliceApp, a: &Value) -> Run {
    let id = clip_of(app.doc.project(), &a["clip"])?;
    let keys: Vec<Point> = a["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|k| Point {
            time: k["time"].as_f64().unwrap_or(0.0),
            // (Percent, as the ramp's other keys.)
            value: k["speed"].as_f64().unwrap_or(1.0) * 100.0,
            interp: k["easing"].as_str().map(Into::into),
            in_handle: None,
            out_handle: None,
            ease: None,
            extra: Default::default(),
        })
        .collect();
    app.run(Command::SetRamp(id.clone(), (!keys.is_empty()).then_some(keys)))?;
    if let Some(s) = a["sound"].as_str() {
        app.run(Command::SetSpeedAudio(id, s.into()))?;
    }
    done()
}

fn transition(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let id = clip_of(&p, &a["clip"])?;
    let c = p.clip(&id).expect("looked up");
    let kind = a["type"].as_str().unwrap_or("dissolve");
    let has = c.transition.as_ref().is_some_and(|t| *t != Transition::None);
    if c.kind == ClipKind::Title && kind != "cut" {
        return Err("A title has no transition. To fade it, animate its opacity with set_keyframes.".into());
    }
    let sound = c.kind == ClipKind::Audio;
    let edit = |app: &mut SpliceApp, e| app.run(Command::EditTransition(id.clone(), e));
    if kind == "cut" {
        if has {
            edit(app, TransitionEdit::Remove)?;
        }
    } else {
        let of = |k: &str| a[k].as_str().map(String::from);
        let style = TransitionStyle {
            motion: motion_named(kind),
            direction: of("direction"),
            softness: a["softness"].as_f64(),
            color: of("color"),
            border: a["border"].as_f64(),
            amount: a["amount"].as_f64(),
            ease: of("ease"),
            picture: match a["picture"].is_null() {
                true => None,
                false => media_of(&p, &a["picture"])?.pop(),
            },
            ..Default::default()
        };
        let length = time_of(&p, &a["length"])?.map(|t| p.frame_rate.frame_round(t).max(1));
        // (A shorter one first: another kind may need footage that there is only so much of.)
        if has && length.is_some_and(|n| c.transition_duration.is_some_and(|d| p.frame_rate.frames(n) < d)) {
            edit(app, TransitionEdit::Length(length.unwrap_or(1)))?;
        }
        let name = kind;
        let mix = kind == "dissolve" || MIXES.contains(&kind);
        let kind = kind_named(kind);
        if c.kind != ClipKind::Audio && (style != TransitionStyle::default() || !mix) {
            fits(&kind, name, &style)?;
            edit(app, TransitionEdit::Style(kind, style))?;
        } else if style != TransitionStyle::default() {
            return Err(
                "A sound has no picture to wipe, blur or push: use dissolve or fade, with none of the look.".into()
            );
        } else if !has {
            app.run(Command::AddTransition(id.clone(), kind))?;
        } else {
            if c.transition.as_ref() != Some(&kind) {
                edit(app, TransitionEdit::Kind(kind))?;
            }
            // (One of the sound's own would be heard in its place.)
            if sound && a["sound"].is_null() && c.audio_transition.is_some() {
                edit(app, TransitionEdit::Sound(AudioTransition::Auto))?;
            }
        }
        if let Some(n) = length {
            edit(app, TransitionEdit::Length(n))?;
        }
        let place = ["center", "start", "end"].into_iter().find(|n| a["place"] == *n);
        if let Some(place) = place {
            edit(app, TransitionEdit::Align(place))?;
        }
    }
    if let Some(s) = a["sound"].as_str() {
        edit(app, TransitionEdit::Sound(AudioTransition::parse(s)))?;
    }
    done()
}

fn set_color(app: &mut SpliceApp, a: &Value) -> Run {
    for id in clips_of(app.doc.project(), &a["clips"])? {
        let p = app.doc.project().clone();
        let c = p.clip(&id).expect("looked up");
        if c.kind == ClipKind::Audio {
            return Err(format!("{id} is a sound clip: it has no colour."));
        }
        let mut now = c.color.clone().unwrap_or_default();
        let lut = now.lut.take();
        let mut v = serde_json::to_value(&now).map_err(|e| e.to_string())?;
        merge(&mut v, &a["changes"]);
        // (A window that follows something keeps on when only its correction changes.)
        keep_tracks(&serde_json::to_value(&now).unwrap_or_default()["secondaries"], &mut v["secondaries"])?;
        if v["secondaries"].is_null() {
            v.as_object_mut().expect("an object").remove("secondaries");
        }
        let mut next: ClipColor = serde_json::from_value(v).map_err(|e| e.to_string())?;
        next.lut = lut;
        app.run(Command::SetColour(id.clone(), Some(Box::new(next))))?;
        stands_still(app, c, &a["changes"])?;
    }
    done()
}

/// Refuses a change of a clip that was `was` when it set, or was to set (`given`), a value that
/// keyframes hold: nothing of it would be seen or heard.
fn stands_still(app: &SpliceApp, was: &Clip, given: &Value) -> Result<(), String> {
    let Some(c) = app.doc.project().clip(&was.id) else { return Ok(()) };
    for name in c.keyframes.iter().flatten().filter(|(_, k)| !k.is_empty()).map(|(n, _)| n) {
        let changed = prop_named(name).is_some_and(|p| static_value(was, p) != static_value(c, p));
        if changed || given.get(name).is_some() {
            return Err(format!(
                "The {name} of {} is animated: set_keyframes changes it, or stops that when it is given no keys.",
                c.id
            ));
        }
    }
    Ok(())
}

/// Puts back what a list of windows or masks followed, where the one with its number (or in its
/// place) still has the same shape and place. Of one that is made from the picture everything comes
/// back that is not said, with its correction: it cannot be written whole here, and a window that lost
/// its "outside" would show what it hides. (Masks have no numbers: those are the first, the second… of
/// their shape. So all of a shape are given or none, or one could get another's distances or clicks.)
fn keep_tracks(was: &Value, now: &mut Value) -> Result<(), String> {
    use splice_model::maps::{DEPTH, SUBJECT, is_shape};
    let Some(list) = now.as_array_mut() else { return Ok(()) };
    let map = |m: &Value| m["shape"].as_str().is_some_and(is_shape);
    let was = || was.as_array().into_iter().flatten();
    for (shape, name, tool) in [(DEPTH, "depth", "depth_mask"), (SUBJECT, "magic", "magic_mask")] {
        let (had, has) =
            (was().filter(|m| m["shape"] == shape).count(), list.iter().filter(|m| m["shape"] == shape).count());
        if has > 0 && has != had {
            return Err(match had {
                0 => format!("The clip has no {name} mask: {tool} makes one."),
                _ => format!(
                    "The clip has {had} {name} masks (shape {shape}): give all of them in their order, or none. enabled false switches one off."
                ),
            });
        }
        let is = |m: &Value| m["window"]["shape"] == shape;
        if list.iter().any(|n| is(n) && !was().any(|w| !n["id"].is_null() && w["id"] == n["id"] && is(w))) {
            return Err(format!("That correction has no {name} mask as its window: {tool} makes one."));
        }
    }
    let shapes: Vec<Value> = list.iter().map(|m| m["shape"].clone()).collect();
    for (i, n) in list.iter_mut().enumerate() {
        let nth = shapes[..i].iter().filter(|s| **s == shapes[i]).count();
        let w = match n["id"].is_null() {
            false => was().find(|w| w["id"] == n["id"]),
            true if map(n) => was().filter(|w| w["shape"] == shapes[i]).nth(nth),
            true => was().nth(i),
        };
        let Some(w) = w else { continue };
        // (Without its window a correction is on the whole picture.)
        if map(&w["window"]) && (n.get("window").is_none() || n["window"]["shape"] == w["window"]["shape"]) {
            fill_in(n, w);
        }
        if map(n) || map(&n["window"]) {
            let (w, n) = if map(n) { (w, n) } else { (&w["window"], &mut n["window"]) };
            fill_in(n, w);
            continue;
        }
        let (w, n) = if n["window"].is_object() { (&w["window"], &mut n["window"]) } else { (w, n) };
        let place = ["shape", "x", "y", "width", "height"].iter().all(|k| w[*k] == n[*k]);
        for k in ["track", "follow"] {
            if place && w[k].is_object() && n[k].is_null() {
                n[k] = w[k].clone();
            }
        }
    }
    Ok(())
}

/// Puts what `was` had into `now` where that does not say it.
fn fill_in(now: &mut Value, was: &Value) {
    let (Some(now), Some(was)) = (now.as_object_mut(), was.as_object()) else { return };
    for (k, v) in was.iter().filter(|(k, _)| !["map", "clicks"].contains(&k.as_str())) {
        now.entry(k.clone()).or_insert_with(|| v.clone());
    }
    // (These are never written here.)
    for k in ["map", "clicks"] {
        if let Some(v) = was.get(k) {
            now.insert(k.into(), v.clone());
        }
    }
}

fn set_effects(app: &mut SpliceApp, a: &Value) -> Run {
    for id in clips_of(app.doc.project(), &a["clips"])? {
        let p = app.doc.project().clone();
        let c = p.clip(&id).expect("looked up");
        if c.kind == ClipKind::Audio {
            return Err(format!("{id} is a sound clip: use set_sound_effects."));
        }
        let was = ClipFx::of(c);
        let before = serde_json::to_value(&was).map_err(|e| e.to_string())?;
        let mut v = before.clone();
        merge(&mut v, &a["changes"]);
        if v["effects"]["masks"].is_array() {
            keep_tracks(&before["effects"]["masks"], &mut v["effects"]["masks"])?;
        }
        let mut next: ClipFx = serde_json::from_value(v).map_err(|e| e.to_string())?;
        // What is gone takes its keyframes along, or it would still be there.
        let masks = next.effects.as_ref().and_then(|e| e.masks.clone()).unwrap_or_default();
        if let Some(k) = next.keyframes.as_mut() {
            k.retain(|name, _| {
                let n = name.strip_prefix("mask.").and_then(|r| r.split('.').next()?.parse::<usize>().ok());
                let has = n.is_none_or(|n| n < masks.len()) && splice_model::maps::has_key(&masks, name);
                has && !taken_away(&a["changes"], name)
            });
        }
        app.run(Command::SetFx(id, Box::new(next)))?;
        stands_still(app, c, &Value::Null)?;
    }
    done()
}

/// Whether a change of effects takes away what this value belongs to: it has a `null` there.
fn taken_away(changes: &Value, name: &str) -> bool {
    let mut at = if name.starts_with("finish.") { changes } else { &changes["effects"] };
    for part in name.split('.') {
        match at.get(part) {
            Some(Value::Null) => return true,
            Some(v) => at = v,
            None => return false,
        }
    }
    false
}

fn reduce_noise(app: &mut SpliceApp, a: &Value) -> Run {
    let id = clip_of(app.doc.project(), &a["clip"])?;
    let on = a["on"] == true;
    if on && app.doc.project().clip(&id).is_some_and(|c| c.kind == ClipKind::Audio) {
        return Err("This takes the noise out of a picture, and that is a sound clip.".into());
    }
    let kept = |k: &str| a[k].as_f64();
    let sets = ["brightness", "colors", "frames"].map(kept);
    if !on && (sets.iter().any(Option::is_some) || a["measure_again"] == true) {
        return Err("Off, it takes nothing out: strengths and measuring are for on.".into());
    }
    app.run(Command::SwitchDenoise(id.clone(), on))?;
    if sets.iter().any(Option::is_some) {
        let mut fx = ClipFx::of(app.doc.project().clip(&id).ok_or("That clip is gone.")?);
        let d = fx.denoise.get_or_insert_with(Default::default);
        let [luma, color, frames] = sets;
        for (now, to, usual) in [(&mut d.luma, luma, 100.0), (&mut d.color, color, 100.0), (&mut d.frames, frames, 1.0)]
        {
            if to.is_some() {
                *now = to.filter(|v| *v != usual);
            }
        }
        app.run(Command::SetFx(id.clone(), Box::new(fx)))?;
    }
    if a["measure_again"] == true {
        app.run(Command::MeasureNoise(id))?;
    }
    done()
}

fn stabilize(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let id = clip_of(&p, &a["clip"])?;
    let mut fx = ClipFx::of(p.clip(&id).expect("looked up"));
    let on = a["on"] == true;
    let has = fx.effects.as_ref().is_some_and(|e| e.stabilize.is_some());
    if on || has {
        let s = fx.effects.get_or_insert_with(Default::default).stabilize.get_or_insert_with(Default::default);
        s.enabled = (!on).then_some(false);
        s.smoothing = a["smoothing"].as_f64().or(s.smoothing);
        s.tripod = a["tripod"].as_bool().or(s.tripod);
        app.run(Command::SetFx(id.clone(), Box::new(fx)))?;
    }
    if on {
        app.run(Command::Analyse(id))?;
        return Ok(Did::Said("Its motion is being analysed; the picture is steady once that is done.".into()));
    }
    done()
}

/// The names of the values that can be keyframed; of the masks' and the secondary corrections',
/// which are many, the first one's as an example.
fn animatable() -> String {
    let props = crate::grade::PROPS.iter().chain(crate::grade::effect_props()).chain(crate::grade::finish_props());
    let one = |n: &&str| !n.starts_with("mask.") || n.starts_with("mask.0.");
    let mut names: Vec<&str> = props.map(|p| p.name).filter(one).collect();
    names.push("secondary.1.exposure");
    names.join(", ")
}

fn set_keyframes(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let id = clip_of(&p, &a["clip"])?;
    let c = p.clip(&id).expect("looked up").clone();
    let name = a["value"].as_str().unwrap_or_default();
    let prop: &'static Prop =
        prop_named(name).ok_or_else(|| format!("\"{name}\" cannot be animated. Use: {}.", animatable()))?;
    let sound = c.kind == ClipKind::Audio;
    if (prop.group == Group::Sound) != sound {
        let other = if sound {
            "a sound clip: only its volume can be animated"
        } else {
            "a picture: its sound's volume is on the sound clip linked to it"
        };
        return Err(format!("{id} is {other}."));
    }
    let mask = name.strip_prefix("mask.").and_then(|r| r.split('.').next()?.parse::<usize>().ok());
    let masks = c.effects.as_ref().and_then(|e| e.masks.as_ref()).map_or(0, Vec::len);
    let correction = splice_model::secondary::parse_key(name);
    if mask.is_some_and(|n| n >= masks)
        || correction.is_some_and(|(n, _)| splice_model::secondary::find(&c, n).is_none())
    {
        return Err(format!("{id} has no such mask or correction: make it first, with set_effects or set_color."));
    }
    let (rate, frame) = (p.frame_rate, p.frame_rate.frame());
    let mut keys: Vec<(Time, f64, Option<&str>)> = Vec::new();
    for k in a["keys"].as_array().into_iter().flatten() {
        let (t, v) = (time_of(&p, &k["time"])?.unwrap_or(Time::ZERO), k["value"].as_f64().unwrap_or(0.0));
        if v < prop.min || v > prop.max {
            return Err(format!("{name} goes from {} to {}, not {v}.", prop.min, prop.max));
        }
        // (A key at the very end is on the last frame.)
        let last = (c.duration - frame).max(Time::ZERO);
        if t > c.duration + rate.frame() {
            return Err(format!(
                "{} s is after the clip's end: its times go from 0 to {} s.",
                secs(t),
                secs(c.duration)
            ));
        }
        keys.push((t.min(last), v, k["easing"].as_str().filter(|e| *e != "linear")));
    }
    app.edit(|p, ctx, _| {
        crate::grade::edit_clip(p, &id, ctx, |c| {
            let first =
                c.keyframes.as_ref().and_then(|k| k.get(prop.name)?.first().map(|k| k.time)).unwrap_or(Time::ZERO);
            crate::grade::set_animated(c, prop, false, first, frame);
            for (t, v, _) in &keys {
                crate::grade::set_key(c, prop, *t, *v, frame);
            }
            for (t, _, e) in &keys {
                crate::grade::set_easing(c, prop, *t, frame, *e);
            }
        })
    })?;
    done()
}

fn set_sound(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let sound = ClipSound {
        volume: a["volume"].as_f64(),
        pan: a["pan"].as_f64(),
        fade_in: time_of(&p, &a["fade_in"])?,
        fade_out: time_of(&p, &a["fade_out"])?,
        channel_map: a["channels"].as_str().map(ChannelMap::parse),
        transition: None,
        fx: None,
        separate: None,
    };
    for id in clips_of(&p, &a["clips"])? {
        app.run(Command::SetSound(id.clone(), Box::new(sound.clone())))?;
        stands_still(app, p.clip(&id).expect("looked up"), a)?;
    }
    done()
}

fn sound_effects(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let t = a["target"].as_str().unwrap_or_default();
    let (target, now) = if t.eq_ignore_ascii_case("master") {
        (FxTarget::Master, p.master_fx.clone())
    } else if let Some(c) = p.clip(t) {
        (FxTarget::Clip(c.id.clone()), c.audio_fx.clone())
    } else {
        let track = track_of(&a["target"]).ok().flatten().filter(|t| t.is_audio());
        let track = track.ok_or_else(|| format!("\"{t}\" is no clip, no sound track (like A1) and not master."))?;
        let mix = p.track_mix.as_ref().and_then(|m| m.get(&track.signed().to_string()));
        (FxTarget::Track(track.index()), mix.and_then(|m| m.fx.clone()))
    };
    let mut v = serde_json::to_value(now.unwrap_or_default()).map_err(|e| e.to_string())?;
    merge(&mut v, &a["changes"]);
    fields::complete_sound(&mut v);
    let fx: AudioFx = serde_json::from_value(v).map_err(|e| e.to_string())?;
    app.run(Command::SoundFx(target, (fx != AudioFx::default()).then(|| Box::new(fx))))?;
    done()
}

fn duck_music(app: &mut SpliceApp, a: &Value) -> Run {
    let on = |k: &str| {
        let t = track_of(&a[k])?
            .filter(|t| t.is_audio())
            .ok_or_else(|| format!("Name the sound track with the {k}, like A2."))?;
        Ok::<u16, String>(t.index())
    };
    let music = on("music")?;
    if a["remove"] == true {
        app.run(Command::Sound(Do::RemoveDucking(music)))?;
        return done();
    }
    let speech = on("speech")?;
    let usual = Ducking::default();
    let or = |k: &str, usual: f64| a[k].as_f64().unwrap_or(usual);
    let how = Ducking {
        amount: or("by", usual.amount),
        down: or("fade_down", usual.down),
        up: or("fade_up", usual.up),
        threshold: or("speech_over", usual.threshold),
        pause: or("bridge", usual.pause),
    };
    app.run(Command::Sound(Do::Duck { music, speech, how }))?;
    Ok(Did::Measuring(Measure::Sound))
}

fn automation(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let track = track_of(&a["track"])?.filter(|t| t.is_audio()).ok_or("Name a sound track, like A1.")?;
    let curve = if a["what"] == "pan" { crate::automation::Curve::Pan } else { crate::automation::Curve::Volume };
    let mut points = Vec::new();
    for k in a["points"].as_array().into_iter().flatten() {
        let time = time_of(&p, &k["time"])?.unwrap_or(Time::ZERO);
        points.push(AutomationPoint {
            time,
            value: k["value"].as_f64().unwrap_or(0.0),
            ease: None,
            duck: None,
            extra: Default::default(),
        });
    }
    points.sort_by_key(|k| k.time);
    app.run(Command::SetAutomation(track.index(), curve, points))?;
    done()
}

fn set_track(app: &mut SpliceApp, a: &Value) -> Run {
    let t = track_of(&a["track"])?.ok_or("Name a track.")?;
    let sound = t.is_audio();
    let only = |k: &str, for_sound: bool| {
        if a[k].is_null() || sound == for_sound {
            return Ok(());
        }
        Err(format!("{t} has no \"{k}\": that is for {} tracks.", if for_sound { "sound" } else { "picture" }))
    };
    only("hidden", false)?;
    ["mute", "solo", "gain", "pan"].iter().try_for_each(|k| only(k, true))?;
    let n = t.index();
    let mut all: Vec<Command> = Vec::new();
    // (Unlocked first, or locked last.)
    all.extend(a["ripples"].as_bool().map(|on| Command::TrackSync(t, on)));
    all.extend(a["hidden"].as_bool().map(|on| Command::TrackHide(t, on)));
    all.extend(a["mute"].as_bool().map(|on| Command::TrackMute(n, on)));
    all.extend(a["solo"].as_bool().map(|on| Command::TrackSolo(n, on)));
    all.extend(a["gain"].as_f64().map(|v| Command::TrackGain(n, v)));
    all.extend(a["pan"].as_f64().map(|v| Command::TrackPan(n, v)));
    all.extend(a["locked"].as_bool().map(|on| Command::TrackLock(t, on)));
    for c in all {
        app.run(c)?;
    }
    done()
}

fn title(a: &Value) -> TitlePatch {
    TitlePatch {
        text: a["text"].as_str().map(Into::into),
        more: fields::style_values(&a["style"]),
        ..Default::default()
    }
}

/// The clip made at `start` since `before` was the project.
fn made_at(app: &SpliceApp, before: &ValidProject, start: Time) -> Result<ClipId, String> {
    let now = app.doc.project();
    let new = now.clips.iter().find(|c| before.clip(&c.id).is_none() && c.start == start);
    new.map(|c| c.id.clone()).ok_or_else(|| "Nothing was made.".into())
}

fn made_as_long(app: &mut SpliceApp, before: &ValidProject, start: Time, length: Option<Time>) -> Run {
    let id = made_at(app, before, start)?;
    if let Some(l) = length {
        app.run(Command::Trim { id, edge: Edge::End, at: start + l, ripple: false, linked: false })?;
    }
    done()
}

fn add_title(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let start = time_of(&p, &a["at"])?.unwrap_or(Time::ZERO);
    app.run(Command::NewTitle { at: start })?;
    let id = made_at(app, &p, start)?;
    app.run(Command::SetTitle(id.clone(), Box::new(title(a))))?;
    if let Some(l) = time_of(&p, &a["length"])? {
        app.run(Command::TitleLength(id, p.frame_rate.frame_round(l).max(1)))?;
    }
    done()
}

fn add_captions(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let mut all = Vec::new();
    for c in a["captions"].as_array().into_iter().flatten() {
        let (from, to) =
            (time_of(&p, &c["start"])?.unwrap_or(Time::ZERO), time_of(&p, &c["end"])?.unwrap_or(Time::ZERO));
        if to <= from {
            return Err(format!("The caption at {} s ends before it begins.", secs(from)));
        }
        all.push((from, to - from, c["text"].as_str().unwrap_or_default().to_string()));
    }
    app.edit(|p, ctx, ids| {
        let mut now = p.clone();
        for (start, duration, text) in all {
            let id: String = ids.fresh();
            now = captions::add_caption(&now, id.clone(), start, ctx)?.unwrap_or(now);
            let patch = CaptionPatch { text: Some(text), start: Some(start), duration: Some(duration) };
            now = captions::update_caption(&now, &id, &patch, ctx)?.unwrap_or(now);
        }
        Ok(Some(now))
    })?;
    Ok(Did::Said("The captions are on the timeline.".into()))
}

fn change_caption(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let id = a["caption"].as_str().unwrap_or_default().to_string();
    let c = p.captions.iter().flatten().find(|c| c.id.as_deref() == Some(id.as_str()));
    let c = c.ok_or_else(|| format!("There is no caption {id}."))?;
    if a["remove"] == true {
        app.run(Command::EditCaption(id, None))?;
        return Ok(Did::Said("Removed.".into()));
    }
    let start = time_of(&p, &a["start"])?;
    let end = time_of(&p, &a["end"])?;
    let from = start.unwrap_or(c.start);
    let to = end.unwrap_or(c.start + c.duration);
    if to <= from {
        return Err("A caption ends after it begins.".into());
    }
    let patch = CaptionPatch { text: a["text"].as_str().map(Into::into), start, duration: Some(to - from) };
    app.run(Command::EditCaption(id, Some(Box::new(patch))))?;
    Ok(Did::Said("Changed.".into()))
}

fn add_marker(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let time = time_of(&p, &a["at"])?.unwrap_or(Time::ZERO);
    let known: std::collections::HashSet<String> =
        p.markers.iter().flatten().filter_map(|m| Some(m.id.clone()?.to_string())).collect();
    let s = |k: &str| a[k].as_str().map(str::to_string);
    let patch = MarkerPatch {
        name: s("name"),
        note: s("note"),
        color: s("color"),
        duration: time_of(&p, &a["length"])?,
        time: None,
    };
    app.edit(|p, c, ids| {
        let Some(now) = ops::add_marker(p, Ctx { time, ..c }, ids)? else { return Ok(None) };
        let new = now.markers.iter().flatten().find_map(|m| m.id.clone().filter(|i| !known.contains(&i.to_string())));
        let Some(id) = new else { return Ok(Some(now)) };
        Ok(Some(ops::update_marker(&now, id.as_str(), Some(&patch), c)?.unwrap_or(now)))
    })
    .and_then(|made| if made { done() } else { Err("There is a marker on that frame already.".into()) })
}

fn create_multicam(app: &mut SpliceApp, a: &Value) -> Run {
    use crate::multicam::SyncBy;
    let media = media_of(app.doc.project(), &a["media"])?;
    let sync = match a["sync"].as_str() {
        Some("timecode") => SyncBy::Timecode,
        Some("in_points") => SyncBy::InPoints,
        Some("marker") => SyncBy::Marker,
        _ => SyncBy::Sound,
    };
    let audio = AudioMode::parse(a["heard"].as_str().unwrap_or("camera1"));
    let name = a["name"].as_str().map(Into::into);
    if sync == SyncBy::Sound {
        // (Listening takes a while: the window goes on.)
        app.run(Command::ListenForMulticam { media, audio, name })?;
        return Ok(Did::Measuring(Measure::Multicam));
    }
    let id = app.create_multicam(&media, sync, audio, name)?;
    Ok(Did::Said(format!("The multicam item is {id}.")))
}

fn organize(app: &mut SpliceApp, a: &Value) -> Run {
    let ids = media_of(app.doc.project(), &a["media"])?;
    if let Some(name) = a["name"].as_str() {
        let [id] = ids.as_slice() else { return Err("Name one item to rename.".into()) };
        app.run(Command::RenameMedia(id.clone(), name.into()))?;
    }
    if let Some(bin) = a["bin"].as_str() {
        if !app.doc.project().bins.iter().flatten().any(|b| b == bin) {
            app.edit(|p, c, _| po::add_bin(p, bin, c))?;
        }
        if !ids.is_empty() {
            app.run(Command::FileMedia(ids, Some(bin.into())))?;
        }
    } else if a.get("bin").is_some() && !ids.is_empty() {
        app.run(Command::FileMedia(ids, None))?;
    }
    if let Some(b) = a["remove_bin"].as_str() {
        app.run(Command::RemoveBin(b.into()))?;
    }
    Ok(Did::Said("Done.".into()))
}
