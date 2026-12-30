//! Speech to text (the `splice-speech` crate) in the editor: files' transcripts and the model that
//! makes them, and what is done with words: cutting them out, captions, clips put together from
//! what somebody said.
//!
//! * [`jobs`]: what runs on threads of its own.
//! * [`heard`]: the words of a sequence, taken from its files' transcripts.
//! * [`panel`]: the Text panel. [`windows`]: the model, and the lists that are ticked first.
//!
//! Every edit is a [`Do`] and one step to undo. A transcript is not in the project (why:
//! [`splice_speech::store`]), so a corrected word is not undone with it.

pub mod heard;
pub mod jobs;
mod panel;
mod windows;

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use splice_model::edit::captions::write_captions;
use splice_model::edit::ops::{self, PlaceMode, Placement};
use splice_model::schema::{Media, MediaKind, SourceMarks, TrackRef};
use splice_model::{MediaId, Time, ValidProject};
use splice_speech::captions::Shape;
use splice_speech::find::{self, Found};
use splice_speech::models::{Checked, MODELS, Model};
use splice_speech::store::{Kept, Store, Transcript};
use splice_speech::{Error, Word, models, whisper};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::media_files::Names;

pub use heard::{Doubt, Gone, Have, Said};
pub use jobs::end;
use jobs::{Chosen, Comes, Entry, Fetching, Keeper, Listening, News, Open, Source, Task, Threads, Told, sentence};

/// The most clips put together from quotes at a time.
pub const MOST_QUOTES: usize = 500;
/// What a quote keeps before and after its words, ms, where nobody says anything else.
const LEAD: u32 = 100;
const TAIL: u32 = 200;

/// Some of what a media item's file says, by its source times.
#[derive(Clone, Debug, PartialEq)]
pub struct Quote {
    pub media: MediaId,
    pub from: Time,
    pub to: Time,
}

/// The commands.
#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    /// Listen to media items' files; none: to all that is heard in the sequence. `again`: also to
    /// those that have a transcript.
    Transcribe {
        media: Vec<MediaId>,
        again: bool,
    },
    /// Stop listening or fetching.
    Cancel,
    /// Fetch one of [`MODELS`], and use it.
    Fetch(&'static str),
    /// Use one of [`MODELS`] that is there, or a file.
    Use(&'static str),
    UseFile(PathBuf),
    /// The language that is spoken (`en`, `de`; `None`: it is found out).
    Language(Option<String>),
    /// Take these stretches out and close the gaps: on the tracks the words are on, and on those
    /// that go along with a ripple.
    Cut {
        ranges: Vec<(Time, Time)>,
        about: Vec<TrackRef>,
    },
    /// The same with the words that are selected in the Text panel.
    CutSelected,
    /// Captions of what is said, between two times if they are given.
    Captions {
        shape: Shape,
        replace: bool,
        between: Option<(Time, Time)>,
    },
    /// Write a word of a transcript differently.
    Correct {
        source: Source,
        word: usize,
        text: String,
    },
    /// Put clips of these one after another: at a time, making room for them, or at the end.
    Quotes {
        quotes: Vec<Quote>,
        at: Option<Time>,
    },
    /// Delete a media item's transcript, with what was corrected in it.
    Delete(MediaId),
    /// Delete all that were ever made on this computer.
    DeleteAll,
    Show(Window),
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    Model,
    /// Hesitations and repeats to take out, ticked one by one.
    Fillers,
    Repeats,
    Pauses,
    Captions,
    /// Whether the transcript of the clip in the source monitor is to be deleted, or all are.
    Delete,
    DeleteAll,
}

impl Window {
    fn title(self) -> &'static str {
        match self {
            Window::Model => "Speech model",
            Window::Fillers => "Remove fillers",
            Window::Repeats => "Remove repeats",
            Window::Pauses => "Shorten pauses",
            Window::Captions => "Captions from speech",
            Window::Delete => "Delete this transcript",
            Window::DeleteAll => "Delete all transcripts",
        }
    }
}

/// What of it is kept in the preferences.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    /// One of [`MODELS`] (empty: the usual one), unless there is a file.
    pub model: String,
    pub file: Option<PathBuf>,
    pub language: Option<String>,
}

/// The settings in a preferences file; the usual ones when they cannot be read.
pub fn read<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Settings, D::Error> {
    let v = <serde_json::Value as serde::Deserialize>::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

impl Settings {
    pub fn model(&self) -> &'static Model {
        models::named(&self.model).unwrap_or(&MODELS[0])
    }
}

/// How far a job is.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub what: String,
    pub done: f64,
}

/// What was made of the open project's words, for as long as neither changes.
struct Made {
    project: ValidProject,
    version: u64,
    base: Option<PathBuf>,
    said: Arc<Said>,
}

