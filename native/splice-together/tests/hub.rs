//! Who is let in, what is told, and work that agents have taken on.

mod common;

use std::time::{Duration, Instant};

use common::{delete, editor, film, put, title, volume, with_sound};
use splice_model::Time;
use splice_model::change::Change;
use splice_model::edit::session::Editor;
use splice_together::hub::{Hub, MEMBERS, Say, To};
use splice_together::words::{Ask, Claim, HOST, Place, Tell, Who};

fn hub(clips: i64) -> Hub {
    let mut h = Hub::new(film(clips), "Host", "t", Some("/films/a.splice".into()), Instant::now());
    h.agents = true;
    h
}

fn come(h: &mut Hub, name: &str, agent: bool) -> Who {
    h.come(name, agent, true, Instant::now()).expect("let in").0
}

fn change(h: &mut Hub, who: Who, f: impl FnOnce(&mut Editor) -> bool) -> Tell {
    let mut e = editor(h.state(), &format!("t-{who}-"));
    assert!(f(&mut e), "the edit was refused");
    let change = Box::new(Change::between(h.state(), e.project()));
    let say = h.take(who, Ask::Change { n: 1, change, said: String::new() }, Instant::now());
    let own = say.into_iter().find(|(to, _)| *to == To::One(who));
    own.expect("an answer").1
}

fn what(t: &Tell) -> &str {
    match t {
        Tell::Taken { did, .. } => &did.what,
        Tell::Refused { why, .. } => why,
        t => panic!("{t:?}"),
    }
}

fn claim(h: &mut Hub, who: Who, clips: &[&str], span: Option<(i64, i64)>) -> Result<u32, String> {
    let c = Claim {
        id: 0,
        who: 0,
        nests: Vec::new(),
        clips: clips.iter().map(|c| c.to_string()).collect(),
        span: span.map(|(a, b)| (Time::from_secs(a), Time::from_secs(b))),
        what: "colour of scene 1".into(),
    };
    let say = h.take(who, Ask::Claim(c), Instant::now());
    say.into_iter().find_map(|(_, t)| if let Tell::Claimed(a) = t { Some(a) } else { None }).expect("an answer")
}

#[test]
fn agents_come_in_only_where_they_may_and_names_are_told_apart() {
    let mut h = Hub::new(film(1), "Host", "t", None, Instant::now());
    let e = h.come("Claude", true, true, Instant::now()).expect_err("not allowed");
    assert!(e.contains("Work together"), "{e}");
    h.agents = true;
    let (a, b) = (come(&mut h, "Claude\u{202e}\n", true), come(&mut h, "Claude", true));
    let names: Vec<&str> = h.members().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["Host", "Claude", "Claude 2"]);
    assert_ne!(a, b);
    while h.members().count() < MEMBERS {
        come(&mut h, "", false);
    }
    assert!(h.come("One more", false, true, Instant::now()).is_err());
    let say = h.leave(a);
    assert!(matches!(&say[..], [(To::All, Tell::Members(m))] if m.len() == MEMBERS - 1));
    assert_eq!(h.leave(a), Say::new());
    assert!(come(&mut h, "Later", false) > b, "a number is given once");
    // Somebody who says later what they are called.
    let say = h.take(b, Ask::Name("Host".into()), Instant::now());
    assert!(matches!(&say[..], [(To::All, Tell::Members(m))] if m.iter().any(|m| m.id == b && m.name == "Host 2")));
}

#[test]
fn where_the_file_is_only_this_computer_hears() {
    let mut h = hub(1);
    for here in [true, false] {
        let (_, say) = h.come("Somebody", false, here, Instant::now()).expect("let in");
        let Tell::Welcome(w) = &say[0].1 else { panic!("no welcome") };
        assert_eq!(w.file.is_some(), here);
        // (Nor when they ask again.)
        let say = h.take(w.you, Ask::Again, Instant::now());
        assert!(matches!(&say[0].1, Tell::Welcome(w) if w.file.is_some() == here));
    }
    let moved = Some("/films/b.splice".to_string());
    let say = h.take(HOST, Ask::File(moved.clone()), Instant::now());
    assert_eq!(say, vec![(To::One(1), Tell::File(moved))]);
}

#[test]
fn what_was_done_is_told_in_plain_words() {
    let mut h = hub(5);
    let a = come(&mut h, "Ann", false);
    assert_eq!(what(&change(&mut h, a, |e| put(e, "c4", 200, 2))), "moved “Interview”");
    assert_eq!(what(&change(&mut h, a, |e| volume(e, "c1", 0.5))), "changed the sound of “Interview”");
    let said = change(&mut h, a, |e| delete(e, "c0", true));
    assert_eq!(what(&said), "removed “Interview”; moved “Interview” and 3 others");
    let said = change(&mut h, a, |e| title(e, 400));
    assert!(what(&said).starts_with("added “"), "{}", what(&said));

    // A picture and its sound are one thing.
    let mut h = Hub::new(with_sound(2), "Host", "t", None, Instant::now());
    let a = come(&mut h, "Ann", false);
    let said = change(&mut h, a, |e| {
        delete(e, "c0", false);
        delete(e, "s0", false);
        true
    });
    assert_eq!(what(&said), "removed “Interview”");
}

#[test]
fn what_an_agent_has_taken_on_other_agents_leave_alone_and_people_do_not() {
    let mut h = hub(8);
    let (a, b, ann) = (come(&mut h, "Claude", true), come(&mut h, "Codex", true), come(&mut h, "Ann", false));
    let id = claim(&mut h, a, &["c1"], Some((40, 60))).expect("free");
    // The same clip, a clip in the stretch, and one that comes into it.
    let said = change(&mut h, b, |e| volume(e, "c1", 0.5));
    assert!(what(&said).contains("Claude") && what(&said).contains("colour of scene 1"), "{}", what(&said));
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
