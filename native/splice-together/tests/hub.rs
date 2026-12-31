//! Who is let in, what is told, and work that agents have taken on.

mod common;

use std::time::{Duration, Instant};

use common::{delete, editor, film, nested, put, title, volume, with_sound};
use splice_model::Time;
use splice_model::change::Change;
use splice_model::edit::project_ops;
use splice_model::edit::replace::replace_clip;
use splice_model::edit::session::Editor;
use splice_model::edit::subclips::{Subclip, add_subclip};
use splice_together::hub::{Hub, MEMBERS, Say, To};
use splice_together::seat::ON_THEIR_WAY;
use splice_together::words::{Ask, Claim, HOST, Place, Tell, Who, showing};

fn hub(clips: i64) -> Hub {
    let mut h = Hub::new(film(clips), "Host", "t", Some("/films/a.splice".into()), Instant::now());
    h.agents = true;
    h
}

fn come(h: &mut Hub, name: &str, agent: bool) -> Who {
    h.come(name, agent, Instant::now()).expect("let in").0
}

fn change(h: &mut Hub, who: Who, f: impl FnOnce(&mut Editor) -> bool) -> Tell {
    let mut e = editor(h.state(), &format!("t-{who}-"));
    assert!(f(&mut e), "the edit was refused");
    let change = Box::new(Change::between(h.state(), e.project()));
    let say = h.take(who, Ask::Change { n: 1, change, said: String::new(), apart: false }, Instant::now());
    let own = say.into_iter().find(|(to, _)| *to == To::One(who));
    own.expect("an answer").1
}

fn what_of(t: &Tell) -> &str {
    match t {
        Tell::Taken { did, .. } => &did.what,
        Tell::Refused { why, .. } => why,
        t => panic!("{t:?}"),
    }
}

fn claim(h: &mut Hub, who: Who, clips: &[&str], span: Option<(i64, i64)>) -> Result<u32, String> {
    claim_in(h, who, &[], clips, span)
}

fn claim_in(h: &mut Hub, who: Who, nests: &[&str], clips: &[&str], span: Option<(i64, i64)>) -> Result<u32, String> {
    let c = Claim {
        id: 0,
        who: 0,
        nests: nests.iter().map(|n| n.to_string()).collect(),
        clips: clips.iter().map(|c| c.to_string()).collect(),
        span: span.map(|(a, b)| (Time::from_secs(a), Time::from_secs(b))),
        what: "colour of scene 1".into(),
    };
    let mut say = h.take(who, Ask::Claim(c), Instant::now());
    let Some((To::One(_), Tell::Claimed(got))) = say.pop() else { panic!("the answer is not the last word: {say:?}") };
    if let Ok(id) = got {
        // (They read the list as soon as they have the answer.)
        assert!(say.iter().any(|(_, t)| matches!(t, Tell::Claims(c) if c.iter().any(|c| c.id == id))));
    }
    got
}

#[test]
fn agents_come_in_only_where_they_may_and_names_are_told_apart() {
    let mut h = Hub::new(film(1), "Host", "t", None, Instant::now());
    let e = h.come("Claude", true, Instant::now()).expect_err("not allowed");
    assert!(e.contains("Work together"), "{e}");
    h.agents = true;
    let (a, b) = (come(&mut h, "Claude\u{202e}\n", true), come(&mut h, "Claude", true));
    let names: Vec<&str> = h.members().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["Host", "Claude", "Claude 2"]);
    assert_ne!(a, b);
    while h.members().count() < MEMBERS {
        come(&mut h, "", false);
    }
    assert!(h.come("One more", false, Instant::now()).is_err());
    let say = h.leave(a);
    assert!(matches!(&say[..], [(To::All, Tell::Members(m))] if m.len() == MEMBERS - 1));
    assert_eq!(h.leave(a), Say::new());
    assert!(come(&mut h, "Later", false) > b, "a number is given once");
    // Somebody who says later what they are called.
    let say = h.take(b, Ask::Name("Host".into()), Instant::now());
    assert!(matches!(&say[..], [(To::All, Tell::Members(m))] if m.iter().any(|m| m.id == b && m.name == "Host 2")));
}

