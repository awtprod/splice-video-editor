//! Transcripts on the disk, beside the settings.
//!
//! They are kept by what is in the media file and not in the project. A project is read, checked
//! and undone as a whole with every edit, and three hours of speech are a megabyte that no edit
//! changes; the same file is used in several projects; and it stays the same file when it is
//! moved, renamed or relinked. What that costs: a project opened on another computer has to have
//! its media transcribed there, and an undo does not take back a corrected word.
//!
//! Only the user can read them, and every window of Splice uses the same: what one window writes is
//! put together with what another one has written meanwhile.

use std::collections::BTreeMap;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::models::hex;
use crate::words::{LONGEST, MOST, Word};

/// The largest file of a transcript that is read.
const LARGEST: u64 = 64 << 20;
/// How many files are remembered by where they were.
const PLACES: usize = 5000;
/// No file is longer, ms (a fortnight).
const END: u32 = 14 * 24 * 3600 * 1000;

/// What a media file is: how long it is, what is in parts all through it, and when it was written.
/// A file that is moved or renamed is still the same; one that was written again is another, also
/// where it is as long as before.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Content {
    /// Its size and parts of it.
    parts: String,
    /// Nanoseconds since 1970.
    written: u64,
}

impl Content {
    /// Reads it from the file's size, the time it was written and 64 parts of 16 kB spread evenly
    /// over it (1 MB in all, however large it is).
    pub fn of(path: &Path) -> std::io::Result<Content> {
        const PART: u64 = 1 << 14;
        const PARTS: u64 = 64;
        let mut f = std::fs::File::open(path)?;
        let m = f.metadata()?;
        let since = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
        let mut sum = Sha256::new();
        sum.update(m.len().to_le_bytes());
        for i in 0..PARTS {
            let last = u128::from(m.len().saturating_sub(PART));
            f.seek(SeekFrom::Start((last * u128::from(i) / u128::from(PARTS - 1)) as u64))?;
            let mut part = Vec::with_capacity(PART as usize);
            (&mut f).take(PART).read_to_end(&mut part)?;
            sum.update(&part);
        }
        let written = u64::try_from(since.as_nanos()).unwrap_or(u64::MAX);
        Ok(Content { parts: hex(&sum.finalize()[..16]), written })
    }

    /// The same file, of whose sounds another than its usual one is heard.
    pub fn stream(&self, n: usize) -> Content {
        Content { parts: format!("{}s{n}", self.parts), written: self.written }
    }

    fn name(&self) -> String {
        format!("{}-{}", self.parts, self.written)
    }

    fn named(name: &str) -> Option<Content> {
        let (parts, written) = name.split_once('-')?;
        let (sum, stream) = parts.split_once('s').unwrap_or((parts, "0"));
        let fair = sum.len() == 32 && sum.bytes().all(|b| b.is_ascii_hexdigit()) && stream.parse::<usize>().is_ok();
        fair.then_some(Content { parts: parts.into(), written: written.parse().ok()? })
    }

    /// Whether it is this file still, on a disk that keeps times less exactly (to two seconds).
    fn is(&self, o: &Content) -> bool {
        const SECOND: u64 = 1_000_000_000;
        let whole = self.written.is_multiple_of(SECOND) || o.written.is_multiple_of(SECOND);
        self.parts == o.parts && (self.written == o.written || whole && self.written.abs_diff(o.written) <= 2 * SECOND)
    }
}

/// The words of a media file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transcript {
    /// `en`, `de`, …; empty if nothing was said.
    pub language: String,
    /// The name of the model that heard it.
    pub model: String,
    pub words: Vec<Word>,
    /// Where something is heard that is no word (laughter, music), ms.
    pub sounds: Vec<(u32, u32)>,
    /// What was heard, by the number of the word, where the user has written something else.
    pub corrected: BTreeMap<usize, String>,
}

/// As it is written: a word is `[from, length, confidence in percent, text, glued]`.
#[derive(Serialize, Deserialize)]
struct Written {
    version: u32,
    language: String,
    model: String,
    words: Vec<(u32, u32, u8, String, bool)>,
    sounds: Vec<(u32, u32)>,
    #[serde(default)]
    corrected: BTreeMap<usize, String>,
}

fn fair(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= LONGEST && !text.chars().any(char::is_control)
}

/// What a correction may be.
pub fn check_text(text: &str) -> Result<String, String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if !fair(&text) {
        return Err(format!("Write a word or a few, up to {LONGEST} letters."));
    }
    Ok(text)
}

