//! Several people at one project over a line that is slow: whatever they do and whenever it
//! arrives, all of them end with the same project, and nobody's work goes without a word.

mod common;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use common::{Dice, alike, anything, delete, editor, film, film_and_camera, nested, opacity, put, title, volume};
use serde_json::json;
use splice_model::edit::captions::{self, CaptionPatch};
use splice_model::edit::session::Editor;
use splice_model::schema::Project;
use splice_model::{Time, ValidProject};
use splice_together::hub::{Hub, Say, To};
use splice_together::seat::Seat;
use splice_together::words::{Ask, HOST, Tell, Who};

struct Person {
    editor: Editor,
    seat: Seat,
    /// The number they came in with.
    first: Who,
    /// What is on its way to them, and from them.
    to: VecDeque<Tell>,
    from: VecDeque<Ask>,
    told: Vec<String>,
}

struct Room {
    hub: Hub,
    people: Vec<Person>,
    /// How much the hub has heard.
    heard: usize,
}

impl Room {
    fn new(p: &ValidProject, others: usize) -> Room {
        let now = Instant::now();
        let mut hub = Hub::new(p.clone(), "Host", "t", None, now);
        let person = |me: Who, ids: &str| Person {
            editor: editor(p, ids),
            seat: Seat::new(me, p.clone()),
            to: VecDeque::new(),
            from: VecDeque::new(),
            told: Vec::new(),
            first: me,
        };
        let mut people = vec![person(HOST, "id-")];
        for i in 0..others {
            let (who, say) = hub.come(&format!("Guest {i}"), false, now).expect("let in");
            let Some((To::One(_), Tell::Welcome(w))) = say.first() else { panic!("no welcome") };
            people.push(person(who, &w.ids));
        }
        Room { hub, people, heard: 0 }
    }

    fn deliver(&mut self, say: Say) {
        for (to, tell) in say {
            for p in &mut self.people {
                let meant = match to {
                    To::One(w) | To::Last(w) => w == p.seat.me,
                    To::Others(w) => w != p.seat.me,
                    To::All => true,
                };
                if meant {
                    p.to.push_back(tell.clone());
                }
            }
        }
    }

    /// The hub hears one thing of somebody.
    fn hub_hears(&mut self, i: usize) -> bool {
        let Some(ask) = self.people[i].from.pop_front().map(sent) else { return false };
        self.heard += 1;
        let who = self.people[i].seat.me;
        let say = self.hub.take(who, ask, Instant::now());
        self.deliver(say);
        true
    }

    /// Somebody hears one thing, as the editor does it.
    fn hears(&mut self, i: usize) -> bool {
        let p = &mut self.people[i];
        let Some(tell) = p.to.pop_front().map(sent) else { return false };
        let root = p.editor.project().clone();
        let moved = match &tell {
            Tell::Welcome(w) => p.seat.again(w, &root).expect("a project"),
            t => match p.seat.take(t, &root) {
                Ok(m) => m,
                Err(_) => panic!("what the hub has can always be followed"),
            },
        };
        p.editor.absorb(&moved.change).expect("what is told fits the project that is open");
        if let Some(lost) = moved.lost {
            p.editor.forget_lost(&lost.back);
            p.told.push(lost.why);
        }
        true
    }

    fn sends(&mut self, i: usize) -> bool {
        let p = &mut self.people[i];
        let (root, before) = (p.editor.project().clone(), p.from.len());
        while let Some(ask) = p.seat.send(&root, "") {
            p.from.push_back(ask);
        }
        p.from.len() > before
    }

    /// Somebody does something, and their window looks what that was.
    fn does(&mut self, i: usize, what: impl FnOnce(&mut Editor) -> bool) {
        let p = &mut self.people[i];
        assert!(what(&mut p.editor));
        p.seat.note(&p.editor.project().clone(), "");
    }

    /// The line to somebody is cut, whatever was on it, and they come back. (The hub may not have
    /// noticed the one when it hears of the other.)
    fn cut(&mut self, i: usize, noticed: bool, twice: bool) {
        let p = &mut self.people[i];
        (p.to, p.from) = Default::default();
        let (was, first, now) = (p.seat.me, p.first, Instant::now());
        if noticed {
            let say = self.hub.lose(was, now);
            self.deliver(say);
            self.people[i].to.clear();
        }
        if twice {
            // (They do not hear that they are back: the new line is lost as well.)
            let (_, say) = self.hub.come_back(first, now).expect("back");
            self.deliver(say);
            self.people[i].to.clear();
        }
        let (me, say) = self.hub.come_back(first, now).expect("back");
        self.people[i].seat.me = me;
        self.deliver(say);
        self.hears(i);
    }