#[test]
fn everybody_hears_where_the_file_is() {
    let mut h = hub(1);
    let (who, say) = h.come("Somebody", false, Instant::now()).expect("let in");
    assert!(matches!(&say[0].1, Tell::Welcome(w) if w.file.as_deref() == Some("/films/a.splice")));
    let moved = Some("/films/b.splice".to_string());
    let say = h.take(HOST, Ask::File(moved.clone()), Instant::now());
    assert_eq!(say, vec![(To::Others(HOST), Tell::File(moved.clone()))]);
    let say = h.take(who, Ask::Again, Instant::now());
    assert!(matches!(&say[0].1, Tell::Welcome(w) if w.file == moved));
}

#[test]
fn what_was_done_is_told_in_plain_words() {
    let mut h = hub(5);
    let a = come(&mut h, "Ann", false);
    assert_eq!(what_of(&change(&mut h, a, |e| put(e, "c4", 200, 2))), "moved “Interview”");
    assert_eq!(what_of(&change(&mut h, a, |e| volume(e, "c1", 0.5))), "changed the sound of “Interview”");
    let said = change(&mut h, a, |e| delete(e, "c0", true));
    assert_eq!(what_of(&said), "removed “Interview”; moved “Interview” and 3 others");
    let said = change(&mut h, a, |e| title(e, 400));
    assert!(what_of(&said).starts_with("added “"), "{}", what_of(&said));

    // A picture and its sound are one thing.
    let mut h = Hub::new(with_sound(2), "Host", "t", None, Instant::now());
    let a = come(&mut h, "Ann", false);
    let said = change(&mut h, a, |e| {
        delete(e, "c0", false);
        delete(e, "s0", false);
        true
    });
    assert_eq!(what_of(&said), "removed “Interview”");
}

#[test]
fn what_an_agent_has_taken_on_other_agents_leave_alone_and_people_do_not() {
    let mut h = hub(8);
    let (a, b, ann) = (come(&mut h, "Claude", true), come(&mut h, "Codex", true), come(&mut h, "Ann", false));
    let id = claim(&mut h, a, &["c1"], Some((40, 60))).expect("free");
    // The same clip, a clip in the stretch, and one that comes into it.
    let said = change(&mut h, b, |e| volume(e, "c1", 0.5));
    assert!(what_of(&said).contains("Claude") && what_of(&said).contains("colour of scene 1"), "{}", what_of(&said));
    let into: [fn(&mut Editor) -> bool; 4] =
        [|e| volume(e, "c4", 0.5), |e| put(e, "c7", 45, 2), |e| title(e, 50), |e| delete(e, "c0", true)];
    for f in into {
        assert!(matches!(change(&mut h, b, f), Tell::Refused { .. }));
    }
    assert!(matches!(change(&mut h, b, |e| volume(e, "c2", 0.5)), Tell::Taken { .. }));
    assert!(matches!(change(&mut h, a, |e| volume(e, "c1", 0.6)), Tell::Taken { .. }), "their own");
    assert!(matches!(change(&mut h, ann, |e| volume(e, "c1", 0.7)), Tell::Taken { .. }), "a person");
    // Nobody takes on what is taken, in part either.
    for (clips, span) in [(&["c1"][..], None), (&["c4"], None), (&[], Some((0, 15))), (&[], Some((59, 90)))] {
        let e = claim(&mut h, b, clips, span).expect_err("taken");
        assert!(e.contains("Claude"), "{e}");
    }
    for (clips, span) in [(&[][..], None), (&["nobody"], None), (&[], Some((5, 5)))] {
        claim(&mut h, b, clips, span).expect_err("nothing that can be taken on");
    }
    claim(&mut h, b, &["c2"], None).expect("free");
    h.take(b, Ask::Release(Some(id)), Instant::now());
    assert!(matches!(change(&mut h, b, |e| volume(e, "c1", 0.5)), Tell::Refused { .. }), "not theirs to give up");
    h.take(a, Ask::Release(Some(id)), Instant::now());
    assert!(matches!(change(&mut h, b, |e| volume(e, "c1", 0.5)), Tell::Taken { .. }));
    // It ends with who has it, too.
    h.leave(b);
    assert!(matches!(change(&mut h, a, |e| volume(e, "c2", 0.1)), Tell::Taken { .. }));
}

