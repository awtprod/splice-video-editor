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
use crate::separate_ui::part_name;

pub(super) fn offered(what: &Do) -> Offer {
    match what {
        Do::Into(..) | Do::Set(_) | Do::Work(_) | Do::WorkAll => Offer::Tool("separate_sound"),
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
        about: "Takes clips' sound apart, and sets how loud each part is, in dB: 0 is as recorded, -60 silence. voice: a voice, and the noise, music and room behind it (rest), which is silent at first. music: voice, drums, bass and other instruments (rest). Only what is given changes. The first time a file is worked through, which takes a while for music. Mild noise: set_sound_effects does it lighter.",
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
        says: |_, a| {
            let n = a["clips"].as_array().map_or(0, Vec::len);
            let of = if n == 1 { "a clip's sound".to_string() } else { format!("the sound of {n} clips") };
            let into = match a["into"].as_str() {
                Some("off") => return format!("Put {of} back to how it was recorded"),
                Some("music") => SeparateInto::Music,
                _ => SeparateInto::Voice,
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

fn separate(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let p = app.doc.project().clone();
    let ids = clips_of(&p, &a["clips"])?;
    let into = match a["into"].as_str() {
        Some("off") => {
            app.run(Command::Separate(Do::Set(ids.into_iter().map(|id| (id, None)).collect())))?;
            return Ok(Did::Said(json!({ "separated": false }).to_string()));
        }
        Some("voice") => Some(SeparateInto::Voice),
        Some("music") => Some(SeparateInto::Music),
        _ => None,
    };
    let (mut set, mut clips): (Vec<(ClipId, Option<Separate>)>, Vec<Clip>) = Default::default();
    for id in ids {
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
        clips.push(Clip { separate: Some(s.clone()), ..(**c).clone() });
        set.push((id, Some(s)));
    }
    let stretches = app.heard_files(&clips)?;
    let there = app.are_there(&stretches);
    if !there {
        let packs: Vec<&str> = clips.iter().filter_map(|c| Some(pack(c.separate.as_ref()?.into))).collect();
        packs.iter().try_for_each(|p| app.needs_pack(p))?;
    }
    app.run(Command::Separate(Do::Set(set)))?;
    let files = stretches.clone();
    let answer = move |app: &mut SpliceApp| {
        Ok(json!({ "separated": true, "megabytesOnDisk": app.parts_size(&files) / 1_000_000 }).to_string())
    };
    if there {
        return answer(app).map(Did::Said);
    }
    let (over, waits) = app.work_out_for_tool(stretches)?;
    let then = move |app: &mut SpliceApp| {
        drop(waits);
        answer(app)
    };
    Ok(Did::Once(over, Box::new(then)))
}
