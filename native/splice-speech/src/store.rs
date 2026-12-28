//! Transcripts on the disk, beside the settings.
//!
//! They are kept by what is in the media file and not in the project. A project is read, checked
//! and undone as a whole with every edit, and three hours of speech are a megabyte that no edit
//! changes; the same file is used in several projects; and it stays the same file when it is
//! moved, renamed or relinked. What that costs: a project opened on another computer has to have
//! its media transcribed there, and an undo does not take back a corrected word.

use std::collections::BTreeMap;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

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

/// What a media file is, by what is in it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Content(String);

impl Content {
    /// Reads it from the file's size and five parts of it (up to 320 kB in all).
    pub fn of(path: &Path) -> std::io::Result<Content> {
        const PART: u64 = 1 << 16;
        let mut f = std::fs::File::open(path)?;
        let size = f.metadata()?.len();
        let mut sum = Sha256::new();
        sum.update(size.to_le_bytes());
        for i in 0..5 {
            f.seek(SeekFrom::Start(size.saturating_sub(PART) / 4 * i))?;
            let mut part = Vec::with_capacity(PART as usize);
            (&mut f).take(PART).read_to_end(&mut part)?;
            sum.update(&part);
        }
        Ok(Content(hex(&sum.finalize()[..16])))
    }

    /// The same file, of whose sounds another than its usual one is heard.
    pub fn stream(&self, n: usize) -> Content {
        Content(format!("{}-{n}", self.0))
    }

    pub fn as_str(&self) -> &str {
        &self.0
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

    /// Takes over the user's corrections from an earlier transcript of the same file, where the same
    /// word was heard at the same time.
    pub fn keep_corrections(&mut self, before: &Transcript) {
        for (i, heard) in &before.corrected {
            let Some(old) = before.words.get(*i) else { continue };
            let middle = (old.from + old.to) / 2;
            let at = self.words.partition_point(|w| w.to <= middle);
            if self
                .words
                .get(at)
                .is_some_and(|w| w.from <= middle && crate::words::plain(&w.text) == crate::words::plain(heard))
            {
                let _ = self.correct(at, &old.text);
            }
        }
    }
}

/// The folder they are kept in.
#[derive(Clone, Debug)]
pub struct Store {
    folder: PathBuf,
}

/// Writes a file whole, or not at all.
fn write(path: &Path, text: &str) -> std::io::Result<()> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let beside = path.with_extension(format!("{}-{n}.new", std::process::id()));
    let done = std::fs::write(&beside, text).and_then(|()| std::fs::rename(&beside, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&beside);
    }
    done
}

impl Store {
    pub fn new(folder: PathBuf) -> Store {
        Store { folder }
    }

    fn path(&self, of: &Content) -> PathBuf {
        self.folder.join(format!("{}.json", of.0))
    }

    /// The transcript of a file, if it has one; or why it cannot be read.
    pub fn read(&self, of: &Content) -> Result<Option<Transcript>, String> {
        let why = |e: String| format!("A transcript could not be read: {e}. Transcribe the file again.");
        let path = self.path(of);
        let size = match std::fs::metadata(&path) {
            Ok(m) => m.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(why(e.to_string())),
        };
        if size > LARGEST {
            return Err(why("it is too large".into()));
        }
        let text = std::fs::read_to_string(&path).map_err(|e| why(e.to_string()))?;
        Transcript::from_text(&text).map(Some).map_err(why)
    }

    /// Keeps the transcript of the file that is at `place` now.
    pub fn write(&self, of: &Content, place: &Path, t: &Transcript) -> Result<(), String> {
        let why = |e: std::io::Error| format!("The transcript could not be kept: {e}");
        std::fs::create_dir_all(&self.folder).map_err(why)?;
        write(&self.path(of), &t.to_text()).map_err(why)?;
        let mut places = self.places();
        let name = place.to_string_lossy().into_owned();
        places.retain(|(p, _)| *p != name);
        places.push((name, of.0.clone()));
        let over = places.len().saturating_sub(PLACES);
        places.drain(..over);
        let text = serde_json::to_string(&places).expect("text");
        write(&self.folder.join("places.json"), &text).map_err(why)
    }

    /// Which file was where when it was transcribed, the latest last.
    fn places(&self) -> Vec<(String, String)> {
        let path = self.folder.join("places.json");
        let fair = std::fs::metadata(&path).is_ok_and(|m| m.len() < LARGEST);
        let text = fair.then(|| std::fs::read_to_string(&path).ok()).flatten();
        text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Whether another file was at this place when it was transcribed: this one has been changed.
    pub fn changed(&self, of: &Content, place: &Path) -> bool {
        let name = place.to_string_lossy();
        self.places().iter().any(|(p, id)| *p == name && *id != of.0)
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

    #[test]
    fn a_transcript_is_found_again_when_its_file_was_moved_and_not_when_it_was_changed() {
        let d = folder("moved");
        let (a, b) = (d.join("a.wav"), d.join("b.wav"));
        std::fs::write(&a, vec![7u8; 300_000]).unwrap();
        let (s, t) = (Store::new(d.join("kept")), some());
        let id = Content::of(&a).unwrap();
        assert_eq!(s.read(&id), Ok(None));
        s.write(&id, &a, &t).unwrap();
        std::fs::rename(&a, &b).unwrap();
        assert_eq!(s.read(&Content::of(&b).unwrap()), Ok(Some(t)));
        // Another recording under the old name.
        let mut other = vec![7u8; 300_000];
        other[150_000] = 8;
        std::fs::write(&a, other).unwrap();
        let new = Content::of(&a).unwrap();
        assert_eq!(s.read(&new), Ok(None));
        assert!(s.changed(&new, &a) && !s.changed(&id, &a) && !s.changed(&new, &b));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn what_was_written_by_hand_is_checked() {
        let d = folder("damaged");
        let (s, id) = (Store::new(d.clone()), Content("x".into()));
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
            std::fs::write(d.join("x.json"), good.replacen(from, to, 1)).unwrap();
            assert!(s.read(&id).is_err(), "{from} -> {to}");
        }
        std::fs::write(d.join("x.json"), &good).unwrap();
        assert_eq!(s.read(&id), Ok(Some(some())));
        std::fs::write(d.join("places.json"), "no").unwrap();
        assert!(!s.changed(&id, Path::new("a")));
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
