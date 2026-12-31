//! What others did since an agent last looked. An agent works from what it has read, which may be
//! old by the time it acts: a cut meant for a clip that has moved would hit another one.
//!
//! It is told in words with its next answer, whatever that is about. But only when it has read the
//! very thing again is a call taken to know of it. (Several calls may have been thought of at once,
//! from the same old picture.)

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;
use splice_model::change::{Change, Does, Thing};
use splice_model::schema::{Caption, Project};
use splice_model::{Time, ValidProject};
use splice_together::words::{Did, Place, inside, showing};

use super::hidden::{Hidden, Part, place, places, without};

/// The most things told apart, which is more than a film has that can be exported: of what is changed
/// beyond that, everything counts as changed.
const THINGS: usize = 50_000;
/// How many changes are told in words.
const TOLD: usize = 8;
/// The most looks that are remembered at once.
const LOOKS: usize = 64;
/// The most clips an agent is shown to work on.
const CLIPS: usize = 200;

/// The fields of a clip that say where it is.
const WHERE: [&str; 5] = ["start", "duration", "track", "in", "speed"];
/// Those of them that are different where it is only somewhere else.
const SLIDES: [&str; 2] = ["start", "track"];

/// The arguments that name a moment on the timeline.
const TIMES: [&str; 8] = ["at", "from", "to", "start", "end", "time", "times", "position"];

/// The tools about what the sequence has only one of, and those fields of it.
const SETTINGS: [(&str, &[&str]); 5] = [
    ("set_marks", &["marks"]),
    ("set_caption_style", &["captionStyle"]),
    ("set_sequence", &["width", "height", "frameRate", "startTimecode", "dropFrame"]),
    ("set_sound_effects", &["masterFx"]),
    ("set_track_count", &["trackCounts"]),
];
/// The tools about a track, not only something on it.
const OF_TRACKS: [&str; 3] = ["set_track", "set_automation", "set_sound_effects"];

/// What of a sequence a thing belongs to, as the tools that read it have it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum What {
    Clips,
    /// Captions and their style, and markers, also those of clips.
    Words,
    Media,
    /// The tracks and the sequence's settings.
    Own,
}

impl What {
    fn of_field(name: &str) -> What {
        if ["captions", "captionStyle", "markers"].contains(&name) { What::Words } else { What::Own }
    }

    /// What the tool `name` lists, and the arguments with which that is only some of it.
    fn listed_by(name: &str) -> Option<(What, &'static [&'static str])> {
        Some(match name {
            "list_clips" => (What::Clips, &["track", "from", "to"]),
            "list_markers_and_captions" => (What::Words, &["from", "to"]),
            "list_media" => (What::Media, &["search", "bin", "unused"]),
            "get_project" => (What::Own, &[]),
            _ => return None,
        })
    }

    /// How an agent reads it again, or `all` of it.
    fn how(self, all: bool) -> &'static str {
        match self {
            What::Clips if all => "list_clips (all of them, page after page)",
            What::Clips => "list_clips (of all tracks; from and to are enough where it is about a time)",
            What::Words => "list_markers_and_captions",
            What::Media => "list_media",
            What::Own => "get_project",
        }
    }
}

/// A thing of the sequence inside the media items `nests`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Item {
    nests: Vec<String>,
    what: What,
    id: String,
}

/// What a change does to one thing.
struct Touch<'a> {
    nests: &'a [&'a str],
    what: What,
    id: String,
    /// Where on the timeline it is not as it was.
    span: Option<Span>,
    /// It only comes earlier or later, as what follows a stretch that is taken out does.
    slides: bool,
    /// Which fields of a media item are different.
    fields: Vec<String>,
}

impl Touch<'_> {
    fn item(&self) -> Item {
        Item { nests: self.nests.iter().map(|n| n.to_string()).collect(), what: self.what, id: self.id.clone() }
    }
}

/// What was done to an [`Item`] and has not been read.
struct Touched {
    /// With which change first and with which last, and what is said of the last.
    since: u64,
    by: u64,
    said: Arc<str>,
    /// Where on the timeline it is not as it was, in seconds, as far as that has not been looked at.
    spans: Vec<Part>,
}

/// What an agent has read, or is reading.
#[derive(Clone)]
struct Look {
    /// The last change that it shows.
    upto: u64,
    nests: Vec<String>,
    /// The tool, and what it was asked for but for the page.
    of: (String, serde_json::Map<String, Value>),
    /// What it lists: all of it, or what is in a stretch of time.
    what: Option<What>,
    whole: bool,
    span: Option<Part>,
    /// What was in the answer.
    ids: BTreeSet<String>,
}

impl Look {
    /// Takes from `t`, what was done to `item`, where it has been looked at, and says whether nothing of
    /// it is news any more.
    fn shows(&self, item: &Item, t: &mut Touched) -> bool {
        if t.since > self.upto || item.nests != self.nests {
            return false;
        }
        let listed = self.what == Some(item.what);
        let seen = self.ids.contains(&item.id) || listed && self.whole;
        if t.by > self.upto {
            // (Something more was done to it since.)
            t.since = if seen { self.upto + 1 } else { t.since };
            return false;
        }
        if seen {
            return true;
        }
        let Some(part) = self.span.filter(|_| listed && !t.spans.is_empty()) else { return false };
        t.spans = without(&t.spans, part);
        t.spans.is_empty()
    }
}

#[derive(Default)]
pub(super) struct News {
    /// How many changes there were.
    all: u64,
    touched: BTreeMap<Item, Touched>,
    /// Where more was changed than is told apart, and with which change last.
    more: BTreeMap<(Vec<String>, What), u64>,
    /// The nested sequence that was open is gone: with which change, and what is said of that.
    left: Option<(u64, String)>,
    /// What has not been told in words yet: the last of it, and how many there are.
    tell: VecDeque<Arc<str>>,
    untold: usize,
    /// The look that is under way; and those that were answered, and when.
    look: Option<Look>,
    looked: VecDeque<(Instant, Look)>,
    /// A look at the first pages of a long list, and where the next one begins.
    page: Option<(Look, u64)>,
}

type Span = (Time, Time);

/// The ids of the things in two lists that are not the same in both.
fn unlike<'a, T: PartialEq>(a: Option<&'a Vec<T>>, b: Option<&'a Vec<T>>, id: fn(&T) -> Option<&str>) -> Vec<String> {
    let all = |v: Option<&'a Vec<T>>| -> BTreeMap<&str, &T> {
        v.into_iter().flatten().filter_map(|t| Some((id(t)?, t))).collect()
    };
    let (a, b) = (all(a), all(b));
    let ids: BTreeSet<&str> = a.keys().chain(b.keys()).copied().collect();
    ids.into_iter().filter(|i| a.get(i) != b.get(i)).map(str::to_string).collect()
}

/// A track as a tool names it (`V1`, `A2`), from the name of its switches or its fader.
fn track(key: &str) -> Option<String> {
    let n: i64 = key.rsplit(':').next()?.parse().ok()?;
    Some(format!("track {}{}", if n < 0 || key.starts_with("audio") { 'A' } else { 'V' }, n.abs()))
}

/// What of the sequence's own `field` is not the same in `a` and `b`, as [`About::names`] has it.
fn parts_of(field: &str, a: Option<&Project>, b: Option<&Project>) -> Vec<String> {
    let maps = |v: [Option<serde_json::Value>; 2]| {
        let [a, b] = v.map(|v| v.and_then(|v| v.as_object().cloned()).unwrap_or_default());
        let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
        keys.into_iter().filter(|k| a.get(*k) != b.get(*k)).filter_map(|k| track(k)).collect()
    };
    let both = [a, b];
    match field {
        "captions" => {
            unlike(a.and_then(|p| p.captions.as_ref()), b.and_then(|p| p.captions.as_ref()), |c| c.id.as_deref())
        }
        "markers" => {
            unlike(a.and_then(|p| p.markers.as_ref()), b.and_then(|p| p.markers.as_ref()), |m| m.id.as_deref())
        }
        "bins" => {
            let of = |p: Option<&Project>| -> BTreeSet<String> {
                p.into_iter().flat_map(|p| p.bins.clone()).flatten().collect()
            };
            of(a).symmetric_difference(&of(b)).cloned().collect()
        }
        "trackState" => maps(both.map(|p| serde_json::to_value(&p?.track_state).ok())),
        "trackMix" => maps(both.map(|p| serde_json::to_value(&p?.track_mix).ok())),
        _ => vec![field.into()],
    }
}

