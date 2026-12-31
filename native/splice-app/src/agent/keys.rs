//! The keys to the models' services: in the system's own keychain (Windows' credential manager,
//! the desktop's keyring on Linux, the macOS keychain), each for the address it is for, and never
//! in a file of Splice's. Where the system has no keychain a key is good until the program ends.
//! A keychain may ask the user something, or not answer: it is spoken to on threads of its own.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::http::Wake;

/// What the keychain lists the keys under.
const SERVICE: &str = "Splice assistant";

/// A key. Its text is never in a debug line.
#[derive(Clone, PartialEq, Eq)]
pub struct Key(String);

impl Key {
    /// As typed or pasted; `None` when there is nothing.
    pub fn new(text: &str) -> Option<Key> {
        let text = text.trim();
        // (It becomes a header: what cannot be in one is no part of a key.)
        (!text.is_empty() && text.bytes().all(|b| b.is_ascii_graphic())).then(|| Key(text.into()))
    }
    pub fn text(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(…)")
    }
}

/// Where keys are kept.
#[derive(Clone, Default)]
pub enum Store {
    #[default]
    System,
    /// Only while the program runs (tests).
    Memory(Arc<Mutex<HashMap<String, Key>>>),
}

impl Store {
    pub fn memory() -> Store {
        Store::Memory(Default::default())
    }

    fn read(&self, origin: &str) -> Result<Option<Key>, String> {
        match self {
            Store::Memory(m) => Ok(m.lock().unwrap_or_else(|e| e.into_inner()).get(origin).cloned()),
            Store::System => match entry(origin)?.get_password() {
                Ok(k) => Ok(Key::new(&k)),
                Err(keyring::v1::Error::NoEntry) => Ok(None),
                Err(e) => Err(refused(&e)),
            },
        }
    }

    fn write(&self, origin: &str, key: Option<&Key>) -> Result<(), String> {
        match (self, key) {
            (Store::Memory(m), key) => {
                let mut m = m.lock().unwrap_or_else(|e| e.into_inner());
                match key {
                    Some(k) => m.insert(origin.into(), k.clone()),
                    None => m.remove(origin),
                };
                Ok(())
            }
            (Store::System, Some(k)) => entry(origin)?.set_password(k.text()).map_err(|e| refused(&e)),
            (Store::System, None) => match entry(origin)?.delete_credential() {
                Ok(()) | Err(keyring::v1::Error::NoEntry) => Ok(()),
                Err(e) => Err(refused(&e)),
            },
        }
    }
}

fn entry(origin: &str) -> Result<keyring::v1::Entry, String> {
    keyring::v1::Entry::new(SERVICE, origin).map_err(|e| refused(&e))
}

/// (Its own words may name the key's bytes.)
fn refused(e: &keyring::v1::Error) -> String {
    match e {
        keyring::v1::Error::NoDefaultStore => "This system has no keychain running.",
        keyring::v1::Error::NoStorageAccess(_) => "The system's keychain is locked.",
        _ => "The system's keychain did not answer.",
    }
    .into()
}

/// The key of a service, as far as it is known.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Known {
    /// Not asked for yet.
    #[default]
    Unread,
    /// The keychain is being asked.
    Reading,
    None,
    /// From the keychain.
    Kept(Key),
    /// Typed, and good until the program ends: the keychain would not have it.
    Session(Key),
    /// From an environment variable (its name).
    Given(Key, &'static str),
}

impl Known {
    pub fn key(&self) -> Option<&Key> {
        match self {
            Known::Kept(k) | Known::Session(k) | Known::Given(k, _) => Some(k),
            _ => None,
        }
    }
}

#[derive(PartialEq)]
enum Asks {
    Read,
    Write,
}

/// How long the keychain may take before the user is told that it does not answer.
const PATIENCE: Duration = Duration::from_secs(5);

enum Done {
    Read(String, Result<Option<Key>, String>),
    Wrote(String, Option<Key>, Result<(), String>),
}

/// The keys in use, and the keychain's answers on their way.
#[derive(Default)]
pub struct Keys {
    pub store: Store,
    known: HashMap<String, Known>,
    /// The thread that asks the keychain, one thing after the other: a key that is kept and then
    /// forgotten must not end up kept.
    worker: Option<Sender<Box<dyn FnOnce() + Send>>>,
    waiting: Vec<(Asks, Receiver<Done>)>,
    /// Since when it has said nothing, while something is asked of it.
    silent: Option<Instant>,
    /// How long that may last ([`PATIENCE`]): a test on a busy computer sets it.
    pub patience: Option<Duration>,
    /// What the keychain said last, when it refused.
    pub trouble: Option<String>,
}

impl Keys {
    pub fn with(store: Store) -> Keys {
        Keys { store, ..Default::default() }
    }

    /// The key for `origin`; the keychain is asked the first time, and `take` brings what it
    /// answered.
    pub fn of(&mut self, origin: &str, wake: &Wake) -> Known {
        let known = self.known.entry(origin.into()).or_default();
        if *known != Known::Unread {
            return known.clone();
        }
        *known = Known::Reading;
        let (store, at) = (self.store.clone(), origin.to_string());
        self.run(Asks::Read, wake, move || {
            let got = store.read(&at);
            Done::Read(at, got)
        });
        Known::Reading
    }

