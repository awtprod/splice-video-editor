//! Every way two sounds can meet at a cut, for the writers of other formats (each includes this
//! file in its own tests): what a file holds, read back, against what the mix plays. A writer may
//! put a camera clip's sound beside others or on a track of its own; either way the file sounds the
//! same, or the save is refused, or the report names the sound that differs.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use splice_audio::plan::{Plan, PlanOptions};
use splice_model::migrate::{ImportOptions, import_reference};

/// The length of a clip, in frames: `lead` plays up to the cut, `next` from it (20 s sources).
pub const LENGTH: i64 = 60;
/// Where the cut is, in frames: the cases take turns. The seconds of a start and a length need not
/// add up to those of the next start (they do where the first clip starts at 0).
pub const CUTS: [i64; 5] = [60, 83, 112, 164, 1439];

pub struct Case {
    pub lead: &'static str,
    pub next: &'static str,
    /// The transition at the cut, and what the sound after it is told.
    pub style: &'static str,
    pub before: i64,
    pub told: &'static str,
    pub cut: i64,
    pub project: Value,
}

impl std::fmt::Display for Case {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} | {} | {} {} | {} at {}", self.lead, self.next, self.style, self.before, self.told, self.cut)
    }
}

pub const LEADS: [&str; 17] = [
    "nothing",
    "sound clip",
    "sound clip, disabled",
    "sound clip, on another track",
    "sound clip, a frame short",
    "sound clip, 0.3 frame short",
    "linked pair",
    "camera sound",
    "camera sound, silenced",
    "camera sound, disabled",
    "camera sound, on another track",
    "camera sound, on a muted track",
    "camera sound, on a hidden track",
    "camera sound, a frame short",
    "camera sound, 0.3 frame short",
    "camera sound, with a fade out",
    "silent picture",
];
pub const NEXTS: [&str; 4] = ["linked pair", "camera sound", "silent picture", "sound clip"];

/// The clips of `lead` (media "lead"), ending at the cut.
pub fn lead(kind: &str, cut: i64, fps: f64) -> Vec<Value> {
    let (what, how) = kind.split_once(", ").unwrap_or((kind, ""));
    let short = match how {
        "a frame short" => 1.0,
        "0.3 frame short" => 0.3,
        _ => 0.0,
    };
    let mut out = clips("lead", what, (cut - LENGTH) as f64, LENGTH as f64 - short, fps);
    for c in &mut out {
        match how {
            "disabled" => c["enabled"] = json!(false),
            "silenced" => c["volume"] = json!(0),
            "on another track" => c["track"] = json!(c["track"].as_i64().unwrap() * 2),
            "with a fade out" => c["fadeOut"] = json!(10.0 / fps),
            _ => {}
        }
    }
    out
}

/// `media` as the clip or clips a person places: a picture is on V1, a sound clip on A1.
fn clips(media: &str, what: &str, start: f64, frames: f64, fps: f64) -> Vec<Value> {
    let clip = |kind: &str| {
        json!({"id": format!("{media}-{kind}"), "type": kind, "mediaId": media, "track": if kind == "audio" { -1 } else { 1 },
            "start": start / fps, "duration": frames / fps, "in": 100.0 / fps, "title": "", "volume": 100,
            "transition": "none"})
    };
    let (mut picture, mut sound) = (clip("video"), clip("audio"));
    match what {
        "nothing" => Vec::new(),
        "sound clip" => vec![sound],
        "camera sound" => vec![picture],
        "silent picture" => {
            picture["embeddedAudio"] = json!(false);
            vec![picture]
        }
        "linked pair" => {
            picture["embeddedAudio"] = json!(false);
            picture["linkGroup"] = json!(media);
            sound["linkGroup"] = json!(media);
            vec![picture, sound]
        }
        other => panic!("{other}"),
    }
}

/// Every case, in a project of `fps` with `media` (ids "lead" and "next").
pub fn cases(fps: f64, media: &Value) -> Vec<Case> {
    cases_at(&CUTS, fps, media)
}

