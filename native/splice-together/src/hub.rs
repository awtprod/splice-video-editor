//! The state that counts, and who works on it. It does nothing by itself: it takes what a member
//! says and gives back what is to be said to whom ([`crate::session`] sees to that).

use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use splice_model::change::{Change, Does, Thing, Whole};
use splice_model::{Time, ValidProject};

use crate::seat;
use crate::words::{self, Ask, Claim, Did, HOST, Member, Place, Tell, Welcome, Who};

/// The most members at once.
pub const MEMBERS: usize = 32;
/// The most claims a member has.
const CLAIMS: usize = 20;
/// How much of what was done is told to who joins later.
const TOLD: usize = 60;
/// A claim ends when nothing has been heard of who has it for this long; or of who has lost the
/// line, for this one: they come back soon or not at all.
const CLAIM_ENDS: Duration = Duration::from_secs(600);
const COMES_BACK: Duration = Duration::from_secs(120);
/// How many of a member's changes are remembered: more are not on their way at once.
const REMEMBERED: usize = seat::ON_THEIR_WAY;
/// How much of what the members say waits while the host holds them up: more than all of them can
/// have on their way.
const HELD: usize = MEMBERS * REMEMBERED * 2;
/// How often somebody may ask for the whole project again, and in what time.
const AGAIN: (usize, Duration) = (8, Duration::from_secs(60));

/// Who is to hear something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    One(Who),
    /// Everybody but them.
    Others(Who),
    All,
    /// Them, as the last thing they hear.
    Last(Who),
}

/// What is to be said, in order.
pub type Say = Vec<(To, Tell)>;

struct Seated {
    member: Member,
    /// The number they came in with, which their pass is for.
    first: Who,
    /// When something was last heard of them.
    heard: Instant,
    /// The numbers of their latest changes that count.
    taken: VecDeque<u64>,
    /// When they have asked for the whole project.
    again: VecDeque<Instant>,
}

impl Seated {
    fn new(member: Member, now: Instant) -> Seated {
        Seated { first: member.id, member, heard: now, taken: VecDeque::new(), again: VecDeque::new() }
    }
}

pub struct Hub {
    state: ValidProject,
    revision: u64,
    /// What ids made in this session begin with, before the member's number.
    tag: String,
    members: Vec<Seated>,
    /// Who has lost the line and may come back.
    lost: Vec<Seated>,
    /// What the others have said since the host holds them up ([`Ask::Hold`]).
    held: Option<Vec<(Who, Ask)>>,
    next: Who,
    did: VecDeque<Did>,
    claims: Vec<Claim>,
    next_claim: u32,
    /// Agents are let in.
    pub agents: bool,
    file: Option<String>,
}

impl Hub {
    /// A hub for the project `state`, which `host` shares. `tag`: a few letters no other session has.
    pub fn new(state: ValidProject, host: &str, tag: &str, file: Option<String>, now: Instant) -> Hub {
        let host = Member { id: HOST, name: words::name(host), agent: false, place: Place::default() };
        Hub {
            state,
            revision: 0,
            tag: tag.into(),
            members: vec![Seated::new(host, now)],
            lost: Vec::new(),
            held: None,
            next: HOST + 1,
            did: VecDeque::new(),
            claims: Vec::new(),
            next_claim: 1,
            agents: false,
            file,
        }
    }

    pub fn state(&self) -> &ValidProject {
        &self.state
    }

    pub fn members(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().map(|s| &s.member)
    }

    fn member(&self, who: Who) -> Option<&Member> {
        self.members().find(|m| m.id == who)
    }

    fn everybody(&self) -> Tell {
        Tell::Members(self.members().cloned().collect())
    }

    /// `name`, or that with a number: two of one name could not be told apart.
    fn free_name(&self, name: &str, who: Who) -> String {
        let name = words::name(name);
        let taken = |n: &String| self.members().any(|m| m.id != who && m.name == *n);
        let numbered = (2..).map(|n| format!("{name} {n}"));
        std::iter::once(name.clone()).chain(numbered).find(|n| !taken(n)).unwrap_or(name)
    }

    /// Lets somebody in.
    pub fn come(&mut self, name: &str, agent: bool, now: Instant) -> Result<(Who, Say), String> {
        self.room_for(agent, MEMBERS)?;
        let member = Member { id: self.next, name: name.into(), agent, place: Place::default() };
        Ok(self.seat(Seated::new(member, now), now))
    }

    /// Whether another one can be let in, where fewer than `most` are in already.
    fn room_for(&self, agent: bool, most: usize) -> Result<(), String> {
        if agent && !self.agents {
            return Err("AI agents are not let into this project. The person who shares it can allow it in Splice: \
                        Window, Work together."
                .into());
        }
        if self.members.len() >= most {
            return Err(format!("There are {MEMBERS} in this project already: no more can join."));
        }
        Ok(())
    }

