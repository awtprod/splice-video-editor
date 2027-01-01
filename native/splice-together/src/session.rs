//! A project being shared: the hub on a thread of its own, the door that others come in by, and
//! the lines to them. And joining one.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use splice_model::ValidProject;

use crate::hub::{Hub, Say, To};
use crate::line::{self, Entry, FROM_HUB, FROM_MEMBER, Greeting, Invitation, Key, Line, framed};
use crate::seat::Seat;
use crate::words::{Ask, FORM, HOST, Hello, Tell, Welcome, Who};

/// The port, unless another program has it.
const PORT: u16 = 24874;
/// The most who are greeted at once.
const GREETED: usize = 16;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Called when there is something to hear.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// What reaches the hub's thread.
enum Event {
    /// Somebody who has the secret, or a pass.
    Come(Box<Greeting>, Hello, Entry),
    Said(Who, Box<Ask>),
    Gone(Who),
    Agents(bool),
    /// The host shares it no more.
    Stop(String),
}

/// How a member speaks with the hub, and hears of it.
pub struct Way {
    says: Says,
    hears: Receiver<Tell>,
    /// The number of a change that is more than the hub takes at once: it was not sent.
    too_much: Cell<Option<u64>>,
}

enum Says {
    /// In the window that shares the project.
    Hub(Sender<Event>),
    Line(Line),
}

/// Nothing more will be heard.
#[derive(Debug, PartialEq, Eq)]
pub struct Ended;

impl Way {
    /// False when nothing more is taken in.
    pub fn say(&self, ask: Ask) -> bool {
        match &self.says {
            Says::Hub(tx) => tx.send(Event::Said(HOST, Box::new(ask))).is_ok(),
            Says::Line(line) => {
                let m = framed(&ask);
                match ask {
                    // (The hub would end the line, and get the same again on the next one.)
                    Ask::Change { n, .. } if m.len() > FROM_MEMBER => {
                        self.too_much.set(Some(n));
                        true
                    }
                    _ => line.send(m),
                }
            }
        }
    }

    /// What was said to this member and not yet heard.
    pub fn next(&self) -> Result<Option<Tell>, Ended> {
        if let Some(n) = self.too_much.take() {
            let why = "It is more than can be sent to the others at once: do it in several parts.".into();
            return Ok(Some(Tell::Refused { n, why }));
        }
        match self.hears.try_recv() {
            Ok(t) => Ok(Some(t)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(Ended),
        }
    }
}

/// How the hub reaches a member.
enum Out {
    Here(Sender<Tell>, Wake),
    Line(Line),
}

struct Work {
    hub: Hub,
    key: Arc<Key>,
    outs: BTreeMap<Who, Out>,
    /// To this very thread.
    tx: Sender<Event>,
}

impl Work {
    fn run(mut self, rx: Receiver<Event>) {
        for e in rx {
            let now = Instant::now();
            let say = match e {
                Event::Come(greeting, hello, entry) => self.come(*greeting, &hello, entry, now),
                Event::Said(who, ask) => {
                    if matches!(*ask, Ask::Bye) {
                        // (They hear nothing more either.)
                        self.outs.remove(&who);
                    }
                    self.hub.take(who, *ask, now)
                }
                Event::Gone(who) => {
                    self.outs.remove(&who);
                    self.hub.lose(who, now)
                }
                Event::Agents(on) => {
                    self.hub.agents = on;
                    let agents = self.hub.members().filter(|m| m.agent && !on).map(|m| m.id);
                    let why = "The person who shares the project does not let AI agents work in it any more.";
                    let mut say: Say = agents.map(|who| (To::Last(who), Tell::Over(why.into()))).collect();
                    let gone: Vec<Who> =
                        say.iter().filter_map(|(to, _)| if let To::Last(w) = to { Some(*w) } else { None }).collect();
                    gone.into_iter().for_each(|who| say.extend(self.hub.leave(who)));
                    say
                }
                Event::Stop(why) => {
                    self.outs.remove(&HOST);
                    self.deliver(vec![(To::All, Tell::Over(why))], now);
                    // (The lines end once that is sent.)
                    return;
                }
            };
            self.deliver(say, now);
        }
    }

