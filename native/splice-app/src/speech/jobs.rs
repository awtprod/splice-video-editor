//! What takes long, each on a thread of its own: finding files' transcripts and keeping them
//! ([`Keeper`]), listening ([`Listening`]) and bringing in a model ([`Fetching`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use splice_audio::source::{MediaProvider, SourceProvider, SourceReader};
use splice_model::schema::Media;
use splice_speech::models::Model;
use splice_speech::store::{Content, Kept, Store, Transcript};
use splice_speech::{Error, Listened, RATE, Recogniser, Sound};

use crate::media_files::Names;

/// A sound that can be transcribed: a media item's file, and which of its sounds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Source {
    pub names: Arc<Names>,
    pub stream: Option<usize>,
}

/// What there is of a source.
#[derive(Clone, Debug, Default)]
pub struct Entry {
    /// The file as it was found. (`None`: it is not there.)
    pub file: Option<(PathBuf, Content)>,
    pub transcript: Option<Arc<Transcript>>,
    /// What the file, or another at its place, said before it was changed.
    pub before: Option<Arc<Transcript>>,
    /// Why its transcript cannot be read.
    pub trouble: Option<String>,
}

impl Entry {
    /// The file was transcribed and has been changed since.
    pub fn changed(&self) -> bool {
        self.transcript.is_none() && self.before.is_some()
    }
}

enum Ask {
    Look(Source),
    /// A new transcript, which takes the place of the one there.
    Keep(Source, Content, PathBuf, Arc<Transcript>),
    /// One word written differently, by its number in the transcript that is shown.
    Correct(Source, Content, PathBuf, Arc<Transcript>, usize, String),
    Delete(Source),
    DeleteAll,
}

pub(super) enum Told {
    Found(Source, Entry),
    /// What was asked for could not be done, and why.
    Trouble(String),
    DeletedAll(Kept),
}

/// Reads and writes the transcripts, one after another.
pub(super) struct Keeper {
    asks: Sender<Ask>,
    told: Receiver<(Option<Source>, bool, Result<Told, String>)>,
    /// How many files are still looked for.
    pub looking: usize,
    /// How much is still to be written, and of which.
    writing: HashMap<Option<Source>, usize>,
}

