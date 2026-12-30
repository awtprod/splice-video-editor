//! The proxy attached to a camera RAW item (mostly the camera's own film): whose it is, and whether
//! it still is that.
//!
//! Cards repeat names, a card's place on the disk is the next card's, and a copy may have another
//! time: neither says whose a film is. So an attachment holds what its original and its film *are*
//! ([`print`]), and it counts only while both are that, wherever they lie: a card or a whole project
//! that was moved keeps it, an item relinked to another card's clip of the same name does not, nor
//! does one whose film was replaced. Then it rests, the section and the monitor say why, and the film
//! the camera's rule finds beside the original there is now is offered.
//!
//! Without the original only the film can be looked at: it counts for the name the item had for the
//! original it was attached for. What nobody can see: a file changed in between the pieces read, its
//! length kept.
//!
//! Reading is for a thread: [`View::attached`] answers with what is known and asks one. That thread
//! also finds that an item was relinked to the same clip at another place ([`moved`]).

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use splice_engine::raw_proxy;
use splice_model::paths::plain;
use splice_model::schema::Media;

use crate::document::named_path;
use crate::media_files::Names;
use crate::proxies::View;
use crate::raw_proxies::{camera_proxy, is_raw};

/// Where an item keeps it. (The reference's `rawAttachedProxy` lets an export read it: this one is
/// never exported.)
pub(crate) const KEY: &str = splice_model::camera_raw::ATTACHED;

/// What an item keeps of its proxy.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Attachment {
    pub path: String,
    /// The way to it from the original's folder, `/` between the names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    beside: Option<String>,
    /// The item's name for the original when that was last here with it.
    of: String,
    /// What the original is (`None`: it was not here).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original: Option<String>,
    /// What the film is.
    film: String,
}

/// How an attachment is.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Not looked at yet.
    Asked,
    /// The film is here, and the clip's.
    Here(PathBuf),
    Rests(Rests),
}

/// An attachment that does not count.
#[derive(Clone, Debug, PartialEq)]
pub struct Rests {
    pub why: String,
    /// The film that can be attached again, if the user knows it is the clip's.
    pub again: Option<PathBuf>,
}

/// As much is read of a file at its start, its middle and its end.
const PIECE: u64 = 64 << 10;

