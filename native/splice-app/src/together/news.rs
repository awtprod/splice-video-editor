//! What others did since an agent last looked. An agent works from what it has read, which may be
//! old by the time it acts: a cut meant for a clip that has moved would hit another one.
//!
//! It is told in words with its next answer, whatever that is about. But only when it has looked at
//! the project since is a call taken to know of it: several may have been thought of at once, from
//! the same old picture.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use serde_json::Value;
use splice_model::change::{Change, Does, Thing};
use splice_model::schema::Project;
use splice_model::{Time, ValidProject};
use splice_together::words::{Did, HOST, Place, inside};

/// The most changes and things told apart: with more, everything counts as changed.
const CHANGES: usize = 500;
const THINGS: usize = 20_000;
/// How many changes are told in words.
const TOLD: usize = 8;
/// The most clips an agent is shown to work on.
const CLIPS: usize = 200;

/// The fields of a clip that say where it is.
const WHERE: [&str; 5] = ["start", "duration", "track", "in", "speed"];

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

/// Something that was changed.
struct Touched {
    /// Which of [`News::did`] did it.
    by: usize,
    nests: Vec<String>,
    id: String,
    /// The stretch of the timeline that is not as it was.
    span: Option<(Time, Time)>,
    /// Whatever the agent would do now is about it.
    all: bool,
}

/// How much of the news there was at some time.
#[derive(Clone, Copy, Default)]
struct Until {
    did: usize,
    more: usize,
}

#[derive(Default)]
pub(super) struct News {
    did: Vec<Did>,
    touched: Vec<Touched>,
    /// There were more than can be told apart.
    more: usize,
    /// How many of all of them have been told in words.
    told: usize,
    /// What a look that is under way shows, and what the last one did, with when it was answered.
    looks: Option<Until>,
    looked: Option<(Instant, Until)>,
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
        "trackState" => maps(both.map(|p| serde_json::to_value(&p?.track_state).ok())),
        "trackMix" => maps(both.map(|p| serde_json::to_value(&p?.track_mix).ok())),
        _ => vec![field.into()],
    }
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
    spans: Vec<(f64, f64)>,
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
                let ends =
                    times.fold(None, |s: Option<(f64, f64)>, t| Some(s.map_or((t, t), |(a, b)| (a.min(t), b.max(t)))));
                self.spans.extend(ends);
                fields.iter().for_each(|(k, v)| self.read(v, k));
            }
            _ => {}
        }
    }
}

impl News {
    /// Notes what somebody did to the project, which was `was` before and is `now`.
    pub fn add(&mut self, change: &Change, did: &Did, was: &ValidProject, now: &ValidProject) {
        if self.did.len() >= CHANGES || self.touched.len() >= THINGS {
            self.more += 1;
            return;
        }
        let by = self.did.len();
        self.did.push(did.clone());
        change.each(&mut |nests, thing, does| {
            let mut touch = |id: String, span| {
                let nests = nests.iter().map(|n| n.to_string()).collect();
                self.touched.push(Touched { by, nests, id, span, all: false });
            };
            match (thing, does) {
                (Thing::Field(name), _) => {
                    let parts = parts_of(name, inside(was, nests), inside(now, nests));
                    parts.into_iter().for_each(|id| touch(id, None));
                }
                (Thing::Media(id), _) => touch(id.into(), None),
                (Thing::Clip(id), does) => {
                    let of = |p| inside(p, nests).and_then(|p| p.clips.find(id));
                    let markers = |p| of(p).and_then(|c| c.markers.as_ref());
                    let marked = matches!(&does, Does::Changed(fields) if fields.contains(&"markers"));
                    if marked {
                        let ids = unlike(markers(was), markers(now), |m| m.id.as_deref());
                        ids.into_iter().for_each(|id| touch(id, None));
                    }
                    let stays = matches!(&does, Does::Changed(fields) if !fields.iter().any(|f| WHERE.contains(f)));
                    touch(id.into(), if stays { None } else { both(span(was, nests, id), span(now, nests, id)) });
                }
            }
        });
    }

    /// The nested sequence an agent had open, `name`, is gone: it is in the one around it now.
    pub fn left(&mut self, name: &str) {
        let what = format!("the nested sequence “{name}” that you had open is gone. The one around it is open now");
        let by = self.did.len();
        self.did.push(Did { who: HOST, name: "Splice".into(), agent: false, what });
        self.touched.push(Touched { by, nests: Vec::new(), id: String::new(), span: None, all: true });
    }

    /// A call begins that was sent at `came`: what a look had shown by then is no news to it, nor to
    /// any after it. `looks`: it is a look itself.
    pub fn call(&mut self, came: Instant, looks: bool) {
        if let Some((_, seen)) = self.looked.take_if(|(at, _)| came > *at) {
            self.did.drain(..seen.did);
            self.touched.retain_mut(|t| {
                let new = t.by >= seen.did;
                t.by = t.by.saturating_sub(seen.did);
                new
            });
            self.more -= seen.more;
            self.told = self.told.saturating_sub(seen.did + seen.more);
        }
        self.looks = looks.then_some(Until { did: self.did.len(), more: self.more });
    }

    /// The look that is under way, if there is one, has been answered.
    pub fn looked(&mut self) {
        if let Some(seen) = self.looks.take() {
            self.looked = Some((Instant::now(), seen));
        }
    }