    fn settle(&mut self) {
        let mut turns = 0;
        loop {
            let mut any = false;
            for i in 0..self.people.len() {
                any |= self.sends(i);
                while self.hub_hears(i) {
                    any = true;
                }
            }
            for i in 0..self.people.len() {
                while self.hears(i) {
                    any = true;
                }
            }
            if !any {
                return;
            }
            turns += 1;
            assert!(turns < 200, "they never come to rest");
        }
    }

    fn all_alike(&self) {
        for p in &self.people {
            assert!(alike(p.editor.project(), self.hub.state()), "member {} has another project", p.seat.me);
            assert!(p.seat.level(p.editor.project()), "member {} is not level", p.seat.me);
        }
    }
}

/// As it is once it has gone over the line.
fn sent<T: serde::Serialize + serde::de::DeserializeOwned>(message: T) -> T {
    serde_json::from_str(&serde_json::to_string(&message).expect("written")).expect("read")
}

#[test]
fn whatever_they_do_all_end_with_the_same() {
    let runs = std::env::var("SPLICE_TOGETHER_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(120);
    let first: u64 = std::env::var("SPLICE_TOGETHER_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let (mut told, mut changes, mut nests, mut luts, mut cuts) = (0, 0, 0, 0, 0);
    for seed in first..first + runs {
        let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut room = Room::new(&film_and_camera(12), 1 + dice.below(3));
        let n = room.people.len();
        for _ in 0..150 {
            let i = dice.below(n);
            if i > 0 && dice.below(30) == 0 {
                room.cut(i, dice.below(2) == 0, dice.below(3) == 0);
                cuts += 1;
            }
            match dice.below(5) {
                0 => {
                    let p = &mut room.people[i];
                    anything(&mut p.editor, &mut dice);
                    if dice.below(3) > 0 {
                        p.seat.note(&p.editor.project().clone(), "");
                    }
                }
                1 => {
                    room.sends(i);
                }
                2 | 3 => {
                    room.hub_hears(i);
                }
                _ => {
                    room.hears(i);
                }
            }
        }
        room.settle();
        room.all_alike();
        let checked = ValidProject::check(room.hub.state().to_project());
        assert!(checked.is_ok(), "seed {seed}: {checked:?}");
        // (What an item says of its nest's length holds, whoever made it that long.)
        for m in &room.hub.state().media {
            let long = m.nested_project.as_ref().map(|n| n.timeline_end());
            assert!(long.is_none_or(|l| l <= m.duration), "seed {seed}: {} says {:?} for {long:?}", m.name, m.duration);
            nests += usize::from(long.is_some());
        }
        luts += room.hub.state().clips.iter().filter(|c| c.color.as_ref().is_some_and(|c| c.lut.is_some())).count();
        told += room.people.iter().map(|p| p.told.len()).sum::<usize>();
        // Everybody can still undo to where nothing of theirs is left, and all follow.
        for i in 0..n {
            for _ in 0..60 {
                changes += usize::from(room.people[i].editor.undo());
                room.settle();
            }
        }
        room.all_alike();
    }
    println!(
        "{runs} runs: {told} times something was in the way, {changes} undone, {nests} nests, {luts} LUTs, {cuts} cuts"
    );
    assert!(told > 10 && changes > 200 && nests > 10 && luts > 10 && cuts > 100, "{told} {changes} {nests} {luts}");
}

/// The first two of a room of three.
fn two() -> Room {
    Room::new(&film(6), 1)
}

#[test]
fn different_work_all_stays_and_each_undoes_their_own() {
    let mut r = two();
    assert!(volume(&mut r.people[0].editor, "c1", 0.25));
    assert!(opacity(&mut r.people[1].editor, "c1", 40.0) && put(&mut r.people[1].editor, "c5", 100, 2));
    r.settle();
    r.all_alike();
    let c = |r: &Room, id: &str| r.hub.state().clip(id).cloned().expect("there");
    assert_eq!((c(&r, "c1").volume, c(&r, "c1").opacity), (Some(0.25), Some(40.0)));
    assert!(r.people.iter().all(|p| p.told.is_empty()));
    assert!(r.people[0].editor.undo());
    r.settle();
    r.all_alike();
    assert_eq!((c(&r, "c1").volume, c(&r, "c1").opacity), (None, Some(40.0)), "the other's work was undone");
    assert!(r.people[1].editor.undo() && r.people[1].editor.undo());
    r.settle();
    r.all_alike();
    assert!(alike(r.hub.state(), &film(6)));
}

#[test]
fn the_same_thing_at_once_goes_to_who_came_first_and_the_other_is_told() {
    let mut r = two();
    volume(&mut r.people[0].editor, "c1", 0.25);
    volume(&mut r.people[1].editor, "c1", 0.75);
    r.sends(0);
    r.sends(1);
    r.hub_hears(1);
    r.settle();
    r.all_alike();
    assert_eq!(r.hub.state().clip("c1").and_then(|c| c.volume), Some(0.75));
    let told = &r.people[0].told;
    assert!(told.len() == 1 && told[0].contains("“Interview” (clip c1)"), "{told:?}");
    assert!(r.people[1].told.is_empty());
}

#[test]
fn what_is_done_while_something_is_on_its_way_follows_it() {
    let mut r = two();
    volume(&mut r.people[1].editor, "c1", 0.5);
    r.sends(1);
    // Before the word comes back: more of their own, and something of the other's.
    opacity(&mut r.people[1].editor, "c2", 50.0);
    title(&mut r.people[1].editor, 200);
    delete(&mut r.people[0].editor, "c4", true);
    r.sends(0);
    r.hub_hears(0);
    r.hub_hears(1);
    r.settle();
    r.all_alike();
    let p = r.hub.state();
    assert!(p.clip("c4").is_none() && p.clips.len() == 6);
    assert_eq!(p.clip("c2").and_then(|c| c.opacity), Some(50.0));
    assert_eq!(p.clip("c5").map(|c| c.start.as_secs_f64()), Some(40.0));
}

#[test]
fn a_step_that_is_in_the_way_takes_no_other_with_it() {
    let mut r = two();
    volume(&mut r.people[0].editor, "c1", 0.25);
    r.sends(0);
    r.hub_hears(0);
    // Four steps before the first word comes back, the second of them late.
    let steps: [fn(&mut Editor) -> bool; 4] =
        [|e| title(e, 200), |e| volume(e, "c1", 0.75), |e| opacity(e, "c1", 30.0), |e| opacity(e, "c2", 40.0)];
    for step in steps {
        assert!(step(&mut r.people[1].editor));
        r.sends(1);
    }
    r.settle();
    r.all_alike();
    let p = r.hub.state();
    let c = p.clip("c1").expect("there");
    assert_eq!((c.volume, c.opacity), (Some(0.25), Some(30.0)));
    assert!(p.clips.len() == 7 && p.clip("c2").and_then(|c| c.opacity) == Some(40.0));
    assert_eq!(r.people[1].told.len(), 1, "told once: {:?}", r.people[1].told);
    // The three that are there are what they can undo.
    let e = &mut r.people[1].editor;
    assert!(e.undo() && e.undo() && e.undo() && !e.undo());
    r.settle();
    r.all_alike();
    let mut only_mine = editor(&film(6), "x");
    volume(&mut only_mine, "c1", 0.25);
    assert!(alike(r.hub.state(), only_mine.project()));
}

/// Two edits that are one step, of which only one stays: that one is undone, and nothing comes back
/// that the other has removed since. Whichever is first, and however far they have come by then.
#[test]
fn what_stays_of_a_step_is_what_is_undone() {
    type Edit = dyn Fn(&mut Editor);
    let flags = |n: u32| (n & 1 > 0, n & 2 > 0, n & 4 > 0, n & 8 > 0, n & 16 > 0);
    for (n, (lost_first, one_sent, two_sent, heard, cut)) in (0..32).map(|n| (n, flags(n))) {
        let mut r = two();
        r.settle();
        let quieter = |e: &mut Editor| assert!(volume(e, "c1", 0.5));
        let gone = |e: &mut Editor| assert!(delete(e, "c3", false));
        let (one, two): (&Edit, &Edit) = if lost_first { (&gone, &quieter) } else { (&quieter, &gone) };
        r.people[1].editor.join(true);
        for (edit, sent) in [(one, one_sent), (two, two_sent)] {
            edit(&mut r.people[1].editor);
            if sent {
                r.sends(1);
            }
        }
        r.people[1].editor.join(false);
        volume(&mut r.people[0].editor, "c3", 0.9);
        r.sends(0);
        r.hub_hears(0);
        if heard {
            while r.hears(1) {}
        }
        if cut {
            r.cut(1, true, false);
        }
        r.settle();
        r.all_alike();
        // (Told of as one, they go or stay as one, also after the line was lost.)
        let stays = one_sent;
        let (told, depth) = (&r.people[1].told, r.people[1].editor.undo_depth());
        assert_eq!((told.len(), depth), (1, usize::from(stays)), "{n}: {told:?}");
        assert_eq!(r.hub.state().clip("c1").and_then(|c| c.volume), stays.then_some(0.5), "{n}");
        assert!(delete(&mut r.people[0].editor, "c3", false));
        r.settle();
        assert_eq!(r.people[1].editor.undo(), stays, "{n}");
        r.settle();
        r.all_alike();
        let p = r.hub.state();
        assert!(p.clip("c3").is_none() && p.clip("c1").is_some_and(|c| c.volume.is_none()), "{n}");
        assert!(!r.people[1].editor.undo());
    }
}

#[test]
fn more_steps_than_can_be_on_their_way_all_arrive() {
    let mut r = two();
    for i in 0..100 {
        assert!(volume(&mut r.people[1].editor, &format!("c{}", i % 6), 0.001 * f64::from(i + 1)));
        r.sends(1);
        if i == 50 {
            // Something of the other's while some of them are not even sent.
            title(&mut r.people[0].editor, 300);
            r.sends(0);
            r.hub_hears(0);
            while r.hears(1) {}
        }
    }
    r.settle();
    r.all_alike();
    assert_eq!(r.hub.state().clip("c3").and_then(|c| c.volume), Some(0.1));
    assert!(r.people[1].told.is_empty() && r.hub.state().clips.len() == 7);
}

/// What somebody made had reached the hub, but not the word of it, when their line was cut.
#[test]
fn what_others_removed_since_does_not_come_back_with_who_was_cut_off() {
    for (noticed, twice) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut r = two();
        r.settle();
        assert!(title(&mut r.people[1].editor, 200));
        r.sends(1);
        assert!(volume(&mut r.people[1].editor, "c1", 0.5));
        r.sends(1);
        r.hub_hears(1);
        while r.hears(0) {}
        let made = r.hub.state().clips.iter().find(|c| c.title.is_some()).expect("it counts").id.to_string();
        assert!(delete(&mut r.people[0].editor, &made, false));
        r.sends(0);
        r.hub_hears(0);
        r.cut(1, noticed, twice);
        r.settle();
        r.all_alike();
        assert!(r.hub.state().clip(&made).is_none(), "it was removed");
        assert_eq!(r.hub.state().clip("c1").and_then(|c| c.volume), Some(0.5), "this had not arrived");
        assert!(r.people[1].told.is_empty(), "{:?}", r.people[1].told);
    }
}

#[test]
fn who_was_cut_off_keeps_what_still_goes_on_it() {
    let mut r = two();
    r.settle();
    // Cut off: both go on by themselves.
    r.does(1, |e| volume(e, "c1", 0.5));
    r.does(1, |e| volume(e, "c2", 0.5));
    r.does(1, |e| title(e, 300));
    volume(&mut r.people[0].editor, "c1", 0.9);
    delete(&mut r.people[0].editor, "c3", false);
    r.sends(0);
    r.hub_hears(0);
    // Back again: the whole project comes, theirs is laid onto it.
    r.cut(1, true, false);
    r.settle();
    r.all_alike();
    let p = r.hub.state();
    assert_eq!(p.clip("c1").and_then(|c| c.volume), Some(0.9), "the other had it first");
    assert_eq!(p.clip("c2").and_then(|c| c.volume), Some(0.5));
    assert!(p.clip("c3").is_none() && p.clips.len() == 6);
    assert!(r.people[1].told.len() == 1 && r.people[1].told[0].contains("c1"), "{:?}", r.people[1].told);
}

/// Of what was done without the line only what somebody else touches is lost when it is back: also just
/// then, before it is sent or on its way, and when the line is lost once more with the word on it.
#[test]
fn who_comes_back_loses_no_more_than_what_others_touch_just_then() {
    let flags = |n: u32| (n & 1 > 0, n & 2 > 0, n & 4 > 0, n & 8 > 0, n & 16 > 0);
    for (n, (sent, heard, again, late, arrived)) in (0..32).map(|n| (n, flags(n))) {
        let mut r = two();
        r.settle();
        let steps: [fn(&mut Editor) -> bool; 4] =
            [|e| volume(e, "c1", 0.5), |e| volume(e, "c2", 0.5), |e| title(e, 300), |e| delete(e, "c4", false)];
        steps.into_iter().for_each(|step| r.does(1, step));
        r.cut(1, true, false);
        if sent {
            r.sends(1);
        }
        let touched: &[&str] = if again { &["c1", "c4"] } else { &["c1"] };
        for clip in touched {
            assert!(volume(&mut r.people[0].editor, clip, 0.9));
            r.sends(0);
            r.hub_hears(0);
            while heard && r.hears(1) {}
        }
        if late {
            r.sends(1);
            while arrived && r.hub_hears(1) {}
            r.cut(1, true, false);
        }
        r.settle();
        r.all_alike();
        let p = r.hub.state();
        let loud = |id: &str| p.clip(id).and_then(|c| c.volume);
        assert_eq!((loud("c1"), loud("c2"), p.clips.len()), (Some(0.9), Some(0.5), 6 + touched.len() - 1), "{n}");
        assert_eq!(loud("c4"), again.then_some(0.9), "{n}");
        // Each is told of once, by its name or as one more.
        let told = r.people[1].told.join(" ");
        let more = told.matches("1 more").count();
        assert_eq!(r.people[1].told.len() + more, touched.len(), "{n}: {told}");
        assert!(told.contains("c1") && told.contains("c4") == (again && more == 0), "{n}: {told}");
        // What is left is what can be undone.
        let left = steps.len() - touched.len();
        assert_eq!(r.people[1].editor.undo_depth(), left, "{n}");
        for _ in 0..left {
            assert!(r.people[1].editor.undo(), "{n}");
            r.settle();
        }
        r.all_alike();
        let mut theirs = editor(&film(6), "x");
        assert!(touched.iter().all(|clip| volume(&mut theirs, clip, 0.9)));
        assert!(alike(r.hub.state(), theirs.project()), "{n}");
    }
}

/// Two put something in one place while the line of one of them is lost, or just when it is back: that
/// costs who comes back what they put there, and nothing else.
#[test]
fn one_thing_in_the_place_of_another_costs_nothing_else() {
    for (before, moved) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut r = two();
        r.settle();
        for clip in ["c0", "c1", "c2"] {
            r.does(1, |e| volume(e, clip, 0.5));
        }
        r.does(1, |e| if moved { put(e, "c5", 300, 1) } else { title(e, 300) });
        r.does(1, |e| delete(e, "c3", false));
        if !before {
            r.cut(1, true, false);
            r.sends(1);
        }
        assert!(if moved { put(&mut r.people[0].editor, "c4", 300, 1) } else { title(&mut r.people[0].editor, 300) });
        r.sends(0);
        r.hub_hears(0);
        if before {
            r.cut(1, true, false);
        }
        r.settle();
        r.all_alike();
        let p = r.hub.state();
        assert!(p.clip("c3").is_none() && p.clips.len() == if moved { 5 } else { 6 });
        assert!(["c0", "c1", "c2"].iter().all(|c| p.clip(c).and_then(|c| c.volume) == Some(0.5)));
        assert_eq!((r.people[1].told.len(), r.people[1].editor.undo_depth()), (1, 4), "{:?}", r.people[1].told);
    }
}

