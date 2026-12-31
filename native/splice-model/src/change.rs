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
//! somebody else has changed it since.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use crate::clips::Clips;
use crate::edit::checks::settled;
use crate::error::ModelError;
use crate::schema::{Clip, Media, Project};
use crate::valid::ValidProject;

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
fn sum(v: &Value) -> u64 {
    // (FNV-1a: the same on every computer and in every build.)
    fn eat(h: &mut u64, bytes: &[u8]) {
        for b in bytes {
            *h = (*h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    fn walk(h: &mut u64, v: &Value) {
        match v {
            Value::Object(o) => {
                eat(h, b"{");
                let mut fields: Vec<_> = o.iter().collect();
                fields.sort_unstable_by_key(|(k, _)| k.as_str());
                for (k, v) in fields {
                    eat(h, k.as_bytes());
                    eat(h, b":\0");
                    walk(h, v);
                }
                eat(h, b"}");
            }
            Value::Array(a) => {
                eat(h, b"[");
                for v in a {
                    walk(h, v);
                    eat(h, b",");
                }
                eat(h, b"]");
            }
            Value::String(s) => {
                eat(h, b"\"");
                eat(h, s.as_bytes());
                eat(h, b"\0");
            }
            other => eat(h, other.to_string().as_bytes()),
        }
    }
    let mut h = 0xcbf2_9ce4_8422_2325;
    walk(&mut h, v);
    // (Spread over all the bits, which the last letters alone do not do.)
    h ^= h >> 32;
    h = h.wrapping_mul(0xd6e8_feb8_6659_fd93);
    h ^ (h >> 32)
}

fn json(v: &impl Serialize) -> Value {
    serde_json::to_value(v).expect("the project's types are written as JSON")
}

fn object(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(o) => o,
        _ => Map::new(),
    }
}

/// A sequence's own fields: all but its clips and media, and its length, which follows from them.
fn own_fields(p: &Project) -> Map<String, Value> {
    let bare = Project { media: Vec::new(), clips: Clips::new(), duration: None, ..p.clone() };
    let mut o = object(json(&bare));
    for list in ["media", "clips"] {
        o.shift_remove(list);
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

fn fields_between(was: &Map<String, Value>, now: &Map<String, Value>) -> Fields {
    let keys = was.keys().chain(now.keys().filter(|k| !was.contains_key(*k)));
    keys.filter_map(|k| Some((k.clone(), diff(was.get(k), now.get(k))?))).collect()
}

fn diff(was: Option<&Value>, now: Option<&Value>) -> Option<Diff> {
    if was == now {
        return None;
    }
    match (was, now) {
        (Some(Value::Object(a)), Some(Value::Object(b))) => Some(Diff::Fields(fields_between(a, b))),
        (Some(Value::Array(a)), Some(Value::Array(b))) if ids(a).is_some() && ids(b).is_some() => {
            Some(Diff::Items(Box::new(items_between(a, b))))
        }
        // (The first marker of one person must not be in the way of another's.)
        (None, Some(Value::Array(b))) if !b.is_empty() && ids(b).is_some() => {
            Some(Diff::Items(Box::new(items_between(&[], b))))
        }
        (Some(Value::Array(a)), None) if !a.is_empty() && ids(a).is_some() => {
            Some(Diff::Items(Box::new(Items { none: true, ..items_between(a, &[]) })))
        }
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

/// Lays changes onto states. Told to be `free`, it leaves out what clashes and goes on.
struct Laying {
    free: bool,
    clashes: Vec<Clash>,
    at: Vec<String>,
}

impl Laying {
    fn clash(&mut self, why: Why) -> Result<(), Clash> {
        let c = Clash::new(&self.at, why);
        if !self.free {
            return Err(c);
        }
        self.clashes.push(c);
        Ok(())
    }

    fn inside<T>(&mut self, name: &str, f: impl FnOnce(&mut Laying) -> Result<T, Clash>) -> Result<T, Clash> {
        self.at.push(name.to_owned());
        let r = f(self);
        self.at.pop();
        r
    }

    fn fields(&mut self, all: &Fields, onto: &mut Map<String, Value>) -> Result<(), Clash> {
        for (name, d) in all {
            self.inside(name, |l| {
                let new = l.value(d, onto.get(name))?;
                match new {
                    None => {}
                    Some(Some(v)) => drop(onto.insert(name.clone(), v)),
                    Some(None) => drop(onto.shift_remove(name)),
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// The value as it is with `d` laid onto it (`None`: as it was).
    fn value(&mut self, d: &Diff, now: Option<&Value>) -> Result<Option<Option<Value>>, Clash> {
        match (d, now) {
            (Diff::Set(was, new), now) => {
                if new.as_ref() == now {
                    return Ok(None);
                }
                if now.map(sum) == *was {
                    return Ok(Some(new.clone()));
                }
                self.clash(if now.is_none() { Why::Gone } else { Why::Changed })?;
            }
            (Diff::Fields(f), Some(Value::Object(o))) => {
                let mut o = o.clone();
                self.fields(f, &mut o)?;
                return Ok(Some(Some(o.into())));
            }
            (Diff::Items(items), now) if now.is_none_or(|v| v.as_array().is_some_and(|a| ids(a).is_some())) => {
                let all = now.and_then(Value::as_array).cloned().unwrap_or_default();
                let list = self.items(items, all, |l, d, v| Ok(l.value(d, Some(v))?.flatten()))?;
                let gone = list.is_empty() && (items.none || now.is_none());
                return Ok(Some((!gone).then(|| list.into())));
            }
            (_, None) => self.clash(Why::Gone)?,
            _ => self.clash(Why::Changed)?,
        }
        Ok(None)
    }

    /// A short list with its changes. (Clips have their own, [`Laying::clips`].)
    fn items<C>(
        &mut self,
        items: &Items<C>,
        mut list: Vec<Value>,
        mut each: impl FnMut(&mut Laying, &C, &Value) -> Result<Option<Value>, Clash>,
    ) -> Result<Vec<Value>, Clash> {
        let place = |list: &[Value], id: &str| list.iter().position(|v| id_of(v).as_deref() == Some(id));
        for (id, was) in &items.gone {
            let Some(i) = place(&list, id) else { continue };
            self.inside(id, |l| if sum(&list[i]) == *was { Ok(()) } else { l.clash(Why::Changed) })?;
            if sum(&list[i]) == *was {
                list.remove(i);
            }
        }
        for (id, d) in &items.changed {
            self.inside(id, |l| {
                let Some(i) = place(&list, id) else { return l.clash(Why::Gone) };
                if let Some(v) = each(l, d, &list[i])? {
                    list[i] = v;
                }
                Ok(())
            })?;
        }
        for (after, v) in &items.added {
            let id = id_of(v).unwrap_or_default();
            match place(&list, &id) {
                Some(i) if list[i] == *v => {}
                Some(_) => self.inside(&id, |l| l.clash(Why::There))?,
                None => {
                    let at = after.as_ref().map_or(Some(0), |a| place(&list, a).map(|i| i + 1));
                    list.insert(at.unwrap_or(list.len()), v.clone());
                }
            }
        }
        if let Some(order) = &items.order {
            let name = |v: &Value| id_of(v).unwrap_or_default();
            list = in_order(list, name, order);
        }
        Ok(list)
    }

    fn project(&mut self, change: &Change, p: &Project) -> Result<Project, Clash> {
        let mut next = p.clone();
        if !change.fields.is_empty() {
            let mut own = own_fields(p);
            self.fields(&change.fields, &mut own)?;
            own.insert("media".into(), Value::Array(Vec::new()));
            own.insert("clips".into(), Value::Array(Vec::new()));
            let own: Project = self.read(own.into())?;
            next = Project { media: next.media, clips: next.clips, duration: next.duration, ..own };
        }
        self.inside("media", |l| l.media(&change.media, &mut next.media))?;
        self.inside("clips", |l| l.clips(&change.clips, &mut next.clips))?;
        Ok(next)
    }

    /// A value as the type it is of. (What somebody else sent may be anything.)
    fn read<T: DeserializeOwned>(&self, v: Value) -> Result<T, Clash> {
        serde_json::from_value(v).map_err(|e| {
            let error = ModelError::new(crate::error::Code::Unreadable, e.to_string());
            Clash { error: Some(Box::new(error)), ..Clash::new(&self.at, Why::Impossible) }
        })
    }

    fn media(&mut self, items: &Items<MediaDiff>, all: &mut Vec<Arc<Media>>) -> Result<(), Clash> {
        let place = |all: &[Arc<Media>], id: &str| all.iter().position(|m| m.id == *id);
        for (id, was) in &items.gone {
            let Some(i) = place(all, id) else { continue };
            let same = sum(&json(&*all[i])) == *was;
            if same {
                all.remove(i);
            } else {
                self.inside(id, |l| l.clash(Why::Changed))?;
            }
        }
        for (id, d) in &items.changed {
            self.inside(id, |l| {
                let Some(i) = place(all, id) else { return l.clash(Why::Gone) };
                let item = &all[i];
                let nested = match (&d.nested, &item.nested_project) {
                    (Some(c), Some(n)) => {
                        let mut n = l.inside("nestedProject", |l| l.project(c, n))?;
                        // (As a nest's length is kept when it is written back.)
                        n.duration = Some(n.timeline_end().max(n.frame_rate.frames(1)));
                        Some(Box::new(n))
                    }
                    (Some(_), None) => {
                        l.clash(Why::Gone)?;
                        None
                    }
                    (None, n) => n.clone(),
                };
                let mut new = if d.fields.is_empty() {
                    bare(item)
                } else {
                    let mut o = object(json(&bare(item)));
                    l.fields(&d.fields, &mut o)?;
                    l.read(o.into())?
                };
                if new.nested_project.is_none() {
                    new.nested_project = nested;
                }
                all[i] = Arc::new(new);
                Ok(())
            })?;
        }
        for (after, v) in &items.added {
            let new: Media = self.read(v.clone())?;
            match place(all, &new.id) {
                Some(i) if *all[i] == new => {}
                Some(_) => self.inside(&new.id, |l| l.clash(Why::There))?,
                None => {
                    let at = after.as_ref().map_or(Some(0), |a| place(all, a).map(|i| i + 1));
                    all.insert(at.unwrap_or(all.len()), Arc::new(new));
                }
            }
        }
        if let Some(order) = &items.order {
            *all = in_order(std::mem::take(all), |m| m.id.to_string(), order);
        }
        Ok(())
    }

    fn clips(&mut self, items: &Items<Diff>, all: &mut Clips) -> Result<(), Clash> {
        let mut gone: HashSet<&str> = HashSet::new();
        for (id, was) in &items.gone {
            let Some(c) = all.find(id) else { continue };
            if sum(&json(&**c)) == *was {
                gone.insert(id);
            } else {
                self.inside(id, |l| l.clash(Why::Changed))?;
            }
        }
        for (id, d) in &items.changed {
            self.inside(id, |l| {
                let Some(i) = all.position(id) else { return l.clash(Why::Gone) };
                if let Some(Some(v)) = l.value(d, Some(&json(&*all[i])))? {
                    let new: Clip = l.read(v)?;
                    all.set(i, Arc::new(new));
                }
                Ok(())
            })?;
        }
        if !gone.is_empty() {
            all.retain(|c| !gone.contains(c.id.as_str()));
        }
        // (Most new clips come at the end; only others need the whole list written again.)
        let mut between: Vec<(Option<&String>, Arc<Clip>)> = Vec::new();
        for (after, v) in &items.added {
            let new: Clip = self.read(v.clone())?;
            match all.find(&new.id) {
                Some(c) if **c == new => {}
                Some(_) => self.inside(&new.id, |l| l.clash(Why::There))?,
                None => {
                    let last = all.len().checked_sub(1).map(|i| all[i].id.as_str());
                    let there = after.as_ref().is_none_or(|a| all.position(a).is_some());
                    if between.is_empty() && (after.as_deref() == last || !there) {
                        all.push(Arc::new(new));
                    } else {
                        between.push((after.as_ref(), Arc::new(new)));
                    }
                }
            }
        }
        if !between.is_empty() {
            let mut list = all.to_vec();
            for (after, clip) in between {
                if list.iter().any(|c| c.id == clip.id) {
                    self.inside(&clip.id, |l| l.clash(Why::There))?;
                    continue;
                }
                let at = after.map_or(Some(0), |a| list.iter().position(|c| c.id == **a).map(|i| i + 1));
                list.insert(at.unwrap_or(list.len()), clip);
            }
            *all = Clips::from_vec(list);
        }
        if let Some(order) = &items.order {
            *all = Clips::from_vec(in_order(all.to_vec(), |c| c.id.to_string(), order));
        }
        Ok(())
    }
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

/// What with a nest is written back into its item by itself ([`crate::edit::nest::with_nest`]).
const OF_THE_NEST: [&str; 6] = ["duration", "fps", "width", "height", "audioChannels", "src"];

impl Change {
    /// What is to be done to `was` for it to be `now`. (Not the sequence's length, which follows.)
    pub fn between(was: &Project, now: &Project) -> Change {
        let mut out = Change::default();
        if !crate::edit::checks::header_eq(was, now) {
            out.fields = fields_between(&own_fields(was), &own_fields(now));
        }
        out.media = media_between(&was.media, &now.media);
        out.clips = clips_between(&was.clips, &now.clips);
        out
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
        let next = Laying { free: false, clashes: Vec::new(), at: Vec::new() }.project(self, p)?;
        settled(p, next).map_err(Clash::together)
    }

    /// `p` with as much of this done to it as nothing is in the way of, and what was. (Nothing of
    /// it when the rest does not go together.)
    pub fn as_far_as_free(&self, p: &ValidProject) -> (ValidProject, Vec<Clash>) {
        let mut l = Laying { free: true, clashes: Vec::new(), at: Vec::new() };
        let next = l.project(self, p).and_then(|next| settled(p, next).map_err(Clash::together));
        match next {
            Ok(next) => (next, l.clashes),
            Err(e) => {
                l.clashes.push(e);
                (p.clone(), l.clashes)
            }
        }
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
        gone || self.media.changed.iter().any(|(m, d)| m == id && d.fields.contains_key("nestedProject"))
    }
}

fn media_between(was: &[Arc<Media>], now: &[Arc<Media>]) -> Items<MediaDiff> {
    let same = |a: &Arc<Media>, b: &Arc<Media>| Arc::ptr_eq(a, b) || a == b;
    let mut out = Items::default();
    if was.len() == now.len() && was.iter().zip(now).all(|(a, b)| same(a, b)) {
        return out;
    }
    let old: HashMap<&str, &Arc<Media>> = was.iter().map(|m| (m.id.as_str(), m)).collect();
    let new: HashSet<&str> = now.iter().map(|m| m.id.as_str()).collect();
    let gone = was.iter().filter(|m| !new.contains(m.id.as_str()));
    out.gone = gone.map(|m| (m.id.to_string(), sum(&json(&**m)))).collect();
    for (i, m) in now.iter().enumerate() {
        let Some(o) = old.get(m.id.as_str()) else {
            out.added.push((i.checked_sub(1).map(|i| now[i].id.to_string()), json(&**m)));
            continue;
        };
        if same(o, m) {
            continue;
        }
        let (mut a, mut b) = (object(json(&bare(o))), object(json(&bare(m))));
        let mut d = MediaDiff::default();
        match (&o.nested_project, &m.nested_project) {
            (Some(x), Some(y)) => d.nested = Some(Change::between(x, y)).filter(|c| !c.is_empty()).map(Box::new),
            (x, y) => {
                a.extend(x.iter().map(|n| ("nestedProject".into(), json(n))));
                b.extend(y.iter().map(|n| ("nestedProject".into(), json(n))));
            }
        }
        d.fields = fields_between(&a, &b);
        if d != MediaDiff::default() {
            out.changed.push((m.id.to_string(), d));
        }
    }
    let names = |all: &[Arc<Media>]| all.iter().map(|m| m.id.to_string()).collect::<Vec<_>>();
    out.order = order_between(&names(was), &names(now));
    out
}

fn clips_between(was: &Clips, now: &Clips) -> Items<Diff> {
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
            Some(o) => out.changed.extend(diff(Some(&json(&**o)), Some(&json(&**c))).map(|d| (c.id.to_string(), d))),
            None => drop(added.insert(&c.id)),
        }
    }
    // (In the order they were in: the same for the same two states.)
    let gone = was.iter().filter(|c| old.contains_key(c.id.as_str()));
    out.gone = gone.map(|c| (c.id.to_string(), sum(&json(&**c)))).collect();
    if !added.is_empty() {
        let before = std::iter::once(None).chain(now.iter().map(Some));
        let new = now.iter().zip(before).filter(|(c, _)| added.contains(c.id.as_str()));
        out.added = new.map(|(c, before)| (before.map(|b| b.id.to_string()), json(&**c))).collect();
    }
    let kept = was.iter().filter(|c| !old.contains_key(c.id.as_str())).map(|c| &c.id);
    if !kept.eq(now.iter().filter(|c| !added.contains(c.id.as_str())).map(|c| &c.id)) {
        out.order = Some(now.iter().map(|c| c.id.to_string()).collect());
    }
    out
}