/// The same with a clip of a part of it: a subclip of the nested sequence.
#[test]
fn a_part_of_what_is_taken_on_in_a_nest_is_not_taken_away_either() {
    let mut h = hub(4);
    let (a, b, ann) = (come(&mut h, "Claude", true), come(&mut h, "Codex", true), come(&mut h, "Ann", false));
    assert!(matches!(change(&mut h, ann, |e| nested(e, "c1")), Tell::Taken { .. }));
    let nest = h.state().media.iter().find(|m| m.nested_project.is_some()).expect("a nest").clone();
    let around = showing(h.state(), &nest.id)[0].id.to_string();
    let part = |e: &mut Editor| {
        let range = (Time::ZERO, nest.duration);
        let whole = Subclip { of: nest.id.clone(), range, name: None, bin: None, restricted: true };
        let made = e.apply(|p, ctx, _| add_subclip(p, "part".into(), &whole, ctx)).unwrap_or(false);
        made && e.apply(|p, ctx, _| replace_clip(p, &around, &"part".into(), ctx, &mut false)).unwrap_or(false)
    };
    assert!(matches!(change(&mut h, ann, part), Tell::Taken { .. }));
    let clip = nest.nested_project.as_ref().unwrap().clips.iter().next().expect("a clip").id.to_string();
    claim_in(&mut h, a, &[&nest.id], &[&clip], None).expect("free");
    let said = change(&mut h, b, |e| delete(e, &around, false));
    assert!(what_of(&said).contains("Claude"), "{}", what_of(&said));
    // Nor by something else in that clip; the whole of it there is as good.
    let with = |e: &mut Editor, media: &str| {
        e.apply(|p, ctx, _| replace_clip(p, &around, &media.into(), ctx, &mut false)).unwrap_or(false)
    };
    let said = change(&mut h, b, |e| with(e, "m"));
    assert!(what_of(&said).contains("Claude"), "{}", what_of(&said));
    assert!(matches!(change(&mut h, b, |e| with(e, &nest.id)), Tell::Taken { .. }));
}

#[test]
fn what_is_taken_on_in_a_nest_is_not_taken_away_with_it() {
    let mut h = hub(4);
    let (a, b, ann) = (come(&mut h, "Claude", true), come(&mut h, "Codex", true), come(&mut h, "Ann", false));
    assert!(matches!(change(&mut h, ann, |e| nested(e, "c1")), Tell::Taken { .. }));
    let nest = h.state().media.iter().find(|m| m.nested_project.is_some()).expect("a nest").id.to_string();
    let shows = |h: &Hub| {
        let of = |c: &splice_model::schema::Clip| c.media_id.as_ref().is_some_and(|m| *m == *nest);
        h.state().clips.iter().find(|c| of(c)).map(|c| c.id.to_string())
    };
    let inside = h.state().media_by_id(&nest).and_then(|m| m.nested_project.as_ref()).expect("a nest");
    let clip = inside.clips.iter().next().expect("a clip").id.to_string();
    claim_in(&mut h, a, &[&nest], &[&clip], None).expect("free");
    let around = shows(&h).expect("on the timeline");
    let without = |e: &mut Editor| {
        delete(e, &around, false)
            && e.apply(|p, ctx, _| project_ops::remove_media(p, &[nest.as_str().into()], ctx)).unwrap_or(false)
    };
    for (what, said) in
        [("the clip", change(&mut h, b, |e| delete(e, &around, false))), ("its item", change(&mut h, b, without))]
    {
        assert!(what_of(&said).contains("Claude"), "{what}: {}", what_of(&said));
    }
    // What does not take it away goes on, and so does whatever a person does.
    assert!(matches!(change(&mut h, b, |e| volume(e, "c2", 0.5)), Tell::Taken { .. }));
    assert!(matches!(change(&mut h, b, |e| put(e, &around, 300, 2)), Tell::Taken { .. }));
    assert!(matches!(change(&mut h, ann, without), Tell::Taken { .. }));
    assert!(shows(&h).is_none());
}