    /// Lets back in who came as member `first` and lost the line. (That may not be known here yet;
    /// and they may not know that they were let back in before, if that line was lost as well.) They
    /// have another number from then on, and what they have taken on is still theirs.
    pub fn come_back(&mut self, first: Who, now: Instant) -> Result<(Who, Say), String> {
        self.forget_lost(now);
        let of = |all: &[Seated]| all.iter().position(|s| s.first == first && first != HOST);
        let (seated, lost) = (of(&self.members), of(&self.lost));
        let from = if seated.is_some() { &self.members } else { &self.lost };
        let i = seated.or(lost).ok_or("You are not a member of this project any more: ask for an invitation.")?;
        // (Who is not let in just now may be in a moment. Who is known to be in has a place.)
        self.room_for(from[i].member.agent, if seated.is_some() { usize::MAX } else { MEMBERS })?;
        let s = if seated.is_some() { self.members.remove(i) } else { self.lost.remove(i) };
        Ok(self.seat(s, now))
    }

    /// The number that who came as member `first` has now, unless it is known that their line is lost.
    pub fn is_now(&self, first: Who) -> Option<Who> {
        self.members.iter().find(|s| s.first == first).map(|s| s.member.id)
    }

    fn seat(&mut self, mut s: Seated, now: Instant) -> (Who, Say) {
        let (was, id) = (s.member.id, self.next);
        self.next += 1;
        (s.member.id, s.member.name, s.heard) = (id, self.free_name(&s.member.name, id), now);
        self.members.push(s);
        self.claims.iter_mut().filter(|c| c.who == was).for_each(|c| c.who = id);
        let hello = Tell::Welcome(self.welcome(id));
        let mut say = vec![(To::One(id), hello), (To::Others(id), self.everybody())];
        if self.claims.iter().any(|c| c.who == id) {
            say.push((To::Others(id), Tell::Claims(self.claims.clone())));
        }
        (id, say)
    }

    fn welcome(&self, who: Who) -> Box<Welcome> {
        let taken = self.members.iter().find(|s| s.member.id == who).map(|s| s.taken.iter().copied().collect());
        Box::new(Welcome {
            you: who,
            ids: if who == HOST { "id-".into() } else { format!("{}-{who}-", self.tag) },
            revision: self.revision,
            project: Whole::of(&self.state),
            members: self.members().cloned().collect(),
            claims: self.claims.clone(),
            did: self.did.iter().cloned().collect(),
            file: self.file.clone(),
            taken: taken.unwrap_or_default(),
            pass: String::new(),
        })
    }

    /// The line to somebody is lost. For a while they can come back, and what they have taken on
    /// is still theirs.
    pub fn lose(&mut self, who: Who, now: Instant) -> Say {
        let Some(i) = self.members.iter().position(|s| s.member.id == who) else { return Vec::new() };
        let mut s = self.members.remove(i);
        s.heard = now;
        if self.lost.len() >= MEMBERS {
            self.lost.remove(0);
        }
        self.lost.push(s);
        vec![(To::All, self.everybody())]
    }

    /// Who does not come back after all is gone.
    fn forget_lost(&mut self, now: Instant) {
        self.lost.retain(|s| now.duration_since(s.heard) <= COMES_BACK);
    }

    /// Somebody is gone, by themselves or not, and does not come back with their pass.
    pub fn leave(&mut self, who: Who) -> Say {
        let mut gone = false;
        for all in [&mut self.members, &mut self.lost] {
            gone |= all.extract_if(.., |s| s.member.id == who).count() > 0;
        }
        if !gone {
            return Vec::new();
        }
        let mut say = self.release(|c| c.who == who);
        say.push((To::All, self.everybody()));
        say
    }

    /// Ends the claims that `ends` picks out.
    fn release(&mut self, ends: impl Fn(&Claim) -> bool) -> Say {
        let had = self.claims.len();
        self.claims.retain(|c| !ends(c));
        if self.claims.len() == had { Vec::new() } else { vec![(To::All, Tell::Claims(self.claims.clone()))] }
    }

    /// Has somebody leave who says more than can be followed.
    fn let_go(&mut self, who: Who) -> Say {
        let mut say = vec![(To::Last(who), Tell::Over("The shared project cannot be followed.".into()))];
        say.extend(self.leave(who));
        say
    }