    /// What of it a call of `tool` with `args` is about, made in the sequence inside `nests`: who did
    /// what. `changes`: it would change something, not only go somewhere.
    pub fn concerns(&self, tool: &str, args: &Value, nests: &[String], changes: bool) -> Option<String> {
        if self.more > 0 && changes {
            return Some("very many things".into());
        }
        let about = if changes { About::of(tool, args) } else { About::default() };
        let meets = |t: &&Touched| {
            t.all
                || about.names.contains(&t.id)
                || t.nests == nests
                    && t.span.is_some_and(|(a, b)| {
                        about.spans.iter().any(|(from, to)| *from <= b.as_secs_f64() && a.as_secs_f64() <= *to)
                    })
        };
        let by: BTreeSet<usize> = self.touched.iter().filter(meets).map(|t| t.by).collect();
        let last = by.iter().next_back()?;
        let more = if by.len() > 1 { format!(", and {} more like it", by.len() - 1) } else { String::new() };
        let did = &self.did[*last];
        Some(format!("{}: {}{more}", super::who(did), did.what))
    }

    /// What has not been told in words yet.
    pub fn tell(&mut self) -> Option<String> {
        let n = self.did.len() + self.more - self.told;
        if n == 0 {
            return None;
        }
        let new = &self.did[self.told.min(self.did.len())..];
        let new = &new[new.len().saturating_sub(TOLD)..];
        let mut out = String::from("Since your last call others have changed the project:");
        if n > new.len() {
            out.push_str(&format!("\n- ({} changes more)", n - new.len()));
        }
        self.told += n;
        for d in new {
            out.push_str(&format!("\n- {}: {}", super::who(d), d.what));
        }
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

    #[test]
    fn it_is_news_until_a_look_that_showed_it_was_answered_before_the_call_was_sent() {
        let (a, b) = (project(&[("c1", "One"), ("c2", "Two")], 1.0), project(&[("c1", "Uno"), ("c2", "Two")], 0.5));
        let mut news = News::default();
        let add = |news: &mut News, n| news.add(&Change::between(&a, &b), &note(n), &a, &b);
        let about = |news: &News, id: &str| news.concerns("change_caption", &json!({ "caption": id }), &[], true);
        let (early, tick) = (Instant::now(), || std::thread::sleep(Duration::from_millis(2)));
        add(&mut news, 1);
        assert!(about(&news, "c1").is_some_and(|w| w.contains("Ann: work 1")) && about(&news, "c2").is_none());
        let track = |news: &News, t: &str| news.concerns("set_track", &json!({ "track": t }), &[], true).is_some();
        assert!(track(&news, "A1") && !track(&news, "V1") && !track(&news, "A2"));
        // (That is about the track, not about what is put on it.)
        assert!(news.concerns("add_clip", &json!({ "track": "A1" }), &[], true).is_none());

        // Told in words once, which is no look; and something comes while the look is under way.
        assert!(news.tell().is_some_and(|t| t.contains("work 1")) && news.tell().is_none());
        news.call(Instant::now(), true);
        add(&mut news, 2);
        assert!(about(&news, "c1").is_some());
        news.looked();
        tick();
        // Sent before the answer to that look, a call cannot know what it showed.
        news.call(early, false);
        assert_eq!(news.touched.iter().map(|t| t.by).collect::<BTreeSet<_>>(), [0, 1].into());
        news.call(Instant::now(), false);
        assert!(about(&news, "c1").is_some_and(|w| w.contains("work 2")));
        assert!(news.tell().is_some_and(|t| t.contains("work 2") && !t.contains("work 1")));
        news.call(Instant::now(), true);
        news.looked();
        tick();
        news.call(Instant::now(), false);
        assert!(about(&news, "c1").is_none() && news.touched.is_empty() && news.did.is_empty());
        assert!(news.tell().is_none());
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
                "media": [{ "id": "m", "name": "A", "src": "/a.mov", "type": "video", "duration": 60 }] });
            let read = splice_model::migrate::import_reference(&v, Default::default());
            read.and_then(|i| i.valid()).expect("valid")
        };
        let (a, b) = (project(1920, "One"), project(1280, "Uno"));
        let mut news = News::default();
        news.add(&Change::between(&a, &b), &note(1), &a, &b);
        let about = |tool: &str, args: Value| news.concerns(tool, &args, &[], true).is_some();
        assert!(about("set_sequence", json!({ "width": 1080 })) && !about("set_marks", json!({ "clear": true })));
        assert!(
            about("change_marker", json!({ "marker": "k1" })) && !about("change_marker", json!({ "marker": "k2" }))
        );
        // (It is still where it was, but not what it was.)
        assert!(about("set_clip", json!({ "clip": "a" })) && !about("split", json!({ "at": [1.0] })));
    }

    #[test]
    fn more_than_can_be_told_apart_is_about_everything_until_the_next_look() {
        let (a, b) = (project(&[("c1", "One")], 1.0), project(&[("c1", "Uno")], 1.0));
        let mut news = News::default();
        (0..CHANGES + 7).for_each(|n| news.add(&Change::between(&a, &b), &note(n), &a, &b));
        assert!(news.concerns("split", &json!({ "at": [1.0] }), &[], true).is_some());
        assert!(news.concerns("go_to", &json!({ "at": 1.0 }), &[], false).is_none());
        let told = news.tell().expect("told");
        assert!(told.lines().count() == TOLD + 2 && told.contains("(499 changes more)"), "{told}");
        // A nest that is gone is told however many there were, and stops whatever is not a look.
        news.left("Inside");
        assert!(news.concerns("go_to", &json!({ "at": 1.0 }), &[], false).is_some_and(|w| w.contains("“Inside”")));
        news.call(Instant::now(), true);
        news.looked();
        std::thread::sleep(Duration::from_millis(2));
        news.call(Instant::now(), false);
        assert!(news.more == 0 && news.concerns("split", &json!({ "at": [1.0] }), &[], true).is_none());
        assert!(news.concerns("go_to", &json!({}), &[], false).is_none() && news.tell().is_none());
    }
}