/// The same, with the cut at each of `cuts` in turn.
pub fn cases_at(cuts: &[i64], fps: f64, media: &Value) -> Vec<Case> {
    let mut out = Vec::new();
    for lead_kind in LEADS {
        for next in NEXTS {
            for (style, before) in
                [("none", 0), ("dissolve", 0), ("dissolve", 6), ("fade", 0), ("fade", 6), ("fade", 12)]
            {
                for told in ["auto", "cut", "crossfade", "dip"] {
                    // (A sound can be told something where there is a transition to tell it of.)
                    if told != "auto" && (style == "none" || next == "silent picture") {
                        continue;
                    }
                    let cut = cuts[out.len() % cuts.len()];
                    let mut after = clips("next", next, cut as f64, LENGTH as f64, fps);
                    after[0]["transition"] = json!(style);
                    after[0]["transitionDuration"] = json!(12.0 / fps);
                    after[0]["transitionBefore"] = json!(before as f64 / fps);
                    after.last_mut().unwrap()["audioTransition"] = json!(told);
                    let mut project = json!({"name": "Layouts", "fps": fps, "width": 1920, "height": 1080,
                        "media": media, "clips": ([lead(lead_kind, cut, fps), after].concat())});
                    if lead_kind.ends_with("muted track") {
                        project["trackMix"] = json!({"1": {"gain": 100, "mute": true}});
                    }
                    if lead_kind.ends_with("hidden track") {
                        project["trackState"] = json!({"video:1": {"hidden": true}});
                    }
                    out.push(Case { lead: lead_kind, next, style, before, told, cut, project });
                }
            }
        }
    }
    out
}

/// Four times a frame: the level of each source ("lead", "next") and the place in it that sounds.
type Heard = BTreeMap<String, Vec<(f64, f64)>>;

/// What the mix of `project` plays of "lead" and "next" around `cut`.
pub fn heard(project: &Value, fps: f64, cut: i64) -> Heard {
    heard_of(&["lead", "next"], project, fps, cut - LENGTH, cut + LENGTH + 2)
}

/// What it plays from one frame to another, by the beginning of the media's name (the last of
/// `names` for any other).
pub fn heard_of(names: &[&str], project: &Value, fps: f64, from: i64, to: i64) -> Heard {
    const RATE: f64 = 48000.0;
    let options = ImportOptions { validate: false, ..Default::default() };
    let project = import_reference(project, options).unwrap_or_else(|e| panic!("{e}")).project;
    let plan = Plan::new(&project, &PlanOptions::default()).unwrap_or_else(|e| panic!("{e}"));
    let mut out: Heard = names.iter().map(|n| (n.to_string(), vec![(0.0, 0.0); (to - from) as usize * 4])).collect();
    for e in &plan.events {
        let media = e.media.name.to_lowercase();
        let name = names.iter().find(|n| media.starts_with(**n)).or(names.last()).unwrap();
        for (n, slot) in out.get_mut(*name).unwrap().iter_mut().enumerate() {
            // (Between the frames, so that no edge falls on one.)
            let at = (from as f64 + (n as f64 + 0.5) / 4.0) / fps - e.start.as_secs_f64();
            if (0.0..e.length.as_secs_f64()).contains(&at) {
                let level = e.gain_at((at * RATE).round() as i64, RATE);
                if level > 0.02 {
                    *slot = (slot.0 + level, slot.1 + e.source.as_secs_f64() + at);
                }
            }
        }
    }
    out
}

/// Whether one moment sounds the same.
pub fn alike(a: (f64, f64), b: (f64, f64), places: bool) -> bool {
    (a.0 - b.0).abs() < 0.06 && (!places || a.0.min(b.0) < 0.1 || (a.1 - b.1).abs() < 0.002)
}

/// The sources that do not sound the same in both. (A gap of less than half a frame before the cut
/// is closed by a format that counts in frames.) `places`: the place in the source counts too.
pub fn differ(a: &Heard, b: &Heard, places: bool) -> Vec<&'static str> {
    let cut = LENGTH as usize * 4;
    let same = |a: &[(f64, f64)], b: &[(f64, f64)]| {
        a.iter()
            .zip(b)
            .enumerate()
            .filter(|(n, _)| !(cut - 2..cut).contains(n))
            .all(|(_, (a, b))| alike(*a, *b, places))
    };
    ["lead", "next"].into_iter().filter(|n| !same(&a[*n], &b[*n])).collect()
}

/// How often each outcome came, by the clip before the cut and the one after it, for the notes.
#[derive(Default)]
pub struct Table(BTreeMap<(String, String), BTreeMap<String, usize>>);

impl Table {
    pub fn add(&mut self, case: &Case, outcome: &str) {
        *self.0.entry((case.lead.into(), case.next.into())).or_default().entry(outcome.into()).or_default() += 1;
    }

    /// How many cases came to each outcome, so that refusing or reporting more than needed shows.
    pub fn totals(&self) -> Vec<(&str, usize)> {
        let mut all = BTreeMap::<&str, usize>::new();
        for (outcome, count) in self.0.values().flatten() {
            *all.entry(outcome).or_default() += count;
        }
        all.into_iter().collect()
    }

    pub fn print(&self, writer: &str) {
        println!("{writer}");
        for ((lead, next), outcomes) in &self.0 {
            println!("| {lead} | {next} | {outcomes:?} |");
        }
    }
}