thread_local! {
    static PRINTED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many files this thread has read for [`print`] (tests check that the interface's does not).
pub fn printed_here() -> u64 {
    PRINTED.get()
}

/// What a file is, wherever it lies and whatever its time: its length and a hash of three pieces of
/// it; of a clip of frames, their number and that of the first, the middle and the last one.
pub fn print(path: &Path) -> Option<String> {
    PRINTED.set(PRINTED.get() + 1);
    let frames = raw_proxy::frames(path);
    let all = frames.as_deref().unwrap_or(std::slice::from_ref(&path.to_path_buf())).to_vec();
    let last = all.len().checked_sub(1)?;
    let (mut hash, mut length) = (0, 0);
    let mut piece = Vec::new();
    for i in [0, last / 2, last] {
        let mut f = File::open(&all[i]).ok()?;
        let size = f.metadata().ok()?.len();
        length += size;
        for at in [0, (size / 2).saturating_sub(PIECE / 2), size.saturating_sub(PIECE)] {
            f.seek(SeekFrom::Start(at)).ok()?;
            piece.clear();
            f.by_ref().take(PIECE).read_to_end(&mut piece).ok()?;
            hash = splice_raw::fnv1a(hash, &piece);
        }
        if last == 0 {
            break;
        }
    }
    Some(format!("{}-{length}-{hash:016x}", all.len()))
}

/// The way from the folder of `original` to `film`.
fn way(original: &Path, film: &Path) -> Option<String> {
    let from: Vec<Component> = original.parent()?.components().collect();
    let to: Vec<Component> = film.components().collect();
    let same = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let names = to[same..].iter().map(|c| c.as_os_str().to_str());
    let up = from[same..].iter().map(|_| Some(".."));
    (same > 0).then(|| up.chain(names).collect::<Option<Vec<_>>>())?.map(|w| w.join("/"))
}

fn follow(original: &Path, way: &str) -> Option<PathBuf> {
    let mut at = original.parent()?.to_path_buf();
    for name in way.split('/') {
        match name {
            ".." => at = at.parent()?.to_path_buf(),
            _ => at.push(name),
        }
    }
    Some(at)
}

/// The item's name for its original.
fn original_of(m: &Media) -> &str {
    crate::document::original_name(m).unwrap_or(&m.src)
}

impl Attachment {
    /// The one item `m` has.
    pub fn of(m: &Media) -> Option<Attachment> {
        let a = m.extra.get(KEY).filter(|_| is_raw(m))?;
        Attachment::deserialize(a).ok().filter(|a| !a.path.is_empty())
    }

    /// `film` for `m`, whose original is at `original` when that is here (reads both).
    pub(crate) fn new(m: &Media, base: Option<&Path>, original: Option<&Path>, film: &Path) -> Option<Attachment> {
        let named = original.map(Path::to_path_buf).or_else(|| named_path(original_of(m), base));
        let of = original_of(m).to_owned();
        let before = || Attachment::of(m).filter(|a| a.of == of)?.original;
        Some(Attachment {
            path: film.to_str()?.to_owned(),
            beside: named.and_then(|o| way(&plain(&o), film)),
            original: match original {
                Some(o) => Some(print(o)?),
                None => before(),
            },
            film: print(film)?,
            of,
        })
    }

    /// Whether it goes by the name `m` has for its original.
    pub(crate) fn names(&self, m: &Media) -> bool {
        self.of == original_of(m)
    }

    /// The film's name.
    fn name(&self) -> &str {
        self.path.rsplit(['/', '\\']).next().unwrap_or(&self.path)
    }
}

/// Where the film may be: where it was; as it lay to the original (`named`: here or not); where the
/// camera puts it beside an original that is here.
fn places<'a>(
    a: &'a Attachment,
    base: Option<&Path>,
    named: Option<&'a Path>,
    here: Option<&'a Path>,
) -> impl Iterator<Item = PathBuf> + use<'a> {
    let was = named_path(&a.path, base).map(|p| plain(&p));
    let beside = move || follow(named?, a.beside.as_deref()?);
    was.into_iter()
        .chain(std::iter::once_with(beside).flatten())
        .chain(std::iter::once_with(move || camera_proxy(here?)).flatten())
        .filter(|p| p.is_file())
}

/// The files of the proxy attached to `m`, wherever it may be now (all its frames, where it has one
/// file for each): none of them may be written over.
pub(crate) fn files(m: &Media, base: Option<&Path>) -> Vec<PathBuf> {
    let Some(a) = Attachment::of(m) else { return Vec::new() };
    let here = crate::document::resolve_media(m, base).filter(|f| !f.proxy).map(|f| plain(&f.path));
    let named = here.clone().or_else(|| named_path(original_of(m), base));
    places(&a, base, named.as_deref(), here.as_deref())
        .flat_map(|p| raw_proxy::frames(&p).unwrap_or_else(|| vec![p]))
        .collect()
}