/// Whether caption `id` of `a` only comes at another time in `b`.
fn caption_slides(a: Option<&Project>, b: Option<&Project>, id: &str) -> bool {
    let of = |p: Option<&Project>| p?.captions.iter().flatten().find(|c| c.id.as_deref() == Some(id)).cloned();
    of(a).zip(of(b)).is_some_and(|(a, b)| Caption { start: b.start, ..a } == b)
}

/// Everything that `change` does, which leads from `was` to `now`.
fn touches(change: &Change, was: &ValidProject, now: &ValidProject, tell: &mut dyn FnMut(Touch)) {
    change.each(&mut |nests, thing, does| {
        let mut touch = |what, id: String, span, slides| {
            tell(Touch { nests, what, id, span, slides, fields: Vec::new() });
        };
        match (thing, does) {
            (Thing::Field(name), _) => {
                let parts = parts_of(name, inside(was, nests), inside(now, nests));
                parts.into_iter().for_each(|id| touch(What::of_field(name), id, None, false));
            }
            (Thing::Media(id), does) => {
                let fields = if let Does::Changed(fields) = does { fields } else { Vec::new() };
                let fields = fields.into_iter().map(str::to_string).collect();
                tell(Touch { nests, what: What::Media, id: id.into(), span: None, slides: false, fields });
            }
            (Thing::Clip(id), does) => {
                let of = |p| inside(p, nests).and_then(|p| p.clips.find(id));
                let markers = |p| of(p).and_then(|c| c.markers.as_ref());
                let (mut stays, mut slides) = (false, false);
                if let Does::Changed(fields) = &does {
                    if fields.contains(&"markers") {
                        let ids = unlike(markers(was), markers(now), |m| m.id.as_deref());
                        ids.into_iter().for_each(|id| touch(What::Words, id, None, false));
                    }
                    stays = !fields.iter().any(|f| WHERE.contains(f));
                    slides = !fields.is_empty() && fields.iter().all(|f| SLIDES.contains(f));
                }
                let span = if stays { None } else { both(span(was, nests, id), span(now, nests, id)) };
                touch(What::Clips, id.into(), span, slides);
            }
        }
    });
}

fn both(a: Option<Span>, b: Option<Span>) -> Option<Span> {
    match (a, b) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
        (a, b) => a.or(b),
    }
}

/// Where clip `id` of the sequence inside `nests` is.
fn span(p: &ValidProject, nests: &[&str], id: &str) -> Option<Span> {
    let c = inside(p, nests)?.clips.find(id)?;
    Some((c.start, c.end()))
}

/// What the arguments of a call are about: times on the timeline, and everything they name.
#[derive(Default)]
struct About {
    spans: Vec<Part>,
    names: BTreeSet<String>,
}

impl About {
    fn of(tool: &str, args: &Value) -> About {
        let mut about = About::default();
        about.read(args, "");
        if OF_TRACKS.contains(&tool) {
            let tracks: Vec<String> = about.names.iter().map(|n| format!("track {n}")).collect();
            about.names.extend(tracks);
        }
        let settings = SETTINGS.iter().filter(|(name, _)| *name == tool).flat_map(|(_, fields)| *fields);
        about.names.extend(settings.map(|f| f.to_string()));
        about
    }

    fn read(&mut self, v: &Value, key: &str) {
        match v {
            Value::String(s) => drop(self.names.insert(s.clone())),
            Value::Array(all) => {
                for v in all {
                    match v.as_f64().filter(|_| TIMES.contains(&key)) {
                        Some(t) => self.spans.push((t, t)),
                        None => self.read(v, key),
                    }
                }
            }
            Value::Object(fields) => {
                // (From one time to another is everything in between.)
                let times = fields.iter().filter(|(k, _)| TIMES.contains(&k.as_str())).filter_map(|(_, v)| v.as_f64());
                let ends = times.fold(None, |s: Option<Part>, t| Some(s.map_or((t, t), |(a, b)| (a.min(t), b.max(t)))));
                self.spans.extend(ends);
                fields.iter().for_each(|(k, v)| self.read(v, k));
            }
            _ => {}
        }
    }
}

/// Said where more was changed than is told apart.
const VERY_MANY: &str = "Very many things";

/// How an agent reads these again, or `all` of them.
fn how(these: impl IntoIterator<Item = What>, all: bool) -> String {
    let these: BTreeSet<What> = these.into_iter().collect();
    these.into_iter().map(|what| what.how(all)).collect::<Vec<_>>().join(", ")
}

/// Where that is, for who has the sequence inside `here` of `p` open: the one inside `there`.
fn way(p: &Project, here: &[String], there: &[String]) -> String {
    if here == there {
        return String::new();
    }
    let same = here.iter().zip(there).take_while(|(a, b)| a == b).count();
    let out = here[same..].iter().map(|_| "without nested".to_string());
    let steps: Vec<String> = out.chain(there[same..].iter().map(|n| format!("with nested “{n}”"))).collect();
    let name = sequence(p, there).map_or("the main sequence".into(), |n| format!("the nested sequence “{n}”"));
    format!(" in {name} (you get there by open_sequence {}; come back here after)", steps.join(", then "))
}

/// What the sequence inside `nests` is called, with those it is in; the main one has no name.
pub(super) fn sequence(p: &Project, nests: &[String]) -> Option<String> {
    let name = |n| Some(inside(p, &nests[..n])?.media.iter().find(|m| m.id == *nests[n])?.name.clone());
    let names: Vec<String> = (0..nests.len()).map(name).collect::<Option<_>>()?;
    (!names.is_empty()).then(|| names.join(" › "))
}

/// Who did what to these.
fn said_of<'a>(met: impl Iterator<Item = &'a Touched> + Clone) -> Option<String> {
    let last = met.clone().max_by_key(|t| t.by)?;
    let by: BTreeSet<u64> = met.map(|t| t.by).collect();
    let more = if by.len() > 1 { format!(", and {} more like it", by.len() - 1) } else { String::new() };
    Some(format!("{}{more}", last.said))
}

/// Which file item `id` of the sequence inside `nests` plays, and what these `fields` of it are.
fn facts(p: &Project, nests: &[String], id: &str, fields: &[String]) -> Option<String> {
    let m = inside(p, nests)?.media.iter().find(|m| m.id == *id).filter(|m| m.nested_project.is_none())?;
    let all = serde_json::to_value(&**m).ok()?;
    let of = ["src", "subclipIn", "subclipOut"].into_iter().chain(fields.iter().map(String::as_str));
    Some(of.map(|f| format!("{f}: {}", all[f])).collect::<Vec<_>>().join("\n"))
}

impl News {
    fn say(&mut self, what: String) -> Arc<str> {
        let what: Arc<str> = what.into();
        self.all += 1;
        self.untold += 1;
        self.tell.push_back(what.clone());
        if self.tell.len() > TOLD {
            self.tell.pop_front();
        }
        what
    }

    /// Notes what somebody did to the project, which was `was` before and is `now`.
    pub fn add(&mut self, change: &Change, did: &Did, was: &ValidProject, now: &ValidProject) {
        let said = self.say(format!("{}: {}", super::who(did), did.what));
        let by = self.all;
        // (What was on the next page may be on the last one now, or on none that will be given.)
        self.page = None;
        touches(change, was, now, &mut |t| {
            let (item, room) = (t.item(), self.touched.len() < THINGS);
            if !room && !self.touched.contains_key(&item) {
                self.more.insert((item.nests, item.what), by);
                return;
            }
            let new = || Touched { since: by, by, said: said.clone(), spans: Vec::new() };
            let it = self.touched.entry(item).or_insert_with(new);
            (it.by, it.said) = (by, said.clone());
            if let Some((a, b)) = t.span.map(|(a, b)| (a.as_secs_f64(), b.as_secs_f64())) {
                // (What it meets of the places before is one with it.)
                let (met, mut rest): (Vec<Part>, _) = it.spans.iter().partition(|(from, to)| *from <= b && a <= *to);
                rest.push(met.iter().fold((a, b), |s, m| (s.0.min(m.0), s.1.max(m.1))));
                it.spans = rest;
            }
        });
    }