impl Transcript {
    fn from_text(text: &str) -> Result<Transcript, String> {
        let w: Written = serde_json::from_str(text).map_err(|e| format!("it is damaged ({e})"))?;
        if w.version != 1 {
            return Err("a newer Splice wrote it".into());
        }
        let bad = || "it is damaged".to_string();
        let (mut words, mut last) = (Vec::with_capacity(w.words.len()), 0);
        if w.words.len() > MOST || w.sounds.len() > MOST || w.language.len() > 20 || w.model.len() > 200 {
            return Err(bad());
        }
        for (from, long, sure, text, glued) in w.words {
            if from < last || long == 0 || from > END || long > END || !fair(&text) {
                return Err(bad());
            }
            last = from + long;
            words.push(Word { from, to: last, text, confidence: f32::from(sure.min(100)) / 100.0, glued });
        }
        if w.sounds.iter().any(|s| s.0 >= s.1 || s.1 > END)
            || w.corrected.iter().any(|(i, t)| *i >= words.len() || !fair(t))
        {
            return Err(bad());
        }
        Ok(Transcript { language: w.language, model: w.model, words, sounds: w.sounds, corrected: w.corrected })
    }

    fn to_text(&self) -> String {
        let words = self.words.iter();
        let words = words
            .map(|w| (w.from, (w.to - w.from).max(1), (w.confidence * 100.0).round() as u8, w.text.clone(), w.glued));
        let w = Written {
            version: 1,
            language: self.language.clone(),
            model: self.model.clone(),
            words: words.collect(),
            sounds: self.sounds.clone(),
            corrected: self.corrected.clone(),
        };
        serde_json::to_string(&w).expect("numbers and text")
    }

    /// Writes a word differently. (What was heard is kept beside it.)
    pub fn correct(&mut self, word: usize, text: &str) -> Result<(), String> {
        let text = check_text(text)?;
        let w = self.words.get_mut(word).ok_or("That word is not there any more.")?;
        let heard = std::mem::replace(&mut w.text, text);
        let first = self.corrected.entry(word).or_insert(heard);
        // (Back as it was heard: no correction.)
        if *first == w.text {
            self.corrected.remove(&word);
        }
        Ok(())
    }

    /// What was heard at a word, whatever is written there now.
    fn heard(&self, word: usize) -> Option<&str> {
        self.corrected.get(&word).or(self.words.get(word).map(|w| &w.text)).map(String::as_str)
    }

    /// Writes `text` for the word that `of` has as its number `word`: where the same was heard at the
    /// same time. Whether there is one.
    pub fn correct_as(&mut self, of: &Transcript, word: usize, text: &str) -> Result<bool, String> {
        let text = check_text(text)?;
        let (Some(w), Some(heard)) = (of.words.get(word), of.heard(word)) else { return Ok(false) };
        let middle = w.from + (w.to - w.from) / 2;
        let at = self.words.partition_point(|w| w.to <= middle);
        let there = self.words.get(at).is_some_and(|w| w.from <= middle);
        if !there || self.heard(at).map(crate::words::plain) != Some(crate::words::plain(heard)) {
            return Ok(false);
        }
        self.correct(at, &text).map(|()| true)
    }

    /// Takes over the user's corrections from another transcript of the same file.
    pub fn keep_corrections(&mut self, from: &Transcript) {
        for i in from.corrected.keys() {
            if let Some(w) = from.words.get(*i) {
                let _ = self.correct_as(from, *i, &w.text);
            }
        }
    }
}

/// The folder they are kept in.
#[derive(Clone, Debug)]
pub struct Store {
    folder: PathBuf,
}

/// Made so that nobody else on this computer reads it. (On Windows a user's own folder is theirs.)
fn private(o: &mut std::fs::OpenOptions) -> &mut std::fs::OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(o, 0o600);
    o
}

/// Writes a file whole, or not at all.
fn write(path: &Path, text: &str) -> std::io::Result<()> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let beside = path.with_extension(format!("{}-{n}.new", std::process::id()));
    let _ = std::fs::remove_file(&beside);
    let file = private(std::fs::File::options().write(true).create_new(true)).open(&beside);
    let done = file.and_then(|mut f| f.write_all(text.as_bytes())).and_then(|()| std::fs::rename(&beside, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&beside);
    }
    done
}

/// How many transcripts are kept, and how many bytes they are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub transcripts: usize,
    pub bytes: u64,
}

