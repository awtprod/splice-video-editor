//! What differs between two states of a project, as a value of its own: it can be sent to
//! somebody else, and laid onto a third state that has moved on in the meantime.
//!
//! It goes by what people edit: clips, media items, markers and whatever else has an id are each
//! told by that id, and of one that is in both states only the fields that differ are kept. So two
//! people who change different clips, or different fields of one clip, both keep what they did.
//! Where both changed the same field, or one changed what the other took away, there is a [`Clash`],
//! and nothing is done by halves: [`Change::on`] lays all of a change or none of it.
//!
//! What a field was before is kept as a sum of it, not as the value: enough to see whether
//! somebody else has changed it since. A field that is `null` is one that is not there: a project
//! that was sent or saved does not tell the two apart. And a LUT, which is large and held by many
//! clips, is named by what is in it; its samples are in a change once, where somebody gets it anew.

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use crate::chain::Chain;
use crate::clips::Clips;
use crate::edit::checks::settled;
use crate::edit::nest;
use crate::error::{Code, ModelError};
use crate::luts;
use crate::schema::{Clip, Lut, Media, Project, SCHEMA_VERSION};
use crate::valid::ValidProject;

/// LUTs by their names ([`luts::name`]).
type Luts = BTreeMap<String, Arc<Lut>>;

/// What differs between two states of a project. Empty when nothing does.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Change {
    /// The sequence's own fields.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    fields: Fields,
    #[serde(skip_serializing_if = "Items::is_empty")]
    media: Items<MediaDiff>,
    #[serde(skip_serializing_if = "Items::is_empty")]
    clips: Items<Diff>,
    /// Those that clips and items have from now on: elsewhere in here are only their names.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    luts: Luts,
}

/// A whole project as it is sent to somebody: a LUT that many clips have is in it once.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Whole {
    project: Project,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    luts: Luts,
}

type Fields = BTreeMap<String, Diff>;

/// What differs in one value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Diff {
    /// The [`sum`] of what it was (none: it was not there), and what it is now.
    Set(#[serde(default)] Option<u64>, #[serde(default)] Option<Value>),
    Fields(Fields),
    /// A list of things that each have an id.
    Items(Box<Items<Diff>>),
}

/// What differs in a list of things with ids.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Items<C> {
    /// Those taken away, with the sum of what each was.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    gone: Vec<(String, u64)>,
    /// Those that are in both and differ.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    changed: Vec<(String, C)>,
    /// New ones, each with the one it comes after (none: it is the first).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    added: Vec<(Option<String>, Value)>,
    /// All of them in order, where the others alone do not give it.
    #[serde(skip_serializing_if = "Option::is_none")]
    order: Option<Vec<String>>,
    /// With nothing in it the list is not there at all.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    none: bool,
}

/// What differs in a media item: the sequence nested in it is told as a sequence.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct MediaDiff {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    fields: Fields,
    #[serde(skip_serializing_if = "Option::is_none")]
    nested: Option<Box<Change>>,
}

/// One of the things a change is about ([`Change::each`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Thing<'a> {
    /// A clip, by its id.
    Clip(&'a str),
    /// A media item, by its id.
    Media(&'a str),
    /// One of the sequence's own fields.
    Field(&'a str),
}

/// What a change does to a [`Thing`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Does<'a> {
    /// It is new.
    Made,
    /// It is taken away.
    Gone,
    /// These fields of it are different.
    Changed(Vec<&'a str>),
}

/// How what others did stands in a change's way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// It was changed to something else.
    Changed,
    /// It is not there any more.
    Gone,
    /// Another is there by the same id.
    There,
    /// Together the two make a project that cannot be.
    Impossible,
}

/// Why a change cannot be laid onto a state.
#[derive(Clone, Debug, PartialEq)]
pub struct Clash {
    /// Where: the names of fields, and the ids of things in lists, from the outside in.
    pub at: Vec<String>,
    /// Why.
    pub why: Why,
    /// What the checks say of the two together ([`Why::Impossible`]).
    pub error: Option<Box<ModelError>>,
}

impl Clash {
    fn new(at: &[String], why: Why) -> Clash {
        Clash { at: at.to_vec(), why, error: None }
    }

    /// What the checks say of the project that a change and a state make together.
    fn together(e: ModelError) -> Clash {
        Clash { at: Vec::new(), why: Why::Impossible, error: Some(Box::new(e)) }
    }

    /// The clip it is about, in the innermost sequence it is about.
    pub fn clip(&self) -> Option<&str> {
        self.after("clips")
    }

    /// The media item it is about, in the innermost sequence it is about.
    pub fn media(&self) -> Option<&str> {
        self.after("media")
    }

    /// The field of that clip or item, or of the sequence.
    pub fn field(&self) -> Option<&str> {
        let list = self.at.iter().rposition(|s| s == "clips" || s == "media");
        self.at.get(list.map_or(0, |i| i + 2)).map(String::as_str)
    }

    fn after(&self, list: &str) -> Option<&str> {
        let at = self.at.iter().rposition(|s| s == "clips" || s == "media")?;
        (self.at[at] == list).then(|| self.at.get(at + 1).map(String::as_str)).flatten()
    }
}

impl std::fmt::Display for Clash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let place = self.at.join(" › ");
        match (self.why, &self.error) {
            (Why::Impossible, Some(e)) => write!(f, "{}", e.message),
            (Why::Impossible, None) => write!(f, "the two do not go together"),
            (Why::Changed, _) => write!(f, "{place} was changed meanwhile"),
            (Why::Gone, _) => write!(f, "{place} is not there any more"),
            (Why::There, _) => write!(f, "another {place} is there already"),
        }
    }
}

impl std::error::Error for Clash {}

impl<C> Default for Items<C> {
    fn default() -> Self {
        Items { gone: Vec::new(), changed: Vec::new(), added: Vec::new(), order: None, none: false }
    }
}

impl<C> Items<C> {
    fn is_empty(&self) -> bool {
        self.gone.is_empty() && self.changed.is_empty() && self.added.is_empty() && self.order.is_none()
    }
}