/// A number that is drawn along without the line is one step, and what is done beyond the most steps that
/// can wait gets there as well.
#[test]
fn steps_that_wait_do_not_pile_up() {
    let mut r = two();
    r.settle();
    (1..=300).for_each(|i| r.does(1, |e| volume(e, "c1", 0.001 * f64::from(i))));
    r.does(1, |e| opacity(e, "c1", 50.0));
    r.sends(1);
    assert_eq!(r.people[1].from.len(), 2);
    // (One that is on its way is not touched any more.)
    r.does(1, |e| opacity(e, "c1", 40.0));
    r.settle();
    assert_eq!(r.hub.state().clip("c1").and_then(|c| c.opacity), Some(40.0));
    // One that comes to nothing is none, and the one before it is not taken for it.
    r.does(1, |e| volume(e, "c2", 0.5));
    r.does(1, |e| volume(e, "c3", 0.5));
    r.does(1, Editor::undo);
    r.does(1, |e| opacity(e, "c2", 50.0));
    r.does(1, Editor::undo);
    r.does(1, |e| volume(e, "c2", 0.7));
    r.settle();
    r.all_alike();
    let loud = |r: &Room, id: &str| r.hub.state().clip(id).and_then(|c| c.volume);
    assert_eq!((loud(&r, "c1"), loud(&r, "c2"), loud(&r, "c3")), (Some(0.3), Some(0.7), None));
    (0..700).for_each(|i| r.does(1, |e| volume(e, &format!("c{}", i % 6), f64::from(i + 1) / 1000.0)));
    let heard = r.heard;
    r.cut(1, true, false);
    r.settle();
    r.all_alike();
    assert_eq!((loud(&r, "c3"), loud(&r, "c2"), r.heard - heard), (Some(0.7), Some(0.699), 201));
    assert!(r.people[1].told.is_empty());
}