pub struct State {
    models: PathBuf,
    transcripts: PathBuf,
    /// What listens, or did until it was told to stop.
    threads: Threads,
    keeper: Keeper,
    /// (`None`: it is being looked for.)
    known: HashMap<Source, Option<Entry>>,
    /// Grows with every change of what is known.
    version: u64,
    made: Option<Made>,
    listening: Option<Listening>,
    fetching: Option<Fetching>,
    /// What is done once a model is there.
    then: Option<Do>,
    /// How the last job ended, until somebody is told.
    over: Option<Result<String, String>>,
    window: Option<Window>,
    /// A tool asks: no window opens for a model that is missing, but `lacks_model` says so, and what
    /// begins is the tool's job.
    pub(crate) for_tool: bool,
    /// What is under way was begun by a tool.
    tools: bool,
    pub(crate) lacks_model: bool,
    /// Which of [`MODELS`] are there.
    there: [bool; MODELS.len()],
    lists: windows::Lists,
    panel: panel::Panel,
    /// What hears words instead of Whisper, and where a model comes from instead of its own
    /// address (tests).
    pub hears: Option<Open>,
    pub fetches_from: Option<String>,
}

impl State {
    /// The title of the window that is open.
    pub(crate) fn title(&self) -> Option<&'static str> {
        self.window.map(Window::title)
    }

    pub fn new(config: &std::path::Path) -> State {
        State {
            models: config.join("speech"),
            transcripts: config.join("transcripts"),
            threads: Threads::default(),
            keeper: Keeper::new(config.join("transcripts")),
            known: HashMap::new(),
            version: 0,
            made: None,
            listening: None,
            fetching: None,
            then: None,
            over: None,
            window: None,
            for_tool: false,
            tools: false,
            lacks_model: false,
            there: Default::default(),
            lists: Default::default(),
            panel: Default::default(),
            hears: None,
            fetches_from: None,
        }
    }

    /// How far it is, while it listens or fetches.
    pub fn progress(&self) -> Option<Progress> {
        if let Some(f) = &self.fetching {
            let what = match &f.what {
                Comes::Net(m) => format!("Fetching the speech model “{}” ({} MB)", m.name, m.megabytes()),
                Comes::File(f) => format!("Checking {}", f.file_name().unwrap_or_default().to_string_lossy()),
            };
            return Some(Progress { what, done: f.done() });
        }
        let l = self.listening.as_ref()?;
        let of =
            if l.files > 1 { format!(" ({} of {})", l.heard + l.failed.len() + 1, l.files) } else { String::new() };
        let what =
            if l.now.is_empty() { "Getting ready to listen".into() } else { format!("Transcribing {}{of}", l.now) };
        Some(Progress { what, done: l.done() })
    }

    pub fn busy(&self) -> bool {
        self.fetching.is_some() || self.listening.is_some()
    }

    /// Whether a tool's job is under way. (What the user asked for may begin when its model is there.)
    pub(crate) fn busy_for_tool(&self) -> bool {
        self.busy() && self.tools
    }

    /// Whether a word of a transcript is written otherwise than it was heard.
    pub(crate) fn is_corrected(&mut self, of: &Source, word: usize) -> bool {
        self.entry(of).and_then(|e| e.transcript.as_ref()).is_some_and(|t| t.corrected.contains_key(&word))
    }

    /// What is being fetched has come (tests: no model is fetched there).
    pub fn has_fetched(&mut self) {
        if let Some(f) = &mut self.fetching {
            let (tx, rx) = std::sync::mpsc::channel();
            let _ = tx.send(Ok(()));
            f.over = rx;
        }
    }

    /// The window that is open (tests).
    pub fn open_window(&self) -> Option<Window> {
        self.window
    }

    /// Another project opens. What is listened to is kept for the file, whatever is open; but what
    /// waits for a model would be done to that project's items.
    pub(crate) fn leave(&mut self) {
        if self.then.take().is_some() {
            self.window = None;
        }
    }

    pub(crate) fn models_folder(&self) -> &std::path::Path {
        &self.models
    }

    /// Ends what is under way for somebody, and says what came of it.
    fn stopped(&mut self) -> Result<String, String> {
        let n = |n: usize| if n == 1 { "1 file".into() } else { format!("{n} files") };
        // (It ended just before.)
        if !self.busy_for_tool() {
            return self.over.take().unwrap_or_else(|| Err("Stopped. Nothing was left to do.".into()));
        }
        let said = match (&self.listening, &self.fetching) {
            (Some(l), _) if l.heard == 0 => "Nothing was transcribed until then.".into(),
            (Some(l), _) => format!("{} of {} was transcribed until then, and is kept.", n(l.heard), l.files),
            (_, Some(Fetching { what: Comes::File(_), .. })) => "The model file was not checked to its end.".into(),
            (_, Some(_)) => "The speech model was not fetched to its end. What there is of it is kept.".into(),
            _ => "Nothing was left to do.".into(),
        };
        self.stop_tool();
        Err(format!("Stopped. {said}"))
    }

    /// Ends what a tool began, if that is under way. What the user wants done once a model is there
    /// goes on waiting for it.
    pub(crate) fn stop_tool(&mut self) {
        if self.busy_for_tool() {
            let then = self.then.take();
            self.stop();
            self.then = then;
        }
    }

    /// Listening and fetching end; what was heard until now is kept.
    pub(crate) fn stop(&mut self) {
        self.hear_on();
        (self.fetching, self.listening, self.then) = (None, None, None);
    }

    /// The program ends: nothing listens any more, and what was corrected is on the disk. Not longer
    /// than it takes at most ([`jobs::LAST`]).
    fn settle(&mut self) -> bool {
        let until = Instant::now() + jobs::LAST;
        self.hear_on();
        // (A file that is finished at this very moment is still taken in.)
        let last = self.listening.take();
        if let Some(l) = &last {
            l.stop();
        }
        let ended = self.threads.join(until.saturating_duration_since(Instant::now()));
        self.listening = last;
        self.stop();
        while self.keeper.writing() && Instant::now() < until {
            if let Some(e) = self.keeper.next(Duration::from_millis(50)).and_then(|told| self.told(told)) {
                log::warn!("{e}");
            }
        }
        ended
    }

    /// Files may have changed: they are looked at again. What is known shows until then.
    pub(crate) fn look_again(&mut self) {
        for s in self.known.keys() {
            self.keeper.look(s.clone());
        }
    }

    /// What is known of a source; it is looked for if nothing is.
    fn entry(&mut self, s: &Source) -> Option<&Entry> {
        if !self.known.contains_key(s) {
            self.keeper.look(s.clone());
            self.known.insert(s.clone(), None);
        }
        self.known[s].as_ref()
    }

    fn have(&mut self, s: &Source) -> Have {
        match self.entry(s) {
            None => Have::Looking,
            Some(Entry { transcript: Some(t), .. }) => Have::Words(t.clone()),
            Some(_) => Have::Nothing,
        }
    }

    /// Takes in what the threads have found; waits for so long while files are looked for.
    fn take(&mut self, wait: Duration) -> Option<String> {
        let until = Instant::now() + wait;
        let mut trouble = None;
        loop {
            let left =
                if self.keeper.looking > 0 { until.saturating_duration_since(Instant::now()) } else { Duration::ZERO };
            match self.keeper.next(left) {
                Some(told) => trouble = self.told(told).or(trouble),
                None => return trouble,
            }
        }
    }

    fn told(&mut self, told: Told) -> Option<String> {
        match told {
            Told::Found(s, e) => {
                self.known.insert(s, Some(e));
                self.version += 1;
            }
            Told::Trouble(e) => {
                // (What shows may not be what is kept.)
                self.look_again();
                return Some(e);
            }
            Told::DeletedAll(k) => {
                let n =
                    if k.transcripts == 1 { "1 transcript".into() } else { format!("{} transcripts", k.transcripts) };
                self.over = Some(Ok(format!("Deleted {n}.")));
                self.look_again();
            }
        }
        None
    }

    /// Takes in what was heard.
    fn hear_on(&mut self) {
        while let Some(l) = &mut self.listening {
            match l.news.try_recv() {
                Ok(News::At(name)) => l.now = name,
                Ok(News::Failed(e)) => l.failed.push(e),
                Ok(News::Heard(source, path, content, t)) => {
                    l.heard += 1;
                    l.words += t.words.len();
                    self.keeper.keep(source.clone(), content.clone(), path.clone(), t.clone());
                    let e = Entry { file: Some((path, content)), transcript: Some(t), ..Entry::default() };
                    self.known.insert(source, Some(e));
                    self.version += 1;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    let l = self.listening.take().expect("it was there");
                    let files = if l.heard == 1 { "the file".into() } else { format!("{} files", l.heard) };
                    let words = if l.words == 1 { "1 word".into() } else { format!("{} words", l.words) };
                    let mut said = format!("Transcribed {files}: {words}.");
                    let done = l.heard + l.failed.len();
                    if done == 0 {
                        self.over = Some(Err("The speech could not be transcribed: it stopped by itself.".into()));
                        return;
                    }
                    if l.heard == 0 {
                        said = "The speech could not be transcribed.".into();
                    }
                    for e in l.failed.iter().take(5) {
                        said += &format!(" {e}");
                    }
                    self.over = Some(if l.failed.is_empty() { Ok(said) } else { Err(said) });
                }
            }
        }
    }
}