/// A number that differs for values that differ. Not of the order in which an object's fields
/// come: a field that somebody adds may come elsewhere for somebody else.
pub(crate) fn sum(v: &Value) -> u64 {
    // (FNV-1a: the same on every computer and in every build.)
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    walk(v, &mut |bytes| {
        for b in bytes {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    });
    // (Spread over all the bits, which the last letters alone do not do.)
    h ^= h >> 32;
    h = h.wrapping_mul(0xd6e8_feb8_6659_fd93);
    h ^ (h >> 32)
}

/// Tells `eat` all of `v`, so that no two values that differ are told alike. (How long everything is
/// comes before it.)
pub(crate) fn walk(v: &Value, eat: &mut dyn FnMut(&[u8])) {
    fn text(kind: &[u8], s: &str, eat: &mut dyn FnMut(&[u8])) {
        eat(kind);
        eat(&(s.len() as u64).to_le_bytes());
        eat(s.as_bytes());
    }
    match v {
        Value::Object(o) => {
            let mut fields: Vec<_> = o.iter().filter(|(_, v)| !v.is_null()).collect();
            fields.sort_unstable_by_key(|(k, _)| k.as_str());
            eat(b"{");
            eat(&(fields.len() as u64).to_le_bytes());
            for (k, v) in fields {
                text(b":", k, eat);
                walk(v, eat);
            }
        }
        Value::Array(a) => {
            eat(b"[");
            eat(&(a.len() as u64).to_le_bytes());
            a.iter().for_each(|v| walk(v, eat));
        }
        Value::String(s) => text(b"\"", s, eat),
        // (Minus nought is nought.)
        Value::Number(n) if n.is_f64() && n.as_f64() == Some(0.0) => text(b"#", "0.0", eat),
        other => text(b"#", &other.to_string(), eat),
    }
}

/// Whether the two are the same, but for fields that are `null` in one.
fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    let (a, b) = (there(a), there(b));
    a == b || a.map(sum) == b.map(sum)
}

pub(crate) fn json(v: &impl Serialize) -> Value {
    serde_json::to_value(v).expect("the project's types are written as JSON")
}

fn object(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(o) => o,
        _ => Map::new(),
    }
}

/// A clip as JSON, with its LUT's name for its LUT.
fn clip_json(c: &Arc<Clip>) -> Value {
    let mut c = c.clone();
    luts::in_clip(&mut c, &mut |l| Some(luts::stand_in(l)));
    json(&*c)
}

/// A media item as JSON, with the names of its LUTs and its nest's for them. How long the sequences
/// nested in it are is not in it: that follows, and two can have it otherwise (a step that is taken back brings back the old one).
fn media_json(m: Media) -> Value {
    fn no_length(m: &mut Media) {
        if let Some(n) = m.nested_project.as_deref_mut() {
            n.duration = None;
            let nests = n.media.iter_mut().filter(|m| m.nested_project.is_some());
            nests.for_each(|m| no_length(Arc::make_mut(m)));
        }
    }
    let mut m = Arc::new(m);
    luts::in_media(&mut m, &mut |l| Some(luts::stand_in(l)));
    if m.nested_project.is_some() {
        no_length(Arc::make_mut(&mut m));
    }
    json(&*m)
}

/// A sequence's own fields: all but its clips and media, and its length, which follows from them.
/// (Nor the version of the format, which is this Splice's in every project that is open.)
fn own_fields(p: &Project) -> Map<String, Value> {
    let bare = Project { media: Vec::new(), clips: Clips::new(), duration: None, ..p.clone() };
    let mut o = object(json(&bare));
    for not_its_own in ["media", "clips", "schemaVersion"] {
        o.shift_remove(not_its_own);
    }
    o
}

/// A media item without the sequence nested in it.
fn bare(m: &Media) -> Media {
    Media { nested_project: None, ..m.clone() }
}