    fn come(&mut self, greeting: Greeting, hello: &Hello, entry: Entry, now: Instant) -> Say {
        let mut come = match entry {
            Entry::New => self.hub.come(&hello.name, hello.agent, now),
            Entry::Back(first) => {
                // (The line they have lost, if it is not known here yet.)
                let was = self.hub.is_now(first);
                let come = self.hub.come_back(first, now);
                come.inspect(|_| drop(was.and_then(|w| self.outs.remove(&w))))
            }
        };
        if let Ok((who, say)) = &mut come
            && let Some((_, Tell::Welcome(w))) = say.first_mut()
        {
            // (The same one each time: they may never hear of this.)
            w.pass = self.key.pass(if let Entry::Back(first) = entry { first } else { *who });
        }
        let who = come.as_ref().map_or(Who::MAX, |(who, _)| *who);
        let tx = self.tx.clone();
        let hears = move |ask: Option<Ask>| match ask {
            Some(ask) => who != Who::MAX && tx.send(Event::Said(who, Box::new(ask))).is_ok(),
            None => {
                let _ = tx.send(Event::Gone(who));
                false
            }
        };
        match (greeting.talk(FROM_MEMBER, hears), come) {
            (Ok(line), Ok((who, say))) => {
                self.outs.insert(who, Out::Line(line));
                say
            }
            (Ok(line), Err(why)) => {
                line.say(&Tell::Over(why));
                Say::new()
            }
            (Err(_), Ok((who, _))) => self.hub.lose(who, now),
            (Err(_), Err(_)) => Say::new(),
        }
    }