/// What somebody was told is not kept does not come back when what was in its way is gone: neither a step
/// that waits, nor one that was on its way when the line was lost.
#[test]
fn what_was_not_kept_does_not_come_back_by_itself() {
    for on_its_way in [false, true] {
        let mut r = two();
        r.settle();
        r.does(1, |e| volume(e, "c1", 0.5));
        if on_its_way {
            r.sends(1);
        }
        for step in [(|e| volume(e, "c1", 0.9)) as fn(&mut Editor) -> bool, Editor::undo] {
            assert!(step(&mut r.people[0].editor));
            r.sends(0);
            r.hub_hears(0);
            // (Of the undo it hears by the project that comes when the line is back.)
            while r.people[1].told.is_empty() && r.hears(1) {}
        }
        if on_its_way {
            r.cut(1, true, false);
        }
        r.settle();
        r.all_alike();
        assert_eq!(r.hub.state().clip("c1").and_then(|c| c.volume), None);
        assert_eq!((r.people[1].told.len(), r.people[1].editor.undo_depth()), (1, 0));
    }
}

/// One step comes back just when another is lost: that is no part of what is lost.
#[test]
fn what_is_lost_is_told_apart_from_what_comes_back() {
    let mut r = two();
    r.settle();
    r.does(1, |e| volume(e, "c1", 0.5) && volume(e, "c3", 0.5));
    r.does(1, |e| volume(e, "c2", 0.5));
    r.sends(1);
    let host = |r: &mut Room, step: fn(&mut Editor) -> bool| {
        assert!(step(&mut r.people[0].editor));
        r.sends(0);
        r.hub_hears(0);
    };
    host(&mut r, |e| volume(e, "c1", 0.9));
    while r.hears(1) {}
    host(&mut r, |e| e.undo() && volume(e, "c2", 0.9));
    let p = &mut r.people[1];
    let root = p.editor.project().clone();
    let lost = p.seat.take(&p.to.pop_front().expect("told"), &root).expect("followed").lost.expect("one is lost");
    let without = lost.back.on(&root).expect("it leads from there");
    let loud = |id: &str| without.clip(id).and_then(|c| c.volume);
    assert_eq!((loud("c1"), loud("c2"), loud("c3")), (Some(0.9), None, None));
}