fn id_of(v: &Value) -> Option<String> {
    match &v["id"] {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The ids of a list of things that each have one of their own.
fn ids(list: &[Value]) -> Option<Vec<String>> {
    let all: Vec<String> = list.iter().map(id_of).collect::<Option<_>>()?;
    let mut seen = HashSet::new();
    all.iter().all(|id| seen.insert(id.as_str())).then_some(all)
}

/// A field that is there. (One that is `null` is not.)
fn there(v: Option<&Value>) -> Option<&Value> {
    v.filter(|v| !v.is_null())
}

fn fields_between(was: &Map<String, Value>, now: &Map<String, Value>) -> Fields {
    let keys = was.keys().chain(now.keys().filter(|k| !was.contains_key(*k)));
    keys.filter_map(|k| Some((k.clone(), diff(was.get(k), now.get(k))?))).collect()
}

fn diff(was: Option<&Value>, now: Option<&Value>) -> Option<Diff> {
    let (was, now) = (there(was), there(now));
    if was == now {
        return None;
    }
    match (was, now) {
        // (The two may differ in nothing but fields that are `null`.)
        (Some(Value::Object(a)), Some(Value::Object(b))) => {
            Some(fields_between(a, b)).filter(|f| !f.is_empty()).map(Diff::Fields)
        }
        (Some(Value::Array(a)), Some(Value::Array(b))) if ids(a).is_some() && ids(b).is_some() => {
            Some(items_between(a, b)).filter(|i| !i.is_empty()).map(|i| Diff::Items(Box::new(i)))
        }
        // (The first marker of one person must not be in the way of another's.)
        (None, Some(Value::Array(b))) if !b.is_empty() && ids(b).is_some() => {
            Some(Diff::Items(Box::new(items_between(&[], b))))
        }
        (Some(Value::Array(a)), None) if !a.is_empty() && ids(a).is_some() => {
            Some(Diff::Items(Box::new(Items { none: true, ..items_between(a, &[]) })))
        }
        _ if same(was, now) => None,
        _ => Some(Diff::Set(was.map(sum), now.cloned())),
    }
}

/// (Both lists have [`ids`].)
fn items_between(was: &[Value], now: &[Value]) -> Items<Diff> {
    let (a, b) = (ids(was).unwrap_or_default(), ids(now).unwrap_or_default());
    let old: HashMap<&str, &Value> = a.iter().map(String::as_str).zip(was).collect();
    let new: HashSet<&str> = b.iter().map(String::as_str).collect();
    let gone = a.iter().zip(was).filter(|(id, _)| !new.contains(id.as_str())).map(|(id, v)| (id.clone(), sum(v)));
    let mut out = Items { gone: gone.collect(), ..Items::default() };
    for (i, (id, v)) in b.iter().zip(now).enumerate() {
        match old.get(id.as_str()) {
            None => out.added.push((i.checked_sub(1).map(|i| b[i].clone()), v.clone())),
            Some(o) => out.changed.extend(diff(Some(o), Some(v)).map(|d| (id.clone(), d))),
        }
    }
    out.order = order_between(&a, &b);
    out
}

/// The whole order of `now`, unless it is `was` without what is gone and with what is new put in
/// after its neighbour.
fn order_between(was: &[String], now: &[String]) -> Option<Vec<String>> {
    let (old, new): (HashSet<&String>, HashSet<&String>) = (was.iter().collect(), now.iter().collect());
    let same = was.iter().filter(|id| new.contains(id)).eq(now.iter().filter(|id| old.contains(id)));
    (!same).then(|| now.to_vec())
}

/// How a change is laid onto a state.
#[derive(Clone, Copy, PartialEq)]
enum How {
    /// All of it, or nothing.
    Whole,
    /// What clashes is left out.
    Free,
    /// What it is about is as the change has it, whatever it was.
    Over,
}

/// Lays changes onto states.
struct Laying<'a> {
    how: How,
    /// [`How::Over`]: the state that the change leads to, and those that came before the one it is laid
    /// onto, the latest first.
    states: Option<(&'a Project, &'a [&'a Project])>,
    clashes: Vec<Clash>,
    at: Vec<String>,
    /// The LUTs that somebody may have from now on: the project's own, and those the change brings.
    luts: HashMap<String, Arc<Lut>>,
}

impl<'a> Laying<'a> {
    /// `p` with `change` done to it, not yet checked.
    fn lay(how: How, change: &Change, p: &Project) -> (Result<Project, Clash>, Vec<Clash>) {
        Laying { how, states: None, clashes: Vec::new(), at: Vec::new(), luts: HashMap::new() }.all(change, p)
    }

    fn all(mut self, change: &Change, p: &Project) -> (Result<Project, Clash>, Vec<Clash>) {
        let l = &mut self;
        if change.brings_luts() {
            // (One that is there already is that one, and not held a second time.)
            let mut seen = HashSet::new();
            luts::each(p, &mut |lut| {
                if seen.insert(Arc::as_ptr(lut)) {
                    l.luts.entry(luts::name(lut)).or_insert_with(|| lut.clone());
                }
            });
        }
        let next = l.project(change, p);
        (next, self.clashes)
    }

    /// It cannot be, whatever it is laid onto.
    fn nonsense(&self, what: &str) -> Clash {
        let error = ModelError::new(Code::Unreadable, what);
        Clash { error: Some(Box::new(error)), ..Clash::new(&self.at, Why::Impossible) }
    }

    /// No list tells of one thing twice.
    fn once<C>(&self, items: &Items<C>) -> Result<(), Clash> {
        let mut seen = HashSet::new();
        let ids = items.gone.iter().map(|(id, _)| id).chain(items.changed.iter().map(|(id, _)| id));
        if !ids.into_iter().all(|id| seen.insert(id)) {
            return Err(self.nonsense("one thing is told of twice"));
        }
        // (Two new ones by one name are two different ones. And each is compared with the one that is there.)
        let mut seen = HashSet::new();
        match items.added.iter().filter_map(|(_, v)| id_of(v)).find(|id| !seen.insert(id.clone())) {
            Some(id) => Err(Clash::new(&[&self.at[..], &[id]].concat(), Why::There)),
            None => Ok(()),
        }
    }

    fn clash(&mut self, why: Why) -> Result<(), Clash> {
        let c = Clash::new(&self.at, why);
        if self.how == How::Whole {
            return Err(c);
        }
        self.clashes.push(c);
        Ok(())
    }

    /// Whether something that is `now` this is what the change takes it for, `was`.
    fn is(&self, now: Option<u64>, was: Option<u64>) -> bool {
        self.how == How::Over || now == was
    }

    fn inside<T>(&mut self, name: &str, f: impl FnOnce(&mut Self) -> Result<T, Clash>) -> Result<T, Clash> {
        self.at.push(name.to_owned());
        let r = f(self);
        self.at.pop();
        r
    }

    fn fields(&mut self, all: &Fields, onto: &mut Map<String, Value>) -> Result<(), Clash> {
        let mut gone = HashSet::new();
        for (name, d) in all {
            let mut v = onto.get_mut(name).map(Value::take);
            self.inside(name, |l| l.value(d, &mut v))?;
            match v {
                Some(v) => drop(onto.insert(name.clone(), v)),
                None => drop(gone.insert(name)),
            }
        }
        // (At once: each by itself would move all that come after it.)
        if !gone.is_empty() {
            onto.retain(|name, _| !gone.contains(name));
        }
        Ok(())
    }

    /// Lays `d` onto a value, `now`, that has been taken out for that. (All that is in it stays where it
    /// is: a copy for each level would be many of what is far down.)
    fn value(&mut self, d: &Diff, now: &mut Option<Value>) -> Result<(), Clash> {
        let is_there = there(now.as_ref()).is_some();
        match (d, &mut *now) {
            (Diff::Set(was, new), _) => {
                if same(new.as_ref(), now.as_ref()) {
                    return Ok(());
                }
                if self.is(there(now.as_ref()).map(sum), *was) {
                    *now = new.clone();
                    return Ok(());
                }
            }
            (Diff::Fields(f), Some(Value::Object(o))) => return self.fields(f, o),
            (Diff::Fields(_), _) if !is_there => {
                if let Some(v) = self.put_back() {
                    *now = Some(v);
                    return Ok(());
                }
            }
            (Diff::Items(items), list) => {
                let list = match list {
                    Some(Value::Array(a)) if ids(a).is_some() => Some(std::mem::take(a)),
                    _ => (!is_there).then(Vec::new),
                };
                if let Some(list) = list {
                    let list = self.items(items, list)?;
                    let gone = list.is_empty() && (items.none || !is_there);
                    *now = (!gone).then(|| list.into());
                    return Ok(());
                }
            }
            _ => {}
        }
        self.clash(if is_there { Why::Changed } else { Why::Gone })
    }

    /// What is to be changed here is not there: it was taken away, and something else has been put there
    /// since. If it is to be as it was before that, neither held, and it is there again. (Else only what
    /// was done to it later did not hold, and it comes with the step that put it there.)
    fn put_back(&mut self) -> Option<Value> {
        let (leads_to, before) = self.states?;
        let mut luts = Luts::new();
        let v = value_at(leads_to, &self.at, &mut |l| bring(&mut luts, l))?;
        // (Most of them have the very same clip, or item: that is written out once.)
        let within = |p: &Project| match &self.at[..] {
            [list, id, ..] if list == "clips" => p.clips.find(id).map(|c| Arc::as_ptr(c).addr()),
            [list, id, ..] if list == "media" => p.media_by_id(id).map(|m| Arc::as_ptr(m).addr()),
            _ => None,
        };
        let mut seen = HashSet::new();
        let mut was = |p: &&Project| {
            within(p).is_none_or(|it| seen.insert(it)) && same(value_at(p, &self.at, &mut |_| ()).as_ref(), Some(&v))
        };
        before.iter().any(&mut was).then(|| {
            self.luts.extend(luts);
            v
        })
    }

    /// A short list with its changes. (Clips have their own, [`Laying::clips`].)
    fn items(&mut self, items: &Items<Diff>, list: Vec<Value>) -> Result<Vec<Value>, Clash> {
        self.once(items)?;
        let mut list = Chain::new(list.into_iter().map(|v| (id_of(&v).unwrap_or_default(), v)));
        for (id, was) in &items.gone {
            let Some(v) = list.get(id) else { continue };
            if self.is(Some(sum(v)), Some(*was)) {
                list.take(id);
            } else {
                self.inside(id, |l| l.clash(Why::Changed))?;
            }
        }
        for (id, d) in &items.changed {
            self.inside(id, |l| {
                let Some(v) = list.get_mut(id) else { return l.clash(Why::Gone) };
                let mut new = Some(v.take());
                l.value(d, &mut new)?;
                *v = new.ok_or_else(|| l.nonsense("one of a list is told of as a field"))?;
                Ok(())
            })?;
        }
        for (after, v) in &items.added {
            let Some(id) = id_of(v) else { return Err(self.nonsense("something new has no id")) };
            match list.get(&id) {
                Some(there) if same(Some(there), Some(v)) => {}
                Some(_) if self.how == How::Over => list.set(&id, v.clone()),
                Some(_) => self.inside(&id, |l| l.clash(Why::There))?,
                None => list.put(after.as_deref(), id, v.clone()),
            }
        }
        let list = list.into_list();
        Ok(match &items.order {
            Some(order) => in_order(list, |v| id_of(v).unwrap_or_default(), order),
            None => list,
        })
    }

    fn project(&mut self, change: &Change, p: &Project) -> Result<Project, Clash> {
        for (name, lut) in &change.luts {
            if !self.luts.contains_key(name) {
                // (Everybody has to get the same by the same name.)
                if luts::name(lut) != *name {
                    return Err(self.nonsense("a LUT is called what another one is"));
                }
                self.luts.insert(name.clone(), lut.clone());
            }
        }
        let mut next = p.clone();
        if !change.fields.is_empty() {
            let mut own = own_fields(p);
            self.fields(&change.fields, &mut own)?;
            own.insert("media".into(), Value::Array(Vec::new()));
            own.insert("clips".into(), Value::Array(Vec::new()));
            let own: Project = self.read(own.into())?;
            next = Project {
                schema_version: p.schema_version,
                media: next.media,
                clips: next.clips,
                duration: next.duration,
                ..own
            };
        }
        self.inside("media", |l| l.media(&change.media, &mut next.media))?;
        self.inside("clips", |l| l.clips(&change.clips, &mut next.clips))?;
        self.inside("media", |l| l.around_nests(change, p, &mut next))?;
        Ok(next)
    }

    /// What items say of the nests that were changed in them, now that everything else is done.
    fn around_nests(&self, change: &Change, was: &Project, next: &mut Project) -> Result<(), Clash> {
        let changed: Vec<_> = change.media.changed.iter().filter(|(_, d)| d.nested.is_some()).collect();
        if changed.is_empty() {
            return Ok(());
        }
        let used = nest::uses(&next.clips, &changed.iter().map(|(id, _)| id.as_str()).collect());
        let places: HashMap<String, usize> = next.media.iter().zip(0..).map(|(m, i)| (m.id.to_string(), i)).collect();
        let olds: HashMap<&str, &Arc<Media>> = was.media.iter().map(|m| (m.id.as_str(), m)).collect();
        for (id, d) in changed {
            let Some(&i) = places.get(id) else { continue };
            let laid = next.media[i].clone();
            let (Some(old), Some(nest)) = (olds.get(id.as_str()), laid.nested_project.as_deref()) else { continue };
            let mut item = Media { nested_project: old.nested_project.clone(), ..(*laid).clone() };
            nest::put_in(&mut item, nest, used.get(id.as_str()).copied(), next.frame_rate);
            // (But for what the change says itself.)
            let said: Vec<&str> = OF_THE_NEST.into_iter().filter(|name| d.fields.contains_key(*name)).collect();
            if !said.is_empty() {
                let nest = item.nested_project.take();
                let (mut o, laid) = (object(json(&item)), object(json(&bare(&laid))));
                for name in said {
                    match laid.get(name) {
                        Some(v) => drop(o.insert(name.into(), v.clone())),
                        None => drop(o.shift_remove(name)),
                    }
                }
                item = Media { nested_project: nest, ..self.read(o.into())? };
            }
            next.media[i] = Arc::new(item);
        }
        Ok(())
    }

    /// A clip as it was sent, with its LUT: its own from before, or one that the change brings.
    fn clip(&self, v: Value, own: Option<&Arc<Lut>>) -> Result<Arc<Clip>, Clash> {
        let mut clip: Arc<Clip> = Arc::new(self.read(v)?);
        let own = |name: &str| own.filter(|l| luts::name(l) == name);
        self.with_luts(&own, &mut |f| luts::in_clip(&mut clip, f))?;
        Ok(clip)
    }

    /// The same of a media item, `own` being those that were in it by their names.
    fn item(&self, v: Value, own: &HashMap<String, Arc<Lut>>) -> Result<Arc<Media>, Clash> {
        let mut item: Media = self.read(v)?;
        item.nested_project.as_deref_mut().into_iter().for_each(nested_here);
        let mut item = Arc::new(item);
        self.with_luts(&|name| own.get(name), &mut |f| luts::in_media(&mut item, f))?;
        Ok(item)
    }

    /// Has `put` put LUTs in place of the names of them.
    fn with_luts<'l>(
        &'l self,
        own: &dyn Fn(&str) -> Option<&'l Arc<Lut>>,
        put: &mut dyn FnMut(luts::Instead),
    ) -> Result<(), Clash> {
        let mut missing = false;
        put(&mut |l| {
            let name = luts::stands_for(l)?;
            let found = own(name).or_else(|| self.luts.get(name));
            missing |= found.is_none();
            found.cloned()
        });
        if missing { Err(self.nonsense("a LUT is missing")) } else { Ok(()) }
    }

    /// A value as the type it is of. (What somebody else sent may be anything.)
    fn read<T: DeserializeOwned>(&self, v: Value) -> Result<T, Clash> {
        serde_json::from_value(v).map_err(|e| self.nonsense(&e.to_string()))
    }

    fn media(&mut self, items: &Items<MediaDiff>, all: &mut Vec<Arc<Media>>) -> Result<(), Clash> {
        if items.is_empty() {
            return Ok(());
        }
        self.once(items)?;
        let mut list = Chain::new(std::mem::take(all).into_iter().map(|m| (m.id.to_string(), m)));
        for (id, was) in &items.gone {
            let Some(m) = list.get(id) else { continue };
            if self.is(Some(sum(&media_json((**m).clone()))), Some(*was)) {
                list.take(id);
            } else {
                self.inside(id, |l| l.clash(Why::Changed))?;
            }
        }
        for (id, d) in &items.changed {
            self.inside(id, |l| {
                let Some(item) = list.get(id) else { return l.clash(Why::Gone) };
                let new = l.changed_item(d, item)?;
                list.set(id, new);
                Ok(())
            })?;
        }
        for (after, v) in &items.added {
            let new = self.item(v.clone(), &HashMap::new())?;
            match list.get(&new.id) {
                Some(m) if **m == *new || sum(&media_json((**m).clone())) == sum(&media_json((*new).clone())) => {}
                Some(_) if self.how == How::Over => list.set(new.id.clone().as_str(), new),
                Some(_) => self.inside(&new.id, |l| l.clash(Why::There))?,
                None => list.put(after.as_deref(), new.id.to_string(), new),
            }
        }
        *all = list.into_list();
        if let Some(order) = &items.order {
            *all = in_order(std::mem::take(all), |m| m.id.to_string(), order);
        }
        Ok(())
    }

    fn changed_item(&mut self, d: &MediaDiff, item: &Arc<Media>) -> Result<Arc<Media>, Clash> {
        // (A nest that comes, goes or is another one altogether is a field like the others.)
        let whole = d.fields.contains_key(NEST);
        let mut new = if d.fields.is_empty() {
            bare(item)
        } else {
            let mut o = object(media_json(if whole { (**item).clone() } else { bare(item) }));
            self.fields(&d.fields, &mut o)?;
            let mut own = HashMap::new();
            item.input_lut.iter().for_each(|l| drop(own.insert(luts::name(l), l.clone())));
            let nest = item.nested_project.as_deref().filter(|_| whole);
            nest.into_iter().for_each(|n| luts::each(n, &mut |l| drop(own.insert(luts::name(l), l.clone()))));
            Arc::unwrap_or_clone(self.item(o.into(), &own)?)
        };
        if !whole {
            new.nested_project = match (&d.nested, &item.nested_project) {
                (Some(c), Some(n)) => {
                    let mut n = self.inside(NEST, |l| l.project(c, n))?;
                    // (As a nest's length is kept when it is written back.)
                    n.duration = Some(n.timeline_end().max(n.frame_rate.frames(1)));
                    Some(Box::new(n))
                }
                (Some(_), None) => {
                    self.clash(Why::Gone)?;
                    None
                }
                (None, n) => n.clone(),
            };
        }
        Ok(Arc::new(new))
    }

    fn clips(&mut self, items: &Items<Diff>, all: &mut Clips) -> Result<(), Clash> {
        self.once(items)?;
        let mut gone: HashSet<&str> = HashSet::new();
        for (id, was) in &items.gone {
            let Some(c) = all.find(id) else { continue };
            if self.is(Some(sum(&clip_json(c))), Some(*was)) {
                gone.insert(id);
            } else {
                self.inside(id, |l| l.clash(Why::Changed))?;
            }
        }
        // (Looked up first: they keep their places, but another link would have them all looked for again.)
        let places: Vec<Option<usize>> = items.changed.iter().map(|(id, _)| all.position(id)).collect();
        for ((id, d), place) in items.changed.iter().zip(places) {
            self.inside(id, |l| {
                let Some(i) = place else { return l.clash(Why::Gone) };
                let mut new = Some(clip_json(&all[i]));
                l.value(d, &mut new)?;
                let new = new.ok_or_else(|| l.nonsense("a clip is told of as a field"))?;
                let new = l.clip(new, luts::of_clip(&all[i]))?;
                all.set(i, new);
                Ok(())
            })?;
        }
        if !gone.is_empty() {
            all.retain(|c| !gone.contains(c.id.as_str()));
        }
        // (Most new clips come at the end; only others need the whole list written again.)
        let mut between: Option<Chain<Arc<Clip>>> = None;
        for (after, v) in &items.added {
            let new = self.clip(v.clone(), None)?;
            let there = match &between {
                Some(list) => list.get(&new.id),
                None => all.find(&new.id),
            };
            if let Some(c) = there {
                let other = **c != *new && !same(Some(&clip_json(c)), Some(v));
                match &mut between {
                    _ if !other => {}
                    _ if self.how != How::Over => self.inside(&new.id, |l| l.clash(Why::There))?,
                    Some(list) => list.set(new.id.clone().as_str(), new),
                    None => all.position(&new.id).into_iter().for_each(|i| all.set(i, new.clone())),
                }
                continue;
            }
            let last = all.len().checked_sub(1).map(|i| all[i].id.as_str());
            let at_end = after.as_deref() == last || after.as_ref().is_some_and(|a| all.position(a).is_none());
            if between.is_none() && at_end {
                all.push(new);
            } else {
                let list = between.get_or_insert_with(|| Chain::new(all.iter().map(|c| (c.id.to_string(), c.clone()))));
                list.put(after.as_deref(), new.id.to_string(), new);
            }
        }
        if let Some(list) = between {
            *all = Clips::from_vec(list.into_list());
        }
        if let Some(order) = &items.order {
            *all = Clips::from_vec(in_order(all.to_vec(), |c| c.id.to_string(), order));
        }
        Ok(())
    }
}

/// What `at` ([`Clash::at`]) leads to in `p`, and in `luts` the LUT of the clip that it is in.
fn value_at(p: &Project, at: &[String], luts: &mut dyn FnMut(&Arc<Lut>)) -> Option<Value> {
    let (list, rest) = at.split_first()?;
    let (mut v, rest) = match (list.as_str(), rest.split_first()) {
        ("clips", Some((id, rest))) => {
            let c = p.clips.find(id)?;
            luts::of_clip(c).into_iter().for_each(luts);
            (clip_json(c), rest)
        }
        ("media", Some((id, rest))) => {
            let m = p.media_by_id(id)?;
            if let (Some(n), Some((NEST, rest))) =
                (&m.nested_project, rest.split_first().map(|(name, rest)| (name.as_str(), rest)))
            {
                return value_at(n, rest, luts);
            }
            (media_json(bare(m)), rest)
        }
        (field, _) => (own_fields(p).shift_remove(field)?, rest),
    };
    for name in rest {
        v = match v {
            Value::Object(mut o) => o.shift_remove(name)?,
            Value::Array(list) => list.into_iter().find(|v| id_of(v).as_ref() == Some(name))?,
            _ => return None,
        };
    }
    Some(v).filter(|v| !v.is_null())
}

/// What `to` is for a clip that is to be `without` where it is `from`, if that can be told without
/// writing it out: where many have changed, most have only been moved, or not in this step.
fn plainly(from: &Arc<Clip>, without: &Arc<Clip>, to: &Arc<Clip>) -> Option<Arc<Clip>> {
    if Arc::ptr_eq(from, to) || from == to {
        return Some(without.clone());
    }
    if without == to {
        return Some(to.clone());
    }
    let at = |start, c: &Clip| Arc::new(Clip { start, ..c.clone() });
    if from.start == without.start {
        return (*at(from.start, to) == **from).then(|| at(to.start, without));
    }
    (*at(without.start, from) == **without).then(|| at(without.start, to))
}

/// `list` in the order that is given, each of the others after the one it came after.
fn in_order<T>(list: Vec<T>, name: impl Fn(&T) -> String, order: &[String]) -> Vec<T> {
    let place: HashMap<&str, usize> = order.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
    let mut last = 0;
    let mut keyed: Vec<(usize, T)> = Vec::with_capacity(list.len());
    for v in list {
        last = place.get(name(&v).as_str()).copied().unwrap_or(last);
        keyed.push((last, v));
    }
    keyed.sort_by_key(|(i, _)| *i);
    keyed.into_iter().map(|(_, v)| v).collect()
}

/// What with a nest is written back into its item by itself ([`nest::put_in`]).
const OF_THE_NEST: [&str; 6] = ["duration", "fps", "width", "height", "audioChannels", "src"];
/// The item's field that the nest itself is.
const NEST: &str = "nestedProject";

impl Change {
    /// What is to be done to `was` for it to be `now`. (Not the sequence's length, which follows.)
    pub fn between(was: &Project, now: &Project) -> Change {
        let mut out = Change::default();
        if !crate::edit::checks::header_eq(was, now) {
            out.fields = fields_between(&own_fields(was), &own_fields(now));
        }
        out.media = media_between(was, now, &mut out.luts);
        out.clips = clips_between(&was.clips, &now.clips, &mut out.luts);
        out
    }

    /// Whether `next`, which comes after this, only sets the very same values once more: a number that is
    /// drawn along, or a text that is typed. (Another marker, or another setting of the clip, is not that.)
    pub fn sets_the_same(&self, next: &Change) -> bool {
        fn nest(a: &MediaDiff, b: &MediaDiff) -> bool {
            let nested = match (&a.nested, &b.nested) {
                (Some(a), Some(b)) => a.sets_the_same(b),
                (a, b) => a.is_none() && b.is_none(),
            };
            nested && same_values(&a.fields, &b.fields)
        }
        same_values(&self.fields, &next.fields)
            && same_things(&self.media, &next.media, nest)
            && same_things(&self.clips, &next.clips, same_value)
    }

    /// Whether anybody gets a LUT by this that they did not have.
    fn brings_luts(&self) -> bool {
        let nests = self.media.changed.iter().filter_map(|(_, d)| d.nested.as_deref());
        !self.luts.is_empty() || nests.into_iter().any(Change::brings_luts)
    }

    /// Everything in here that new things are called, link groups too.
    pub(crate) fn names(&self, tell: &mut dyn FnMut(&str)) {
        fn value(v: &Value, tell: &mut dyn FnMut(&str)) {
            match v {
                Value::Object(o) => {
                    let named = ["id", "linkGroup"].into_iter().filter_map(|name| o.get(name)?.as_str());
                    named.for_each(&mut *tell);
                    o.values().for_each(|v| value(v, tell));
                }
                Value::Array(a) => a.iter().for_each(|v| value(v, tell)),
                _ => {}
            }
        }
        fn fields(all: &Fields, tell: &mut dyn FnMut(&str)) {
            for (name, d) in all {
                match d {
                    Diff::Set(_, Some(Value::String(s))) if name == "linkGroup" => tell(s),
                    d => diff(d, tell),
                }
            }
        }
        fn diff(d: &Diff, tell: &mut dyn FnMut(&str)) {
            match d {
                Diff::Set(_, v) => v.iter().for_each(|v| value(v, tell)),
                Diff::Fields(f) => fields(f, tell),
                Diff::Items(i) => {
                    i.added.iter().for_each(|(_, v)| value(v, tell));
                    i.changed.iter().for_each(|(_, d)| diff(d, tell));
                }
            }
        }
        fields(&self.fields, tell);
        let new = self.media.added.iter().chain(&self.clips.added);
        new.for_each(|(_, v)| value(v, tell));
        for (_, d) in &self.media.changed {
            fields(&d.fields, tell);
            d.nested.iter().for_each(|n| n.names(tell));
        }
        self.clips.changed.iter().for_each(|(_, d)| diff(d, tell));
    }

    /// Whether nothing differs.
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.media.is_empty() && self.clips.is_empty()
    }

    /// `p` with this done to it as well: all of it, or nothing where something is in the way.
    pub fn on(&self, p: &ValidProject) -> Result<ValidProject, Clash> {
        if self.is_empty() {
            return Ok(p.clone());
        }
        settled(p, Laying::lay(How::Whole, self, p).0?).map_err(Clash::together)
    }

    /// `p` with as much of this done to it as nothing is in the way of, and what was. (Nothing of
    /// it when the rest does not go together.)
    pub fn as_far_as_free(&self, p: &ValidProject) -> (ValidProject, Vec<Clash>) {
        let (next, mut clashes) = Laying::lay(How::Free, self, p);
        match next.and_then(|next| settled(p, next).map_err(Clash::together)) {
            Ok(next) => (next, clashes),
            Err(e) => {
                clashes.push(e);
                (p.clone(), clashes)
            }
        }
    }

    /// `p` with as much of this done to it as nothing is in the way of (which need not be a project
    /// that can be), if that is anything.
    pub fn part_on(&self, p: &Project) -> Option<Project> {
        let next = Laying::lay(How::Free, self, p).0.ok()?;
        (!Change::between(p, &next).is_empty()).then_some(next)
    }

    /// Whether there is nothing between the two: told by the first clip that is another, where many are.
    pub(crate) fn none_between(before: &Project, after: &Project) -> bool {
        let other = |(a, b): (&Arc<Clip>, &Arc<Clip>)| {
            !Arc::ptr_eq(a, b) && a != b && !same(Some(&clip_json(a)), Some(&clip_json(b)))
        };
        !before.clips.iter().zip(after.clips.iter()).any(other) && Change::between(before, after).is_empty()
    }

    /// What `to` would have been without something: `without` is what a state after it, `from`, would have
    /// been. Everything that is different in it is as it is there, whatever it is in `to`. `before`: the
    /// states that came before `to`, the latest first. (That need not be a project that can be either.)
    pub(crate) fn also_without(from: &Project, without: &Project, to: &Project, before: &[&Project]) -> Project {
        let (mut from, mut to) = (from.clone(), to.clone());
        let differ: Vec<Arc<Clip>> = without.clips.diff(&from.clips).0.into_iter().cloned().collect();
        let places: Vec<_> =
            differ.iter().map(|c| Some((from.clips.position(&c.id)?, to.clips.position(&c.id)?))).collect();
        for (c, places) in differ.into_iter().zip(places) {
            if let Some((i, k)) = places
                && let Some(new) = plainly(&from.clips[i], &c, &to.clips[k])
            {
                to.clips.set(k, new);
                from.clips.set(i, c);
            }
        }
        let states = Some((without, before));
        let laying = Laying { how: How::Over, states, clashes: Vec::new(), at: Vec::new(), luts: HashMap::new() };
        laying.all(&Change::between(&from, without), &to).0.unwrap_or(to)
    }

    /// Takes out what this does inside the sequence nested in item `media`, with what is written
    /// into the item for it: the rest is about everything around that nest. (For a nest that is
    /// open: it is written back when it is left.)
    pub fn take_nested(&mut self, media: &str) -> Change {
        let Some(i) = self.media.changed.iter().position(|(id, _)| id == media) else { return Change::default() };
        let d = &mut self.media.changed[i].1;
        let Some(nested) = d.nested.take() else { return Change::default() };
        d.fields.retain(|name, _| !OF_THE_NEST.contains(&name.as_str()));
        if d.fields.is_empty() {
            self.media.changed.remove(i);
        }
        *nested
    }

    /// Everything this is about, each with the media items of the nested sequences it is in, from
    /// the outside in. (What is written into an item for its nest is told with the nest.)
    pub fn each<'a>(&'a self, tell: &mut dyn FnMut(&[&'a str], Thing<'a>, Does<'a>)) {
        self.each_in(&mut Vec::new(), tell);
    }

    fn each_in<'a>(&'a self, nests: &mut Vec<&'a str>, tell: &mut dyn FnMut(&[&'a str], Thing<'a>, Does<'a>)) {
        for name in self.fields.keys() {
            tell(nests, Thing::Field(name), Does::Changed(Vec::new()));
        }
        let id = |v: &'a Value| v["id"].as_str().unwrap_or_default();
        self.media.gone.iter().for_each(|(m, _)| tell(nests, Thing::Media(m), Does::Gone));
        self.media.added.iter().for_each(|(_, v)| tell(nests, Thing::Media(id(v)), Does::Made));
        for (m, d) in &self.media.changed {
            let own = |name: &&str| d.nested.is_none() || !OF_THE_NEST.contains(name);
            let fields: Vec<&str> = d.fields.keys().map(String::as_str).filter(own).collect();
            if !fields.is_empty() {
                tell(nests, Thing::Media(m), Does::Changed(fields));
            }
            if let Some(n) = &d.nested {
                nests.push(m);
                n.each_in(nests, tell);
                nests.pop();
            }
        }
        self.clips.gone.iter().for_each(|(c, _)| tell(nests, Thing::Clip(c), Does::Gone));
        self.clips.added.iter().for_each(|(_, v)| tell(nests, Thing::Clip(id(v)), Does::Made));
        for (c, d) in &self.clips.changed {
            let fields = match d {
                Diff::Fields(f) => f.keys().map(String::as_str).collect(),
                _ => Vec::new(),
            };
            tell(nests, Thing::Clip(c), Does::Changed(fields));
        }
    }

    /// Whether the sequence nested in media item `id` is not there any more, or another one, once this
    /// is done.
    pub fn ends_nest(&self, id: &str) -> bool {
        let gone = self.media.gone.iter().any(|(m, _)| m == id);
        gone || self.media.changed.iter().any(|(m, d)| m == id && d.fields.contains_key(NEST))
    }
}