impl Keeper {
    pub fn new(folder: PathBuf) -> Keeper {
        let (asks, wanted) = channel();
        let (tell, told) = channel();
        let store = Store::new(folder);
        let kept = |source: &Source, content, place, t| {
            let file = Some((place, content));
            Told::Found(source.clone(), Entry { file, transcript: Some(Arc::new(t)), ..Entry::default() })
        };
        let run = move || {
            for ask in wanted {
                let answer = match ask {
                    Ask::Look(s) => {
                        let e = look(&store, &s);
                        (Some(s.clone()), true, Ok(Told::Found(s, e)))
                    }
                    Ask::Keep(s, content, place, t) => {
                        let done = store.write(&content, &place, &t).map(|t| kept(&s, content, place, t));
                        (Some(s), false, done)
                    }
                    Ask::Correct(s, content, place, shown, word, text) => {
                        let done = store.correct(&content, &place, &shown, word, &text);
                        (Some(s.clone()), false, done.map(|t| kept(&s, content, place, t)))
                    }
                    Ask::Delete(s) => {
                        let done = match found(&s) {
                            Some((path, content)) => store.delete(&content, &path),
                            None => Err("The file is not there, so its transcript cannot be told from others.".into()),
                        };
                        (Some(s.clone()), false, done.map(|()| Told::Found(s.clone(), look(&store, &s))))
                    }
                    Ask::DeleteAll => (None, false, store.delete_all().map(Told::DeletedAll)),
                };
                if tell.send(answer).is_err() {
                    return;
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name("splice-transcripts".into()).spawn(run) {
            log::error!("the transcripts cannot be read: {e}");
        }
        Keeper { asks, told, looking: 0, writing: HashMap::new() }
    }

    pub fn look(&mut self, s: Source) {
        self.looking += usize::from(self.asks.send(Ask::Look(s)).is_ok());
    }

    fn write(&mut self, of: Option<Source>, ask: Ask) {
        if self.asks.send(ask).is_ok() {
            *self.writing.entry(of).or_default() += 1;
        }
    }

    pub fn keep(&mut self, s: Source, content: Content, place: PathBuf, t: Arc<Transcript>) {
        self.write(Some(s.clone()), Ask::Keep(s, content, place, t));
    }

    pub fn correct(&mut self, s: Source, file: (PathBuf, Content), shown: Arc<Transcript>, word: usize, text: String) {
        self.write(Some(s.clone()), Ask::Correct(s, file.1, file.0, shown, word, text));
    }

    pub fn delete(&mut self, s: Source) {
        self.write(Some(s.clone()), Ask::Delete(s));
    }

    pub fn delete_all(&mut self) {
        self.write(None, Ask::DeleteAll);
    }

    /// Whether something is still to be written.
    pub fn writing(&self) -> bool {
        !self.writing.is_empty()
    }

    /// What has come in; `wait` for so long if nothing has. (What was found before something else was
    /// asked to be written of the same file is not told: the answer to that comes.)
    pub fn next(&mut self, wait: Duration) -> Option<Told> {
        let until = Instant::now() + wait;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let got = if left.is_zero() { self.told.try_recv().ok() } else { self.told.recv_timeout(left).ok() };
            let (of, looked, told) = got?;
            if looked {
                self.looking = self.looking.saturating_sub(1);
            } else if let Some(n) = self.writing.get_mut(&of) {
                *n -= 1;
                if *n == 0 {
                    self.writing.remove(&of);
                }
            }
            match told {
                Err(e) => return Some(Told::Trouble(e)),
                Ok(Told::Found(s, _)) if self.writing.contains_key(&Some(s.clone())) => {}
                Ok(Told::Found(..)) if self.writing.contains_key(&None) => {}
                Ok(told) => return Some(told),
            }
        }
    }
}

/// The original's file and what is in it.
fn found(s: &Source) -> Option<(PathBuf, Content)> {
    let path = s.names.file().filter(|f| !f.proxy)?.path;
    let content = Content::of(&path).ok()?;
    Some((path, s.stream.map_or(content.clone(), |n| content.stream(n))))
}

fn look(store: &Store, s: &Source) -> Entry {
    let Some((path, content)) = found(s) else { return Entry::default() };
    let (transcript, trouble) = match store.read(&content) {
        Ok(t) => (t.map(Arc::new), None),
        Err(e) => (None, Some(e)),
    };
    let before = if transcript.is_none() { store.earlier(&content, &path).map(Arc::new) } else { None };
    Entry { file: Some((path, content)), transcript, before, trouble }
}

/// A file to listen to.
#[derive(Clone)]
pub(super) struct Task {
    pub source: Source,
    pub media: Arc<Media>,
    pub before: Option<Arc<Transcript>>,
}

/// Makes what hears words from a model's file; ends soon once it is told to stop.
pub type Open = Arc<dyn Fn(&Path, &AtomicBool) -> Result<Box<dyn Recogniser>, Error> + Send + Sync>;

/// The model that listens: its file and its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chosen {
    pub file: PathBuf,
    pub name: String,
}

pub(super) enum News {
    /// It is at this file now.
    At(String),
    Heard(Source, PathBuf, Content, Arc<Transcript>),
    Failed(String),
}

/// How many threads are in whisper.cpp, in the whole program.
static WORKING: AtomicUsize = AtomicUsize::new(0);

struct Working;

impl Working {
    fn new() -> Working {
        WORKING.fetch_add(1, Ordering::AcqRel);
        Working
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        WORKING.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Waits until nothing listens any more, but not longer than `limit`. Whether that is so.
fn quiet(limit: Duration) -> bool {
    let until = Instant::now() + limit;
    while WORKING.load(Ordering::Acquire) > 0 {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Ends the program. What a C++ library made at its start is taken down at an ordinary end, also
/// while a thread still works with it: whisper.cpp then reads what is gone, and the program crashes
/// instead of ending. So listening ends first (it was told to stop when its application went); and
/// should it not, the program ends without that taking down.
pub fn end(code: i32) -> ! {
    let ended = quiet(LAST);
    log::logger().flush();
    if !ended {
        log::warn!("speech was still being transcribed when the program ended");
        #[cfg(unix)]
        {
            use std::io::Write as _;
            let _ = std::io::stdout().flush();
            // SAFETY: it ends the process, and calls nothing in it.
            unsafe { libc::_exit(code) }
        }
    }
    // (On Windows this takes nothing down either.)
    std::process::exit(code)
}

/// How long the end of the program waits for listening to stop. (A step of it takes some 40 ms. Reading
/// a large model from a slow disk takes longer, and so does everything on a very busy computer.)
pub(super) const LAST: Duration = Duration::from_secs(4);

/// The threads that listen or have been told to stop.
#[derive(Clone, Default)]
pub(super) struct Threads(Arc<Mutex<Vec<JoinHandle<()>>>>);

impl Threads {
    fn add(&self, t: JoinHandle<()>) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|t| !t.is_finished());
        all.push(t);
    }

    /// Waits for those that were told to stop, but not longer than `limit`. Whether all have ended.
    pub fn join(&self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        for t in std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner)) {
            while !t.is_finished() {
                if Instant::now() >= until {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = t.join();
        }
        true
    }
}

/// Files that are transcribed one after another. The model is in memory for as long.
pub(super) struct Listening {
    pub news: Receiver<News>,
    stop: Arc<AtomicBool>,
    /// How much of all is done, from 0 to 1 (an `f64`'s bits).
    done: Arc<AtomicU64>,
    pub now: String,
    pub files: usize,
    pub heard: usize,
    pub words: usize,
    pub failed: Vec<String>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Listening {
    pub fn start(
        tasks: Vec<Task>,
        with: Chosen,
        open: Open,
        language: Option<String>,
        base: Option<PathBuf>,
        threads: &Threads,
    ) -> Result<Listening, String> {
        let (tx, news) = channel();
        let (stop, done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let (stopped, told, files) = (stop.clone(), done.clone(), tasks.len());
        let find = crate::engine::resolver(Arc::new(std::sync::RwLock::new(base)));
        let run = move || {
            let _working = Working::new();
            let all: f64 = tasks.iter().map(|t| t.media.duration.as_secs_f64()).sum::<f64>().max(1.0);
            let mut before = 0.0;
            let mut model = None;
            let provider = MediaProvider::new(move |m| find(m));
            for t in tasks {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                let _ = tx.send(News::At(t.media.name.clone()));
                let heard = (|| {
                    let model = match &mut model {
                        Some(m) => m,
                        none => none.insert(open(&with.file, &stopped)?),
                    };
                    let (path, content) =
                        found(&t.source).ok_or_else(|| Error::Sound("the file is not there. Relink it".into()))?;
                    let mut sound = FileSound::open(&provider, &t)?;
                    let mut tell =
                        |at: f64, _: &Listened| told.store(((before + at) / all).to_bits(), Ordering::Relaxed);
                    let l =
                        splice_speech::transcribe(&mut sound, &mut **model, language.as_deref(), &stopped, &mut tell)?;
                    let mut new = Transcript {
                        language: l.language.unwrap_or_default(),
                        model: with.name.clone(),
                        words: l.words,
                        sounds: l.sounds,
                        corrected: Default::default(),
                    };
                    if let Some(old) = &t.before {
                        new.keep_corrections(old);
                    }
                    if found(&t.source).is_none_or(|f| f.1 != content) {
                        let e = "the file was changed while it was listened to. Transcribe it again";
                        return Err(Error::Sound(e.into()));
                    }
                    Ok((path, content, new))
                })();
                // (What was finished is kept, also when it is stopped just then.)
                if heard.is_err() && stopped.load(Ordering::Relaxed) {
                    return;
                }
                before += t.media.duration.as_secs_f64();
                told.store((before / all).to_bits(), Ordering::Relaxed);
                let lost = matches!(&heard, Err(e) if !matches!(e, Error::Sound(_)));
                let _ = tx.send(match heard {
                    Ok((path, content, new)) => News::Heard(t.source, path, content, Arc::new(new)),
                    Err(e) => News::Failed(format!("{}: {e}.", t.media.name)),
                });
                if lost && model.is_none() {
                    // (The others would fail in the same way.)
                    return;
                }
            }
        };
        let t = std::thread::Builder::new().name("splice-speech".into()).spawn(run).map_err(|e| e.to_string())?;
        threads.add(t);
        Ok(Listening { news, stop, done, now: String::new(), files, heard: 0, words: 0, failed: Vec::new() })
    }

    /// Tells it to end. What it has finished still comes.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn done(&self) -> f64 {
        f64::from_bits(self.done.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }
}

/// A file's sound in one channel at the rate words are heard at.
struct FileSound {
    reader: Box<dyn SourceReader>,
    left: u64,
    block: Vec<f32>,
}

impl FileSound {
    fn open(from: &MediaProvider, t: &Task) -> Result<FileSound, Error> {
        let why = |e: splice_audio::Error| Error::Sound(e.to_string());
        let reader = from.open(&t.media, t.source.stream, RATE).map_err(why)?;
        let reader = reader.ok_or_else(|| Error::Sound("it has none".into()))?;
        let left = (t.media.duration.as_secs_f64() * f64::from(RATE)).ceil().max(0.0) as u64;
        Ok(FileSound { reader, left, block: Vec::new() })
    }
}

impl Sound for FileSound {
    fn read(&mut self, out: &mut [f32]) -> Result<usize, Error> {
        let n = out.len().min(8192).min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let channels = self.reader.channels().max(1);
        self.block.resize(n * channels, 0.0);
        self.reader.read(&mut self.block).map_err(|e| Error::Sound(e.to_string()))?;
        for (o, frame) in out.iter_mut().zip(self.block.chunks_exact(channels)) {
            *o = frame.iter().sum::<f32>() / channels as f32;
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// What a model comes from.
#[derive(Clone, Debug)]
pub(super) enum Comes {
    /// One of the list, over the internet.
    Net(&'static Model),
    /// A file of the user's, which is only looked at.
    File(PathBuf),
}

/// A model on its way.
pub(super) struct Fetching {
    pub what: Comes,
    size: u64,
    pub over: Receiver<Result<(), String>>,
    stop: Arc<AtomicBool>,
    there: Arc<AtomicU64>,
}

impl Drop for Fetching {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Fetching {
    /// `address`: another than the model's own (tests).
    pub fn start(what: Comes, folder: PathBuf, address: Option<String>) -> Result<Fetching, String> {
        let size = match &what {
            Comes::Net(m) => m.size,
            Comes::File(f) => splice_speech::models::may_be(f).map_err(|e| sentence(&e))?,
        };
        let (tx, over) = channel();
        let (stop, there) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let (stopped, told, of) = (stop.clone(), there.clone(), what.clone());
        let run = move || {
            let mut tell = |n: u64| told.store(n, Ordering::Relaxed);
            let _ = tx.send(match of {
                Comes::Net(m) => fetch(m, &folder, address, &stopped, &mut tell),
                Comes::File(f) => {
                    splice_speech::models::check(&f, &stopped, &mut tell).map(drop).map_err(|e| sentence(&e))
                }
            });
        };
        std::thread::Builder::new().name("splice-model".into()).spawn(run).map_err(|e| e.to_string())?;
        Ok(Fetching { what, size, over, stop, there })
    }

    pub fn done(&self) -> f64 {
        self.there.load(Ordering::Relaxed) as f64 / self.size.max(1) as f64
    }
}

/// An error as a sentence of its own.
pub(super) fn sentence(e: &Error) -> String {
    let e = e.to_string();
    let mut letters = e.chars();
    letters.next().map(|c| c.to_uppercase().chain(letters).chain(['.']).collect()).unwrap_or_default()
}

/// Where a model is fetched from, and whether only through https: always, but in tests.
fn address(model: &Model, from: Option<String>) -> (String, bool) {
    let own = from.is_none();
    (from.unwrap_or_else(|| model.address()), own)
}

fn fetch(
    model: &Model,
    folder: &Path,
    from: Option<String>,
    stop: &AtomicBool,
    tell: &mut dyn FnMut(u64),
) -> Result<(), String> {
    use ureq::http::StatusCode;
    // (Of two windows only one, or they would write into one file.)
    let alone = model.alone(folder)?;
    match alone.is_right(stop) {
        Ok(true) => return Ok(()),
        // (Nothing is asked for any more.)
        Err(Error::Stopped) => return Err(splice_speech::models::STOPPED.into()),
        _ => {}
    }
    if stop.load(Ordering::Relaxed) {
        return Err(splice_speech::models::STOPPED.into());
    }
    let (url, only_safe) = address(model, from);
    let host = splice_speech::models::PLACE.split('/').next().unwrap_or_default();
    let agent = crate::agent::http::fetcher(only_safe);
    let begun = alone.begun();
    let mut ask = agent.get(&url);
    if begun > 0 {
        ask = ask.header("range", format!("bytes={begun}-"));
    }
    let answer = ask.call().map_err(|e| crate::agent::http::trouble_at(&e, host))?;
    let from = match answer.status() {
        StatusCode::OK => 0,
        // (It goes on where it was asked to, or what comes would not fit.)
        StatusCode::PARTIAL_CONTENT => {
            let range = answer.headers().get("content-range").and_then(|v| v.to_str().ok()).unwrap_or_default();
            if !range.starts_with(&format!("bytes {begun}-")) {
                return Err(format!("{host} did not go on where it was asked to. Fetch the model again."));
            }
            begun
        }
        s => return Err(format!("{host} did not give the model ({}). Try again later.", s.as_u16())),
    };
    alone.receive(from, &mut answer.into_body().into_reader(), stop, tell).map(drop)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;

    use super::*;

    const WHAT: &[u8] = b"what a model is made of, all of it";
    static SMALL: Model = Model {
        id: "small",
        name: "Small",
        about: "",
        file: "small.bin",
        size: 34,
        sha256: "b805d9c2d3c9609971b51e3acdd5db4ce6ee5773bed6dde031b04e7f204a931e",
        many: false,
    };

    #[test]
    fn what_was_found_before_something_new_was_written_does_not_come_after_it() {
        let folder = std::env::temp_dir().join(format!("splice-keeper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("a.wav");
        std::fs::write(&file, b"a sound").unwrap();
        let media: Media = serde_json::from_value(
            serde_json::json!({ "id": "a", "name": "a", "src": file, "type": "audio", "duration": "1/1" }),
        )
        .unwrap();
        let source = Source { names: Arc::new(Names::of_file(&media, None)), stream: None };
        let content = found(&source).expect("it is there").1;
        let mut keeper = Keeper::new(folder.join("kept"));
        // It is looked for, and heard, before the first answer is taken in.
        keeper.look(source.clone());
        keeper.keep(source, content, file, Arc::default());
        let mut told = Vec::new();
        while keeper.looking > 0 || keeper.writing() {
            if let Some(Told::Found(_, e)) = keeper.next(Duration::from_secs(20)) {
                told.push(e.transcript.is_some());
            }
        }
        assert_eq!(told, [true]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    fn begun(folder: &Path) -> u64 {
        SMALL.alone(folder).unwrap().begun()
    }

    #[test]
    fn a_model_is_only_fetched_through_https() {
        for m in &splice_speech::models::MODELS {
            let (url, only_safe) = address(m, None);
            assert!(only_safe && url.starts_with("https://huggingface.co/"), "{url}");
        }
    }

    /// Answers each request in turn; the requests' lines come back.
    fn answers(all: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}/model", listener.local_addr().unwrap());
        let run = move || {
            let answer = |a: String| {
                let mut s = listener.accept().unwrap().0;
                let lines = BufReader::new(s.try_clone().unwrap()).lines().map(Result::unwrap);
                let asked: Vec<String> = lines.take_while(|l| !l.is_empty()).collect();
                s.write_all(a.as_bytes()).unwrap();
                asked.join("\n").to_lowercase()
            };
            all.into_iter().map(answer).collect()
        };
        (at, std::thread::spawn(run))
    }

    #[test]
    fn a_model_is_fetched_and_goes_on_where_it_was_broken_off() {
        let folder = std::env::temp_dir().join(format!("splice-fetch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let (stop, all) = (AtomicBool::new(false), std::str::from_utf8(WHAT).unwrap());
        let (at, asked) = answers(vec![
            "HTTP/1.1 302 Found\r\nlocation: /elsewhere\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".into(),
            format!("HTTP/1.1 200 OK\r\ncontent-length: 34\r\nconnection: close\r\n\r\n{}", &all[..10]),
            format!(
                "HTTP/1.1 206 Partial Content\r\ncontent-range: bytes 9-33/34\r\ncontent-length: 25\r\nconnection: close\r\n\r\n{}",
                &all[9..]
            ),
            format!(
                "HTTP/1.1 206 Partial Content\r\ncontent-range: bytes 10-33/34\r\ncontent-length: 24\r\nconnection: close\r\n\r\n{}",
                &all[10..]
            ),
            "HTTP/1.1 503 Busy\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".into(),
        ]);
        let mut there = 0;
        let get = |there: &mut u64| fetch(&SMALL, &folder, Some(at.clone()), &stop, &mut |n| *there = n);
        let broken = get(&mut there).unwrap_err();
        assert!(broken.contains("again"), "{broken}");
        assert_eq!((there, begun(&folder), SMALL.is_in(&folder)), (10, 10, false));
        // An answer that goes on somewhere else is not written behind what is there.
        assert!(get(&mut there).unwrap_err().contains("did not go on"));
        assert_eq!(begun(&folder), 10);
        get(&mut there).unwrap();
        assert_eq!(std::fs::read(SMALL.path(&folder)).unwrap(), WHAT);
        assert_eq!((there, begun(&folder), SMALL.is_in(&folder)), (34, 0, true));
        // What is there and right is not fetched again; what is damaged is.
        get(&mut there).unwrap();
        std::fs::write(SMALL.path(&folder), [0; 34]).unwrap();
        assert!(get(&mut there).unwrap_err().contains("503"));
        // While another window fetches it, nothing is asked for.
        let other = SMALL.alone(&folder).unwrap();
        assert!(get(&mut there).unwrap_err().contains("Another window"));
        drop(other);
        let asked = asked.join().unwrap();
        let from: Vec<Option<&str>> = asked.iter().map(|a| a.lines().find_map(|l| l.strip_prefix("range: "))).collect();
        assert_eq!(from, [None, None, Some("bytes=10-"), Some("bytes=10-"), None]);
        assert!(asked[1].starts_with("get /elsewhere"));
        // Only what is meant to be safe is asked for where no other address is given.
        let safe = crate::agent::http::fetcher(true).get(&at).call().unwrap_err();
        assert!(safe.to_string().contains("https"), "{safe}");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn nothing_is_asked_for_once_it_was_cancelled() {
        let folder = std::env::temp_dir().join(format!("splice-cancelled-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let (at, _) = answers(vec!["HTTP/1.1 503 Busy\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".into()]);
        // Cancelled before it began, and while what is there already was checked.
        for there in [false, true] {
            if there {
                std::fs::write(SMALL.path(&folder), [0; 34]).unwrap();
            }
            let e = fetch(&SMALL, &folder, Some(at.clone()), &AtomicBool::new(true), &mut |_| ()).unwrap_err();
            assert_eq!(e, splice_speech::models::STOPPED);
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