/// The hesitations, or what is said twice.
pub(crate) fn found(said: &Said, what: Window) -> Vec<Found> {
    if what == Window::Repeats { said.repeats() } else { find::fillers(&said.words) }
}

/// What goes, for the user: "0:04.2 – 0:05.1".
pub(crate) fn from_to(tc: &splice_model::timecode::SequenceTimecode, g: &Gone) -> String {
    format!("{} – {}", tc.label(g.from), tc.label(g.to))
}

/// The words of a part of a file (whose middle is in it, as on the timeline), by the part's own times,
/// and the number of the first of them.
pub(crate) fn part(words: &[Word], from: Time, long: Time) -> (Vec<Word>, usize) {
    let ms = |t: Time| (t.as_secs_f64() * 1000.0).round() as u32;
    let (from, to) = (ms(from), if long > Time::ZERO { ms(from + long) } else { u32::MAX });
    let middle = |w: &Word| w.from.midpoint(w.to);
    let first = words.partition_point(|w| middle(w) < from);
    let words = words[first..].iter().take_while(|w| middle(w) < to);
    let own = |t: u32| t.clamp(from, to) - from;
    (words.map(|w| Word { from: own(w.from), to: own(w.to), ..w.clone() }).collect(), first)
}

/// The source times of words that are quoted, ms.
pub(crate) fn quoted(words: &[Word], r: &Range<usize>) -> (u32, u32) {
    let (from, to) = (words[r.start].from, words[r.end - 1].to);
    let before = r.start.checked_sub(1).map_or(0, |i| words[i].to).min(from);
    let after = words.get(r.end).map_or(u32::MAX, |w| w.from).max(to);
    (from - ((from - before) / 2).min(LEAD), to + ((after - to) / 2).min(TAIL))
}

