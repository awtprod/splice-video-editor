//! What a hub and its members say to each other, and what a change did in plain words.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use splice_model::change::{Change, Does, Thing, Whole};
use splice_model::schema::{Clip, Project};
use splice_model::{LinkGroupId, Time, ValidProject};

/// Which form these words have. Members with another one are not let in.
pub const FORM: u32 = 1;

/// The longest name, note and sentence that is passed on, in characters.
const NAME: usize = 40;
const LINE: usize = 200;
/// The most clips that a place or a claim names, and the longest id in them.
const CLIPS: usize = 500;
const ID: usize = 200;

/// A member's number, for as long as the project is shared.
pub type Who = u32;

/// The member whose window shares the project.
pub const HOST: Who = 0;

/// Where somebody is and what they do.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Place {
    /// The media items of the nested sequences they have open, from the outside in.
    pub nests: Vec<String>,
    /// Their playhead.
    pub time: Time,
    /// The clips they have selected.
    pub clips: Vec<String>,
    /// What they are doing, if they say so.
    pub doing: String,
}

/// The ids that somebody else names, `most` of them. (One that is longer than any is of nothing.)
fn ids(mut all: Vec<String>, most: usize) -> Vec<String> {
    all.truncate(most);
    all.iter_mut().filter(|id| id.len() > ID).for_each(|id| *id = String::new());
    all
}

impl Place {
    fn tidied(mut self) -> Place {
        (self.nests, self.clips) = (ids(self.nests, 64), ids(self.clips, CLIPS));
        self.doing = line(&self.doing);
        self
    }
}

/// Somebody who works in the project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub id: Who,
    pub name: String,
    /// An AI agent, not a person.
    pub agent: bool,
    pub place: Place,
}

/// Something that was done to the project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Did {
    pub who: Who,
    /// Their name: they may have left since.
    pub name: String,
    pub agent: bool,
    /// What, in plain words.
    pub what: String,
}

/// Work that somebody has taken on: other agents leave it alone meanwhile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Claim {
    pub id: u32,
    pub who: Who,
    /// The sequence it is in, as in [`Place::nests`].
    #[serde(default)]
    pub nests: Vec<String>,
    /// These clips.
    #[serde(default)]
    pub clips: Vec<String>,
    /// Everything on the timeline from here to there.
    #[serde(default)]
    pub span: Option<(Time, Time)>,
    /// What they do there.
    pub what: String,
}

/// The first thing somebody says who wants to join.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    pub form: u32,
    /// Their Splice's version: what a project may be is not the same in every one.
    pub version: String,
    /// The invitation's secret, or the pass of who was in before ([`Welcome::pass`]).
    pub secret: String,
    pub name: String,
    pub agent: bool,
}

/// The project as it is, and who is in it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Welcome {
    pub you: Who,
    /// What the ids of things this member makes begin with: nobody else's do.
    pub ids: String,
    /// The changes until now.
    pub revision: u64,
    pub project: Whole,
    pub members: Vec<Member>,
    pub claims: Vec<Claim>,
    /// What was done last, the oldest first.
    pub did: Vec<Did>,
    /// The project's file: its media may be named from there.
    #[serde(default)]
    pub file: Option<String>,
    /// The latest of this member's own changes that are in the project, by their numbers. (They
    /// may not have heard that these count: the line was lost.)
    #[serde(default)]
    pub taken: Vec<u64>,
    /// What they come back with after the line was lost.
    #[serde(default)]
    pub pass: String,
}

/// What a member says to the hub.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Ask {
    /// Theirs number `n`. `said`: what it is, in their own words. `apart`: it is more than one step, so
    /// that what is in nobody's way is done though something else in it is ([`crate::seat::lay`]).
    Change {
        n: u64,
        change: Box<Change>,
        #[serde(default)]
        said: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        apart: bool,
    },
    Place(Place),
    /// They are called something else.
    Name(String),
    /// They have lost the thread and want the whole project again.
    Again,
    /// The project is to be saved.
    Save,
    /// Other agents are to leave this alone (the claim's number and its member are the hub's to say).
    Claim(Claim),
    /// They are done with a claim of theirs (`None`: with all of them).
    Release(Option<u32>),
    /// The host alone: how saving went.
    Saved(Result<(), String>),
    /// The host alone: somebody is to leave.
    Remove(Who),
    /// The host alone: where the project's file is now.
    File(Option<String>),
    /// The host alone: what the others say from now on waits, or waits no more. (While the project
    /// is about to be left, nobody is told that something counts which would then be lost.)
    Hold(bool),
    /// They leave.
    Bye,
}