/// A window that could not take in what others did asks for everything again, and takes back nothing of theirs.
#[test]
fn what_a_window_did_not_take_in_stays() {
    let mut r = two();
    r.settle();
    r.does(1, |e| volume(e, "c1", 0.5));
    assert!(volume(&mut r.people[0].editor, "c2", 0.9));
    r.sends(0);
    r.hub_hears(0);
    let p = &mut r.people[1];
    let root = p.editor.project().clone();
    assert!(!p.seat.take(&p.to.pop_front().expect("told"), &root).expect("followed").change.is_empty());
    p.seat.lose(&root);
    p.from.push_back(Ask::Again);
    // (Also where the step that waits goes on.)
    r.does(1, |e| volume(e, "c1", 0.6));
    r.settle();
    r.all_alike();
    let loud = |id: &str| r.hub.state().clip(id).and_then(|c| c.volume);
    assert_eq!((loud("c1"), loud("c2")), (Some(0.6), Some(0.9)));
}

/// Different things of one list, and different settings of one clip, are steps of their own: only the one
/// that somebody else touched is lost.
#[test]
fn different_things_in_a_row_are_not_one_step() {
    let text = |e: &mut Editor, id: &str, t: &str| {
        let patch = CaptionPatch { text: Some(t.into()), ..Default::default() };
        e.apply(|p, ctx, _| captions::update_caption(p, id, &patch, ctx)).unwrap()
    };
    let colour = |e: &mut Editor, brightness: f64, contrast: f64| {
        let mut next = e.project().to_project();
        next.clips.make_mut(1).color =
            serde_json::from_value(json!({"brightness": brightness, "contrast": contrast})).unwrap();
        let next = ValidProject::check(next).unwrap();
        e.apply(|_, _, _| Ok(Some(next))).unwrap()
    };
    let mut made = editor(&film(6), "id-");
    for i in 0..4 {
        let at = Time::from_secs(5 * i);
        assert!(made.apply(|p, ctx, _| captions::add_caption(p, format!("k{i}"), at, ctx)).unwrap());
    }
    assert!(colour(&mut made, 100.0, 100.0));
    let mut r = Room::new(made.project(), 1);
    (0..4).for_each(|i| r.does(1, |e| text(e, &format!("k{i}"), "mine")));
    r.does(1, |e| colour(e, 120.0, 100.0));
    r.does(1, |e| colour(e, 120.0, 130.0));
    assert!(text(&mut r.people[0].editor, "k2", "theirs") && colour(&mut r.people[0].editor, 100.0, 60.0));
    r.sends(0);
    r.hub_hears(0);
    r.cut(1, true, false);
    r.settle();
    r.all_alike();
    let p = r.hub.state();
    let said: Vec<_> = p.captions.iter().flatten().map(|c| c.text.as_str()).collect();
    assert_eq!(said, ["mine", "mine", "theirs", "mine"]);
    let c = serde_json::to_value(&p.clip("c1").unwrap().color).unwrap();
    assert_eq!((&c["brightness"], &c["contrast"]), (&json!(120.0), &json!(60.0)));
    let told = &r.people[1].told;
    assert!(told.len() == 1 && told[0].contains("(1 more like it)"), "{told:?}");
    assert_eq!(r.people[1].editor.undo_depth(), 4);
}