/// Looks whether attachment `a` of the item with these names counts (reads both files, unless they
/// are as they were: `print`).
fn look(a: &Attachment, names: &Names, print: &mut dyn FnMut(&Path) -> Option<String>) -> State {
    let film = a.name();
    let rests = |why: String, again| State::Rests(Rests { why, again });
    let original = names.file().filter(|f| !f.proxy).map(|f| plain(&f.path));
    let named = original.clone().or_else(|| names.originals().find_map(|n| named_path(n, names.base())));
    let first = named_path(&a.path, names.base()).filter(|p| p.is_file());
    if let Some(o) = &original {
        let now = print(o);
        if now.is_none() {
            return State::Asked;
        }
        if a.original.is_none() {
            let why = format!(
                "The proxy {film} was attached while the original was not here: whether it is this clip's is not known, so it is not shown."
            );
            return rests(why, first);
        }
        if a.original != now {
            return rests(
                format!(
                    "The attached proxy {film} was made for another file than this clip plays now: it is not shown."
                ),
                None,
            );
        }
    } else if names.originals().next() != Some(a.of.as_str()) {
        let why = format!(
            "The proxy {film} was attached for another file, and the original is not here to tell whether it is this clip's: it is not shown."
        );
        return rests(why, None);
    }
    match places(a, names.base(), named.as_deref(), original.as_deref()).find(|p| print(p).as_ref() == Some(&a.film)) {
        // (RAW is shown as it lies: a film that is turned as it says is another picture.)
        Some(p) if splice_media::video::is_turned(&p) => rests(
            format!(
                "The attached proxy {film} stands upright, and Splice shows this camera RAW as it lies in its file: it is not shown."
            ),
            None,
        ),
        Some(p) => State::Here(p),
        None if first.is_some() => {
            rests(format!("Another file lies where the attached proxy {film} was: it is not shown."), first)
        }
        None => rests(format!("The attached proxy {film} is not where it was."), None),
    }
}

/// The attachment of an item that was relinked to the same clip at another place, by its name there,
/// with the film where it was found: without the original it is known by that name.
fn moved(
    a: &Attachment,
    names: &Names,
    state: &State,
    print: &mut dyn FnMut(&Path) -> Option<String>,
) -> Option<Names> {
    let of = names.originals().next().filter(|of| *of != a.of)?;
    let original = names.file().filter(|f| !f.proxy)?;
    (a.original.is_some() && a.original == print(&plain(&original.path))).then_some(())?;
    let film = if let State::Here(film) = state { film.to_str() } else { None };
    let path = film.unwrap_or(&a.path).to_owned();
    Some(names.with_attached(Attachment { of: of.to_owned(), path, ..a.clone() }))
}

/// What is known of the attachments.
#[derive(Debug, Default)]
pub(crate) struct Known {
    of: HashMap<Names, Look>,
    /// What each file was when it was last read, by [`raw_proxy::version`].
    prints: HashMap<PathBuf, (u64, String)>,
    queue: VecDeque<Names>,
    /// Items whose attachment goes by an earlier name of the same clip, and how they are from now on.
    moved: Vec<(Names, Names)>,
    /// A thread works at the queue.
    working: bool,
    /// How often an attachment turned out another than it was known to be.
    turns: u64,
}

#[derive(Clone, Debug)]
struct Look {
    state: State,
    at: Instant,
    /// How long it is good for.
    good: Duration,
    asked: bool,
}

impl Known {
    fn answer(&mut self, names: Names, state: State, took: Duration) {
        if self.of.len() > 10_000 {
            self.of.clear();
        }
        let good = (took * 100).max(Duration::from_secs(1));
        let new = Look { state, at: Instant::now(), good, asked: false };
        let state = new.state.clone();
        let before = self.of.insert(names, new);
        self.turns += u64::from(before.is_none_or(|b| b.state != state));
    }

    /// All are looked at again at the next question.
    pub(crate) fn look_again(&mut self) {
        self.of.values_mut().for_each(|l| l.good = Duration::ZERO);
    }
}

fn work(known: &Mutex<Known>) {
    loop {
        let Ok(mut k) = known.lock() else { return };
        let Some(names) = k.queue.pop_front() else {
            k.working = false;
            return;
        };
        drop(k);
        let Some(a) = names.attached() else { continue };
        let t = Instant::now();
        let mut print = |p: &Path| {
            let now = raw_proxy::version(p)?;
            let known_as = known.lock().ok()?.prints.get(p).filter(|(v, _)| *v == now).map(|(_, print)| print.clone());
            known_as.or_else(|| {
                let new = print(p)?;
                let mut k = known.lock().ok()?;
                if k.prints.len() > 10_000 {
                    k.prints.clear();
                }
                k.prints.insert(p.to_path_buf(), (now, new.clone()));
                Some(new)
            })
        };
        let state = look(a, &names, &mut print);
        let now = moved(a, &names, &state, &mut print);
        if let Ok(mut k) = known.lock() {
            if let Some(now) = now {
                // (Known by the new name at once: the monitor goes on showing it.)
                k.answer(now.clone(), state.clone(), t.elapsed());
                k.moved.push((names.clone(), now));
            }
            k.answer(names, state, t.elapsed());
        }
    }
}

