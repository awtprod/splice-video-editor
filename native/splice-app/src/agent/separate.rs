//! The tool that takes clips' sound apart ([`crate::separate`]).

use serde_json::{Value, json};
use splice_model::ClipId;
use splice_model::schema::Clip;
use splice_model::separate::{LOUDEST, SILENT, Separate, SeparateInto};

use super::schema::{choice, list, number, object, text};
use super::tools::{Did, ENDS, Kind, Offer, Tool, clips_of};
use crate::app::SpliceApp;
use crate::commands::Command;
use crate::separate::{Do, first, pack};
use crate::separate_ui::{megabytes, part_name};

pub(super) fn offered(what: &Do) -> Offer {
    match what {
        Do::Into(..) | Do::Set(_) | Do::Work(_) | Do::WorkHeard(_) => Offer::Tool("separate_sound"),
        Do::WorkQueued(_) => Offer::Tool("render_queue"),
        Do::Stop => ENDS,
        Do::Clear(_) | Do::ClearAll => {
            Offer::No("frees disk space by deleting what other projects may use too: the user's to say")
        }
    }
}

pub fn tools() -> Vec<Tool> {
    let level = |about: &str| number(SILENT, LOUDEST, about);
    vec![Tool {
        name: "separate_sound",
        kind: Kind::Change,
        about: "Takes clips' sound apart, and sets how loud each part is, in dB: 0 is as recorded, -60 silence. voice: a voice, and the noise, music and room behind it (rest), which is silent at first. music: voice, drums, bass and other instruments (rest). Only what is given changes, but another into begins with its own levels. What is not worked out yet is worked through first, which takes a while for music. Mild noise: set_sound_effects does it lighter.",
        schema: object(
            &[
                ("clips", list(text("A clip's id."), 1, 500, "Their ids.")),
                ("into", choice(&["voice", "music", "off"], "Needed the first time. off: as recorded again.")),
                ("voice", level("")),
                ("drums", level("Music only.")),
                ("bass", level("Music only.")),
                ("rest", level("Everything else.")),
            ],
            &["clips"],
        ),
        run: separate,
        says: |p, a| {
            let n = a["clips"].as_array().map_or(0, Vec::len);
            let of = if n == 1 { "a clip's sound".to_string() } else { format!("the sound of {n} clips") };
            let into = match a["into"].as_str() {
                Some("off") => return format!("Put {of} back to how it was recorded"),
                Some("music") => SeparateInto::Music,
                Some(_) => SeparateInto::Voice,
                None => {
                    let ids = a["clips"].as_array().into_iter().flatten().filter_map(Value::as_str);
                    let now = ids.filter_map(|id| p.clip(id)?.separate.as_ref()).map(|s| s.into).next();
                    now.unwrap_or(SeparateInto::Voice)
                }
            };
            let level = |part: &&str| Some(format!("{} {:+} dB", part_name(into, part), a[*part].as_f64()?));
            let levels: Vec<String> = SeparateInto::Music.parts().iter().filter_map(level).collect();
            let what = match a["into"].as_str() {
                Some("voice") => format!("Isolate the voice in {of}"),
                Some(_) => format!("Separate {of} into voice, drums, bass and the rest"),
                None => format!("Set the parts of {of}"),
            };
            if levels.is_empty() { what } else { format!("{what}: {}", levels.join(", ")) }
        },
    }]
}

/// Clips as a call sets their sound, into something.
fn asked(app: &SpliceApp, a: &Value) -> Result<Vec<Clip>, String> {
    let p = app.doc.project();
    let into = match a["into"].as_str() {
        Some("voice") => Some(SeparateInto::Voice),
        Some("music") => Some(SeparateInto::Music),
        _ => None,
    };
    let mut clips: Vec<Clip> = Vec::new();
    for id in clips_of(p, &a["clips"])? {
        let c = p.clip(&id).ok_or_else(|| format!("There is no clip {id}."))?;
        if let Some(why) = app.why_not_separate(c) {
            return Err(format!("{id}: {why}"));
        }
        let now = c.separate.clone().filter(|s| into.is_none_or(|i| s.into == i));
        let mut s = match (now, into) {
            (Some(s), _) => s,
            (None, Some(i)) => first(i),
            (None, None) => return Err(format!("The sound of {id} is not separated yet: say into what.")),
        };
        for part in SeparateInto::Music.parts() {
            let Some(db) = a[*part].as_f64() else { continue };
            if !s.into.parts().contains(part) {
                return Err(format!("{id} is separated into a voice and the rest: {part} is only there with music."));
            }
            s.set_level(part, db);
        }
        clips.push(Clip { separate: Some(s), ..(**c).clone() });
    }
    Ok(clips)
}

/// What the question says beside the levels: the work that comes first.
pub(super) fn work_of(app: &SpliceApp, a: &Value) -> Option<String> {
    let clips = asked(app, a).ok()?;
    let lacking = app.lacking(app.heard_files(&clips).ok()?.0);
    let (seconds, bytes) = app.cost(&lacking);
    let long = if seconds < 90.0 { format!("{seconds:.0} seconds") } else { format!("{:.0} minutes", seconds / 60.0) };
    (!lacking.is_empty()).then(|| {
        format!(
            "{long} of sound are worked through first, which takes a while; the parts take up to {} on the disk",
            megabytes(bytes)
        )
    })
}

fn separate(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    if a["into"] == "off" {
        let ids = clips_of(app.doc.project(), &a["clips"])?;
        app.run(Command::Separate(Do::Set(ids.into_iter().map(|id| (id, None)).collect())))?;
        return Ok(Did::Said(json!({ "separated": false }).to_string()));
    }
    let clips = asked(app, a)?;
    let (stretches, gone) = app.heard_files(&clips)?;
    if let Some(name) = gone.first() {
        return Err(format!("The file of “{name}” is not here: its sound cannot be separated. Leave its clips out."));
    }
    let lacking = app.lacking(stretches.clone());
    lacking.iter().try_for_each(|(h, _)| app.needs_pack(pack(h.into)))?;
    let set: Vec<(ClipId, Option<Separate>)> = clips.into_iter().map(|c| (c.id, c.separate)).collect();
    app.run(Command::Separate(Do::Set(set)))?;
    let answer = move |app: &mut SpliceApp| {
        Ok(json!({ "separated": true, "megabytesOnDisk": app.parts_size(&stretches) / 1_000_000 }).to_string())
    };
    if lacking.is_empty() {
        return answer(app).map(Did::Said);
    }
    let (over, waits) = app.work_out_for_tool(&lacking)?;
    let then = move |app: &mut SpliceApp| {
        drop(waits);
        answer(app)
    };
    Ok(Did::Once(over, Box::new(then)))
}
