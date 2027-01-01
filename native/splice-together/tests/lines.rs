//! Joining over the encrypted line: who gets in, who does not, and how it ends.

mod common;

use std::io::{Read as _, Write as _};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{alike, editor, film, title, volume};
use splice_model::edit::session::Editor;
use splice_model::{Time, ValidProject};
use splice_together::line::{FROM_MEMBER, Invitation};
use splice_together::seat::Seat;
use splice_together::session::{Ended, Sharing, Wake, Way, join, share};
use splice_together::words::{Ask, Claim, HOST, Place, Tell};

const SOON: Duration = Duration::from_secs(20);

fn quiet() -> Wake {
    Arc::new(|| {})
}

struct Person {
    way: Way,
    /// What they come back with.
    pass: String,
    seat: Seat,
    editor: Editor,
    ended: Option<String>,
    lost: Vec<String>,
    /// How much is taken on.
    claims: usize,
}

impl Person {
    fn frame(&mut self) {
        while let Ok(Some(t)) = self.way.next() {
            match &t {
                Tell::Over(why) => self.ended = Some(why.clone()),
                Tell::Removed => self.ended = Some("removed".into()),
                Tell::Claims(all) => self.claims = all.len(),
                _ => {}
            }
            let moved = self.seat.take(&t, &self.editor.project().clone()).expect("it can be followed");
            self.lost.extend(moved.lost.map(|l| l.why));
            self.editor.absorb(&moved.change).expect("it fits");
        }
        if let Some(ask) = self.seat.send(&self.editor.project().clone(), "") {
            self.way.say(ask);
        }
    }
}

fn host(p: &ValidProject) -> (Sharing, Person) {
    let (s, way, seat) = share(p, "Host", None, quiet()).expect("shared");
    (s, Person { way, pass: String::new(), seat, editor: editor(p, "id-"), ended: None, lost: Vec::new(), claims: 0 })
}

fn guest(to: &Invitation, name: &str, agent: bool) -> Result<Person, String> {
    come(to, None, name, agent)
}

