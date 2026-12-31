//! What others did since an agent was last answered. An agent works from what it has read, which
//! may be old by the time it acts: a cut meant for a clip that has moved would hit another one.

use std::collections::BTreeSet;

use serde_json::Value;
use splice_model::change::{Change, Does, Thing};
use splice_model::{Time, ValidProject};
use splice_together::words::{Did, Place, inside};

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

/// Something that was changed.
struct Touched {
    /// Which of [`News::did`] did it.
    by: usize,
    nests: Vec<String>,
    id: String,
    /// The stretch of the timeline that is not as it was.
    span: Option<(Time, Time)>,
}

#[derive(Default)]
pub(super) struct News {
    did: Vec<Did>,
    touched: Vec<Touched>,
    /// There were more than can be told apart.
    more: usize,
}

type Span = (Time, Time);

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
            let (id, span) = match (thing, does) {
                (Thing::Field(_), _) => return,
                (Thing::Media(id), _) => (id, None),
                (Thing::Clip(id), Does::Changed(fields)) if !fields.iter().any(|f| WHERE.contains(f)) => (id, None),
                (Thing::Clip(id), _) => (id, both(span(was, nests, id), span(now, nests, id))),
            };
            let nests = nests.iter().map(|n| n.to_string()).collect();
            self.touched.push(Touched { by, nests, id: id.into(), span });
        });
    }

    /// What of it a call with `args` is about, made in the sequence inside `nests`: who did what.
    pub fn concerns(&self, args: &Value, nests: &[String]) -> Option<String> {
        if self.more > 0 {
            return Some("very many things".into());
        }
        let mut about = About::default();
        about.read(args, "");
        let meets = |t: &&Touched| {
            about.names.contains(&t.id)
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

    /// All of it in words, once: it is no news from then on.
    pub fn tell(&mut self) -> Option<String> {
        let all = std::mem::take(self);
        let n = all.did.len() + all.more;
        if n == 0 {
            return None;
        }
        let first = all.did.len().saturating_sub(TOLD);
        let mut out = String::from("Since your last call others have changed the project:");
        if n > TOLD.min(all.did.len()) {
            out.push_str(&format!("\n- ({} changes before these)", n - (all.did.len() - first)));
        }
        for d in &all.did[first..] {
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