/// A number that is set over and over is one step, also in a keyframe: what is done after it stays by itself.
#[test]
fn a_keyframe_set_over_and_over_is_one_step() {
    let mut r = two();
    for i in 0..230 {
        r.does(1, |e| {
            let mut next = e.project().to_project();
            let keys = json!({"opacity": [{"time": "0", "value": 1}, {"time": "2", "value": f64::from(i) / 4.0}]});
            next.clips.make_mut(0).keyframes = serde_json::from_value(keys).unwrap();
            let next = ValidProject::check(next).unwrap();
            e.apply(|_, _, _| Ok(Some(next))).unwrap()
        });
    }
    r.does(1, |e| volume(e, "c2", 0.4));
    r.does(1, |e| volume(e, "c3", 0.3));
    assert!(volume(&mut r.people[0].editor, "c2", 0.7));
    r.sends(0);
    r.hub_hears(0);
    r.cut(1, true, false);
    r.settle();
    r.all_alike();
    let p = r.hub.state();
    assert_eq!(["c2", "c3"].map(|c| p.clip(c).unwrap().volume), [Some(0.7), Some(0.3)]);
    assert!(p.clip("c0").unwrap().keyframes.is_some());
    assert_eq!(r.people[1].told.len(), 1, "{:?}", r.people[1].told);
}