impl Whole {
    /// All of `p`.
    pub fn of(p: &Project) -> Whole {
        let (mut project, mut luts) = (p.clone(), Luts::new());
        luts::each(p, &mut |l| bring(&mut luts, l));
        if !luts.is_empty() {
            luts::replace(&mut project, &mut |l| Some(luts::stand_in(l)));
        }
        Whole { project, luts }
    }

    /// The project, if it is one that can be. (Somebody else sent it.)
    pub fn open(self) -> crate::error::Result<ValidProject> {
        let Whole { mut project, luts } = self;
        let mut missing = luts.iter().any(|(name, l)| luts::name(l) != *name);
        luts::replace(&mut project, &mut |l| {
            let found = luts.get(luts::stands_for(l)?);
            missing |= found.is_none();
            found.cloned()
        });
        if missing || project.schema_version != SCHEMA_VERSION {
            return crate::error::fail(Code::Unreadable, "What was sent of the project is not whole.");
        }
        as_here(&mut project);
        project.duration = project.duration.and(Some(project.timeline_end()));
        ValidProject::check(project)
    }
}

/// Whatever version of the format somebody else says a sequence is, it is of this Splice's here. And
/// the sequences nested in it are as long as they are.
fn as_here(p: &mut Project) {
    p.schema_version = SCHEMA_VERSION;
    for m in p.media.iter_mut().filter(|m| m.nested_project.is_some()) {
        Arc::make_mut(m).nested_project.as_deref_mut().into_iter().for_each(nested_here);
    }
}