    /// Keeps a key, or (`None`) forgets it. It is in use at once.
    pub fn set(&mut self, origin: &str, key: Option<Key>, wake: &Wake) {
        self.trouble = None;
        self.known.insert(origin.into(), key.clone().map_or(Known::None, Known::Session));
        let (store, at) = (self.store.clone(), origin.to_string());
        self.run(Asks::Write, wake, move || {
            let done = store.write(&at, key.as_ref());
            Done::Wrote(at, key, done)
        });
    }

    /// Whether the keychain has not answered for so long that the user is to know.
    pub fn silent(&self) -> bool {
        self.silent.is_some_and(|s| s.elapsed() > self.patience.unwrap_or(PATIENCE))
    }

    /// Asks it for the keys once more, on another thread than the one it holds up. (Not past a
    /// key that is still to be kept or forgotten: that has to come first.) If it answers the first
    /// time after all, that is as good.
    pub fn ask_again(&mut self) {
        self.silent = Some(Instant::now());
        if self.waiting.iter().all(|w| w.0 == Asks::Read) {
            self.worker = None;
            self.known.values_mut().filter(|k| **k == Known::Reading).for_each(|k| *k = Known::Unread);
        }
    }

    fn run(&mut self, what: Asks, wake: &Wake, job: impl FnOnce() -> Done + Send + 'static) {
        let ((tx, rx), wake) = (channel(), wake.clone());
        self.silent.get_or_insert_with(Instant::now);
        let mut job: Box<dyn FnOnce() + Send> = Box::new(move || {
            let _ = tx.send(job());
            wake();
        });
        if let Some(w) = &self.worker {
            match w.send(job) {
                Ok(()) => return self.waiting.push((what, rx)),
                Err(back) => job = back.0,
            }
        }
        let (worker, jobs) = channel::<Box<dyn FnOnce() + Send>>();
        let _ = worker.send(job);
        let _ = std::thread::Builder::new().name("splice-keychain".into()).spawn(move || {
            jobs.into_iter().for_each(|job| job());
        });
        self.worker = Some(worker);
        self.waiting.push((what, rx));
    }

    /// Takes in the keychain's answers. `variable` names the environment variable that has the
    /// key of an address, if there is one.
    pub fn take(&mut self, variable: impl Fn(&str) -> Option<&'static str>) {
        let mut done = Vec::new();
        self.waiting.retain(|(_, rx)| match rx.try_recv() {
            Ok(d) => {
                done.push(d);
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(_) => false,
        });
        if self.waiting.is_empty() {
            self.silent = None;
        } else if !done.is_empty() {
            self.silent = Some(Instant::now());
        }
        for d in done {
            match d {
                Done::Read(origin, got) => {
                    if self.known.get(&origin) != Some(&Known::Reading) {
                        // (One was typed meanwhile.)
                        continue;
                    }
                    let given = || {
                        let name = variable(&origin)?;
                        Some(Known::Given(Key::new(&std::env::var(name).ok()?)?, name))
                    };
                    // (A system without a keychain is only worth a word when a key is typed.)
                    let known = got.ok().flatten().map(Known::Kept).or_else(given).unwrap_or(Known::None);
                    self.known.insert(origin, known);
                }
                Done::Wrote(origin, key, Ok(())) => {
                    if let Some(k) = key.filter(|k| self.known.get(&origin).and_then(Known::key) == Some(k)) {
                        self.known.insert(origin, Known::Kept(k));
                    }
                }
                Done::Wrote(_, _, Err(e)) => self.trouble = Some(e),
            }
        }
    }

    pub fn busy(&self) -> bool {
        !self.waiting.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settle(k: &mut Keys) {
        for _ in 0..500 {
            k.take(|_| None);
            if !k.busy() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("the store did not answer");
    }

    #[test]
    fn a_key_is_for_its_own_address_and_outlives_the_program() {
        let wake: Wake = Arc::new(|| {});
        let store = Store::memory();
        let mut k = Keys::with(store.clone());
        assert_eq!(k.of("https://a:443", &wake), Known::Reading);
        settle(&mut k);
        assert_eq!(k.of("https://a:443", &wake), Known::None);
        k.set("https://a:443", Key::new(" sk-1 \n"), &wake);
        assert_eq!(k.of("https://a:443", &wake).key().map(Key::text), Some("sk-1"));
        settle(&mut k);
        // The next start.
        let mut k = Keys::with(store);
        for (origin, want) in [("https://a:443", Some("sk-1")), ("https://b:443", None)] {
            k.of(origin, &wake);
            settle(&mut k);
            assert_eq!(k.of(origin, &wake).key().map(Key::text), want);
        }
        // Kept and at once forgotten, it is forgotten there too.
        for _ in 0..200 {
            k.set("https://a:443", Key::new("sk-2"), &wake);
            k.set("https://a:443", None, &wake);
        }
        assert_eq!(k.of("https://a:443", &wake), Known::None);
        settle(&mut k);
        let mut k = Keys::with(k.store.clone());
        k.of("https://a:443", &wake);
        settle(&mut k);
        assert_eq!(k.of("https://a:443", &wake), Known::None);
    }

    #[test]
    fn a_key_is_one_word_and_is_not_written_out() {
        assert_eq!(Key::new("  "), None);
        assert_eq!(Key::new("a\nb"), None);
        assert_eq!(format!("{:?}", Known::Kept(Key::new("sk-1").expect("a key"))), "Kept(Key(…))");
    }
}