#[test]
fn who_lost_the_line_comes_back_with_what_they_had() {
    let mut h = hub(3);
    let now = Instant::now();
    let (a, b) = (come(&mut h, "Claude", true), come(&mut h, "Codex", true));
    let id = claim(&mut h, a, &["c1"], None).expect("free");
    assert!(matches!(change(&mut h, a, |e| volume(e, "c1", 0.6)), Tell::Taken { .. }));
    let say = h.lose(a, now);
    assert!(matches!(&say[..], [(To::All, Tell::Members(m))] if m.len() == 2), "{say:?}");
    let refused = change(&mut h, b, |e| volume(e, "c1", 0.5));
    assert!(what_of(&refused).contains("Claude"), "still theirs: {}", what_of(&refused));

    // Back, under another number; and once more before the hub knows of the second loss.
    let mut was = a;
    for _ in 0..2 {
        let (me, say) = h.come_back(a, now).expect("back");
        let Tell::Welcome(w) = &say[0].1 else { panic!("no welcome") };
        assert!(me != was && w.you == me && w.ids.contains(&format!("-{me}-")));
        assert_eq!((w.taken.as_slice(), w.claims.len(), w.claims[0].who, w.claims[0].id), (&[1][..], 1, me, id));
        assert!(say.iter().any(|(to, t)| *to == To::Others(me) && matches!(t, Tell::Claims(c) if c[0].who == me)));
        assert_eq!(h.members().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["Host", "Codex", "Claude"]);
        assert!(h.is_now(a) == Some(me) && h.come_back(me, now).is_err(), "the pass is for the first one");
        assert_eq!(h.lose(was, now), Say::new(), "that was the old line");
        was = me;
    }
    assert!(matches!(change(&mut h, was, |e| volume(e, "c1", 0.7)), Tell::Taken { .. }));

    // Not after they left, were sent away, or stayed away too long; and nobody is the host.
    h.lose(was, now);
    let late = now + Duration::from_secs(121);
    assert!(h.is_now(a).is_none() && h.come_back(a, late).is_err());
    let say = h.take(b, Ask::Place(Place::default()), late);
    assert!(say.contains(&(To::All, Tell::Claims(Vec::new()))), "{say:?}");
    let ann = come(&mut h, "Ann", false);
    let ben = come(&mut h, "Ben", false);
    h.lose(ben, now);
    [ann, ben].into_iter().for_each(|who| drop(h.take(HOST, Ask::Remove(who), now)));
    h.take(b, Ask::Bye, now);
    assert!([ann, ben, b, HOST].iter().all(|w| h.come_back(*w, now).is_err()));
    // An agent not where agents are not let in any more, nor anybody while there is no room: both may
    // change, and who they were is kept for that.
    let c = come(&mut h, "Claude", true);
    for lost in [false, true] {
        if lost {
            h.lose(c, now);
        }
        h.agents = false;
        assert!(h.come_back(c, now).expect_err("kept out").contains("AI agents"));
        assert_eq!(h.is_now(c).is_some(), !lost);
    }
    h.agents = true;
    let mut last = HOST;
    while h.members().count() < MEMBERS {
        last = come(&mut h, "", false);
    }
    assert!(h.come_back(c, now).expect_err("full").contains("no more can join"));
    h.leave(last);
    assert!(h.come_back(c, now).is_ok() && h.come("x", false, now).is_err());
    assert!(h.come_back(c, now).is_ok(), "who is in has a place");
}