impl SpliceApp {
    pub(crate) fn speech_do(&mut self, what: Do) -> Result<(), String> {
        match what {
            Do::Transcribe { media, again } => self.transcribe(&media, again),
            Do::Cancel => {
                self.speech.then = None;
                self.speech_come();
                if self.speech.busy() {
                    self.speech.stop();
                    self.notify("Stopped. What was transcribed or fetched until now is kept.");
                }
                Ok(())
            }
            Do::Fetch(id) => self.bring_model(Comes::Net(models::named(id).ok_or("There is no such speech model.")?)),
            Do::Use(id) => {
                let model = models::named(id).ok_or("There is no such speech model.")?;
                if !model.is_in(&self.speech.models) {
                    return Err(format!("The speech model “{}” is not there yet. Fetch it first.", model.name));
                }
                (self.prefs.speech.model, self.prefs.speech.file) = (model.id.into(), None);
                self.save_prefs();
                Ok(())
            }
            Do::UseFile(path) => self.bring_model(Comes::File(path)),
            Do::Language(l) => {
                if l.as_ref().is_some_and(|l| !LANGUAGES.iter().any(|(id, _)| id == l)) {
                    return Err("That language is not one that can be chosen.".into());
                }
                self.prefs.speech.language = l;
                self.save_prefs();
                Ok(())
            }
            Do::Cut { ranges, about } => self.cut_out(&ranges, &about),
            Do::CutSelected => self.cut_selected(),
            Do::Captions { shape, replace, between } => self.caption_speech(&shape, replace, between).map(|_| ()),
            Do::Correct { source, word, text } => self.correct_word(&source, word, &text),
            Do::Quotes { quotes, at } => self.put_quotes(&quotes, at),
            Do::Delete(media) => {
                self.not_busy()?;
                let (_, source, _) = self.sound_of(&media)?;
                self.speech.keeper.delete(source);
                Ok(())
            }
            Do::DeleteAll => {
                self.not_busy()?;
                self.speech.keeper.delete_all();
                Ok(())
            }
            Do::Show(w) => {
                self.speech.window = Some(w);
                self.speech.lists.kept = self.speech.kept();
                self.speech.look_for_models();
                self.speech.lists.anew();
                let used = self.prefs.speech.model().id;
                self.speech.lists.model = MODELS.iter().position(|m| m.id == used).unwrap_or(0);
                Ok(())
            }
            Do::Close => {
                (self.speech.window, self.speech.then) = (None, None);
                Ok(())
            }
        }
    }

    fn not_busy(&self) -> Result<(), String> {
        if self.speech.busy() {
            return Err("Splice is transcribing or fetching a model already. Wait for it, or cancel it.".into());
        }
        Ok(())
    }

    /// Fetches a model or checks a file; it is used once it is there and right.
    fn bring_model(&mut self, what: Comes) -> Result<(), String> {
        self.not_busy()?;
        whisper::runs_here().map_err(|e| sentence(&e))?;
        let f = Fetching::start(what, self.speech.models.clone(), self.speech.fetches_from.clone())?;
        self.speech.fetching = Some(f);
        self.speech.tools = self.speech.for_tool;
        Ok(())
    }