/// What was done and taken back without the line is nothing, whatever somebody else does there.
#[test]
fn what_was_taken_back_is_not_told_as_lost() {
    let mut r = two();
    r.does(1, |e| delete(e, "c3", false));
    r.does(1, |e| volume(e, "c1", 0.5));
    r.does(1, Editor::undo);
    r.does(1, Editor::undo);
    assert!(volume(&mut r.people[0].editor, "c3", 0.9));
    r.sends(0);
    r.hub_hears(0);
    r.cut(1, true, false);
    r.settle();
    r.all_alike();
    assert_eq!(r.hub.state().clip("c3").and_then(|c| c.volume), Some(0.9));
    assert!(r.people[1].told.is_empty(), "{:?}", r.people[1].told);
}

/// Who changed a clip that somebody else has removed is told its name, which only they still have. On a line
/// that is slow and without one.
#[test]
fn a_clip_that_is_not_there_any_more_is_told_by_its_name() {
    for away in [false, true] {
        let mut r = two();
        r.does(1, |e| volume(e, "c2", 0.4));
        assert!(delete(&mut r.people[0].editor, "c2", false));
        r.sends(0);
        r.hub_hears(0);
        if away {
            r.cut(1, true, false);
        }
        r.settle();
        r.all_alike();
        assert_eq!(r.people[1].told, ["Somebody else has just removed “Interview” (clip c2)."], "{away}");
    }
}