    /// The nested sequence an agent had open, `name`, is gone: it is in the one around it now.
    pub fn left(&mut self, name: &str) {
        let what = format!("The nested sequence “{name}” that you had open is gone. The one around it is open now");
        self.say(what.clone());
        self.left = Some((self.all, what));
    }

    /// A call of `tool` with `args` begins that was sent at `came`, in the sequence inside `nests`:
    /// what a look had shown by then is no news to it, nor to any after it.
    pub fn call(&mut self, came: Instant, tool: &str, args: &Value, nests: &[String]) {
        while let Some((_, look)) = self.looked.pop_front_if(|(at, _)| came > *at) {
            self.touched.retain(|item, t| !look.shows(item, t));
            if let Some(what) = look.what {
                self.left.take_if(|(by, _)| *by <= look.upto);
                self.more.retain(|(n, w), by| *by > look.upto || !look.whole || (n, *w) != (&look.nests, what));
            }
        }
        let list = What::listed_by(tool);
        let all = list.is_some_and(|(_, some)| some.iter().all(|k| args[*k].is_null()));
        let ends = (args["from"].as_f64(), args["to"].as_f64());
        let span = (ends != (None, None) && args["track"].is_null())
            .then(|| (ends.0.unwrap_or(f64::MIN), ends.1.unwrap_or(f64::MAX)));
        let skip = args["skip"].as_u64().unwrap_or(0);
        let asked = args.as_object().into_iter().flatten().filter(|(k, v)| *k != "skip" && !v.is_null());
        let of = (tool.to_string(), asked.map(|(k, v)| (k.clone(), v.clone())).collect());
        // (With its last page all of a list has been seen, if nothing was done in between, also not here.)
        let goes_on = self.page.take().filter(|(l, next)| *next == skip && l.of == of && l.nests == nests);
        let begins = || Look {
            upto: self.all,
            nests: nests.to_vec(),
            of,
            what: list.map(|(what, _)| what),
            whole: all && skip == 0,
            span: span.filter(|_| skip == 0),
            ids: BTreeSet::new(),
        };
        self.look = goes_on.map(|(look, _)| look).or_else(|| (list.is_some() || tool == "get_clips").then(begins));
    }

    /// The look that is under way, if there is one, has been answered with `text`.
    pub fn looked(&mut self, text: &str) {
        fn ids(v: &Value, all: &mut BTreeSet<String>) {
            match v {
                Value::Array(a) => a.iter().for_each(|v| ids(v, all)),
                Value::Object(o) => {
                    all.extend(o.get("id").and_then(Value::as_str).map(str::to_string));
                    o.values().for_each(|v| ids(v, all));
                }
                _ => {}
            }
        }
        let Some(mut look) = self.look.take() else { return };
        let answer: Value = serde_json::from_str(text).unwrap_or_default();
        let next = answer.get("goOnWith").map(|v| v["skip"].as_u64());
        if let Some(Some(next)) = next {
            self.page = Some((look.clone(), next));
        }
        if answer.is_null() || next.is_some() {
            // (What is not listed here may come on the next page.)
            (look.whole, look.span) = (false, None);
        }
        ids(&answer, &mut look.ids);
        // (There is one of it, on every page.)
        look.ids.extend(answer.get("captionStyle").map(|_| "captionStyle".to_string()));
        if self.looked.len() >= LOOKS {
            self.looked.pop_front();
        }
        self.looked.push_back((Instant::now(), look));
    }

    /// What of it a call of `tool` with `args` is about, made in the sequence inside `nests`: who did
    /// what, and how to read it again. `changes`: it would change something, not only go somewhere.
    pub fn concerns(&self, tool: &str, args: &Value, nests: &[String], changes: bool) -> Option<(String, String)> {
        if let Some((_, what)) = &self.left {
            return Some((what.clone(), how([What::Clips], false)));
        }
        if !changes {
            return None;
        }
        let mut more = self.more.keys().filter(|(n, _)| n == nests).map(|(_, w)| *w).peekable();
        if more.peek().is_some() {
            return Some((VERY_MANY.into(), how(more, true)));
        }
        let about = About::of(tool, args);
        let meets = |(item, t): &(&Item, &Touched)| {
            item.nests == nests
                && (about.names.contains(&item.id)
                    || t.spans.iter().any(|(a, b)| about.spans.iter().any(|(from, to)| from <= b && a <= to)))
        };
        let met = self.touched.iter().filter(meets);
        Some((said_of(met.clone().map(|(_, t)| t))?, how(met.map(|(item, _)| item.what), false)))
    }

    /// How many changes there were until now.
    pub fn all(&self) -> u64 {
        self.all
    }

    /// Whether everything that others did has been read.
    pub fn is_read(&self) -> bool {
        self.touched.is_empty() && self.more.is_empty()
    }

    /// The same of what a call has done, whatever it named: `change` leads from the project `was` to
    /// `now`. (What only slides along with what comes before it is as the others have made it.) Only the
    /// first `upto` of the others' changes count. What is in a nested sequence is met too where that is not
    /// shown any more. The agent has the sequence inside `here` open.
    pub fn met_by(
        &self,
        change: &Change,
        was: &ValidProject,
        now: &ValidProject,
        here: &[String],
        upto: u64,
    ) -> Option<(String, String)> {
        let unread = |(_, t): &(&Item, &Touched)| t.since <= upto;
        let (mut met, mut more) = (BTreeMap::new(), BTreeSet::new());
        let mut media = Vec::new();
        touches(change, was, now, &mut |t| {
            let item = t.item();
            let hit = self.touched.get_key_value(&item).filter(unread);
            let many = self.more.get_key_value(&(item.nests.clone(), t.what)).map(|(place, _)| place);
            let slides = || caption_slides(inside(was, t.nests), inside(now, t.nests), &t.id);
            if (hit.is_some() || many.is_some()) && !t.slides && !(t.what == What::Words && slides()) {
                met.extend(hit);
                more.extend(many);
            }
            if t.what == What::Media && !t.fields.is_empty() {
                media.push((item, t.fields));
            }
        });
        // (A file's colour is changed wherever the file is. That is about the item it was meant for, if the
        // others were as that one was: whoever has read it knows of them.)
        if met.keys().any(|item| item.what == What::Media && !item.nests.is_empty()) {
            let mut all: BTreeMap<String, Vec<&Item>> = BTreeMap::new();
            for (item, fields) in &media {
                let facts = facts(was, &item.nests, &item.id, fields);
                facts.into_iter().for_each(|f| all.entry(f).or_default().push(item));
            }
            for alike in all.values() {
                let around =
                    |i: &&Item| alike.iter().any(|o| o.nests.len() < i.nests.len() && i.nests.starts_with(&o.nests));
                alike.iter().copied().filter(around).for_each(|i| _ = met.remove(i));
            }
        }
        let all = || self.touched.iter().filter(unread);
        let within = all().map(|(item, _)| &item.nests).chain(self.more.keys().map(|(nests, _)| nests));
        let nested: BTreeSet<&[String]> = within.flat_map(|n| (1..=n.len()).map(|to| &n[..to])).collect();
        for nests in nested {
            let Some(p) = inside(was, nests) else { continue };
            let hidden = Hidden::of(was, now, nests);
            if !hidden.gone && hidden.parts.is_empty() {
                continue;
            }
            let (places, mut deeper) = (places(p), HashMap::new());
            for (item, t) in all().filter(|(item, _)| item.nests.starts_with(nests)) {
                let hides = match item.nests.get(nests.len()) {
                    _ if hidden.gone || item.what == What::Media => hidden.gone,
                    Some(next) => *deeper
                        .entry(next)
                        .or_insert_with(|| hidden.has(&showing(p, next).into_iter().map(place).collect::<Vec<_>>())),
                    None => match places.get(&(item.what, &item.id)) {
                        Some(at) => hidden.has(&[*at]),
                        None => hidden.has(&t.spans),
                    },
                };
                met.extend(hides.then_some((item, t)));
            }
            more.extend(self.more.keys().filter(|(n, _)| n.starts_with(nests)));
        }
        let mut read: BTreeMap<&[String], Vec<What>> = BTreeMap::new();
        let many = !more.is_empty();
        if many {
            more.into_iter().for_each(|(nests, what)| read.entry(nests).or_default().push(*what));
        } else {
            met.keys().for_each(|item| read.entry(&item.nests).or_default().push(item.what));
        }
        let said = if many { VERY_MANY.into() } else { said_of(met.values().copied())? };
        let read = read.into_iter().map(|(there, what)| how(what, many) + &way(was, here, there));
        Some((said, read.collect::<Vec<_>>().join(", and ")))
    }