fn come(to: &Invitation, pass: Option<&str>, name: &str, agent: bool) -> Result<Person, String> {
    let (way, w) = join(to, pass, name, agent, quiet())?;
    let p = w.project.clone().open().expect("valid");
    let seat = Seat::new(w.you, p.clone());
    Ok(Person { way, pass: w.pass.clone(), seat, editor: editor(&p, &w.ids), ended: None, lost: Vec::new(), claims: 0 })
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + SOON;
    while !done() {
        assert!(Instant::now() < end, "{what}: not within {SOON:?}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn several_at_once_on_a_real_line() {
    let base = film(40);
    let (sharing, mut a) = host(&base);
    sharing.agents(true);
    let invitation: Invitation = sharing.invitation().to_string().parse().expect("it reads back");
    assert_eq!(invitation, sharing.invitation());
    let others: Vec<_> = (0..5)
        .map(|k| {
            let to = invitation.clone();
            std::thread::spawn(move || {
                let mut me = guest(&to, &format!("Guest {k}"), k % 2 == 0).expect("let in");
                for i in 0..20 {
                    // (Each their own clips, and one that all want.)
                    volume(&mut me.editor, &format!("c{}", k * 8 + i % 7), 0.01 * f64::from(i + 1));
                    me.frame();
                    if i % 5 == 0 {
                        title(&mut me.editor, 500 + i64::from(k * 100 + i * 4));
                        me.frame();
                    }
                    volume(&mut me.editor, "c39", 0.1 * f64::from(k));
                    me.frame();
                }
                me
            })
        })
        .collect();
    let mut all: Vec<Person> = Vec::new();
    for t in others {
        while !t.is_finished() {
            a.frame();
        }
        all.push(t.join().expect("no panic"));
    }
    all.push(a);
    until("all have the same", || {
        all.iter_mut().for_each(Person::frame);
        let level = |p: &Person| p.seat.level(p.editor.project());
        all.iter().all(|p| level(p) && alike(p.editor.project(), all[5].editor.project()))
            && all[5].editor.project().clips.len() == 60
    });
    for (k, p) in all[..5].iter().enumerate() {
        for i in 0..7 {
            let v = p.editor.project().clip(&format!("c{}", k * 8 + i)).and_then(|c| c.volume);
            assert_eq!(v, Some(0.01 * (if i < 6 { 15 + i } else { 14 }) as f64), "clip {i} of guest {k}");
        }
    }
    drop(sharing);
    until("they hear that it is over", || {
        all[..5].iter_mut().for_each(Person::frame);
        all[..5].iter().all(|p| p.ended.is_some() && p.way.next() == Err(Ended))
    });
}

#[test]
fn only_who_was_invited_gets_in() {
    let (sharing, mut a) = host(&film(2));
    let good = sharing.invitation().to_string();
    let (rest, last) = good.split_at(good.len() - 1);
    let other = |c: &str| if c == "0" { "1" } else { "0" };
    // Another secret.
    let wrong: Invitation = format!("{rest}{}", other(last)).parse().expect("it reads");
    let e = guest(&wrong, "Eve", false).err().expect("kept out");
    assert!(e.contains("does not hold any more"), "{e}");
    // Another key: somebody who only pretends to be there.
    let at = good.rfind('/').expect("a code") + 1;
    let wrong: Invitation =
        format!("{}{}{}", &good[..at], other(&good[at..=at]), &good[at + 1..]).parse().expect("it reads");
    let e = guest(&wrong, "Ann", false).err().expect("not trusted");
    assert!(e.contains("Somebody else answers"), "{e}");
    // An agent where agents may not.
    let good: Invitation = good.parse().expect("it reads");
    let e = guest(&good, "Claude", true).err().expect("kept out");
    assert!(e.contains("AI agents are not let into"), "{e}");
    // Somebody who says nothing, or nonsense, is in nobody's way.
    let silent = TcpStream::connect(("127.0.0.1", good.port)).expect("a door");
    let mut loud = TcpStream::connect(("127.0.0.1", good.port)).expect("a door");
    loud.write_all(b"GET / HTTP/1.1\r\n\r\n").expect("said");
    let _ = loud.shutdown(Shutdown::Write);
    let _ = loud.read_to_end(&mut Vec::new());
    let mut ann = guest(&good, "Ann", false).expect("let in");
    drop(silent);
    volume(&mut ann.editor, "c1", 0.5);
    until("the host has it", || {
        ann.frame();
        a.frame();
        a.editor.project().clip("c1").and_then(|c| c.volume) == Some(0.5)
    });
}

#[test]
fn who_is_asked_to_leave_stays_out() {
    let (sharing, mut a) = host(&film(2));
    let old = sharing.invitation();
    let (mut ann, mut ben) = (guest(&old, "Ann", false).expect("in"), guest(&old, "Ben", false).expect("in"));
    sharing.remove(ann.seat.me).expect("removed");
    until("Ann hears it", || {
        ann.frame();
        ann.ended.is_some() && ann.way.next() == Err(Ended)
    });
    assert_eq!(ann.ended.as_deref(), Some("removed"));
    assert!(guest(&old, "Ann", false).is_err(), "the old invitation still holds");
    volume(&mut ben.editor, "c0", 0.5);
    until("Ben works on", || {
        ben.frame();
        a.frame();
        a.editor.project().clip("c0").and_then(|c| c.volume) == Some(0.5)
    });
    assert!(guest(&sharing.invitation(), "Cleo", false).is_ok());
    assert!(ben.ended.is_none() && HOST == a.seat.me);

    // Who stayed comes back after a lost line, though the invitation they had holds no more.
    let (pass, was) = (ben.pass.clone(), ben.seat.me);
    let mut ben = come(&old, Some(&pass), "Ben", false).expect("back");
    assert!(ben.seat.me != was);
    volume(&mut ben.editor, "c1", 0.5);
    until("Ben works on", || {
        ben.frame();
        a.frame();
        a.editor.project().clip("c1").and_then(|c| c.volume) == Some(0.5)
    });
    // And again with the same pass: that they were back may never have reached them.
    let before = ben.seat.me;
    let again = come(&old, Some(&pass), "Ben", false).expect("back");
    assert!(again.seat.me != before && again.pass == pass);
    until("the line before is over", || ben.way.next() == Err(Ended));
    // Not with the pass of who was sent away, nor one that is made up.
    let made_up = pass.replacen(&was.to_string(), &again.seat.me.to_string(), 1);
    for (pass, who) in [(&ann.pass, "Ann"), (&made_up, "Eve")] {
        assert!(come(&sharing.invitation(), Some(pass), who, false).is_err(), "{who} got in");
    }
    assert!(come(&old, Some(&format!("{HOST}-{}", &pass[2..])), "Eve", false).is_err());
}

/// Who leaves while the others are busy has said goodbye all the same, and what they did last counts.
#[test]
fn what_is_said_last_is_heard_however_much_goes_on() {
    let (sharing, mut a) = host(&film(8));
    sharing.agents(true);
    let to = sharing.invitation();
    for i in 0..8 {
        let mut claude = guest(&to, "Claude", true).expect("in");
        let clip = format!("c{i}");
        let claim =
            Claim { id: 0, who: 0, nests: Vec::new(), clips: vec![clip.clone()], span: None, what: "it".into() };
        claude.way.say(Ask::Claim(claim));
        until("the claim", || {
            claude.frame();
            a.frame();
            a.claims == 1
        });
        for k in 0..200 {
            a.way.say(Ask::Place(Place { time: Time::from_secs(1000 * i + k), ..Default::default() }));
        }
        volume(&mut claude.editor, &clip, 0.25);
        claude.frame();
        claude.way.say(Ask::Bye);
        drop(claude);
        until("nothing being taken on any more", || {
            a.frame();
            a.claims == 0
        });
        assert_eq!(a.editor.project().clip(&clip).and_then(|c| c.volume), Some(0.25));
    }
}

#[test]
fn who_has_said_goodbye_hears_nothing_more() {
    let (sharing, _a) = host(&film(2));
    let ann = guest(&sharing.invitation(), "Ann", false).expect("in");
    ann.way.say(Ask::Bye);
    until("the end of the line", || ann.way.next() == Err(Ended));
}

#[test]
fn agents_leave_when_they_are_no_longer_let_in() {
    let (sharing, _a) = host(&film(2));
    sharing.agents(true);
    let mut claude = guest(&sharing.invitation(), "Claude", true).expect("in");
    let mut ann = guest(&sharing.invitation(), "Ann", false).expect("in");
    sharing.agents(false);
    until("the agent hears it", || {
        claude.frame();
        ann.frame();
        claude.ended.is_some()
    });
    assert!(ann.ended.is_none());
}

#[test]
fn the_door_opens_to_others_and_who_is_in_stays() {
    // (The port that everybody tries first: another test could take it while the door is opened anew.)
    let _held = std::net::TcpListener::bind(("127.0.0.1", 24874));
    let (mut sharing, mut a) = host(&film(2));
    let mut ann = guest(&sharing.invitation(), "Ann", false).expect("in");
    let port = sharing.invitation().port;
    assert_eq!(sharing.invitation().hosts, ["127.0.0.1"]);
    sharing.open(true).expect("opened");
    assert_eq!(sharing.invitation().port, port, "an invitation given out holds on");
    let there = sharing.invitation();
    // (A computer with no network has no other address.)
    let mut ben = guest(&there, "Ben", false).expect("in");
    sharing.open(false).expect("closed again");
    volume(&mut ann.editor, "c0", 0.5);
    volume(&mut ben.editor, "c1", 0.5);
    until("both work on", || {
        [&mut a, &mut ann, &mut ben].into_iter().for_each(Person::frame);
        let p = a.editor.project();
        ["c0", "c1"].iter().all(|c| p.clip(c).and_then(|c| c.volume) == Some(0.5))
    });
}

#[test]
fn a_large_project_comes_whole() {
    let base = film(6000);
    let (sharing, mut a) = host(&base);
    let began = Instant::now();
    let mut ann = guest(&sharing.invitation(), "Ann", false).expect("in");
    println!("joined a project of 6000 clips in {:?}", began.elapsed());
    assert!(alike(ann.editor.project(), &base));
    let began = Instant::now();
    volume(&mut ann.editor, "c5999", 0.5);
    until("the host has it", || {
        ann.frame();
        a.frame();
        a.editor.project().clip("c5999").and_then(|c| c.volume) == Some(0.5)
    });
    println!("a change of it reached the other in {:?}", began.elapsed());
    a.way.say(Ask::Bye);
}

/// More than the hub takes at once is refused here, and the line goes on.
#[test]
fn too_much_at_once_is_refused() {
    let base = film(3);
    let (sharing, mut a) = host(&base);
    let mut ann = guest(&sharing.invitation(), "Ann", false).expect("in");
    let mut q = base.to_project();
    q.extra.insert("notes".into(), "x".repeat(FROM_MEMBER).into());
    ann.editor.replace_current(ValidProject::check(q).expect("valid"));
    until("it is refused", || {
        ann.frame();
        !ann.lost.is_empty()
    });
    assert!(ann.lost[0].contains("in several parts"), "{:?}", ann.lost);
    assert!(alike(ann.editor.project(), &base));
    volume(&mut ann.editor, "c1", 0.5);
    until("the host has the next one", || {
        ann.frame();
        a.frame();
        a.editor.project().clip("c1").and_then(|c| c.volume) == Some(0.5)
    });
}

#[test]
fn an_invitation_is_read_whole_or_not_at_all() {
    let (sharing, _a) = host(&film(1));
    let good = sharing.invitation().to_string();
    assert!(
        !format!("{:?}", sharing.invitation()).contains(good.rsplit('/').next().expect("a code")),
        "it would be logged"
    );
    for bad in [
        "",
        "splice://",
        "http://127.0.0.1:1/00",
        &good[1..],
        &good[..good.len() - 2],
        &format!("{good}00"),
        &good.replace("127.0.0.1", ""),
        &good.replace("127.0.0.1", "a b"),
        &format!("{}é", &good[..good.len() - 2]),
    ] {
        assert!(bad.parse::<Invitation>().is_err(), "{bad:?}");
    }
    let six = good.replace("127.0.0.1", "192.168.1.2,[fe80::1]");
    let read: Invitation = format!("  {six}\n").parse().expect("it reads");
    assert_eq!((read.hosts.clone(), read.to_string()), (vec!["192.168.1.2".into(), "fe80::1".into()], six));
}