impl View {
    /// How the attachment of the item with these names is, as last looked at; a thread looks again
    /// when that was a while ago.
    pub(crate) fn attached(&self, names: &Names) -> Option<State> {
        names.attached()?;
        let mut k = self.attached.lock().ok()?;
        let new = || Look { state: State::Asked, at: Instant::now(), good: Duration::ZERO, asked: false };
        let l = k.of.entry(names.clone()).or_insert_with(new);
        let state = l.state.clone();
        if !l.asked && l.at.elapsed() >= l.good {
            l.asked = true;
            k.queue.push_back(names.clone());
        }
        if !k.queue.is_empty() && !k.working {
            let known = self.attached.clone();
            k.working = std::thread::Builder::new().name("splice-attached".into()).spawn(move || work(&known)).is_ok();
        }
        Some(state)
    }

    /// [`View::attached`] as it is known, without asking.
    pub(crate) fn attached_known(&self, names: &Names) -> Option<State> {
        names.attached()?;
        self.attached.lock().ok()?.of.get(names).map(|l| l.state.clone())
    }

    /// Items (before, from now on) that were found to play the same clip by another name, since the
    /// last question.
    pub(crate) fn attached_moved(&self) -> Vec<(Names, Names)> {
        self.attached.lock().map_or_else(|_| Vec::new(), |mut k| std::mem::take(&mut k.moved))
    }