/// While the host may be about to leave the project, nobody hears that something counts.
#[test]
fn what_is_said_while_the_host_holds_everybody_up_counts_afterwards_in_order() {
    let mut h = hub(4);
    let now = Instant::now();
    let (a, b) = (come(&mut h, "Ann", false), come(&mut h, "Ben", false));
    let work = |h: &Hub, who: Who, n, clip: &str, v| {
        let mut e = editor(h.state(), &format!("t-{who}-"));
        assert!(volume(&mut e, clip, v));
        Ask::Change { n, change: Box::new(Change::between(h.state(), e.project())), said: String::new(), apart: false }
    };
    assert_eq!(h.take(a, Ask::Hold(true), now), Say::new(), "the host alone");
    assert_eq!(h.take(HOST, Ask::Hold(true), now), vec![(To::One(HOST), Tell::Held)]);
    let was = h.state().clone();
    let (one, two) = (work(&h, a, 1, "c1", 0.5), work(&h, b, 1, "c3", 0.7));
    assert_eq!((h.take(a, one, now), h.take(b, two, now), h.take(a, Ask::Save, now)), Default::default());
    assert_eq!(*h.state(), was);
    // Where they are is told all the same, and the host does what it likes.
    assert!(matches!(&h.take(a, Ask::Place(Place::default()), now)[..], [(_, Tell::Place(..))]));
    assert!(matches!(change(&mut h, HOST, |e| volume(e, "c2", 0.4)), Tell::Taken { .. }));
    assert_eq!(h.take(a, Ask::Hold(false), now), Say::new(), "and the host alone lets them go on");

    let say = h.take(HOST, Ask::Hold(false), now);
    let taken: Vec<Who> = say
        .iter()
        .filter_map(|(to, t)| match (to, t) {
            (To::One(w), Tell::Taken { .. }) => Some(*w),
            _ => None,
        })
        .collect();
    assert_eq!(taken, [a, b]);
    assert_eq!(say.last(), Some(&(To::One(HOST), Tell::Save(a))));
    let of = |id: &str| h.state().clips.find(id).and_then(|c| c.volume);
    assert_eq!((of("c1"), of("c2"), of("c3")), (Some(0.5), Some(0.4), Some(0.7)));
    // From here on it is as it was before.
    let three = work(&h, a, 2, "c1", 0.9);
    assert!(h.take(a, three, now).iter().any(|(to, t)| *to == To::One(a) && matches!(t, Tell::Taken { .. })));
    assert_eq!(h.take(HOST, Ask::Hold(false), now), Say::new());
}

/// Who leaves meanwhile, or gives up what they have taken on, has done so when they say it: the line
/// may end before the others go on.
#[test]
fn who_leaves_while_held_up_is_gone() {
    let mut h = hub(4);
    let now = Instant::now();
    let (a, b) = (come(&mut h, "Ann", true), come(&mut h, "Ben", true));
    let one = claim(&mut h, a, &["c1"], None).expect("hers");
    claim(&mut h, b, &["c2"], None).expect("his");
    h.take(HOST, Ask::Hold(true), now);
    let taken = |say: &Say| {
        say.iter().find_map(|(_, t)| match t {
            Tell::Claims(all) => Some(all.iter().map(|c| c.who).collect::<Vec<_>>()),
            _ => None,
        })
    };
    assert_eq!(taken(&h.take(a, Ask::Release(Some(one)), now)), Some(vec![b]));
    assert_eq!(taken(&h.take(b, Ask::Bye, now)), Some(vec![]));
    h.lose(b, now);
    assert_eq!(h.members().map(|m| m.id).collect::<Vec<_>>(), [HOST, a]);
    assert!(h.come_back(b, now).is_err(), "no place is kept for them");
}

/// Who loses the line meanwhile says what was not taken once more, and it counts once.
#[test]
fn who_loses_the_line_while_held_up_says_it_again() {
    let mut h = hub(2);
    let now = Instant::now();
    let a = come(&mut h, "Ann", false);
    let mut e = editor(h.state(), "t-");
    assert!(title(&mut e, 100));
    let change = Box::new(Change::between(h.state(), e.project()));
    let ask = || Ask::Change { n: 1, change: change.clone(), said: String::new(), apart: false };
    h.take(HOST, Ask::Hold(true), now);
    h.take(a, ask(), now);
    h.lose(a, now);
    let (me, say) = h.come_back(a, now).expect("back");
    assert!(matches!(&say[0].1, Tell::Welcome(w) if w.taken.is_empty()));
    assert_eq!(h.take(me, ask(), now), Say::new());
    let say = h.take(HOST, Ask::Hold(false), now);
    assert_eq!(say.iter().filter(|(_, t)| matches!(t, Tell::Taken { .. })).count(), 1);
    assert_eq!(h.state().clips.iter().count(), 3);
}