/// Also in a nested sequence, and where a clip outside of it has the same id. Something in a clip that is
/// taken away does not take the clip away.
#[test]
fn what_is_told_is_what_somebody_else_did() {
    type Edit<'e> = &'e dyn Fn(&mut Project);
    let edit = |e: &mut Editor, what: Edit| {
        let mut next = e.project().to_project();
        what(&mut next);
        let next = ValidProject::check(next).unwrap();
        e.apply(|_, _, _| Ok(Some(next))).unwrap()
    };
    fn of(p: &mut Project, id: &str) -> usize {
        p.clips.iter().position(|c| c.id == *id).unwrap()
    }
    fn inner(p: &mut Project) -> &mut Project {
        let nest = p.media.iter().position(|m| m.nested_project.is_some()).unwrap();
        Arc::make_mut(&mut p.media[nest]).nested_project.as_mut().unwrap()
    }
    let colour = |p: &mut Project, v| {
        let i = of(p, "c1");
        p.clips.make_mut(i).color = serde_json::from_value(v).unwrap();
    };
    let mut made = editor(&film(6), "id-");
    assert!(edit(&mut made, &|p| colour(p, json!({"brightness": 100.0}))));
    assert!(nested(&mut made, "c2"));
    // (The nested clip is another one of the film's, by name and id.)
    assert!(edit(&mut made, &|p| {
        let inner = inner(p);
        let mut c = (**inner.clips.iter().next().unwrap()).clone();
        (c.id, c.title) = ("c3".into(), Some("Night".into()));
        inner.clips = [Arc::new(c)].into_iter().collect();
    }));
    let cases: [(Edit, Edit, &str); 2] = [
        (
            &|p| colour(p, json!({"brightness": 120.0})),
            &|p| colour(p, json!(null)),
            "Somebody else changed “Interview” (clip c1) at the same moment.",
        ),
        (
            &|p| inner(p).clips.make_mut(0).volume = Some(0.4),
            &|p| inner(p).clips = Default::default(),
            "Somebody else has just removed “Night” (clip c3).",
        ),
    ];
    for (mine, theirs, told) in cases {
        let mut r = Room::new(made.project(), 1);
        r.does(1, |e| edit(e, mine));
        assert!(edit(&mut r.people[0].editor, theirs));
        r.sends(0);
        r.settle();
        r.all_alike();
        assert_eq!(r.people[1].told, [told]);
    }
}

/// Of two steps that build on each other neither stays, and neither is left to undo.
#[test]
fn a_lost_step_goes_with_what_was_done_on_top_of_it() {
    let mut r = two();
    r.does(1, |e| volume(e, "c1", 0.5));
    r.does(1, |e| delete(e, "c1", false));
    assert!(volume(&mut r.people[0].editor, "c1", 0.9));
    r.sends(0);
    r.hub_hears(0);
    r.cut(1, true, false);
    r.settle();
    r.all_alike();
    assert_eq!(r.hub.state().clip("c1").and_then(|c| c.volume), Some(0.9));
    let p = &r.people[1];
    assert!(p.told.len() == 1 && p.told[0].contains("(1 more like it)"), "{:?}", p.told);
    assert_eq!(p.editor.undo_depth(), 0);
}

/// A step for which a lost one had made room, and somebody else has too, stays and can be undone.
#[test]
fn what_stays_in_the_place_of_something_lost_can_be_undone() {
    let mut r = two();
    r.does(1, |e| delete(e, "c5", false));
    r.does(1, |e| put(e, "c4", 50, 1));
    assert!(put(&mut r.people[0].editor, "c5", 300, 2));
    r.sends(0);
    r.hub_hears(0);
    r.cut(1, true, false);
    r.settle();
    r.all_alike();
    let at = |r: &Room| r.hub.state().clip("c4").map(|c| c.start);
    assert_eq!((at(&r), r.people[1].editor.undo_depth()), (Some(Time::from_secs(50)), 1));
    assert!(r.people[1].editor.undo());
    r.settle();
    assert_eq!(at(&r), Some(Time::from_secs(40)));
    // Also where what was lost made what the others are in: here the first number in the mixer.
    let gain = |e: &mut Editor, track: &str, gain: f64| {
        let mut next = serde_json::to_value(e.project().to_project()).unwrap();
        next["trackMix"][track] = json!({ "gain": gain });
        let next = ValidProject::check(serde_json::from_value(next).unwrap()).unwrap();
        e.apply(|_, _, _| Ok(Some(next))).unwrap()
    };
    let mut r = two();
    ["1", "2", "3"].iter().for_each(|track| r.does(1, |e| gain(e, track, 50.0)));
    assert!(gain(&mut r.people[0].editor, "4", 80.0));
    r.sends(0);
    r.hub_hears(0);
    r.cut(1, true, false);
    r.settle();
    assert_eq!(r.hub.state().track_mix.as_ref().unwrap().len(), 3);
    while r.people[1].editor.undo() {
        r.settle();
    }
    r.all_alike();
    assert_eq!(r.hub.state().track_mix.as_ref().unwrap().len(), 1);
}