/// What the hub says to its members.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tell {
    /// To who joins, and to who asks [`Ask::Again`].
    Welcome(Box<Welcome>),
    /// To everybody but who did it.
    Changed { revision: u64, change: Box<Change>, did: Did },
    /// To who did it: number `n` counts.
    Taken { n: u64, revision: u64, did: Did },
    /// To who did it: number `n` does not.
    Refused { n: u64, why: String },
    /// Who is here now.
    Members(Vec<Member>),
    /// Somebody is somewhere else.
    Place(Who, Place),
    /// What is claimed now.
    Claims(Vec<Claim>),
    /// To who asked for a claim.
    Claimed(Result<u32, String>),
    /// To the host: somebody wants the project saved.
    Save(Who),
    /// How saving went.
    Saved(Result<(), String>),
    /// Where the project's file is now.
    File(Option<String>),
    /// To the host: that was all until the others are not held up any more ([`Ask::Hold`]).
    Held,
    /// It is over, and why. (The last thing somebody hears.)
    Over(String),
    /// The host has sent them away. (So is this.)
    Removed,
}

/// `text` on one line and without what cannot be seen, or turns round what stands beside it.
pub fn line(text: &str) -> String {
    tidy(text, LINE)
}

/// A name as it is shown to the others.
pub fn name(text: &str) -> String {
    Some(tidy(text, NAME)).filter(|n| !n.is_empty()).unwrap_or_else(|| "Somebody".into())
}

fn tidy(text: &str, most: usize) -> String {
    let unseen = |c: char| matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    // (Not more of it than could be left: somebody else wrote it.)
    let text: String = text.chars().take(most * 8).filter(|c| !unseen(*c)).collect();
    let words = text.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty());
    let one = words.collect::<Vec<_>>().join(" ");
    if one.chars().count() > most { one.chars().take(most - 1).chain(['…']).collect() } else { one }
}

impl Ask {
    /// As it may be passed on: names and notes on one line, lists no longer than anybody needs.
    pub(crate) fn tidied(self) -> Ask {
        match self {
            Ask::Place(p) => Ask::Place(p.tidied()),
            Ask::Change { n, change, said, apart } => Ask::Change { n, change, said: line(&said), apart },
            Ask::Claim(mut c) => {
                (c.nests, c.clips) = (ids(c.nests, 64), ids(c.clips, CLIPS));
                c.what = line(&c.what);
                Ask::Claim(c)
            }
            other => other,
        }
    }
}

/// The sequence nested in the media items `nests` of `p`, from the outside in.
pub fn inside<'a>(p: &'a Project, nests: &[impl AsRef<str>]) -> Option<&'a Project> {
    nests.iter().try_fold(p, |p, id| {
        let item = p.media.iter().find(|m| m.id == *id.as_ref())?;
        item.nested_project.as_deref()
    })
}

/// The clips of `p` that show the sequence nested in its item `nest`: clips of it, of subclips of it, and
/// of multicam clips with it as an angle.
pub fn showing<'a>(p: &'a Project, nest: &str) -> Vec<&'a Clip> {
    let mut made_of: HashMap<&str, Vec<&str>> = HashMap::new();
    for m in &p.media {
        let angles = m.multicam.iter().flat_map(|mc| &mc.angles).map(|a| &a.media_id);
        m.parent_media_id.iter().chain(angles).for_each(|of| made_of.entry(of).or_default().push(&m.id));
    }
    let (mut items, mut next) = (HashSet::new(), vec![nest]);
    while let Some(id) = next.pop() {
        if items.insert(id) {
            next.extend(made_of.get(id).into_iter().flatten());
        }
    }
    p.clips.iter().map(|c| &**c).filter(|c| c.media_id.as_ref().is_some_and(|m| items.contains(&**m))).collect()
}

/// What a clip is called, and what it is linked with.
type Called = (String, Option<LinkGroupId>);

fn called(p: &Project, c: &Clip) -> Called {
    let title = c.title.clone().filter(|t| !t.trim().is_empty());
    let name = title.or_else(|| p.media_of(c).map(|m| m.name.clone())).unwrap_or_default();
    let name = tidy(&name, NAME);
    (if name.is_empty() { "a clip".into() } else { format!("“{name}”") }, c.link_group.clone())
}