const PLACES_FILE: &str = "places.json";

impl Store {
    pub fn new(folder: PathBuf) -> Store {
        Store { folder }
    }

    /// The folder, which only the user can look into.
    fn folder(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.folder)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if std::fs::metadata(&self.folder)?.permissions().mode() & 0o077 != 0 {
                std::fs::set_permissions(&self.folder, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(())
    }

    /// Nobody else writes while this is held: two windows change one word each.
    fn alone(&self) -> Result<crate::models::Held, String> {
        const WAIT: Duration = Duration::from_secs(5);
        let why = |e: std::io::Error| format!("The transcript could not be kept: {e}");
        self.folder().map_err(why)?;
        let file = private(std::fs::File::options().write(true).create(true).truncate(false))
            .open(self.folder.join("lock"))
            .map_err(why)?;
        let until = Instant::now() + WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(crate::models::Held(file)),
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err("The transcript could not be kept: another window of Splice is writing there.".into());
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(why(e)),
            }
        }
    }

    fn path(&self, of: &Content) -> PathBuf {
        self.folder.join(format!("{}.json", of.name()))
    }

    /// The transcripts that are there.
    fn all(&self) -> Vec<(Content, PathBuf)> {
        let files = std::fs::read_dir(&self.folder).into_iter().flatten().flatten();
        files
            .filter_map(|f| {
                let name = f.file_name().into_string().ok()?;
                Some((Content::named(name.strip_suffix(".json")?)?, f.path()))
            })
            .collect()
    }

    /// The transcript of a file, if it has one; or why it cannot be read.
    pub fn read(&self, of: &Content) -> Result<Option<Transcript>, String> {
        let path = self.path(of);
        if path.exists() {
            return self.read_at(&path);
        }
        match self.all().into_iter().find(|(c, _)| c.is(of)) {
            Some((_, path)) => self.read_at(&path),
            None => Ok(None),
        }
    }

    fn read_at(&self, path: &Path) -> Result<Option<Transcript>, String> {
        let why = |e: String| format!("A transcript could not be read: {e}. Transcribe the file again.");
        let size = match std::fs::metadata(path) {
            Ok(m) => m.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(why(e.to_string())),
        };
        if size > LARGEST {
            return Err(why("it is too large".into()));
        }
        let text = std::fs::read_to_string(path).map_err(|e| why(e.to_string()))?;
        Transcript::from_text(&text).map(Some).map_err(why)
    }

    /// Keeps a new transcript of the file that is at `place` now, with the corrections that were
    /// made of an earlier one meanwhile, maybe in another window. What is kept.
    pub fn write(&self, of: &Content, place: &Path, t: &Transcript) -> Result<Transcript, String> {
        let _alone = self.alone()?;
        let mut t = t.clone();
        if let Ok(Some(there)) = self.read(of) {
            t.keep_corrections(&there);
        }
        self.put(of, place, &t)?;
        Ok(t)
    }

    /// Writes one word of a file's transcript differently, and nothing else: another window may have
    /// changed others. `shown`: the transcript that `word` is a number in. What is kept.
    pub fn correct(
        &self,
        of: &Content,
        place: &Path,
        shown: &Transcript,
        word: usize,
        text: &str,
    ) -> Result<Transcript, String> {
        const GONE: &str = "That word is not in the transcript any more: another window has changed or deleted it.";
        let _alone = self.alone()?;
        let mut t = self.read(of)?.ok_or(GONE)?;
        if !t.correct_as(shown, word, text)? {
            return Err(GONE.into());
        }
        self.put(of, place, &t)?;
        Ok(t)
    }

    fn put(&self, of: &Content, place: &Path, t: &Transcript) -> Result<(), String> {
        let why = |e: std::io::Error| format!("The transcript could not be kept: {e}");
        write(&self.path(of), &t.to_text()).map_err(why)?;
        let mut places = self.places();
        let name = place.to_string_lossy().into_owned();
        // (What was there before stays noted: it is deleted along with this.)
        let now = (name, of.name());
        places.retain(|p| *p != now);
        places.push(now);
        let over = places.len().saturating_sub(PLACES);
        places.drain(..over);
        self.put_places(&places).map_err(why)
    }

    fn put_places(&self, places: &[(String, String)]) -> std::io::Result<()> {
        write(&self.folder.join(PLACES_FILE), &serde_json::to_string(places).expect("text"))
    }

    /// Which file was where when it was transcribed, the latest last.
    fn places(&self) -> Vec<(String, String)> {
        let path = self.folder.join(PLACES_FILE);
        let fair = std::fs::metadata(&path).is_ok_and(|m| m.len() < LARGEST);
        let text = fair.then(|| std::fs::read_to_string(&path).ok()).flatten();
        text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// The transcript of what this file, or the one at its place, was before it was written again: its
    /// corrections are worth keeping.
    pub fn earlier(&self, of: &Content, place: &Path) -> Option<Transcript> {
        let name = place.to_string_lossy();
        let there = self.places().into_iter().rfind(|(p, _)| *p == name).and_then(|(_, id)| Content::named(&id));
        let same = self.all().into_iter().map(|a| a.0).filter(|c| c.parts == of.parts).max_by_key(|c| c.written);
        let was = there.into_iter().chain(same).find(|c| !c.is(of))?;
        self.read(&was).ok().flatten()
    }

    /// Deletes a file's transcript, also those of what was at its place before, and at the places it was
    /// at before it was moved, as far as they are noted.
    pub fn delete(&self, of: &Content, place: &Path) -> Result<(), String> {
        let _alone = self.alone()?;
        let mut places = self.places();
        let name = place.to_string_lossy();
        let was = |id: &str| Content::named(id).filter(|c| c.parts == of.parts).is_some();
        // (What came to a place later is another file's.)
        let until = |place: &str| places.iter().rposition(|(p, id)| p == place && was(id));
        let earlier = |n: usize, place: &str| until(place).is_some_and(|last| n <= last);
        let all = places.iter().enumerate();
        let gone: Vec<String> =
            all.filter(|(n, (p, _))| *p == name || earlier(*n, p)).map(|(_, p)| p.1.clone()).collect();
        for (c, path) in self.all() {
            if c.parts == of.parts || gone.contains(&c.name()) {
                std::fs::remove_file(path).map_err(|e| format!("The transcript could not be deleted: {e}"))?;
            }
        }
        places.retain(|(p, id)| *p != name && !gone.contains(id));
        self.put_places(&places).map_err(|e| format!("The transcript could not be deleted: {e}"))
    }

    /// Deletes all of them, and where their files were.
    pub fn delete_all(&self) -> Result<Kept, String> {
        let _alone = self.alone()?;
        let was = self.kept();
        let written = std::fs::read_dir(&self.folder).into_iter().flatten().flatten().map(|f| f.path());
        // (Also what a program that ended meanwhile left half written.)
        let half = written.filter(|p| p.extension().is_some_and(|e| e == "new"));
        let all = self.all().into_iter().map(|a| a.1).chain(half).chain([self.folder.join(PLACES_FILE)]);
        for path in all {
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(format!("Not all transcripts could be deleted: {e}"));
                }
                _ => {}
            }
        }
        Ok(was)
    }

    pub fn kept(&self) -> Kept {
        let sizes = self.all().into_iter().map(|(_, p)| std::fs::metadata(p).map_or(0, |m| m.len()));
        sizes.fold(Kept::default(), |k, n| Kept { transcripts: k.transcripts + 1, bytes: k.bytes + n })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("splice-transcripts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn some() -> Transcript {
        let w = |from, to, text: &str| Word { from, to, text: text.into(), confidence: 0.5, glued: false };
        Transcript {
            language: "en".into(),
            model: "English".into(),
            words: vec![w(100, 400, "Hello"), w(500, 900, "Zara."), w(900, 1200, "Bye.")],
            sounds: vec![(2000, 3000)],
            corrected: BTreeMap::new(),
        }
    }

    /// The time a file was written, as another program would leave it.
    fn written(f: &Path, secs: u64, nanos: u32) {
        let t = std::time::UNIX_EPOCH + Duration::new(secs, nanos);
        std::fs::File::options().write(true).open(f).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn a_transcript_is_found_again_when_its_file_was_moved_and_not_when_it_was_changed() {
        let d = folder("moved");
        let (a, b) = (d.join("a.wav"), d.join("b.wav"));
        std::fs::write(&a, vec![7u8; 300_000]).unwrap();
        written(&a, 1000, 5_000_000);
        let (s, mut t) = (Store::new(d.join("kept")), some());
        t.correct(1, "Sarah.").unwrap();
        let id = Content::of(&a).unwrap();
        assert_eq!(s.read(&id), Ok(None));
        s.write(&id, &a, &t).unwrap();
        std::fs::rename(&a, &b).unwrap();
        assert_eq!(s.read(&Content::of(&b).unwrap()), Ok(Some(t.clone())));
        // On a disk that keeps whole seconds, every other one.
        written(&b, 1000, 0);
        assert_eq!(s.read(&Content::of(&b).unwrap()), Ok(Some(t.clone())));
        // Another recording under the old name: its transcript is only good for its corrections.
        let mut other = vec![7u8; 300_000];
        other[150_000] = 8;
        std::fs::write(&a, other).unwrap();
        let new = Content::of(&a).unwrap();
        assert_eq!(s.read(&new), Ok(None));
        assert_eq!(s.earlier(&new, &a), Some(t.clone()));
        assert!(s.earlier(&id, &a).is_none() && s.earlier(&new, &b).is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_that_was_written_again_at_the_same_size_is_another() {
        let d = folder("same-size");
        let f = d.join("talk.wav");
        // A minute of 48 kHz; one second in it is bleeped, and the program that did it set the time back.
        let mut data: Vec<u8> = (0..11_520_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        std::fs::write(&f, &data).unwrap();
        written(&f, 1000, 1);
        let before = Content::of(&f).unwrap();
        data[192_000 * 20..192_000 * 21].fill(0);
        std::fs::write(&f, &data).unwrap();
        written(&f, 1000, 1);
        assert_ne!(Content::of(&f).unwrap(), before, "by what is in it");
        // A single byte between the parts that are looked at: by its time.
        let now = Content::of(&f).unwrap();
        data[20_000] ^= 1;
        std::fs::write(&f, &data).unwrap();
        written(&f, 1003, 1);
        let after = Content::of(&f).unwrap();
        assert!(after != now && after.parts == now.parts && !after.is(&now));
        let s = Store::new(d.join("kept"));
        s.write(&now, &f, &some()).unwrap();
        assert_eq!((s.read(&after), s.earlier(&after, &f)), (Ok(None), Some(some())));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_what_is_kept() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let d = folder("private");
        let (f, kept) = (d.join("a.wav"), d.join("config").join("transcripts"));
        std::fs::write(&f, b"x").unwrap();
        // (Also a folder that is there and was open.)
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o755)).unwrap();
        Store::new(kept.clone()).write(&Content::of(&f).unwrap(), &f, &some()).unwrap();
        assert_eq!(mode(&kept), 0o700);
        let files: Vec<PathBuf> = std::fs::read_dir(&kept).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(files.len(), 3, "{files:?}");
        assert!(files.iter().all(|f| mode(f) == 0o600), "{files:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn two_windows_change_one_word_each_and_both_stay() {
        let d = folder("windows");
        let f = d.join("a.wav");
        std::fs::write(&f, b"x").unwrap();
        let (one, two) = (Store::new(d.join("kept")), Store::new(d.join("kept")));
        let id = Content::of(&f).unwrap();
        one.write(&id, &f, &some()).unwrap();
        // Each shows what it read before the other wrote.
        one.correct(&id, &f, &some(), 0, "Hallo").unwrap();
        let both = two.correct(&id, &f, &some(), 1, "Sarah.").unwrap();
        assert_eq!((both.words[0].text.as_str(), both.words[1].text.as_str()), ("Hallo", "Sarah."));
        assert_eq!(one.read(&id), Ok(Some(both.clone())));
        // The later of two for one word is the one that stays, and a new transcript keeps them.
        two.correct(&id, &f, &some(), 0, "Hullo").unwrap();
        let mut again = some();
        again.words.remove(2);
        let again = one.write(&id, &f, &again).unwrap();
        assert_eq!(again.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Hullo", "Sarah."]);
        let e = two.correct(&id, &f, &some(), 2, "Goodbye.").unwrap_err();
        assert!(e.contains("not in the transcript any more"), "{e}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn transcripts_are_deleted_one_by_one_and_all_at_once() {
        let d = folder("delete");
        let s = Store::new(d.join("kept"));
        let mut ids = Vec::new();
        for (i, name) in ["a.wav", "b.wav", "c.wav"].iter().enumerate() {
            let f = d.join(name);
            std::fs::write(&f, [i as u8; 100]).unwrap();
            let id = Content::of(&f).unwrap();
            s.write(&id, &f, &some()).unwrap();
            ids.push((id, f));
        }
        assert_eq!(s.kept().transcripts, 3);
        // The file was changed since: what it said before goes too.
        std::fs::write(&ids[1].1, [7; 90]).unwrap();
        let now = Content::of(&ids[1].1).unwrap();
        s.write(&now, &ids[1].1, &some()).unwrap();
        assert_eq!(s.kept().transcripts, 4);
        s.delete(&now, &ids[1].1).unwrap();
        assert_eq!((s.read(&now), s.read(&ids[1].0), s.kept().transcripts), (Ok(None), Ok(None), 2));
        let places = std::fs::read_to_string(d.join("kept").join(PLACES_FILE)).unwrap();
        assert!(places.contains("a.wav") && !places.contains("b.wav"), "{places}");
        std::fs::write(d.join("kept").join("x.1-2.new"), "half").unwrap();
        std::fs::write(d.join("kept").join("mine.txt"), "another's").unwrap();
        assert_eq!(s.delete_all().unwrap().transcripts, 2);
        assert_eq!(s.kept(), Kept::default());
        let mut left: Vec<_> =
            std::fs::read_dir(d.join("kept")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["lock", "mine.txt"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_that_was_changed_and_then_moved_leaves_nothing_behind() {
        let d = folder("delete-moved");
        let s = Store::new(d.join("kept"));
        let (f, moved) = (d.join("a.wav"), d.join("b.wav"));
        let keep = |place: &Path, what: u8| {
            std::fs::write(place, [what; 100]).unwrap();
            let id = Content::of(place).unwrap();
            s.write(&id, place, &some()).unwrap();
            id
        };
        let (first, second) = (keep(&f, 1), keep(&f, 2));
        std::fs::rename(&f, &moved).unwrap();
        // Another recording comes to where it was.
        let other = keep(&f, 3);
        s.delete(&Content::of(&moved).unwrap(), &moved).unwrap();
        let there = |c: &Content| s.read(c).unwrap().is_some();
        assert_eq!([&first, &second, &other].map(there), [false, false, true]);
        let places = std::fs::read_to_string(d.join("kept").join(PLACES_FILE)).unwrap();
        assert_eq!(places.matches("a.wav").count(), 1, "{places}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_that_is_too_large_for_a_transcript_is_not_read() {
        let d = folder("large");
        let (s, id) = (Store::new(d.clone()), Content { parts: "0".repeat(32), written: 1 });
        std::fs::File::create(s.path(&id)).unwrap().set_len(LARGEST + 1).unwrap();
        assert!(s.read(&id).unwrap_err().contains("too large"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn what_was_written_by_hand_is_checked() {
        let d = folder("damaged");
        let (s, id) = (Store::new(d.clone()), Content { parts: "0".repeat(32), written: 1 });
        let file = s.path(&id);
        let good = some().to_text();
        for (from, to) in [
            ("\"version\":1", "\"version\":2"),
            ("[500,", "[50,"),
            ("[900,300", "[900,4294967295"),
            ("\"Bye.\"", "\"B\\u0007e.\""),
            ("\"Bye.\"", "\"\""),
            ("[2000,3000]", "[3000,2000]"),
            ("\"corrected\":{}", "\"corrected\":{\"3\":\"x\"}"),
            ("{", ""),
        ] {
            assert!(good.contains(from), "{from}");
            std::fs::write(&file, good.replacen(from, to, 1)).unwrap();
            assert!(s.read(&id).is_err(), "{from} -> {to}");
        }
        std::fs::write(&file, &good).unwrap();
        assert_eq!(s.read(&id), Ok(Some(some())));
        std::fs::write(d.join("places.json"), "no").unwrap();
        assert!(s.earlier(&id, Path::new("a")).is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_correction_is_kept_when_the_file_is_heard_again() {
        let mut old = some();
        old.correct(1, "  Sarah. ").unwrap();
        assert_eq!((old.words[1].text.as_str(), old.corrected.get(&1).map(String::as_str)), ("Sarah.", Some("Zara.")));
        assert!(old.correct(9, "x").is_err() && old.correct(0, " \n ").is_err());
        let mut new = some();
        new.words.insert(0, Word { from: 0, to: 50, text: "Oh".into(), confidence: 0.4, glued: false });
        new.keep_corrections(&old);
        assert_eq!(new.words[2].text, "Sarah.");
        // Something else was heard there: that is not what was corrected.
        let mut other = some();
        other.words[1].text = "Tomorrow.".into();
        other.keep_corrections(&old);
        assert_eq!(other.words[1].text, "Tomorrow.");
        // Written back as it was heard, it is no correction.
        old.correct(1, "Zara.").unwrap();
        assert!(old.corrected.is_empty());
    }
}
