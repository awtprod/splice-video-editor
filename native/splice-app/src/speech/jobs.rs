//! What takes long, each on a thread of its own: finding files' transcripts and keeping them
//! ([`Keeper`]), listening ([`Listening`]) and fetching a model ([`Fetching`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use splice_audio::source::{MediaProvider, SourceProvider, SourceReader};
use splice_model::schema::Media;
use splice_speech::models::Model;
use splice_speech::store::{Content, Store, Transcript};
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
    /// Another file was at its place when that was transcribed.
    pub changed: bool,
    /// Why its transcript cannot be read.
    pub trouble: Option<String>,
}

enum Ask {
    Look(Source),
    Keep(Content, PathBuf, Arc<Transcript>),
}

pub(super) enum Told {
    Found(Source, Entry),
    NotKept(String),
}

/// Reads and writes the transcripts, one after another.
pub(super) struct Keeper {
    asks: Sender<Ask>,
    told: Receiver<Told>,
    /// How many files are still looked for.
    pub looking: usize,
}

impl Keeper {
    pub fn new(folder: PathBuf) -> Keeper {
        let (asks, wanted) = channel();
        let (tell, told) = channel();
        let store = Store::new(folder);
        let run = move || {
            for ask in wanted {
                let answer = match ask {
                    Ask::Look(s) => {
                        let e = look(&store, &s);
                        Told::Found(s, e)
                    }
                    Ask::Keep(content, place, t) => match store.write(&content, &place, &t) {
                        Ok(()) => continue,
                        Err(e) => Told::NotKept(e),
                    },
                };
                if tell.send(answer).is_err() {
                    return;
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name("splice-transcripts".into()).spawn(run) {
            log::error!("the transcripts cannot be read: {e}");
        }
        Keeper { asks, told, looking: 0 }
    }

    pub fn look(&mut self, s: Source) {
        self.looking += usize::from(self.asks.send(Ask::Look(s)).is_ok());
    }

    pub fn keep(&self, content: Content, place: PathBuf, t: Arc<Transcript>) {
        let _ = self.asks.send(Ask::Keep(content, place, t));
    }

    /// What has come in; `wait` for so long if nothing has.
    pub fn next(&mut self, wait: Duration) -> Option<Told> {
        let told = if wait.is_zero() { self.told.try_recv().ok() } else { self.told.recv_timeout(wait).ok() }?;
        if let Told::Found(..) = told {
            self.looking = self.looking.saturating_sub(1);
        }
        Some(told)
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
    let changed = transcript.is_none() && store.changed(&content, &path);
    Entry { file: Some((path, content)), transcript, changed, trouble }
}

/// A file to listen to.
#[derive(Clone)]
pub(super) struct Task {
    pub source: Source,
    pub media: Arc<Media>,
    pub before: Option<Arc<Transcript>>,
}

/// Makes what hears words from a model's file.
pub type Open = Arc<dyn Fn(&Path) -> Result<Box<dyn Recogniser>, Error> + Send + Sync>;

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
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Listening {
    pub fn start(
        tasks: Vec<Task>,
        with: Chosen,
        open: Open,
        language: Option<String>,
        base: Option<PathBuf>,
    ) -> Result<Listening, String> {
        let (tx, news) = channel();
        let (stop, done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let (stopped, told, files) = (stop.clone(), done.clone(), tasks.len());
        let find = crate::engine::resolver(Arc::new(std::sync::RwLock::new(base)));
        let run = move || {
            let all: f64 = tasks.iter().map(|t| t.media.duration.as_secs_f64()).sum::<f64>().max(1.0);
            let mut before = 0.0;
            let mut model = None;
            let provider = MediaProvider::new(move |m| find(m));
            for t in tasks {
                let _ = tx.send(News::At(t.media.name.clone()));
                let heard = (|| {
                    let model = match &mut model {
                        Some(m) => m,
                        none => none.insert(open(&with.file)?),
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
                    Ok((path, content, new))
                })();
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                before += t.media.duration.as_secs_f64();
                told.store((before / all).to_bits(), Ordering::Relaxed);
                let lost = matches!(heard, Err(Error::NoModel | Error::Model(_) | Error::Processor | Error::Io(_)));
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
        std::thread::Builder::new().name("splice-speech".into()).spawn(run).map_err(|e| e.to_string())?;
        Ok(Listening { news, stop, done, now: String::new(), files, heard: 0, words: 0, failed: Vec::new() })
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

/// A model on its way.
pub(super) struct Fetching {
    pub model: &'static Model,
    pub over: Receiver<Result<PathBuf, String>>,
    stop: Arc<AtomicBool>,
    there: Arc<AtomicU64>,
}

impl Drop for Fetching {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Fetching {
    /// `from`: another address than the model's own (tests).
    pub fn start(model: &'static Model, folder: PathBuf, from: Option<String>) -> Result<Fetching, String> {
        let (tx, over) = channel();
        let (stop, there) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let (stopped, told) = (stop.clone(), there.clone());
        let run = move || {
            let mut tell = |n: u64| told.store(n, Ordering::Relaxed);
            let _ = tx.send(fetch(model, &folder, from, &stopped, &mut tell));
        };
        std::thread::Builder::new().name("splice-model".into()).spawn(run).map_err(|e| e.to_string())?;
        Ok(Fetching { model, over, stop, there })
    }

    pub fn done(&self) -> f64 {
        self.there.load(Ordering::Relaxed) as f64 / self.model.size.max(1) as f64
    }
}

fn fetch(
    model: &Model,
    folder: &Path,
    from: Option<String>,
    stop: &AtomicBool,
    tell: &mut dyn FnMut(u64),
) -> Result<PathBuf, String> {
    use ureq::http::StatusCode;
    let (only_safe, url) = (from.is_none(), from.unwrap_or_else(|| model.address()));
    let host = splice_speech::models::PLACE.split('/').next().unwrap_or_default();
    let agent = crate::agent::http::fetcher(only_safe);
    let begun = model.begun(folder);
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
    model.receive(folder, from, &mut answer.into_body().into_reader(), stop, tell)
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
        assert_eq!((there, SMALL.begun(&folder), SMALL.is_in(&folder)), (10, 10, false));
        // An answer that goes on somewhere else is not written behind what is there.
        assert!(get(&mut there).unwrap_err().contains("did not go on"));
        assert_eq!(SMALL.begun(&folder), 10);
        assert_eq!(std::fs::read(get(&mut there).unwrap()).unwrap(), WHAT);
        assert_eq!((there, SMALL.begun(&folder), SMALL.is_in(&folder)), (34, 0, true));
        assert!(get(&mut there).unwrap_err().contains("503"));
        let asked = asked.join().unwrap();
        let from: Vec<Option<&str>> = asked.iter().map(|a| a.lines().find_map(|l| l.strip_prefix("range: "))).collect();
        assert_eq!(from, [None, None, Some("bytes=10-"), Some("bytes=10-"), None]);
        assert!(asked[1].starts_with("get /elsewhere"));
        // Only what is meant to be safe is asked for where no other address is given.
        let safe = crate::agent::http::fetcher(true).get(&at).call().unwrap_err();
        assert!(safe.to_string().contains("https"), "{safe}");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