    /// Takes what `who` says.
    pub fn take(&mut self, who: Who, ask: Ask, now: Instant) -> Say {
        let Some(seated) = self.members.iter_mut().find(|s| s.member.id == who) else { return Vec::new() };
        seated.heard = now;
        // (Where somebody is can be told all the same, and that they give up what they have taken on.)
        let waits = who != HOST && !matches!(ask, Ask::Place(_) | Ask::Release(_) | Ask::Bye);
        if let Some(held) = self.held.as_mut().filter(|_| waits) {
            if held.len() >= HELD {
                return self.let_go(who);
            }
            held.push((who, ask));
            return Say::new();
        }
        self.forget_lost(now);
        let heard = self.members.iter().filter(|s| now.duration_since(s.heard) <= CLAIM_ENDS);
        let there: Vec<Who> = heard.chain(&self.lost).map(|s| s.member.id).collect();
        let mut say = self.release(|c| !there.contains(&c.who));
        say.extend(match ask.tidied() {
            Ask::Change { n, change, said, apart } => self.change(who, n, change, said, apart),
            Ask::Place(place) => {
                if let Some(s) = self.members.iter_mut().find(|s| s.member.id == who) {
                    s.member.place = place.clone();
                }
                vec![(To::Others(who), Tell::Place(who, place))]
            }
            Ask::Again => {
                let asked = self.members.iter_mut().find(|s| s.member.id == who).map(|s| &mut s.again);
                let often = asked.is_some_and(|all| {
                    all.retain(|t| now.duration_since(*t) < AGAIN.1);
                    all.push_back(now);
                    all.len() > AGAIN.0
                });
                if often {
                    // (Each time is the whole project: that would be all the hub does.)
                    self.let_go(who)
                } else {
                    vec![(To::One(who), Tell::Welcome(self.welcome(who)))]
                }
            }
            Ask::Save => vec![(To::One(HOST), Tell::Save(who))],
            Ask::Claim(c) => self.claim(who, c),
            Ask::Release(which) => self.release(|c| c.who == who && which.is_none_or(|id| id == c.id)),
            Ask::Name(name) => {
                let name = self.free_name(&name, who);
                if let Some(s) = self.members.iter_mut().find(|s| s.member.id == who) {
                    s.member.name = name;
                }
                vec![(To::All, self.everybody())]
            }
            Ask::Bye => self.leave(who),
            // What only the host says.
            Ask::Hold(true) if who == HOST => {
                self.held.get_or_insert_default();
                vec![(To::One(HOST), Tell::Held)]
            }
            Ask::Hold(false) if who == HOST => {
                let held = self.held.take().unwrap_or_default();
                held.into_iter().flat_map(|(who, ask)| self.take(who, ask, now)).collect()
            }
            Ask::Saved(how) if who == HOST => vec![(To::All, Tell::Saved(how))],
            Ask::File(file) if who == HOST => {
                self.file.clone_from(&file);
                vec![(To::Others(HOST), Tell::File(file))]
            }
            // (Also who has just lost the line.)
            Ask::Remove(other) if who == HOST && other != HOST => {
                let mut say = vec![(To::Last(other), Tell::Removed)];
                say.extend(self.leave(other));
                say
            }
            Ask::Saved(_) | Ask::File(_) | Ask::Remove(_) | Ask::Hold(_) => Vec::new(),
        });
        say
    }

    fn change(&mut self, who: Who, n: u64, mut change: Box<Change>, said: String, apart: bool) -> Say {
        let refuse = |why: String| vec![(To::One(who), Tell::Refused { n, why })];
        let Some(Member { name, agent, .. }) = self.member(who).cloned() else { return Vec::new() };
        let (next, clashes) = seat::lay(&change, apart, &self.state);
        if let Some(clash) = clashes.first() {
            *change = Change::between(&self.state, &next);
            if change.is_empty() {
                return refuse(seat::in_the_way(clash, &self.state));
            }
        }
        if agent && let Some(why) = self.claimed(who, &change, &next) {
            return refuse(why);
        }
        let what = if said.is_empty() { words::told(&change, &self.state, &next) } else { said };
        self.state = next;
        self.revision += 1;
        if let Some(s) = self.members.iter_mut().find(|s| s.member.id == who) {
            s.taken.push_back(n);
            if s.taken.len() > REMEMBERED {
                s.taken.pop_front();
            }
        }
        let did = Did { who, name, agent, what };
        self.did.push_back(did.clone());
        if self.did.len() > TOLD {
            self.did.pop_front();
        }
        let revision = self.revision;
        // (Who did it first: they wait for the word.)
        vec![
            (To::One(who), Tell::Taken { n, revision, did: did.clone() }),
            (To::Others(who), Tell::Changed { revision, change, did }),
        ]
    }