    /// Whether attachments are being looked at, and how often one turned out another than it was.
    pub(crate) fn attached_turns(&self) -> (bool, u64) {
        self.attached.lock().map_or((false, 0), |k| (k.working, k.turns))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_told_by_what_is_in_it() {
        let dir = splice_testmedia::scratch("raw-attached-print");
        let write = |name: &str, len: usize, at: usize| {
            let mut b = vec![7u8; len];
            if at < len {
                b[at] = 8;
            }
            std::fs::write(dir.join(name), b).unwrap();
            print(&dir.join(name)).unwrap()
        };
        let whole = write("a.mp4", 1_000_000, usize::MAX);
        assert_eq!(whole, write("moved.mp4", 1_000_000, usize::MAX));
        for (len, at) in [(1_000_001, usize::MAX), (1_000_000, 0), (1_000_000, 500_000), (1_000_000, 999_999)] {
            assert_ne!(whole, write("b.mp4", len, at), "{len} {at}");
        }
        // (Which is what cannot be seen.)
        assert_eq!(whole, write("b.mp4", 1_000_000, 200_000));
        assert_eq!((write("none.mp4", 0, 0).len(), print(&dir.join("gone.mp4"))), (20, None));
    }

    /// A film that stands, attached while Splice showed those on their side too: it rests now.
    #[test]
    fn a_film_that_stands_rests_though_it_is_the_attached_one() {
        let dir = splice_testmedia::scratch("raw-attached-stands");
        let spec = splice_raw::fixtures::DngSpec { width: 48, height: 32, ..Default::default() };
        let original = splice_raw::fixtures::write_sequence(&dir, "A_", 2, &spec).unwrap().remove(0);
        let (lies, stands) = (dir.join("lies.mp4"), dir.join("stands.mp4"));
        let [from, to] = [&lies, &stands].map(|p| p.to_str().unwrap());
        splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=48x32:r=24:d=1", "-c:v", "libx264", from]);
        splice_testmedia::ffmpeg(&["-display_rotation", "180", "-i", from, "-c", "copy", to]);
        let m = serde_json::json!({"id": "r", "name": "A", "src": original.to_str(), "type": "video",
            "duration": "1", "raw": true, "rawFormat": "cinemadng"});
        let mut m: Media = serde_json::from_value(m).unwrap();
        let mut state = |film: &Path| {
            let a = Attachment::new(&m, None, Some(&original), film).unwrap();
            m.extra.insert(KEY.into(), serde_json::to_value(&a).unwrap());
            look(&a, &Names::of(&m, None), &mut |p| print(p))
        };
        assert_eq!(state(&lies), State::Here(plain(&lies)));
        let State::Rests(r) = state(&stands) else { panic!("shown") };
        assert!(r.why.contains("stands.mp4 stands upright") && r.again.is_none(), "{}", r.why);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A clip of frames is told by its first, its middle and its last one, and by how many there are.
    #[test]
    fn a_clip_of_frames_is_told_by_more_than_its_first() {
        let dir = splice_testmedia::scratch("raw-attached-frames");
        let spec = splice_raw::fixtures::DngSpec { width: 48, height: 32, ..Default::default() };
        let all = splice_raw::fixtures::write_sequence(&dir, "A_", 9, &spec).unwrap();
        let whole = print(&all[0]).unwrap();
        for i in [0, 4, 8] {
            let was = std::fs::read(&all[i]).unwrap();
            let mut other = was.clone();
            *other.last_mut().unwrap() ^= 1;
            std::fs::write(&all[i], other).unwrap();
            assert_ne!(print(&all[0]).unwrap(), whole, "frame {i}");
            std::fs::write(&all[i], was).unwrap();
        }
        assert_eq!(print(&all[0]).unwrap(), whole);
        std::fs::remove_file(&all[8]).unwrap();
        assert_ne!(print(&all[0]).unwrap(), whole, "one less");
    }

    /// The files of an attached proxy are found where the project now is, the original there or not.
    #[test]
    fn the_files_of_an_attached_proxy_are_known_after_a_move() {
        let dir = splice_testmedia::scratch("raw-attached-files");
        std::fs::create_dir_all(dir.join("small")).unwrap();
        let film = dir.join("small").join("A001.mp4");
        std::fs::write(&film, "film").unwrap();
        let was =
            serde_json::json!({"path": "/gone/small/A001.mp4", "beside": "../small/A001.mp4", "of": "o", "film": "f"});
        let item = serde_json::json!({"id": "r", "name": "r", "src": dir.join("card/A001.braw"), "type": "video", "duration": 1,
            "raw": true, KEY: was});
        let project =
            serde_json::json!({"name": "p", "width": 64, "height": 36, "fps": 25, "media": [item], "clips": []});
        let options = splice_model::migrate::ImportOptions { validate: false, rate: None };
        let project = splice_model::migrate::import_reference(&project, options).unwrap().project;
        assert_eq!(files(&project.media[0], None), std::slice::from_ref(&film));
        std::fs::create_dir_all(dir.join("card")).unwrap();
        std::fs::write(dir.join("card/A001.braw"), "original").unwrap();
        assert_eq!(files(&project.media[0], None), [film]);
    }

    #[test]
    fn the_way_from_an_original_to_its_film_holds_elsewhere() {
        let p = Path::new;
        let there = |original: &str, film: &str, moved: &str| follow(p(moved), &way(p(original), p(film)).unwrap());
        let all = [
            ("/c/A/A001.braw", "/c/A/Proxy/A001.mp4", "/d/x/A001.braw", "/d/x/Proxy/A001.mp4"),
            ("/c/A/A001.braw", "/c/small/A001.mp4", "/d/A/A001.braw", "/d/small/A001.mp4"),
            ("/c/A/A001.braw", "/c/A/A001.mp4", "/A001.braw", "/A001.mp4"),
        ];
        for (original, film, moved, want) in all {
            assert_eq!(there(original, film, moved).as_deref(), Some(p(want)));
        }
        assert_eq!(there("/c/A/A001.braw", "/e/A001.mp4", "/A001.braw"), None);
    }
}