    /// What has not been told in words yet.
    pub fn tell(&mut self) -> Option<String> {
        let n = std::mem::take(&mut self.untold);
        let new = std::mem::take(&mut self.tell);
        if n == 0 {
            return None;
        }
        let mut out = String::from("Since your last call others have changed the project:");
        if n > new.len() {
            out.push_str(&format!("\n- ({} changes more)", n - new.len()));
        }
        new.iter().for_each(|what| out.push_str(&format!("\n- {what}")));
        Some(out)
    }
}

/// Where an agent works, from what it changed last: the others see it there.
pub(super) fn place_of(change: &Change, now: &ValidProject) -> Option<Place> {
    let mut at: Option<Place> = None;
    change.each(&mut |nests, thing, _| {
        let Thing::Clip(id) = thing else { return };
        let Some((start, _)) = span(now, nests, id) else { return };
        let here = nests.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let at = at.get_or_insert_with(|| Place { nests: here.clone(), time: start, ..Default::default() });
        if at.nests == here && at.clips.len() < CLIPS {
            at.time = at.time.min(start);
            at.clips.push(id.to_string());
        }
    });
    at
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use splice_model::edit::ops::Ctx;
    use splice_model::edit::subclips::{Subclip, add_subclip};
    use splice_together::words::HOST;

    use super::*;

    fn note(n: usize) -> Did {
        Did { who: HOST, name: "Ann".into(), agent: false, what: format!("work {n}") }
    }

    fn project(captions: &[(&str, &str)], gain: f64) -> ValidProject {
        let all: Vec<_> =
            captions.iter().map(|(id, t)| json!({ "id": id, "text": t, "start": 0, "duration": 1 })).collect();
        let v = json!({ "name": "Film", "width": 1920, "height": 1080, "fps": 25, "media": [], "clips": [],
            "captions": all, "trackMix": { "-1": { "gain": gain } } });
        let read = splice_model::migrate::import_reference(&v, Default::default());
        read.and_then(|i| i.valid()).expect("valid")
    }

    const TICK: Duration = Duration::from_millis(2);

    /// A look of `tool` with `args` that is answered with `says`, before the next call is sent.
    fn look(news: &mut News, tool: &str, args: Value, nests: &[String], says: Value) {
        news.call(Instant::now(), tool, &args, nests);
        news.looked(&says.to_string());
        std::thread::sleep(TICK);
        news.call(Instant::now(), "rename", &json!({}), nests);
    }

    #[test]
    fn it_is_news_until_a_look_that_showed_it_was_answered_before_the_call_was_sent() {
        let (a, b) = (project(&[("c1", "One"), ("c2", "Two")], 1.0), project(&[("c1", "Uno"), ("c2", "Two")], 0.5));
        let mut news = News::default();
        let add = |news: &mut News, n| news.add(&Change::between(&a, &b), &note(n), &a, &b);
        let about = |news: &News, id: &str| news.concerns("change_caption", &json!({ "caption": id }), &[], true);
        let (early, list) = (Instant::now(), "list_markers_and_captions");
        add(&mut news, 1);
        assert!(about(&news, "c1").is_some_and(|(what, how)| what.contains("Ann: work 1") && how == list));
        assert!(about(&news, "c2").is_none());
        let track = |news: &News, t: &str| news.concerns("set_track", &json!({ "track": t }), &[], true).is_some();
        assert!(track(&news, "A1") && !track(&news, "V1") && !track(&news, "A2"));
        // (That is about the track, not about what is put on it.)
        assert!(news.concerns("add_clip", &json!({ "track": "A1" }), &[], true).is_none());

        // Told in words once, which is no look; and something comes while the look is under way.
        assert!(news.tell().is_some_and(|t| t.contains("work 1")) && news.tell().is_none());
        news.call(Instant::now(), list, &json!({}), &[]);
        add(&mut news, 2);
        assert!(about(&news, "c1").is_some());
        news.looked("{}");
        std::thread::sleep(TICK);
        // Sent before the answer to that look, a call cannot know what it showed.
        news.call(early, "rename", &json!({}), &[]);
        assert!(about(&news, "c1").is_some_and(|(what, _)| what.ends_with("work 2")) && news.touched.len() == 2);
        news.call(Instant::now(), "rename", &json!({}), &[]);
        assert!(about(&news, "c1").is_some_and(|(what, _)| what.ends_with("work 2")));
        assert_eq!(news.touched.values().map(|t| (t.since, t.by)).collect::<Vec<_>>(), [(2, 2), (1, 2)]);
        assert!(news.tell().is_some_and(|t| t.contains("work 2") && !t.contains("work 1")));
        look(&mut news, list, json!({}), &[], json!({}));
        assert!(about(&news, "c1").is_none() && track(&news, "A1"));
        look(&mut news, "get_project", json!({}), &[], json!({}));
        assert!(news.touched.is_empty() && news.tell().is_none());
    }

    /// Two clips and what is said of each, in the sequence and in one nested in it.
    fn clips(names: [&str; 2], text: &str) -> ValidProject {
        let clip = |id: &str, media: &str, start: f64, name: &str| {
            json!({ "id": id, "mediaId": media, "type": "video", "track": 1, "start": start, "duration": 5, "in": 0,
                "name": name })
        };
        let film = json!({ "id": "m", "name": "A", "src": "/a.mov", "type": "video", "duration": 60 });
        let seq = |clips: Value| {
            json!({ "name": "Film", "width": 1920, "height": 1080, "fps": 25, "clips": clips, "media": [film],
                "captions": [{ "id": "t", "text": text, "start": 0, "duration": 1 }] })
        };
        let inner = seq(json!([clip("a", "m", 0.0, names[0]), clip("b", "m", 10.0, names[1])]));
        let mut v = seq(json!([clip("a", "m", 0.0, names[0]), clip("b", "m", 10.0, names[1])]));
        v["media"] = json!([film, { "id": "n", "name": "Inside", "type": "video", "duration": 15, "src": "",
            "nestedProject": inner }]);
        v["clips"].as_array_mut().unwrap().push(json!({ "id": "n1", "mediaId": "n", "type": "video", "track": 2,
            "start": 0, "duration": 15, "in": 0 }));
        let read = splice_model::migrate::import_reference(&v, Default::default());
        read.and_then(|i| i.valid()).expect("valid")
    }

    /// Whatever else an agent looks at, and however little of the right thing, it does not count.
    #[test]
    fn a_look_is_only_at_what_it_shows() {
        let (a, b) = (clips(["One", "Two"], "Hi"), clips(["Uno", "Due"], "Ho"));
        let mut news = News::default();
        news.add(&Change::between(&a, &b), &note(1), &a, &b);
        let nest = vec!["n".to_string()];
        let still = |news: &News, nests: &[String]| -> String {
            let about = |what: &str, id| news.concerns("set", &json!({ what: id }), nests, true).is_some();
            ["a", "b", "t"].into_iter().filter(|id| about("clip", *id)).collect()
        };
        assert_eq!((still(&news, &[]), still(&news, &nest)), ("abt".into(), "abt".into()));

        look(&mut news, "wait_for_exports", json!({}), &[], json!({ "id": "a" }));
        look(&mut news, "get_project", json!({}), &[], json!({ "media": [] }));
        look(&mut news, "list_media", json!({}), &[], json!([{ "id": "m" }]));
        assert_eq!(still(&news, &[]), "abt");
        look(&mut news, "get_clips", json!({ "clips": ["b"] }), &[], json!([{ "id": "b", "name": "Due" }]));
        assert_eq!((still(&news, &[]), still(&news, &nest)), ("at".into(), "abt".into()));
        // Only some of them, with more to come; then the rest.
        let page = json!({ "clips": [{ "id": "b" }], "goOnWith": { "skip": 1 } });
        look(&mut news, "list_clips", json!({}), &nest, page);
        assert_eq!(still(&news, &nest), "at");
        look(&mut news, "list_clips", json!({ "track": "V2" }), &nest, json!({ "clips": [{ "id": "n1" }] }));
        assert_eq!(still(&news, &nest), "at");
        look(&mut news, "list_clips", json!({ "skip": 1 }), &nest, json!({ "clips": [{ "id": "a" }] }));
        assert_eq!((still(&news, &[]), still(&news, &nest)), ("at".into(), "t".into()));
        look(&mut news, "list_clips", json!({}), &[], json!({ "clips": [] }));
        assert_eq!((still(&news, &[]), still(&news, &nest)), ("t".into(), "t".into()));
        // (Captions have no place in what is noted, so that a stretch alone does not do.)
        look(&mut news, "list_markers_and_captions", json!({ "from": 40 }), &[], json!({ "captions": [] }));
        assert_eq!(still(&news, &[]), "t");
        look(&mut news, "list_markers_and_captions", json!({ "to": 4 }), &[], json!({ "captions": [{ "id": "t" }] }));
        assert_eq!((still(&news, &[]), still(&news, &nest)), (String::new(), "t".into()));
    }

    /// What a call has done counts by what it did, wherever that is: not by what only comes earlier or
    /// later with it.
    #[test]
    fn what_a_call_has_done_meets_what_it_changed_and_not_what_slides_along() {
        let (a, b) = (clips(["One", "Two"], "Hi"), clips(["One", "Due"], "Ho"));
        let mut news = News::default();
        news.add(&Change::between(&a, &b), &note(1), &a, &b);
        let read = news.is_read();
        let met = |news: &News, nested: bool, f: &dyn Fn(&mut Project)| {
            let mut p = b.to_project();
            match nested {
                false => f(&mut p),
                true => {
                    let mut media = (*p.media[1]).clone();
                    f(media.nested_project.as_mut().unwrap());
                    p.media[1] = Arc::new(media);
                }
            }
            let now = ValidProject::check(p).expect("valid");
            let here = if nested { vec!["n".to_string()] } else { Vec::new() };
            news.met_by(&Change::between(&b, &now), &b, &now, &here, 1)
        };
        let second = Time::from_secs_f64(1.0).unwrap();
        let slides = |p: &mut Project| {
            p.clips.for_each_mut(|c| c.to_mut().start += second);
            p.captions.as_mut().unwrap()[0].start += second;
        };
        let trims = |id: &'static str| {
            move |p: &mut Project| {
                p.clips.for_each_mut(|c| {
                    if c.id == *id {
                        c.to_mut().duration -= second
                    }
                })
            }
        };
        let gone = |p: &mut Project| p.clips.retain(|c| c.id != *"b");
        let words = |p: &mut Project| p.captions.as_mut().unwrap()[0].duration += second;
        assert!(!read);
        for nested in [false, true] {
            assert!(met(&news, nested, &slides).is_none() && met(&news, nested, &trims("a")).is_none());
            let (what, how) = met(&news, nested, &trims("b")).expect("met");
            assert!(what == "Ann: work 1" && how.starts_with("list_clips"), "{what} {how}");
            assert!(met(&news, nested, &gone).is_some());
            assert!(met(&news, nested, &words).is_some_and(|(_, how)| how == "list_markers_and_captions"));
        }
        // Read in the one, it is still not in the other; and where very much was done, all of it counts.
        look(&mut news, "list_clips", json!({}), &[], json!({ "clips": [] }));
        assert!(met(&news, false, &gone).is_none() && met(&news, true, &gone).is_some());
        news.more.insert((Vec::new(), What::Clips), 1);
        assert!(met(&news, false, &trims("a")).is_some_and(|(what, _)| what == VERY_MANY));
        assert!(met(&news, false, &slides).is_none());
        // Bins are told apart by their names.
        let bins = |names: &[&str]| {
            let mut p = b.to_project();
            p.bins = Some(names.iter().map(|n| n.to_string()).collect());
            ValidProject::check(p).expect("valid")
        };
        let (none, one, two, other) = (bins(&["A"]), bins(&["A", "B"]), bins(&["A"]), bins(&["A", "B", "C"]));
        let mut news = News::default();
        news.add(&Change::between(&none, &one), &note(1), &none, &one);
        let met = |now: &ValidProject, upto| news.met_by(&Change::between(&one, now), &one, now, &[], upto).is_some();
        assert!(met(&two, 1) && !met(&two, 0) && !met(&other, 1));
    }

    /// `p` with `f` done to the sequence nested in its item `n`.
    fn inside_of(p: &ValidProject, f: impl FnOnce(&mut Project)) -> ValidProject {
        let mut p = p.to_project();
        let item = p.media.iter_mut().find(|m| m.id == *"n").expect("a nest");
        f(Arc::make_mut(item).nested_project.as_mut().unwrap());
        ValidProject::check(p).expect("valid")
    }

    fn with(p: &ValidProject, f: impl FnOnce(&mut Project)) -> ValidProject {
        let mut p = p.to_project();
        f(&mut p);
        ValidProject::check(p).expect("valid")
    }

    fn time(s: f64) -> Time {
        Time::from_secs_f64(s).unwrap()
    }

    /// Clip `id`, with `f` done to it.
    fn one(p: &mut Project, id: &str, mut f: impl FnMut(&mut splice_model::schema::Clip)) {
        p.clips.for_each_mut(|c| {
            if c.id == *id {
                f(c.to_mut());
            }
        });
    }

    /// What was done inside a nested sequence counts for the one around it where it is not shown there any
    /// more: not for all that is done to a clip that shows it.
    #[test]
    fn what_is_nested_is_met_where_it_is_not_shown_any_more() {
        let a = clips(["One", "Two"], "Hi");
        // (Clip `b` is there from 10 to 15, the words from 0 to 1.)
        let b = inside_of(&a, |p| {
            one(p, "b", |c| c.title = Some("Due".into()));
            p.captions.as_mut().unwrap()[0].text = "Ho".into();
        });
        let mut news = News::default();
        news.add(&Change::between(&a, &b), &note(1), &a, &b);
        let met = |news: &News, f: &dyn Fn(&mut Project)| {
            let now = with(&b, f);
            news.met_by(&Change::between(&b, &now), &b, &now, &[], 1)
        };
        let gone = |p: &mut Project| p.clips.retain(|c| c.id != *"n1");
        let there =
            " in the nested sequence “Inside” (you get there by open_sequence with nested “n”; come back here after)";
        let how = |f: &dyn Fn(&mut Project)| {
            met(&news, f).map(|(what, how)| {
                assert!(what == "Ann: work 1" && how.ends_with(there), "{what} {how}");
                (how.contains("list_clips"), how.contains("list_markers_and_captions"))
            })
        };
        assert_eq!(how(&gone), Some((true, true)));
        assert_eq!(how(&|p| one(p, "n1", |c| c.enabled = Some(false))), Some((true, true)));
        let without_item = |p: &mut Project| {
            gone(p);
            p.media.retain(|m| m.id != *"n");
        };
        assert_eq!(how(&without_item), Some((true, true)));
        // Its end and its beginning.
        assert_eq!(how(&|p| one(p, "n1", |c| c.duration = time(12.0))), Some((true, false)));
        let begins = |at: f64| {
            move |p: &mut Project| {
                one(p, "n1", |c| {
                    (c.start, c.source_in, c.duration) = (time(at), time(at), time(15.0 - at));
                })
            }
        };
        assert_eq!((how(&begins(5.0)), how(&begins(11.0))), (Some((false, true)), Some((true, true))));
        assert_eq!(how(&|p| one(p, "n1", |c| (c.duration, c.speed) = (time(5.0), Some(2.0)))), Some((true, false)));
        // All of it is still shown, or all that was changed.
        assert_eq!(how(&|p| one(p, "n1", |c| c.start = time(40.0))), None);
        assert_eq!(how(&|p| one(p, "n1", |c| (c.duration, c.speed) = (time(12.0), Some(1.25)))), None);
        assert_eq!(how(&|p| one(p, "n1", |c| c.reverse = Some(true))), None);
        assert_eq!(how(&|p| one(p, "n1", |c| c.opacity = Some(40.0))), None);
        let parts = |first: f64, then: f64| {
            move |p: &mut Project| {
                let whole = p.clips.find("n1").expect("there").clone();
                one(p, "n1", |c| c.duration = time(first));
                let mut rest = (*whole).clone();
                rest.id = "n2".into();
                (rest.start, rest.source_in, rest.duration) = (time(20.0), time(then), time(15.0 - then));
                p.clips.push(rest.into());
            }
        };
        assert_eq!((how(&parts(7.0, 7.0)), how(&parts(12.0, 12.0)), how(&parts(6.0, 10.0))), (None, None, None));
        assert_eq!(how(&parts(9.0, 11.0)), Some((true, false)));
        // It is as long as somebody hears it, but nobody sees it any more.
        let c = with(&b, |p| {
            let mut sound = (**p.clips.find("n1").unwrap()).clone();
            (sound.id, sound.kind, sound.track) =
                ("n3".into(), splice_model::schema::ClipKind::Audio, serde_json::from_value(json!(-1)).unwrap());
            p.clips.push(sound.into());
        });
        let now = with(&c, gone);
        assert!(news.met_by(&Change::between(&c, &now), &c, &now, &[], 1).is_some());
        // Only what had been done by then; and nothing that has been read there.
        let now = with(&b, gone);
        assert!(news.met_by(&Change::between(&b, &now), &b, &now, &[], 0).is_none());
        let nest = ["n".to_string()];
        look(&mut news, "list_clips", json!({}), &[], json!({ "clips": [] }));
        assert!(met(&news, &gone).is_some_and(|(_, how)| how.contains("list_clips")));
        look(&mut news, "list_clips", json!({}), &nest, json!({ "clips": [] }));
        assert!(met(&news, &gone).is_some_and(|(_, how)| !how.contains("list_clips")));
        // (What there is one of is hidden with all of it.)
        look(&mut news, "list_markers_and_captions", json!({}), &nest, json!({ "captions": [] }));
        assert!(news.is_read() && met(&news, &gone).is_none());
        let louder = inside_of(&b, |p| p.width = 1280);
        news.add(&Change::between(&b, &louder), &note(2), &b, &louder);
        let own = |f: &dyn Fn(&mut Project)| {
            let now = with(&louder, f);
            news.met_by(&Change::between(&louder, &now), &louder, &now, &[], 2).map(|(_, how)| how)
        };
        assert!(own(&gone).is_some_and(|how| how == format!("get_project{there}")));
        assert!(own(&|p| one(p, "n1", |c| c.duration = time(1.0))).is_none());
        // A marker is at one moment; and what a file is called there says nothing of what is shown.
        let marked = inside_of(&b, |p| {
            p.markers = serde_json::from_value(json!([{ "id": "k", "time": "12", "name": "Here" }])).unwrap();
            Arc::make_mut(&mut p.media[0]).name = "Reel 1".into();
        });
        let mut news = News::default();
        news.add(&Change::between(&b, &marked), &note(1), &b, &marked);
        let ends = |at: f64| {
            let now = with(&marked, |p| one(p, "n1", |c| c.duration = time(at)));
            news.met_by(&Change::between(&marked, &now), &marked, &now, &[], 1).map(|(_, how)| how)
        };
        assert_eq!((ends(13.0), ends(11.0)), (None, Some(format!("list_markers_and_captions{there}"))));
        let now = with(&marked, without_item);
        let (_, how) = news.met_by(&Change::between(&marked, &now), &marked, &now, &[], 1).expect("met");
        assert_eq!(how, format!("list_markers_and_captions, list_media{there}"));
        let now = with(&marked, gone);
        let (_, how) = news.met_by(&Change::between(&marked, &now), &marked, &now, &[], 1).expect("met");
        assert_eq!(how, format!("list_markers_and_captions{there}"));
    }

    /// The same further inside, by way of a subclip, and seen from another nested sequence.
    #[test]
    fn what_is_nested_further_inside_is_met_too() {
        let inner = clips(["One", "Two"], "Hi");
        let around = |inner: &ValidProject| {
            let outer = with(inner, |p| {
                let mut item = (*p.media[1]).clone();
                (item.id, item.name) = ("o".into(), "Outer".into());
                item.nested_project = Some(Box::new(inner.to_project()));
                p.media[1] = Arc::new(item);
                p.clips.retain(|c| c.id == *"n1");
                one(p, "n1", |c| c.media_id = Some("o".into()));
            });
            let range = (time(0.0), time(15.0));
            let part = Subclip { of: "o".into(), range, name: None, bin: None, restricted: true };
            let ctx = Ctx { time: Time::ZERO, selected: None, linking: true, block: None };
            let made = add_subclip(&outer, "s".into(), &part, ctx).expect("a subclip");
            with(&made.expect("a change"), |p| one(p, "n1", |c| c.media_id = Some("s".into())))
        };
        let (a, b) = (around(&inner), around(&inside_of(&inner, |p| one(p, "b", |c| c.title = Some("Due".into())))));
        let mut news = News::default();
        news.add(&Change::between(&a, &b), &note(1), &a, &b);
        let met = |here: &[String], f: &dyn Fn(&mut Project)| {
            let now = with(&b, f);
            news.met_by(&Change::between(&b, &now), &b, &now, here, 1).map(|(_, how)| how)
        };
        let gone = |p: &mut Project| p.clips.retain(|_| false);
        let how = met(&[], &gone).expect("met");
        assert!(how.contains("“Outer › Inside”") && how.contains("with nested “o”, then with nested “n”;"), "{how}");
        let how = met(&["x".into(), "y".into()], &gone).expect("met");
        assert!(how.contains("open_sequence without nested, then without nested, then with nested “o”, then"), "{how}");
        // (It is from 10 to 15 there, but the clip that shows it is from the beginning on.)
        assert!(met(&[], &|p| one(p, "n1", |c| c.duration = time(5.0))).is_some());
        let within = |f: &dyn Fn(&mut Project)| {
            met(&["o".into()], &|p: &mut Project| {
                let item = p.media.iter_mut().find(|m| m.id == *"o").unwrap();
                f(Arc::make_mut(item).nested_project.as_mut().unwrap());
            })
        };
        assert!(
            within(&|p| one(p, "n1", |c| c.duration = time(12.0)))
                .is_some_and(|how| how.contains("by open_sequence with nested “n”;"))
        );
        assert!(
            within(&|p| one(p, "n1", |c| c.duration = time(10.0))).is_some()
                && within(&|p| one(p, "a", |c| c.duration = time(3.0))).is_none()
        );
    }

    /// Where a subclip of it is in the film, what counts is what that shows, which counts from its own beginning.
    #[test]
    fn what_is_nested_is_shown_from_where_a_subclip_begins() {
        let shot = |inner: &ValidProject| {
            let part =
                Subclip { of: "n".into(), range: (time(8.0), time(15.0)), name: None, bin: None, restricted: true };
            let ctx = Ctx { time: Time::ZERO, selected: None, linking: true, block: None };
            let made = add_subclip(inner, "s".into(), &part, ctx).expect("a subclip").expect("a change");
            with(&made, |p| one(p, "n1", |c| (c.media_id, c.duration) = (Some("s".into()), time(7.0))))
        };
        // (One title is there from the beginning on, the other from 10 to 15.)
        let a = clips(["One", "Two"], "Hi");
        for (which, is) in [("a", false), ("b", true)] {
            let b = shot(&inside_of(&a, |p| one(p, which, |c| c.title = Some("Due".into()))));
            let mut news = News::default();
            news.add(&Change::between(&shot(&a), &b), &note(1), &shot(&a), &b);
            let met = |f: &dyn Fn(&mut Project)| {
                let now = with(&b, f);
                news.met_by(&Change::between(&b, &now), &b, &now, &[], 1).is_some()
            };
            assert_eq!(met(&|p| p.clips.retain(|c| c.id != *"n1")), is, "{which}");
            assert_eq!(met(&|p| one(p, "n1", |c| c.duration = time(6.0))), is, "{which}");
            let begins = |at: f64| {
                move |c: &mut splice_model::schema::Clip| (c.source_in, c.duration) = (time(at), time(7.0 - at))
            };
            assert!(!met(&|p| one(p, "n1", begins(1.0))) && met(&|p| one(p, "n1", begins(3.0))) == is, "{which}");
        }
    }

    /// Where it is one camera of a multicam clip, what counts is what the clip shows and has heard of that.
    #[test]
    fn what_is_nested_is_shown_by_a_multicam_clip_too() {
        let shot = |inner: &ValidProject| {
            with(inner, |p| {
                let mut item = (*p.media[1]).clone();
                (item.id, item.name, item.nested_project, item.nested_sequence) =
                    ("cams".into(), "Cameras".into(), None, None);
                item.multicam = serde_json::from_value(json!({ "angles": [
                    { "mediaId": "m", "name": "A" }, { "mediaId": "n", "name": "B", "offset": "4", "in": "1" }] }))
                .unwrap();
                p.media.push(Arc::new(item));
                one(p, "n1", |c| (c.media_id, c.multicam_angle) = (Some("cams".into()), Some(1)));
            })
        };
        let a = clips(["One", "Two"], "Hi");
        let b = shot(&inside_of(&a, |p| one(p, "b", |c| c.title = Some("Due".into()))));
        let a = shot(&a);
        let mut news = News::default();
        news.add(&Change::between(&a, &b), &note(1), &a, &b);
        let met = |b: &ValidProject, f: &dyn Fn(&mut Project)| {
            let now = with(b, f);
            news.met_by(&Change::between(b, &now), b, &now, &[], 1).is_some()
        };
        let gone = |p: &mut Project| p.clips.retain(|c| c.id != *"n1");
        assert!(met(&b, &gone));
        // (It begins 3 s into the clip, so that the title in it is there from 13 s on.)
        let from =
            |at: f64| move |c: &mut splice_model::schema::Clip| (c.source_in, c.duration) = (time(at), time(15.0 - at));
        assert!(met(&b, &|p| one(p, "n1", |c| c.duration = time(14.0))) && !met(&b, &|p| one(p, "n1", from(12.0))));
        assert!(met(&b, &|p| one(p, "n1", from(14.0))));
        // (Nor is there more of it than that camera has.)
        let short = with(&b, |p| {
            let item = p.media.iter_mut().find(|m| m.id == *"cams").unwrap();
            Arc::make_mut(item).multicam.as_mut().unwrap().angles[1].duration = Some(time(9.0));
        });
        assert!(!met(&short, &gone));
        // The other camera instead; and what is only one of its cameras is not in the film.
        let other = |p: &mut Project| one(p, "n1", |c| c.multicam_angle = Some(0));
        let away = with(&b, other);
        assert!(met(&b, &other) && !met(&away, &gone));
        // But it can still be heard: with the clip, or by one of its own.
        let hears = |p: &mut Project| one(p, "n1", |c| c.multicam_audio_angle = Some(1));
        let heard = with(&away, hears);
        assert!(met(&heard, &gone) && met(&heard, &|p| one(p, "n1", |c| c.multicam_audio_angle = None)));
        assert!(met(&heard, &|p| one(p, "n1", |c| c.embedded_audio = Some(false))));
        let sound = with(&heard, |p| {
            one(p, "n1", |c| {
                (c.kind, c.track) = (splice_model::schema::ClipKind::Audio, serde_json::from_value(json!(-1)).unwrap());
            });
        });
        assert!(met(&sound, &gone));
        // (Which camera would be seen is nothing to a clip of sound.)
        let other = with(&sound, |p| one(p, "n1", |c| (c.multicam_angle, c.multicam_audio_angle) = (Some(1), None)));
        assert!(!met(&other, &gone));
    }

    /// What is changed of a file wherever it is, is about the item it is asked for: the others are as that
    /// one is, for who has read it. What somebody did to one of them alone is not.
    #[test]
    fn an_item_is_read_where_the_file_is_asked_about() {
        let named = |p: &ValidProject, here: Option<&str>, there: Option<&str>| {
            let put = |p: &mut Project, name: &str| Arc::make_mut(&mut p.media[0]).name = name.into();
            let p = with(p, |p| here.into_iter().for_each(|n| put(p, n)));
            inside_of(&p, |p| there.into_iter().for_each(|n| put(p, n)))
        };
        let a = clips(["One", "Two"], "Hi");
        for alone in [false, true] {
            let b = named(&a, (!alone).then_some("B"), Some("B"));
            let mut news = News::default();
            news.add(&Change::between(&a, &b), &note(1), &a, &b);
            let met = |news: &News| {
                let now = named(&b, Some("C"), Some("C"));
                news.met_by(&Change::between(&b, &now), &b, &now, &[], 1).map(|(_, how)| how)
            };
            assert!(met(&news).is_some_and(|how| how.contains("nested") == alone && how.starts_with("list_media")));
            look(&mut news, "list_media", json!({}), &[], json!([{ "id": "m" }]));
            assert_eq!(met(&news).is_some(), alone);
            look(&mut news, "list_media", json!({}), &["n".to_string()], json!([{ "id": "m" }]));
            assert!(met(&news).is_none() && news.is_read());
        }
        // Another file is another one, also where it is called the same.
        let other = |name: &str| {
            let mut x = (*a.media[0]).clone();
            (x.id, x.name, x.src) = ("x".into(), name.into(), "/x.mov".into());
            Arc::new(x)
        };
        let and = |p: &ValidProject, name: &str| {
            with(p, |p| {
                p.media.retain(|m| m.id != *"x");
                p.media.push(other(name));
            })
        };
        let (a, b) = (and(&a, "B"), and(&named(&a, None, Some("B")), "B"));
        let mut news = News::default();
        news.add(&Change::between(&a, &b), &note(1), &a, &b);
        let now = and(&named(&b, Some("C"), Some("C")), "C");
        assert!(news.met_by(&Change::between(&b, &now), &b, &now, &[], 1).is_some());
    }

    /// What is not there any more is in no list: it has been seen that it is gone where a whole
    /// stretch was looked at.
    #[test]
    fn a_look_at_a_stretch_shows_what_is_gone_from_it() {
        let a = clips(["One", "Two"], "Hi");
        let gone = {
            let mut p = a.to_project();
            p.clips.retain(|c| c.id.as_str() != "b");
            ValidProject::check(p).expect("valid")
        };
        let mut news = News::default();
        news.add(&Change::between(&a, &gone), &note(1), &a, &gone);
        let split = |news: &News| news.concerns("split", &json!({ "at": [12.0] }), &[], true).is_some();
        let none = json!({ "clips": [] });
        look(&mut news, "list_clips", json!({ "from": 20, "to": 30 }), &[], none.clone());
        assert!(split(&news));
        // (That track may be another one.)
        look(&mut news, "list_clips", json!({ "from": 0, "to": 30, "track": "V7" }), &[], none.clone());
        assert!(split(&news));
        // (Nor is this all of the stretch.)
        let first = json!({ "clips": [], "goOnWith": { "skip": 100 } });
        look(&mut news, "list_clips", json!({ "from": 11, "to": 13 }), &[], first);
        look(&mut news, "list_clips", json!({ "from": 11, "to": 13, "skip": 200 }), &[], none.clone());
        assert!(split(&news));
        look(&mut news, "list_clips", json!({ "from": 11, "to": 13 }), &[], none.clone());
        assert!(!split(&news));
        // Where else it was is still news.
        let at = |news: &News, t: f64| news.concerns("split", &json!({ "at": [t] }), &[], true).is_some();
        let now = |news: &News| [10.5, 11.0, 12.0, 13.0, 13.5].map(|t| at(news, t));
        assert_eq!(now(&news), [true, false, false, false, true]);
        assert!(news.concerns("set_clip", &json!({ "clip": "b" }), &[], true).is_some());
        look(&mut news, "list_clips", json!({ "from": 13, "to": 40 }), &[], none.clone());
        assert_eq!(now(&news), [true, false, false, false, false]);
        look(&mut news, "list_clips", json!({ "to": 11 }), &[], none);
        assert!(news.touched.is_empty());
    }

    /// A long list comes in pages. With the last of them all of it has been read, if nobody has done
    /// anything in between: what was on the next page may be on none then.
    #[test]
    fn a_list_in_pages_is_read_with_its_last_page() {
        let (a, b) = (clips(["One", "Two"], "Hi"), clips(["Uno", "Due"], "Ho"));
        let c = clips(["Uno", "Zwei"], "Ho");
        let mut news = News::default();
        news.add(&Change::between(&a, &b), &note(1), &a, &b);
        let give = |news: &mut News, args: Value, next: Option<u64>| {
            let mut v = json!({ "clips": [{ "id": "other" }] });
            if let Some(n) = next {
                v["goOnWith"] = json!({ "skip": n });
            }
            news.call(Instant::now(), "list_clips", &args, &[]);
            news.looked(&v.to_string());
        };
        let read = |news: &mut News| {
            std::thread::sleep(TICK);
            news.call(Instant::now(), "rename", &json!({}), &[]);
            news.concerns("set", &json!({ "clip": "a" }), &[], true).is_none()
        };
        let (first, second, last) = (json!({}), json!({ "skip": 100, "track": null }), json!({ "skip": 200 }));
        give(&mut news, first.clone(), Some(100));
        give(&mut news, second.clone(), Some(200));
        give(&mut news, json!({ "skip": 200, "track": "V1" }), None);
        assert!(!read(&mut news), "that is not how that list goes on");
        give(&mut news, last.clone(), None);
        assert!(!read(&mut news), "the last page alone");
        for others in [true, false] {
            give(&mut news, first.clone(), Some(100));
            if others {
                news.add(&Change::between(&b, &c), &note(2), &b, &c);
            } else {
                news.call(Instant::now(), "delete_clips", &json!({ "clips": ["other"] }), &[]);
            }
            give(&mut news, second.clone(), None);
            assert!(!read(&mut news), "something was done in between");
        }
        give(&mut news, first, Some(100));
        give(&mut news, second, Some(200));
        give(&mut news, last, None);
        assert!(read(&mut news));
    }

    /// What there is one of in a sequence has the name of the tool for it, and a clip's markers their own.
    #[test]
    fn settings_and_the_markers_of_clips_are_news_by_name() {
        let clip = |name: &str| {
            json!({ "id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 5, "in": 0,
                "markers": [{ "id": "k1", "time": 1, "name": name }, { "id": "k2", "time": 2, "name": "Two" }] })
        };
        let project = |width: u32, marker: &str| {
            let v = json!({ "name": "Film", "width": width, "height": 1080, "fps": 25, "clips": [clip(marker)],
                "captionStyle": marker,
                "media": [{ "id": "m", "name": "A", "src": "/a.mov", "type": "video", "duration": 60 }] });
            let read = splice_model::migrate::import_reference(&v, Default::default());
            read.and_then(|i| i.valid()).expect("valid")
        };
        let (a, b) = (project(1920, "One"), project(1280, "Uno"));
        let mut news = News::default();
        news.add(&Change::between(&a, &b), &note(1), &a, &b);
        let about = |tool: &str, args: Value| news.concerns(tool, &args, &[], true).is_some();
        let style = news.concerns("set_caption_style", &json!({ "style": "x" }), &[], true);
        assert!(style.is_some_and(|(_, how)| how == "list_markers_and_captions"));
        assert!(about("set_sequence", json!({ "width": 1080 })) && !about("set_marks", json!({ "clear": true })));
        assert!(
            about("change_marker", json!({ "marker": "k1" })) && !about("change_marker", json!({ "marker": "k2" }))
        );
        // (It is on every page of the captions, of which there may be many.)
        let page = json!({ "captions": [], "goOnWith": { "skip": 200 }, "captionStyle": {} });
        look(&mut news, "list_markers_and_captions", json!({}), &[], page);
        assert!(news.concerns("set_caption_style", &json!({ "style": "x" }), &[], true).is_none());
        let about = |tool: &str, args: Value| news.concerns(tool, &args, &[], true).is_some();
        // (It is still where it was, but not what it was.)
        assert!(about("set_clip", json!({ "clip": "a" })) && !about("split", json!({ "at": [1.0] })));
    }

    /// However often one thing is changed, that is one thing to read again.
    #[test]
    fn what_was_done_to_one_thing_is_one_piece_of_news() {
        let at = |start: f64| {
            let mut p = clips(["One", "Two"], "Hi").to_project();
            p.clips.for_each_mut(|c| {
                if c.id == *"b" {
                    c.to_mut().start = Time::from_secs_f64(start).unwrap();
                }
            });
            ValidProject::check(p).expect("valid")
        };
        let mut news = News::default();
        for n in 0..THINGS / 1000 {
            let (a, b) = (at(10.0 + n as f64), at(11.0 + n as f64));
            news.add(&Change::between(&a, &b), &note(n), &a, &b);
        }
        // (Also what was done first counts, for who had begun after that.)
        let gone = with(&at(65.0), |p| p.clips.retain(|c| c.id != *"b"));
        let met = |upto| news.met_by(&Change::between(&at(65.0), &gone), &at(65.0), &gone, &[], upto).is_some();
        assert!(!met(0) && met(1));
        let there = |news: &News| news.touched.iter().map(|(i, t)| (i.id.clone(), t.spans.clone())).collect::<Vec<_>>();
        assert_eq!(there(&news), [("b".to_string(), vec![(10.0, 65.0)])]);
        // What is looked at while more is done is read as far as it was done by then.
        let (a, b) = (at(60.0), at(10.0));
        news.call(Instant::now(), "get_clips", &json!({ "clips": ["b"] }), &[]);
        news.add(&Change::between(&a, &b), &note(1), &a, &b);
        news.looked(&json!([{ "id": "b" }]).to_string());
        std::thread::sleep(TICK);
        news.call(Instant::now(), "rename", &json!({}), &[]);
        let t = news.touched.values().next().expect("news");
        assert_eq!((t.since, t.by), (news.all, news.all));
    }

    #[test]
    fn more_than_can_be_told_apart_is_about_everything_until_the_next_look() {
        let many = |text: &str| {
            let ids: Vec<String> = (0..THINGS + 7).map(|n| format!("c{n}")).collect();
            project(&ids.iter().map(|id| (id.as_str(), text)).collect::<Vec<_>>(), 1.0)
        };
        let (a, b) = (many("One"), many("Uno"));
        let mut news = News::default();
        let change = Change::between(&a, &b);
        (0..TOLD + 2).for_each(|n| news.add(&change, &note(n), &a, &b));
        assert_eq!((news.touched.len(), news.more.len()), (THINGS, 1));
        let split = |news: &News| news.concerns("split", &json!({ "at": [1.0] }), &[], true);
        assert!(split(&news).is_some_and(|(_, how)| how == "list_markers_and_captions"));
        assert!(news.concerns("go_to", &json!({ "at": 1.0 }), &[], false).is_none());
        assert!(news.concerns("split", &json!({ "at": [1.0] }), &["n1".into()], true).is_none());
        let told = news.tell().expect("told");
        assert!(told.lines().count() == TOLD + 2 && told.contains("(2 changes more)"), "{told}");
        // Some of it, or something else, does not do.
        look(&mut news, "list_markers_and_captions", json!({ "to": 9 }), &[], json!({ "captions": [{ "id": "c1" }] }));
        look(&mut news, "list_clips", json!({}), &[], json!({ "clips": [] }));
        assert!(news.touched.len() == THINGS - 1 && split(&news).is_some());
        look(&mut news, "list_markers_and_captions", json!({}), &[], json!({ "captions": [] }));
        assert!(split(&news).is_none() && news.is_read());
        // (Of clips no stretch does then.)
        news.more.insert((Vec::new(), What::Clips), 1);
        assert!(split(&news).is_some_and(|(_, how)| how.contains("all of them") && !how.contains("from and to")));
    }

    /// Who was in a nested sequence that is gone is told so, whatever they do, until they have looked.
    #[test]
    fn a_nest_that_is_gone_stops_whatever_is_not_a_look() {
        let mut news = News::default();
        news.left("Inside");
        let go = |news: &News| news.concerns("go_to", &json!({ "at": 1.0 }), &[], false);
        assert!(go(&news).is_some_and(|(what, how)| what.contains("“Inside”") && how.starts_with("list_clips")));
        look(&mut news, "wait_for_exports", json!({}), &[], json!({}));
        assert!(go(&news).is_some());
        look(&mut news, "list_clips", json!({ "from": 1, "to": 2 }), &[], json!({ "clips": [] }));
        assert!(go(&news).is_none() && news.tell().is_some());
    }
}