fn nested_here(n: &mut Project) {
    as_here(n);
    n.duration = Some(n.timeline_end().max(n.frame_rate.frames(1)));
}

/// See [`Change::sets_the_same`].
fn same_value(a: &Diff, b: &Diff) -> bool {
    // (Other numbers in the same keyframes are. One keyframe more is something else than the one before.)
    fn alike(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| alike(a, b)),
            (Value::Object(a), Value::Object(b)) => {
                a.len() == b.len() && a.iter().all(|(name, a)| b.get(name).is_some_and(|b| alike(a, b)))
            }
            (a, b) => ![a, b].iter().any(|v| v.is_array() || v.is_object()),
        }
    }
    let null = &Value::Null;
    match (a, b) {
        (Diff::Set(_, a), Diff::Set(_, b)) => alike(a.as_ref().unwrap_or(null), b.as_ref().unwrap_or(null)),
        (Diff::Fields(a), Diff::Fields(b)) => same_values(a, b),
        (Diff::Items(a), Diff::Items(b)) => same_things(a, b, same_value),
        _ => false,
    }
}

fn same_values(a: &Fields, b: &Fields) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|((name, a), (other, b))| name == other && same_value(a, b))
}

fn same_things<C>(a: &Items<C>, b: &Items<C>, same: fn(&C, &C) -> bool) -> bool {
    let in_place = |i: &Items<C>| i.gone.is_empty() && i.added.is_empty() && i.order.is_none() && !i.none;
    let mut both = a.changed.iter().zip(&b.changed);
    in_place(a)
        && in_place(b)
        && a.changed.len() == b.changed.len()
        && both.all(|(a, b)| a.0 == b.0 && same(&a.1, &b.1))
}