    fn deliver(&mut self, say: Say, now: Instant) {
        let mut all = std::collections::VecDeque::from(say);
        while let Some((to, tell)) = all.pop_front() {
            let bytes = OnceLock::new();
            let mut dead = Vec::new();
            for (who, out) in &self.outs {
                let meant = match to {
                    To::One(w) | To::Last(w) => w == *who,
                    To::Others(w) => w != *who,
                    To::All => true,
                };
                let heard = !meant
                    || match out {
                        Out::Here(tx, wake) => {
                            let sent = tx.send(tell.clone()).is_ok();
                            wake();
                            sent
                        }
                        Out::Line(line) => line.send(bytes.get_or_init(|| framed(&tell)).clone()),
                    };
                if !heard {
                    dead.push(*who);
                }
            }
            if let To::Last(who) = to {
                dead.push(who);
            }
            for who in dead {
                // (The line ends when nobody speaks into it any more.)
                self.outs.remove(&who);
                all.extend(self.hub.lose(who, now));
            }
        }
    }
}

/// The door: open until it is dropped.
struct Door {
    port: u16,
    shut: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Door {
    fn drop(&mut self) {
        self.shut.store(true, Ordering::Release);
        // (It lets the port go before this is over: the next door may want it.)
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

impl Door {
    fn open(port: u16, others: bool, key: &Arc<Key>, tx: &Sender<Event>) -> std::io::Result<Door> {
        // (Windows and macOS give a port to two when one of them listens on all addresses, and one only on
        // this computer's own: who comes from here is then sent to the second, whoever they want.)
        let here = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        if port != 0 && TcpStream::connect_timeout(&here, Duration::from_millis(100)).is_ok() {
            return Err(std::io::ErrorKind::AddrInUse.into());
        }
        let on = if others { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
        let door = TcpListener::bind((on, port))?;
        // (Whether it is to be shut is looked at as well. A connection to wake it by may end elsewhere.)
        door.set_nonblocking(true)?;
        let port = door.local_addr()?.port();
        let (shut, greeted) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        let (closed, key, tx) = (shut.clone(), key.clone(), tx.clone());
        let thread = std::thread::Builder::new().name("splice-together".into()).spawn(move || {
            // (Who came before it was shut is heard. No more than that: they could come without end.)
            let mut last = GREETED;
            while last > 0 {
                let shut = closed.load(Ordering::Acquire);
                last -= usize::from(shut);
                // (On Windows and macOS a line is like the door that it came in by.)
                let come = door.accept().and_then(|(s, _)| s.set_nonblocking(false).map(|()| s));
                let Ok(s) = come else {
                    if shut {
                        return;
                    }
                    std::thread::park_timeout(Duration::from_millis(50));
                    continue;
                };
                if greeted.fetch_add(1, Ordering::AcqRel) >= GREETED {
                    greeted.fetch_sub(1, Ordering::AcqRel);
                    continue;
                }
                let (key, tx, count) = (key.clone(), tx.clone(), greeted.clone());
                let work = move || {
                    if let Some((greeting, hello, entry)) = greet(s, &key) {
                        let _ = tx.send(Event::Come(Box::new(greeting), hello, entry));
                    }
                    count.fetch_sub(1, Ordering::AcqRel);
                };
                if std::thread::Builder::new().name("splice-together-greets".into()).spawn(work).is_err() {
                    greeted.fetch_sub(1, Ordering::AcqRel);
                }
            }
        })?;
        Ok(Door { port, shut, thread: Some(thread) })
    }
}

/// Hears who wants to come in, and whether they may.
fn greet(s: TcpStream, key: &Key) -> Option<(Greeting, Hello, Entry)> {
    let mut greeting = Greeting::answer(s, key).ok()?;
    let hello = greeting.hear_first::<Hello>().ok()?;
    let why = match key.lets_in(&hello.secret) {
        None => "This invitation does not hold any more: ask for a new one.".to_string(),
        Some(_) if hello.form != FORM || hello.version != VERSION => format!(
            "Both have to use the same version of Splice: this project is shared from {VERSION}, and you have {}.",
            crate::words::name(&hello.version)
        ),
        Some(entry) => return Some((greeting, hello, entry)),
    };
    let _ = greeting.say(&Tell::Over(why));
    greeting.end();
    None
}

/// A project this window shares. Dropped, it is shared no more.
pub struct Sharing {
    tx: Sender<Event>,
    key: Arc<Key>,
    door: Option<Door>,
    /// Others than on this computer can reach it.
    others: bool,
}

impl Drop for Sharing {
    fn drop(&mut self) {
        self.door = None;
        let _ = self.tx.send(Event::Stop("The project is not shared any more.".into()));
    }
}

/// Shares `project` as `name`, for others on this computer to begin with. The way is the host's own.
pub fn share(
    project: &ValidProject,
    name: &str,
    file: Option<String>,
    wake: Wake,
) -> Result<(Sharing, Way, Seat), String> {
    let (tx, rx) = channel();
    let (tell, hears) = channel();
    let tag = line::hex(&line::random::<3>()?);
    let hub = Hub::new(project.clone(), name, &tag, file, Instant::now());
    let key = Arc::new(Key::new()?);
    let outs = BTreeMap::from([(HOST, Out::Here(tell, wake))]);
    let work = Work { hub, key: key.clone(), outs, tx: tx.clone() };
    let hub = std::thread::Builder::new().name("splice-together-hub".into()).spawn(move || work.run(rx));
    hub.map_err(|e| format!("The project cannot be shared: {e}."))?;
    let mut sharing = Sharing { tx: tx.clone(), key, door: None, others: false };
    sharing.open(false)?;
    Ok((sharing, Way { says: Says::Hub(tx), hears, too_much: Cell::default() }, Seat::new(HOST, project.clone())))
}

impl Sharing {
    /// Opens the door to this computer alone, or to `others` as well. Who is in stays in.
    pub fn open(&mut self, others: bool) -> Result<(), String> {
        let before = self.door.take().map(|d| d.port);
        let opened = [before.unwrap_or(PORT), 0].into_iter().map(|p| Door::open(p, others, &self.key, &self.tx));
        let mut why = String::new();
        for door in opened {
            match door {
                Ok(d) => {
                    (self.door, self.others) = (Some(d), others);
                    return Ok(());
                }
                Err(e) => why = format!("Splice cannot listen for others: {e}."),
            }
        }
        Err(why)
    }

    pub fn to_others(&self) -> bool {
        self.others
    }

    /// Lets AI agents in, or has them leave.
    pub fn agents(&self, on: bool) {
        let _ = self.tx.send(Event::Agents(on));
    }

    /// Has somebody leave. The invitation is another one from now on: they have the old one. (Who
    /// stays comes back with a pass of their own when the line is lost.)
    pub fn remove(&self, who: Who) -> Result<(), String> {
        self.key.renew()?;
        let _ = self.tx.send(Event::Said(HOST, Box::new(Ask::Remove(who))));
        Ok(())
    }

    /// What somebody needs to join: from another computer, if they can reach this one.
    pub fn invitation(&self) -> Invitation {
        let port = self.door.as_ref().map_or(0, |d| d.port);
        let hosts = if self.others { line::addresses() } else { Vec::new() };
        let i = self.key.invitation(hosts, port);
        if i.hosts.is_empty() { i.here() } else { i }
    }
}

/// Joins a shared project as `name`, or comes back to it with the `pass` of the last [`Welcome`].
/// (It takes as long as reaching the other computer does.)
pub fn join(
    to: &Invitation,
    pass: Option<&str>,
    name: &str,
    agent: bool,
    wake: Wake,
) -> Result<(Way, Box<Welcome>), String> {
    let mut greeting = Greeting::reach(to)?;
    let secret = pass.map_or_else(|| to.secret(), str::to_string);
    let hello = Hello { form: FORM, version: VERSION.into(), secret, name: name.into(), agent };
    greeting.say(&hello)?;
    let welcome = match greeting.hear::<Tell>(FROM_HUB)? {
        Tell::Welcome(w) => w,
        Tell::Over(why) => return Err(why),
        _ => return Err("The other side says something else than was expected.".into()),
    };
    let (tx, hears) = channel();
    let mut tx = Some(tx);
    let told = move |tell: Option<Tell>| {
        let goes_on = match (tell, &tx) {
            (Some(t), Some(tx)) => tx.send(t).is_ok(),
            _ => {
                tx = None;
                false
            }
        };
        wake();
        goes_on
    };
    let line = greeting.talk(FROM_HUB, told).map_err(|e| format!("The connection was lost: {e}."))?;
    Ok((Way { says: Says::Line(line), hears, too_much: Cell::default() }, welcome))
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;

    fn door(port: u16, others: bool) -> std::io::Result<Door> {
        Door::open(port, others, &Arc::new(Key::new().expect("a key")), &channel().0)
    }

    /// Also where the system would give it to both.
    #[test]
    fn a_port_that_somebody_else_has_is_left_to_them() {
        for others in [false, true] {
            let on = if others { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
            let theirs = TcpListener::bind((on, 0)).expect("a port");
            let port = theirs.local_addr().expect("an address").port();
            assert!(door(port, others).is_err(), "{others}");
        }
    }

    /// Who had come before the door was shut is still greeted, and not cut off.
    #[test]
    fn who_was_at_the_door_when_it_was_shut_is_heard() {
        for _ in 0..10 {
            let door = door(0, false).expect("opened");
            let here = (Ipv4Addr::LOCALHOST, door.port);
            let mut lines = [(); 3].map(|()| TcpStream::connect(here).expect("reached"));
            drop(door);
            for line in &mut lines {
                line.set_read_timeout(Some(Duration::from_millis(5))).expect("set");
                let heard = std::io::Read::read(line, &mut [0]).map_err(|e| e.kind());
                assert!(matches!(heard, Err(ErrorKind::WouldBlock | ErrorKind::TimedOut)), "{heard:?}");
            }
        }
    }

    /// Who comes from this computer is sent to somebody else, who came to the same port later.
    #[test]
    fn a_door_is_shut_whoever_else_is_at_its_port() {
        let door = door(0, true).expect("opened");
        let port = door.port;
        let theirs = TcpListener::bind((Ipv4Addr::LOCALHOST, port));
        assert!(!cfg!(windows) || theirs.is_ok(), "Windows gives it to both");
        let (tx, shut) = channel();
        std::thread::spawn(move || {
            drop(door);
            let _ = tx.send(());
        });
        shut.recv_timeout(Duration::from_secs(10)).expect("shut");
    }
}
