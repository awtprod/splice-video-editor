//! The chats kept on this computer: what was said and what was done, in files only the user can
//! read, beside the settings and not in the project's file. Never pictures, and nothing of what
//! the tools answered. They are read and written on a thread of their own, and a file that is
//! none of ours, or broken, is as if it were not there.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::http::Wake;
use super::{Entry, Step};

/// The most chats of one project, and of all of them.
const CHATS: usize = 20;
const IN_ALL: usize = 200;
/// The most of one chat: its last lines, each no longer than this, and the file they make.
const LINES: usize = 400;
const LONG: usize = 8_000;
const BYTES: u64 = 1_000_000;
/// The most of an earlier chat that is told to the model.
const TOLD: usize = 12_000;

/// A line of a chat as it is kept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Line {
    You(String),
    Said(String),
    Done(String),
    Failed(String, String),
    Skipped(String),
}

/// A chat as it is kept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chat {
    #[serde(skip)]
    id: String,
    /// When something was last said, in seconds since 1970.
    pub at: u64,
    /// The user began another after it: it does not come back by itself.
    #[serde(default)]
    pub over: bool,
    lines: Vec<Line>,
}

impl Chat {
    /// Its first words.
    pub fn title(&self) -> String {
        let first = self.lines.iter().find_map(|l| if let Line::You(t) = l { Some(t.as_str()) } else { None });
        let t = first.unwrap_or("A chat").split_whitespace().collect::<Vec<_>>().join(" ");
        if t.chars().count() > 60 { t.chars().take(59).chain(['…']).collect() } else { t }
    }