#[test]
fn no_more_waits_than_everybody_can_have_on_their_way() {
    let mut h = hub(1);
    let now = Instant::now();
    let (a, b) = (come(&mut h, "Ann", false), come(&mut h, "Ben", false));
    h.take(HOST, Ask::Hold(true), now);
    let mut said = 0;
    let say = loop {
        let say = h.take(a, Ask::Name("Ann".into()), now);
        if !say.is_empty() {
            break say;
        }
        said += 1;
    };
    assert!((MEMBERS * ON_THEIR_WAY..100_000).contains(&said), "{said}");
    assert!(matches!(&say[0], (To::Last(w), Tell::Over(_)) if *w == a), "{say:?}");
    assert_eq!(h.members().map(|m| m.id).collect::<Vec<_>>(), [HOST, b]);
    h.take(HOST, Ask::Hold(false), now);
    assert_eq!(h.members().count(), 2);
}

#[test]
fn who_asks_for_everything_again_and_again_is_let_go() {
    let mut h = hub(2);
    let (now, a) = (Instant::now(), come(&mut h, "Ann", false));
    let whole = |say: Say| matches!(&say[..], [(To::One(_), Tell::Welcome(_))]);
    assert!((0..8).all(|_| whole(h.take(a, Ask::Again, now))));
    let later = now + Duration::from_secs(61);
    assert!((0..8).all(|_| whole(h.take(a, Ask::Again, later))));
    let say = h.take(a, Ask::Again, later);
    assert!(matches!(&say[0], (To::Last(w), Tell::Over(_)) if *w == a), "{say:?}");
    assert_eq!(h.members().count(), 1);
}

#[test]
fn what_somebody_names_is_no_longer_than_a_name_is() {
    let mut h = hub(2);
    let a = come(&mut h, "Ann", false);
    let long = "x".repeat(1 << 20);
    let place = Place { nests: vec![long.clone(); 65], clips: vec!["c1".into(), long.clone()], ..Default::default() };
    let say = h.take(a, Ask::Place(Place { doing: long, ..place }), Instant::now());
    let [(_, Tell::Place(_, p))] = &say[..] else { panic!("{say:?}") };
    assert!(p.nests == [""; 64] && p.clips == ["c1", ""] && p.doing.len() < 210, "{p:?}");
}

#[test]
fn a_claim_ends_when_nothing_is_heard_of_who_has_it() {
    let mut h = hub(3);
    let (a, b) = (come(&mut h, "Claude", true), come(&mut h, "Codex", true));
    claim(&mut h, a, &["c1"], None).expect("free");
    let later = Instant::now() + Duration::from_secs(601);
    let say = h.take(b, Ask::Place(Place::default()), later);
    assert!(say.contains(&(To::All, Tell::Claims(Vec::new()))), "{say:?}");
}

#[test]
fn only_the_host_has_people_leave_and_says_how_saving_went() {
    let mut h = hub(1);
    let (a, b) = (come(&mut h, "Ann", false), come(&mut h, "Ben", false));
    for ask in [Ask::Remove(b), Ask::Remove(HOST), Ask::Saved(Ok(())), Ask::File(None)] {
        assert_eq!(h.take(a, ask, Instant::now()), Say::new());
    }
    assert_eq!(h.take(a, Ask::Save, Instant::now()), vec![(To::One(HOST), Tell::Save(a))]);
    assert_eq!(h.take(HOST, Ask::Remove(HOST), Instant::now()), Say::new());
    let say = h.take(HOST, Ask::Remove(b), Instant::now());
    assert!(matches!(&say[0], (To::Last(w), Tell::Removed) if *w == b));
    assert_eq!(h.members().count(), 2);
    assert_eq!(h.take(b, Ask::Again, Instant::now()), Say::new(), "they are gone");
}