fn bring(luts: &mut Luts, l: &Arc<Lut>) {
    luts.entry(luts::name(l)).or_insert_with(|| l.clone());
}

fn media_between(before: &Project, after: &Project, luts: &mut Luts) -> Items<MediaDiff> {
    let (was, now) = (&before.media, &after.media);
    let same = |a: &Arc<Media>, b: &Arc<Media>| Arc::ptr_eq(a, b) || a == b;
    let mut out = Items::default();
    if was.len() == now.len() && was.iter().zip(now).all(|(a, b)| same(a, b)) {
        return out;
    }
    let old: HashMap<&str, &Arc<Media>> = was.iter().map(|m| (m.id.as_str(), m)).collect();
    let new: HashSet<&str> = now.iter().map(|m| m.id.as_str()).collect();
    let gone = was.iter().filter(|m| !new.contains(m.id.as_str()));
    out.gone = gone.map(|m| (m.id.to_string(), sum(&media_json((**m).clone())))).collect();
    // (Of the items that have changed, asked when the first nest among them is met.)
    let used = OnceCell::new();
    let uses = || {
        let other = |m: &&Arc<Media>| m.nested_project.is_some() && old.get(m.id.as_str()).is_some_and(|o| !same(o, m));
        nest::uses(&after.clips, &now.iter().filter(other).map(|m| m.id.as_str()).collect())
    };
    for (i, m) in now.iter().enumerate() {
        let Some(o) = old.get(m.id.as_str()) else {
            out.added.push((i.checked_sub(1).map(|i| now[i].id.to_string()), media_json((**m).clone())));
            luts::each_of_media(m, &mut |l| bring(luts, l));
            continue;
        };
        if same(o, m) {
            continue;
        }
        let mut d = MediaDiff::default();
        if let (Some(x), Some(y)) = (&o.nested_project, &m.nested_project) {
            d.nested = Some(Change::between(x, y)).filter(|c| !c.is_empty()).map(Box::new);
            m.input_lut.iter().filter(|l| o.input_lut.as_ref() != Some(l)).for_each(|l| bring(luts, l));
            let (a, b) = (object(media_json(bare(o))), object(media_json(bare(m))));
            d.fields = fields_between(&a, &b);
            if d.nested.is_some() {
                // What follows from the nest is not told, but where it is something else.
                let mut item = (***o).clone();
                nest::put_in(&mut item, y, used.get_or_init(uses).get(m.id.as_str()).copied(), after.frame_rate);
                let follows = object(json(&bare(&item)));
                for name in OF_THE_NEST {
                    if there(follows.get(name)) == there(b.get(name)) {
                        d.fields.remove(name);
                    } else if !d.fields.contains_key(name) {
                        let as_it_was = Diff::Set(there(a.get(name)).map(sum), there(b.get(name)).cloned());
                        d.fields.insert(name.into(), as_it_was);
                    }
                }
            }
        } else {
            let whole = |m: &Media| object(media_json(m.clone()));
            d.fields = fields_between(&whole(o), &whole(m));
            let mut had = HashSet::new();
            luts::each_of_media(o, &mut |l| had.extend([luts::name(l)]));
            luts::each_of_media(m, &mut |l| {
                if !had.contains(&luts::name(l)) {
                    bring(luts, l);
                }
            });
        }
        if d != MediaDiff::default() {
            out.changed.push((m.id.to_string(), d));
        }
    }
    let names = |all: &[Arc<Media>]| all.iter().map(|m| m.id.to_string()).collect::<Vec<_>>();
    out.order = order_between(&names(was), &names(now));
    out
}