/// What a field of a clip is to somebody who edits, as "changed … of".
fn of_a_clip(field: &str) -> &'static str {
    match field {
        "start" | "track" => "moved",
        "duration" | "in" => "trimmed",
        "speed" | "reverse" | "nativeTimeRemap" => "the speed of",
        "volume" | "pan" | "audioFx" | "audioTransition" | "separate" | "channelMap" | "audioStream"
        | "embeddedAudio" => "the sound of",
        "color" | "effects" | "finish" | "denoise" | "rawSettings" => "the colour and effects of",
        "transform" | "opacity" | "keyframes" | "camera" | "placed" | "cornerPin" | "follow" => {
            "the position and look of"
        }
        "title" | "titleStyle" => "the title",
        "transition" | "transitionDuration" | "transitionBefore" | "transitionStyle" | "fadeIn" | "fadeOut" => {
            "the transitions of"
        }
        "markers" => "the markers of",
        "enabled" => "whether it is shown, of",
        _ => "",
    }
}

/// What a field of the sequence is.
fn of_the_sequence(field: &str) -> &'static str {
    match field {
        "markers" => "the markers",
        "captions" => "the captions",
        "marks" => "In and Out",
        "trackCounts" | "trackState" | "trackMix" => "the tracks",
        "masterFx" => "the sound of the whole",
        "bins" => "the bins",
        "width" | "height" | "frameRate" | "startTimecode" | "dropFrame" => "the sequence's settings",
        "name" => "the name",
        _ => "other settings",
    }
}

/// `clips` in a few words: one of them, and how many more. A picture and its sound are one.
fn few(clips: &[Called]) -> String {
    let mut linked = BTreeSet::new();
    let names = clips.iter().filter(|(_, link)| link.as_ref().is_none_or(|l| linked.insert(l)));
    match names.map(|(name, _)| name).collect::<Vec<_>>().as_slice() {
        [] => String::new(),
        [one] => one.to_string(),
        [one, two] => format!("{one} and {two}"),
        [one, more @ ..] => format!("{one} and {} others", more.len()),
    }
}

/// What `change` did, in plain words, `was` being the project before it and `now` with it.
pub fn told(change: &Change, was: &ValidProject, now: &ValidProject) -> String {
    let (mut made, mut gone, mut items) = (Vec::new(), Vec::new(), [0usize; 3]);
    let mut changed: BTreeMap<&str, Vec<Called>> = BTreeMap::new();
    let mut fields: Vec<&str> = Vec::new();
    change.each(&mut |nests, thing, does| {
        let clip = |p: &Project, id: &str| {
            let p = inside(p, nests)?;
            Some(called(p, p.clips.find(id)?))
        };
        let called = |p: &Project, id: &str| clip(p, id).unwrap_or_else(|| ("a clip".into(), None));
        match (thing, does) {
            (Thing::Clip(id), Does::Made) => made.push(called(now, id)),
            (Thing::Clip(id), Does::Gone) => gone.push(called(was, id)),
            (Thing::Clip(id), Does::Changed(what)) => {
                let mut kinds: Vec<&str> = what.into_iter().map(of_a_clip).collect();
                // (What moves the end of a clip that begins later trims it.)
                if kinds.contains(&"trimmed") {
                    kinds.retain(|k| *k != "moved");
                }
                kinds.sort_unstable();
                kinds.dedup();
                for k in kinds {
                    changed.entry(k).or_default().push(called(now, id));
                }
            }
            (Thing::Media(_), Does::Made) => items[0] += 1,
            (Thing::Media(_), Does::Gone) => items[1] += 1,
            (Thing::Media(_), Does::Changed(_)) => items[2] += 1,
            (Thing::Field(name), _) => fields.push(of_the_sequence(name)),
        }
    });
    let mut said = Vec::new();
    let mut say = |verb: &str, names: &[Called]| {
        if !names.is_empty() {
            said.push(format!("{verb} {}", few(names)));
        }
    };
    say("added", &made);
    say("removed", &gone);
    for verb in ["moved", "trimmed"] {
        say(verb, &changed.remove(verb).unwrap_or_default());
    }
    for (what, names) in &changed {
        say(format!("changed {what}").trim_end(), names);
    }
    for (verb, n) in ["added", "removed", "changed"].into_iter().zip(items) {
        // (A title or a new clip brings an item of its own: the clip has been told.)
        if n > 0 && !(verb == "added" && n <= made.len() || verb == "removed" && n <= gone.len()) {
            said.push(format!("{verb} {n} media item{}", if n == 1 { "" } else { "s" }));
        }
    }
    fields.dedup();
    if !fields.is_empty() {
        said.push(format!("changed {}", fields.join(", ")));
    }
    if said.is_empty() {
        return "changed the order of things".into();
    }
    line(&said.join("; "))
}