    /// The model that would listen, if there is one.
    pub(crate) fn speech_model(&self) -> Option<Chosen> {
        let (file, name) = match &self.prefs.speech.file {
            Some(f) => (f.clone(), f.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            None => {
                let m = self.prefs.speech.model();
                (m.path(&self.speech.models), m.name.to_string())
            }
        };
        let there = self.speech.hears.is_some()
            || match &self.prefs.speech.file {
                Some(f) => f.is_file(),
                None => self.prefs.speech.model().is_in(&self.speech.models),
            };
        there.then_some(Chosen { file, name })
    }

    /// What a media item's sound is called.
    fn source_name(base: Option<&std::path::Path>, m: &Media, stream: Option<usize>) -> Source {
        Source { names: Arc::new(Names::of_file(m, base)), stream }
    }

    /// The words of the open sequence.
    pub fn said(&mut self) -> Arc<Said> {
        let p = self.doc.project().clone();
        let base = self.doc.base_dir().map(std::path::Path::to_path_buf);
        let s = &mut self.speech;
        if let Some(m) = &s.made
            && ValidProject::ptr_eq(&m.project, &p)
            && m.version == s.version
            && m.base == base
        {
            return m.said.clone();
        }
        let names = |m: &Media, stream| Self::source_name(base.as_deref(), m, stream);
        let said = Arc::new(heard::said(&p, &names, &mut |x| s.have(x)));
        s.made = Some(Made { project: p, version: s.version, base, said: said.clone() });
        said
    }

    /// The words of the open sequence when every file has been looked for, which does not take long.
    pub(crate) fn said_now(&mut self) -> Result<Arc<Said>, String> {
        for wait in [0, 1000] {
            self.speech.take(Duration::from_millis(wait));
            let said = self.said();
            if !said.looking {
                return Ok(said);
            }
        }
        Err("Splice is still looking for the transcripts. Try again in a moment.".into())
    }

    /// A media item's root (of a subclip its clip's), and its sound.
    fn sound_of(&self, id: &MediaId) -> Result<(Arc<Media>, Source, Time), String> {
        let p = self.doc.project();
        let m = p.media_by_id(id).ok_or("Media is unavailable.")?;
        let (root, shift) = splice_model::editorial::subclip_root(p, m)?;
        if root.nested_project.is_some() || root.multicam.is_some() {
            return Err(format!("{} is made of other clips: transcribe those.", m.name));
        }
        if root.still == Some(true) || root.audio_channels.unwrap_or(0) == 0 {
            return Err(format!("{} has no sound.", m.name));
        }
        let stream = root.audio_stream.as_ref().and_then(|v| v.as_u64()).and_then(|n| usize::try_from(n).ok());
        Ok((root.clone(), Self::source_name(self.doc.base_dir(), root, stream), shift))
    }

    /// A media item's transcript, how far its own beginning is into that, and whether its file has
    /// changed since it was made.
    pub(crate) fn transcript_of(&mut self, id: &MediaId) -> Result<(Source, Option<Entry>, Time), String> {
        let (_, source, shift) = self.sound_of(id)?;
        let entry = self.speech.entry(&source).cloned();
        Ok((source, entry, shift))
    }

    /// The same, when it has been looked for.
    pub(crate) fn transcript_now(&mut self, id: &MediaId) -> Result<(Source, Arc<Transcript>, Time), String> {
        self.speech.take(Duration::ZERO);
        if self.transcript_of(id)?.1.is_none() {
            self.speech.take(Duration::from_secs(1));
        }
        let (source, entry, shift) = self.transcript_of(id)?;
        let name = self.doc.project().media_by_id(id).map(|m| m.name.clone()).unwrap_or_default();
        let e = entry.ok_or("Splice is still looking for the transcript. Try again in a moment.")?;
        match e.transcript {
            Some(t) => Ok((source, t, shift)),
            None if e.file.is_none() => Err(format!("The file of {name} is not there. Relink it.")),
            None if e.changed() => Err(format!("{name} has changed since it was transcribed: transcribe it again.")),
            None => Err(e.trouble.unwrap_or_else(|| format!("{name} has no transcript yet: transcribe it."))),
        }
    }

    fn transcribe(&mut self, media: &[MediaId], again: bool) -> Result<(), String> {
        self.not_busy()?;
        let mut tasks: Vec<(Source, Arc<Media>)> = Vec::new();
        if media.is_empty() {
            let said = self.said_now()?;
            tasks.extend(said.missing.iter().cloned());
            if again {
                tasks.extend(said.media.iter().cloned());
            }
            if tasks.is_empty() && said.media.is_empty() {
                return Err("Nothing is heard in the sequence.".into());
            }
        } else {
            for id in media {
                let (m, source, _) = self.sound_of(id)?;
                let known = again || self.transcript_now(id).is_ok();
                if (again || !known) && !tasks.iter().any(|t| t.0 == source) {
                    tasks.push((source, m));
                }
            }
        }
        if tasks.is_empty() {
            self.speech.over = Some(Ok("All of it has a transcript already.".into()));
            return Ok(());
        }
        let Some(with) = self.speech_model() else {
            if self.speech.for_tool {
                self.speech.lacks_model = true;
                return Ok(());
            }
            self.speech_do(Do::Show(Window::Model))?;
            self.speech.then = Some(Do::Transcribe { media: media.to_vec(), again });
            return Ok(());
        };
        let known = |s: &Source| {
            let e = self.speech.known.get(s)?.as_ref()?;
            e.transcript.clone().or(e.before.clone())
        };
        let tasks: Vec<Task> =
            tasks.into_iter().map(|(source, media)| Task { before: known(&source), source, media }).collect();
        let language = self.prefs.speech.language.clone();
        // (One of Splice's own may be fetched again, should it be damaged.)
        let own = self.prefs.speech.file.is_none().then(|| (self.prefs.speech.model(), self.speech.models.clone()));
        let open: Open = self.speech.hears.clone().unwrap_or_else(|| {
            let language = language.clone();
            Arc::new(move |file: &std::path::Path, stop: &std::sync::atomic::AtomicBool| {
                open_model(file, own.as_ref(), language.as_deref(), stop)
            })
        });
        let base = self.doc.base_dir().map(std::path::Path::to_path_buf);
        self.speech.over = None;
        self.speech.listening = Some(Listening::start(tasks, with, open, language, base, &self.speech.threads)?);
        self.speech.tools = self.speech.for_tool;
        Ok(())
    }

    /// A model has come: what waited for it goes on.
    fn after_model(&mut self) -> Result<(), String> {
        self.speech.look_for_models();
        match self.speech.then.take() {
            Some(then) => {
                self.speech.window = None;
                self.speech_do(then)
            }
            None => Ok(()),
        }
    }

    /// The program ends ([`State::settle`]); a model that has just come is used the next time.
    pub(crate) fn end_speech(&mut self) {
        self.speech.then = None;
        self.speech_come();
        self.speech.settle();
    }

    /// Ends the job of a request that is ended: how it ended, if it just had, or what is kept of it.
    pub(crate) fn stop_speech(&mut self) -> Result<String, String> {
        self.speech_come();
        self.speech.stopped()
    }

    /// How the last job ended, once it has; the edit is somebody else's.
    pub(crate) fn take_speech(&mut self) -> Option<Result<String, String>> {
        self.speech_come();
        self.speech.over.take()
    }

    /// Takes in what was heard and the model that has come.
    fn speech_come(&mut self) {
        self.speech.hear_on();
        let fetched = self.speech.fetching.as_ref().and_then(|f| match f.over.try_recv() {
            Ok(r) => Some((f.what.clone(), r)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some((f.what.clone(), Err("It stopped by itself.".into()))),
        });
        if let Some((what, r)) = fetched {
            self.speech.fetching = None;
            let for_tool = self.speech.tools;
            self.speech.over = Some(r.and_then(|()| {
                let said = match what {
                    Comes::Net(m) => {
                        self.speech_do(Do::Use(m.id))?;
                        format!("The speech model “{}” is there.", m.name)
                    }
                    Comes::File(f) => {
                        let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        self.prefs.speech.file = Some(f);
                        self.save_prefs();
                        format!("{name} is used for speech from now on.")
                    }
                };
                match self.after_model() {
                    // (A tool that brought the model has it: what fails now was the user's.)
                    Err(e) if for_tool => self.notify_failure(e),
                    r => r?,
                }
                Ok(said)
            }));
            // (What waited for it says itself how it ends. A tool is told of its model.)
            if self.speech.listening.is_some() && !for_tool {
                self.speech.over = None;
            }
        }
    }

    /// [`SpliceApp::said`] once every file has been looked for (tests).
    pub fn said_when_found(&mut self) -> Arc<Said> {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            match self.said_now() {
                Ok(said) => return said,
                Err(e) => assert!(Instant::now() < until, "{e}"),
            }
        }
    }

    /// Waits until nothing is listened to or fetched any more (tests).
    pub fn wait_speech(&mut self, timeout: Duration) {
        let until = Instant::now() + timeout;
        while self.speech.busy() && Instant::now() < until {
            self.speech_news();
            std::thread::sleep(Duration::from_millis(5));
        }
        self.speech_news();
    }

    /// Each frame: takes in what was found, and shows the windows.
    pub(crate) fn speech_frame(&mut self, ctx: &egui::Context) {
        self.speech_news();
        if self.speech.busy() || self.speech.keeper.looking > 0 || self.speech.keeper.writing() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        self.speech_windows(ctx);
    }

    fn speech_news(&mut self) {
        if let Some(e) = self.speech.take(Duration::ZERO) {
            self.notify_failure(e);
        }
        if !self.agent.measuring(crate::agent::tools::Measure::Speech) {
            match self.take_speech() {
                Some(Ok(said)) => self.notify(said),
                Some(Err(e)) => self.notify_failure(e),
                None => {}
            }
        }
    }

    fn cut_out(&mut self, ranges: &[(Time, Time)], about: &[TrackRef]) -> Result<(), String> {
        if ranges.is_empty() {
            return Err("There is nothing to cut out.".into());
        }
        let was = self.doc.editor.time;
        let removed = heard::removed_by(self.doc.project(), ranges, about);
        let said = self.said();
        let mut unheard: Vec<String> = ranges.iter().flat_map(|r| said.unheard(r.0, r.1, about)).collect();
        unheard.sort();
        unheard.dedup();
        let before = self.doc.project().clone();
        if !self.edit(|p, c, ids| ops::remove_ranges(p, ranges, true, about, c, ids))? {
            return Ok(());
        }
        let still = crate::following::first_of(crate::following::left_behind(&before, self.doc.project()), 3);
        let still: String = still.into_iter().map(|s| format!(" {s}")).collect();
        let gone = |t: Time| ranges.iter().fold(Time::ZERO, |sum, r| sum + (t.min(r.1) - r.0).max(Time::ZERO));
        self.stop_program();
        // On what comes after the cut, or on what was under it.
        let at = if let [one] = ranges { one.0 } else { was - gone(was) };
        self.seek(at);
        let all = gone(Time::from_secs(1_000_000)).as_secs_f64();
        let cuts = if ranges.len() == 1 { "1 cut".into() } else { format!("{} cuts", ranges.len()) };
        let removed = match removed.len() {
            0 => String::new(),
            n if n > 5 => format!(" {n} things are gone entirely, among them {}.", removed[..5].join(", ")),
            _ => format!(" Gone entirely: {}.", removed.join(", ")),
        };
        let unheard = match unheard.len() {
            0 => String::new(),
            _ => format!(" Cut without a transcript: {}.", unheard.join(", ")),
        };
        self.notify(format!("{cuts}: {all:.1} s shorter.{removed}{unheard}{still}"));
        Ok(())
    }

    /// Writes captions of the sequence's words; how many.
    pub(crate) fn caption_speech(
        &mut self,
        shape: &Shape,
        replace: bool,
        between: Option<(Time, Time)>,
    ) -> Result<usize, String> {
        shape.check()?;
        let said = self.said_now()?;
        let words = match between {
            Some((from, to)) => &said.words[said.between(from, to)],
            None => &said.words[..],
        };
        let lines: Vec<(Time, Time, String)> = splice_speech::captions::captions(words, shape)
            .into_iter()
            .map(|l| (heard::time(l.from), heard::time(l.to), l.text))
            .collect();
        if lines.is_empty() {
            return Err(self.nothing_said(&said));
        }
        self.edit(|p, c, ids| write_captions(p, &lines, replace, c, ids))?;
        let n = lines.len();
        self.notify(format!("Wrote {n} caption{}.", if n == 1 { "" } else { "s" }));
        Ok(n)
    }

    /// Why a sequence has no words.
    pub(crate) fn nothing_said(&self, said: &Said) -> String {
        if said.missing.is_empty() {
            "Nobody says anything there.".into()
        } else {
            "What is heard in the sequence has no transcript yet. Transcribe it first.".into()
        }
    }

    fn correct_word(&mut self, source: &Source, word: usize, text: &str) -> Result<(), String> {
        const GONE: &str = "That word is not there any more.";
        let e = self.speech.known.get_mut(source).and_then(Option::as_mut).ok_or(GONE)?;
        let (Some(t), Some((path, content))) = (&e.transcript, &e.file) else { return Err(GONE.into()) };
        let shown = t.clone();
        let mut new = (*shown).clone();
        new.correct(word, text)?;
        e.transcript = Some(Arc::new(new));
        // (Only this word is written: another window may have corrected others.)
        let file = (path.clone(), content.clone());
        self.speech.keeper.correct(source.clone(), file, shown, word, text.into());
        self.speech.version += 1;
        Ok(())
    }

    fn put_quotes(&mut self, quotes: &[Quote], at: Option<Time>) -> Result<(), String> {
        if quotes.is_empty() || quotes.len() > MOST_QUOTES {
            return Err(format!("Choose 1 to {MOST_QUOTES} quotes."));
        }
        let p = self.doc.project().clone();
        let rate = p.frame_rate;
        let mut how = Vec::with_capacity(quotes.len());
        for q in quotes {
            let item = p.media_by_id(&q.media).ok_or("Media is unavailable.")?;
            let (from, to) = (rate.snap(q.from), rate.snap(q.to));
            let to = if item.duration > Time::ZERO { to.min(item.duration) } else { to };
            if to <= from {
                return Err(format!("A quote from {} has no length.", item.name));
            }
            let (track, audio_track) = match item.kind {
                MediaKind::Audio => (Some(-1), None),
                _ => (Some(1), Some(-1)),
            };
            let marks = SourceMarks { mark_in: Some(from), mark_out: Some(to), extra: Default::default() };
            how.push((
                q.media.clone(),
                Placement { mode: PlaceMode::Overwrite, track, audio_track, marks: Some(marks), at: None },
            ));
        }
        // (At the end of the two tracks they go on, so that none lies over another.)
        let on = |c: &splice_model::schema::Clip| c.track.index() == 1;
        let end = p.clips.iter().filter(|c| on(c)).map(|c| c.end()).max().unwrap_or(Time::ZERO);
        let start = at.map_or(end, |t| rate.snap(t).min(end));
        let mode = if start < end { PlaceMode::Insert } else { PlaceMode::Overwrite };
        let mut to = start;
        self.edit(|p, c, ids| {
            let mut now = p.clone();
            for (id, h) in &how {
                let h = Placement { mode, at: Some(to), ..h.clone() };
                let m = h.marks.as_ref().expect("given");
                let long = m.mark_out.unwrap_or(Time::ZERO) - m.mark_in.unwrap_or(Time::ZERO);
                now = ops::place_source(&now, id, &h, c, ids)?.unwrap_or(now);
                to = rate.snap(to + long);
            }
            Ok(Some(now))
        })?;
        self.seek(start);
        let n = quotes.len();
        self.notify(format!("Added {n} clip{}.", if n == 1 { "" } else { "s" }));
        Ok(())
    }

    /// The Sequence menu's item.
    pub(crate) fn speech_menu(&mut self, ui: &mut egui::Ui) {
        for (name, what) in [
            ("Transcribe…", Do::Transcribe { media: Vec::new(), again: false }),
            ("Captions from speech…", Do::Show(Window::Captions)),
        ] {
            if ui.button(name).clicked() {
                self.show_tab(crate::app::Tab::Text);
                self.pending.push(Command::Speech(what));
                ui.close();
            }
        }
    }
}

/// Reads the model that listens, once its file is found to be right. `own`: which of Splice's it is,
/// and the folder they are in.
fn open_model(
    file: &std::path::Path,
    own: Option<&(&'static Model, PathBuf)>,
    language: Option<&str>,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<Box<dyn splice_speech::Recogniser>, Error> {
    let runs = whisper::runs_here()?;
    let model = match (models::check(file, stop, &mut |_| ()), own) {
        (Err(Error::Damaged | Error::NoModel), Some((m, folder))) => {
            m.known().throw_away(folder, m.name, stop)?;
            models::check(file, stop, &mut |_| ())?
        }
        (checked, _) => checked?,
    };
    knows(&model, language)?;
    Ok(Box::new(whisper::Whisper::open(&model, None, runs)?))
}

/// Whether a model can hear a language.
fn knows(model: &Checked, language: Option<&str>) -> Result<(), Error> {
    if !model.many() && language.is_some_and(|l| l != "en") {
        let e = "it knows only English. Choose one for many languages under “More”, “Speech model and language…” in the Text panel";
        return Err(Error::Model(e.into()));
    }
    Ok(())
}

impl State {
    /// How many transcripts are kept.
    fn kept(&self) -> Kept {
        Store::new(self.transcripts.clone()).kept()
    }

    fn look_for_models(&mut self) {
        for (there, m) in self.there.iter_mut().zip(&MODELS) {
            *there = m.is_in(&self.models);
        }
    }
}

/// Languages to choose from (Whisper knows more, and finds those out by itself).
pub const LANGUAGES: [(&str, &str); 24] = [
    ("ar", "Arabic"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("de", "German"),
    ("el", "Greek"),
    ("en", "English"),
    ("es", "Spanish"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hu", "Hungarian"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("nl", "Dutch"),
    ("no", "Norwegian"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sv", "Swedish"),
    ("tr", "Turkish"),
    ("zh", "Chinese"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_for_english_is_not_asked_for_another_language() {
        let folder = std::env::temp_dir().join(format!("splice-knows-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        // (The names alone: nothing reads the files.)
        for m in &MODELS {
            for language in [None, Some("en"), Some("de")] {
                let c = Checked::of_list(m.path(&folder), m.file).unwrap();
                assert_eq!(knows(&c, language).is_ok(), m.many || language != Some("de"), "{} {language:?}", m.id);
            }
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_damaged_model_of_splice_s_own_is_deleted_and_nothing_reads_it() {
        let folder = std::env::temp_dir().join(format!("splice-damaged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let m: &'static Model = &MODELS[2];
        let file = m.path(&folder);
        std::fs::File::create(&file).unwrap().set_len(m.size).unwrap();
        let stop = std::sync::atomic::AtomicBool::new(false);
        // The user's own file is never touched.
        let e = open_model(&file, None, None, &stop).err().unwrap();
        assert!(matches!(e, Error::Damaged) && file.exists());
        let e = open_model(&file, Some(&(m, folder.clone())), None, &stop).err().unwrap();
        assert!(e.to_string().contains("damaged and is deleted. Fetch it again") && !file.exists(), "{e}");
        // One that another window has put there in the meantime stays.
        static ANY: Model = Model {
            id: "any",
            name: "Any",
            about: "",
            file: "any.bin",
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            many: false,
        };
        let file = ANY.path(&folder);
        std::fs::write(&file, b"abc").unwrap();
        assert!(ANY.known().throw_away(&folder, ANY.name, &stop).is_ok() && file.exists());
        // While another window has the place, or when it is stopped, nothing is deleted.
        std::fs::write(&file, b"abd").unwrap();
        let other = ANY.alone(&folder).unwrap();
        let e = ANY.known().throw_away(&folder, ANY.name, &stop).unwrap_err().to_string();
        assert!(e.contains("Another window") && file.exists(), "{e}");
        drop(other);
        let stopped = std::sync::atomic::AtomicBool::new(true);
        assert!(ANY.known().throw_away(&folder, ANY.name, &stopped).is_err() && file.exists());
        assert!(ANY.known().throw_away(&folder, ANY.name, &stop).is_err() && !file.exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