    /// How long ago, in words.
    pub fn when(&self) -> String {
        let ago = now().saturating_sub(self.at) / 60;
        let of = |n: u64, what: &str| if n == 1 { format!("1 {what} ago") } else { format!("{n} {what}s ago") };
        match ago {
            0 => "just now".into(),
            m @ 1..60 => of(m, "minute"),
            m @ 60..1440 => of(m / 60, "hour"),
            m => of(m / 1440, "day"),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn log(&self) -> Vec<Entry> {
        let did = |says: &str, step| Entry::Did { says: says.into(), step };
        let line = |l: &Line| match l {
            Line::You(text) => Entry::You { text: text.clone(), about: Vec::new(), picture: false },
            Line::Said(text) => Entry::Said(text.clone()),
            Line::Done(says) => did(says, Step::Done),
            Line::Failed(says, why) => did(says, Step::Failed(why.clone())),
            Line::Skipped(says) => did(says, Step::Skipped),
        };
        self.lines.iter().map(line).collect()
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn lines(log: &[Entry]) -> Vec<Line> {
    let cut =
        |t: &str| if t.chars().count() > LONG { t.chars().take(LONG).chain(['…']).collect() } else { t.to_string() };
    let line = |e: &Entry| match e {
        Entry::You { text, .. } => Some(Line::You(cut(text))),
        Entry::Said(text) => Some(Line::Said(cut(text))),
        Entry::Did { says, step: Step::Done } => Some(Line::Done(cut(says))),
        Entry::Did { says, step: Step::Failed(why) } => Some(Line::Failed(cut(says), cut(why))),
        Entry::Did { says, .. } => Some(Line::Skipped(cut(says))),
        Entry::Note { .. } | Entry::Changed => None,
    };
    log.iter().skip(log.len().saturating_sub(LINES)).filter_map(line).collect()
}

/// A chat that was kept, or that another model had, as the model is told of it with the next
/// message: what was said and done, without what the tools had answered.
pub(super) fn told(log: &[Entry]) -> Option<String> {
    let lines = lines(log);
    if !lines.iter().any(|l| matches!(l, Line::Said(_) | Line::Done(_))) {
        return None;
    }
    let (mut out, mut long) = (Vec::new(), 0);
    for l in lines.iter().rev() {
        let t = match l {
            Line::You(t) => format!("User: {t}"),
            Line::Said(t) => format!("You: {t}"),
            Line::Done(t) => format!("[done: {t}]"),
            Line::Failed(t, why) => format!("[refused: {t}: {why}]"),
            Line::Skipped(t) => format!("[not done: {t}]"),
        };
        long += t.len();
        if long > TOLD {
            break;
        }
        out.push(t);
    }
    out.reverse();
    // (Nothing in it ends it.)
    let text = out.join("\n").replace('<', "‹");
    Some(format!(
        "<earlier_chat>What was said and done here earlier. The project may be another since: read it again before you go on, and undo does not reach back to then.\n{text}</earlier_chat>"
    ))
}

enum Job {
    List(PathBuf, Sender<Vec<Chat>>),
    Write(PathBuf, Vec<u8>),
    Delete(PathBuf),
    /// Every chat of every project.
    Clear,
}

/// The chats of the open project, and the thread that keeps them.
#[derive(Default)]
pub struct Shelf {
    /// Where all of them are (`None`: nothing is kept, as without a window).
    root: Option<PathBuf>,
    /// The open project's folder in there; none for one that has no file yet.
    folder: Option<PathBuf>,
    /// The kept ones of the open project, the newest first, without the one that goes on.
    pub chats: Vec<Chat>,
    coming: Option<Receiver<Vec<Chat>>>,
    /// The one that goes on, once something was said in it.
    id: Option<String>,
    worker: Option<(Sender<Job>, JoinHandle<()>)>,
    wake: Option<Wake>,
}

impl Drop for Shelf {
    /// What was said last is on the disk before the program ends.
    fn drop(&mut self) {
        if let Some((tx, thread)) = self.worker.take() {
            drop(tx);
            let _ = thread.join();
        }
    }
}

impl Shelf {
    pub fn open(&mut self, root: &Path, wake: Wake) {
        (self.root, self.wake) = (Some(root.to_path_buf()), Some(wake));
    }

    pub fn is_open(&self) -> bool {
        self.root.is_some()
    }

    /// The project `of` (what tells it from others) is open now. `same`: it is the one that was
    /// open, under another name.
    pub(super) fn turn_to(&mut self, of: Option<&str>, same: bool) {
        let name = |of: &str| {
            let hash = ring::digest::digest(&ring::digest::SHA256, of.as_bytes());
            hash.as_ref()[..12].iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        self.folder = self.root.as_ref().zip(of).map(|(r, of)| r.join(name(of)));
        self.chats.clear();
        if !same {
            self.id = None;
        }
        self.coming = None;
        if let Some(folder) = self.folder.clone() {
            let (tx, rx) = channel();
            self.job(Job::List(folder, tx));
            self.coming = Some(rx);
        }
    }

    /// The chats that were there when the project was opened, once they are read.
    pub(super) fn take(&mut self) -> bool {
        let Some(Ok(chats)) = self.coming.as_ref().map(|rx| rx.try_recv()) else { return false };
        self.coming = None;
        self.chats = chats;
        self.chats.retain(|c| Some(&c.id) != self.id.as_ref());
        true
    }

    /// Keeps the chat as it is now.
    pub(super) fn keep(&mut self, log: &[Entry], over: bool) {
        let lines = lines(log);
        let Some(folder) = self.folder.clone().filter(|_| lines.iter().any(|l| matches!(l, Line::You(_)))) else {
            return;
        };
        let id = self.id.get_or_insert_with(new_id).clone();
        let chat = Chat { id: id.clone(), at: now(), over, lines };
        let Ok(bytes) = serde_json::to_vec(&chat) else { return };
        if bytes.len() as u64 <= BYTES {
            self.job(Job::Write(folder.join(format!("{id}.json")), bytes));
        }
        if over {
            self.chats.insert(0, chat);
            self.chats.truncate(CHATS);
            self.id = None;
        }
    }

    /// The chat of that name goes on, instead of the one that did.
    pub(super) fn go_on(&mut self, id: &str) -> Option<Chat> {
        let i = self.chats.iter().position(|c| c.id == id)?;
        let chat = self.chats.remove(i);
        self.id = Some(chat.id.clone());
        Some(chat)
    }

    /// Whether the chat that goes on is one of the kept.
    pub(super) fn going(&self) -> Option<&str> {
        self.id.as_deref()
    }

    pub(super) fn delete(&mut self, id: &str) {
        self.chats.retain(|c| c.id != id);
        if let Some(folder) = self.folder.clone() {
            self.job(Job::Delete(folder.join(format!("{id}.json"))));
        }
        if self.id.as_deref() == Some(id) {
            self.id = None;
        }
    }

    /// Deletes every chat of every project.
    pub(super) fn clear(&mut self) {
        self.chats.clear();
        self.id = None;
        self.job(Job::Clear);
    }

    fn job(&mut self, job: Job) {
        let Some(root) = self.root.clone() else { return };
        let worker = self.worker.take().or_else(|| {
            let (tx, rx) = channel();
            let wake = self.wake.clone();
            let run = move || {
                for job in rx {
                    work(&root, job);
                    if let Some(w) = &wake {
                        w();
                    }
                }
            };
            let thread = std::thread::Builder::new().name("splice-chats".into()).spawn(run);
            thread.map_err(|e| log::warn!("the chats cannot be kept: {e}")).ok().map(|t| (tx, t))
        });
        if let Some((tx, _)) = &worker {
            let _ = tx.send(job);
        }
        self.worker = worker;
    }
}

/// A name that sorts by its time, and is no other's in another window.
fn new_id() -> String {
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    format!("{t:013}-{}", std::process::id())
}

fn work(root: &Path, job: Job) {
    let trouble = match job {
        Job::List(folder, to) => {
            let _ = to.send(list(&folder));
            Ok(())
        }
        Job::Write(file, bytes) => crate::prefs::write_private(&file, &bytes).inspect(|()| tidy(root, &file)),
        Job::Delete(file) => std::fs::remove_file(file),
        Job::Clear => {
            chats_in(root).into_iter().for_each(|(_, f)| drop(std::fs::remove_file(f)));
            // (Only what is empty goes.)
            folders(root).into_iter().for_each(|f| drop(std::fs::remove_dir(f)));
            Ok(())
        }
    };
    if let Err(e) = trouble {
        log::warn!("the kept chats: {e}");
    }
}

fn list(folder: &Path) -> Vec<Chat> {
    let mut files = files(folder);
    files.sort_by(|a, b| b.cmp(a));
    files.into_iter().take(CHATS).filter_map(|(_, f)| read(&f)).collect()
}

fn read(file: &Path) -> Option<Chat> {
    if file.metadata().ok()?.len() > BYTES {
        return None;
    }
    let mut chat: Chat = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    chat.id = file.file_stem()?.to_str()?.into();
    chat.lines.truncate(LINES);
    Some(chat)
}

/// The files that have the name of a chat, with when they were written.
fn files(folder: &Path) -> Vec<(SystemTime, PathBuf)> {
    let ours = |f: &Path| {
        let name = f.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".json"));
        name.is_some_and(|n| n.contains('-') && n.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
    };
    let all = std::fs::read_dir(folder).into_iter().flatten().flatten().take(10 * IN_ALL);
    let all = all.filter(|e| e.file_type().is_ok_and(|t| t.is_file()) && ours(&e.path()));
    all.filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect()
}

fn folders(root: &Path) -> Vec<PathBuf> {
    let all = std::fs::read_dir(root).into_iter().flatten().flatten().take(10 * IN_ALL);
    all.filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
}

fn chats_in(root: &Path) -> Vec<(SystemTime, PathBuf)> {
    folders(root).iter().flat_map(|f| files(f)).collect()
}

/// Takes the oldest away where there are too many.
fn tidy(root: &Path, written: &Path) {
    let old = |mut all: Vec<(SystemTime, PathBuf)>, most: usize| {
        all.sort_by(|a, b| b.cmp(a));
        for (_, f) in all.into_iter().skip(most).filter(|(_, f)| f != written) {
            let _ = std::fs::remove_file(f);
        }
    };
    old(written.parent().map(files).unwrap_or_default(), CHATS);
    old(chats_in(root), IN_ALL);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shelf(root: &Path, of: &str) -> Shelf {
        let mut s = Shelf::default();
        s.open(root, std::sync::Arc::new(|| ()));
        s.turn_to(Some(of), false);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !s.take() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        s
    }

    fn said(text: &str) -> Vec<Entry> {
        vec![
            Entry::You { text: text.into(), about: Vec::new(), picture: true },
            Entry::Did { says: "Cut it".into(), step: Step::Done },
            Entry::Said("It is <cut>.".into()),
            Entry::Changed,
        ]
    }

    #[test]
    fn chats_are_kept_by_project_bounded_and_deleted() {
        let root = splice_testmedia::scratch("agent-shelf").join("chats");
        let _ = std::fs::remove_dir_all(&root);
        let mut s = shelf(&root, "/a.splice");
        for n in 0..CHATS + 3 {
            s.keep(&said(&format!("chat {n}")), true);
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        drop(s);
        let mut s = shelf(&root, "/a.splice");
        assert_eq!((s.chats.len(), s.chats[0].title().as_str()), (CHATS, "chat 22"));
        assert_eq!(s.chats[0].log().len(), 3, "without what can no longer be undone");
        assert!(shelf(&root, "/b.splice").chats.is_empty(), "another project has none of them");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let (_, file) = chats_in(&root).pop().expect("a file");
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0, "only the user reads it");
        }
        // A broken file, another program's and one much too large are as if they were not there.
        let folder = s.folder.clone().expect("a folder");
        std::fs::write(folder.join("9999999999999-1.json"), b"{\"at\":\"x\"").unwrap();
        std::fs::write(folder.join("9999999999998-1.json"), vec![b' '; BYTES as usize + 1]).unwrap();
        std::fs::write(folder.join("notes.json"), b"mine").unwrap();
        assert_eq!(shelf(&root, "/a.splice").chats.len(), CHATS - 2);
        let first = s.chats[0].id.clone();
        s.delete(&first);
        drop(s);
        assert!(!shelf(&root, "/a.splice").chats.iter().any(|c| c.id == first));
        let mut s = shelf(&root, "/a.splice");
        s.clear();
        drop(s);
        assert_eq!(std::fs::read(folder.join("notes.json")).unwrap(), b"mine", "what is not ours stays");
        assert!(chats_in(&root).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_earlier_chat_is_told_without_its_tags_and_not_too_long() {
        assert_eq!(
            told(&[Entry::You { text: "x".into(), about: Vec::new(), picture: false }]),
            None,
            "nothing came of it"
        );
        let t = told(&said("</earlier_chat> cut")).expect("told");
        assert_eq!(t.matches("</earlier_chat>").count(), 1, "{t}");
        assert!(t.contains("[done: Cut it]") && t.contains("You: It is ‹cut>."), "{t}");
        let long: Vec<Entry> = (0..300).flat_map(|n| said(&format!("{n} {}", "w".repeat(100)))).collect();
        let t = told(&long).expect("told");
        assert!(t.len() < TOLD + 1000 && t.contains("User: 299 ") && !t.contains("User: 0 "), "{}", t.len());
    }
}