    /// Why somebody's change is not theirs to make, `next` being the project with it: another has
    /// taken on what it touches.
    fn claimed(&self, who: Who, change: &Change, next: &ValidProject) -> Option<String> {
        let others: Vec<&Claim> = self.claims.iter().filter(|c| c.who != who).collect();
        if others.is_empty() {
            return None;
        }
        let whose = |c: &Claim| {
            let mut all = self.members.iter().chain(&self.lost).map(|s| &s.member);
            all.find(|m| m.id == c.who).map_or("somebody", |m| &m.name)
        };
        let not_yours = |thing: String, c: &Claim| {
            format!(
                "Nothing was done. {thing} belongs to work that {} has taken on: {}. Work elsewhere, or \
                 try again when they have released it (work_together says what is taken).",
                whose(c),
                c.what
            )
        };
        if let Some(c) = others.iter().find(|c| self.ends_claimed_nest(change, next, &c.nests)) {
            return Some(not_yours("A nested sequence in it".into(), c));
        }
        let mut found = None;
        change.each(&mut |nests, thing, does| {
            let Thing::Clip(id) = thing else { return };
            let of = |c: &&&Claim| {
                let within = |p: &ValidProject| {
                    let clip = words::inside(p, nests)?.clips.find(id)?;
                    Some(c.span.is_some_and(|(from, to)| clip.start < to && clip.end() > from))
                };
                // (Where it was, and where it comes to.)
                let spans = c.nests.iter().map(String::as_str).eq(nests.iter().copied())
                    && [&self.state, next].into_iter().any(|p| within(p) == Some(true));
                spans || c.clips.iter().any(|k| k == id)
            };
            if found.is_none() {
                found = others.iter().find(of).map(|c| (*c, id.to_string(), does == Does::Made));
            }
        });
        let (claim, id, made) = found?;
        Some(not_yours(if made { "The place of a new clip".into() } else { format!("Clip {id}") }, claim))
    }

    /// Whether `change` takes away the sequence inside `nests`, or a clip that shows it (which can also be
    /// there still, with something else in it), `next` being the project with it.
    fn ends_claimed_nest(&self, change: &Change, next: &ValidProject, nests: &[String]) -> bool {
        nests.iter().enumerate().any(|(depth, nest)| {
            let around = &nests[..depth];
            let shows = |p| {
                let shows = words::inside(p, around).map(|p| words::showing(p, nest)).unwrap_or_default();
                shows.into_iter().map(|c| &*c.id).collect::<HashSet<&str>>()
            };
            let mut ends = !shows(&self.state).is_subset(&shows(next));
            change.each(&mut |at, thing, does| {
                let of = matches!(thing, Thing::Media(id) if id == nest)
                    && around.iter().map(String::as_str).eq(at.iter().copied());
                ends |= of && matches!(does, Does::Gone)
                    || of && matches!(&does, Does::Changed(fields) if fields.contains(&"nestedProject"));
            });
            ends
        })
    }

    fn claim(&mut self, who: Who, mut c: Claim) -> Say {
        let answer = |a: Result<u32, String>| vec![(To::One(who), Tell::Claimed(a))];
        let whole = c.span.is_none_or(|(from, to)| from < to && from >= Time::ZERO);
        if !whole || c.clips.is_empty() && c.span.is_none() {
            return answer(Err("Name clips, or a stretch of the timeline that ends after it begins.".into()));
        }
        let Some(p) = words::inside(&self.state, &c.nests) else {
            return answer(Err("The nested sequence is not there any more.".into()));
        };
        if let Some(id) = c.clips.iter().find(|id| p.clips.find(id).is_none()) {
            return answer(Err(format!("There is no clip {id}.")));
        }
        if self.claims.iter().filter(|o| o.who == who).count() >= CLAIMS {
            return answer(Err(format!("You have {CLAIMS} already: release what you are done with.")));
        }
        let meets = |o: &&Claim| {
            let both = |a: Option<(Time, Time)>, b: Option<(Time, Time)>| match (a, b) {
                (Some(a), Some(b)) => a.0 < b.1 && b.0 < a.1,
                _ => false,
            };
            let on = |span: Option<(Time, Time)>, clips: &[String]| {
                let of = |id: &String| p.clips.find(id).map(|c| (c.start, c.end()));
                clips.iter().any(|id| both(span, of(id)))
            };
            o.nests == c.nests
                && (o.clips.iter().any(|id| c.clips.contains(id))
                    || both(o.span, c.span)
                    || on(o.span, &c.clips)
                    || on(c.span, &o.clips))
        };
        if let Some(o) = self.claims.iter().filter(|o| o.who != who).find(meets) {
            let whose = self.member(o.who).map_or("Somebody", |m| &m.name);
            return answer(Err(format!("{whose} has taken that on already: {}.", o.what)));
        }
        (c.id, c.who) = (self.next_claim, who);
        self.next_claim += 1;
        let id = c.id;
        self.claims.push(c);
        // (The list first: with the answer they know that it is in there.)
        let mut say = vec![(To::All, Tell::Claims(self.claims.clone()))];
        say.extend(answer(Ok(id)));
        say
    }
}