fn clips_between(was: &Clips, now: &Clips, luts: &mut Luts) -> Items<Diff> {
    let mut out = Items::default();
    if was.same_order(now) {
        return out;
    }
    let (fresh, old) = now.diff(was);
    let mut old: HashMap<&str, &Arc<Clip>> = old.into_iter().map(|c| (c.id.as_str(), c)).collect();
    let mut added: HashSet<&str> = HashSet::new();
    for c in fresh {
        match old.remove(c.id.as_str()) {
            Some(o) if o == c => {}
            Some(o) => {
                luts::of_clip(c).filter(|l| luts::of_clip(o) != Some(l)).into_iter().for_each(|l| bring(luts, l));
                out.changed.extend(diff(Some(&clip_json(o)), Some(&clip_json(c))).map(|d| (c.id.to_string(), d)));
            }
            None => {
                luts::of_clip(c).into_iter().for_each(|l| bring(luts, l));
                added.insert(&c.id);
            }
        }
    }
    // (In the order they were in: the same for the same two states.)
    let gone = was.iter().filter(|c| old.contains_key(c.id.as_str()));
    out.gone = gone.map(|c| (c.id.to_string(), sum(&clip_json(c)))).collect();
    if !added.is_empty() {
        let before = std::iter::once(None).chain(now.iter().map(Some));
        let new = now.iter().zip(before).filter(|(c, _)| added.contains(c.id.as_str()));
        out.added = new.map(|(c, before)| (before.map(|b| b.id.to_string()), clip_json(c))).collect();
    }
    let kept = was.iter().filter(|c| !old.contains_key(c.id.as_str())).map(|c| &c.id);
    if !kept.eq(now.iter().filter(|c| !added.contains(c.id.as_str())).map(|c| &c.id)) {
        out.order = Some(now.iter().map(|c| c.id.to_string()).collect());
    }
    out
}
