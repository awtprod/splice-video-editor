//! Splice hears words: speech to text on the user's own computer.
//!
//! * [`transcribe`] streams a sound through a [`Recogniser`] ([`whisper`]'s is whisper.cpp) in pieces
//!   that leave the quiet out ([`pack`]), and sets each word's ends to where it is quiet
//!   beside it ([`words`]).
//! * [`models`] are the files Whisper needs: never bundled, fetched only when the user says so.
//! * [`find`] looks for hesitations, repeats, pauses and phrases among words; [`captions`] makes
//!   lines of them.
//! * [`store`] keeps transcripts by what is in the file, not by where it is.

pub mod captions;
pub mod find;
pub mod models;
pub mod pack;
pub mod store;
#[cfg(feature = "whisper")]
pub mod whisper;
pub mod words;

use std::sync::atomic::{AtomicBool, Ordering};

pub use words::Word;

/// Samples in a second of what is heard, one channel.
pub const RATE: u32 = 16_000;

/// Why there is no transcript.
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// The sound could not be read, and why.
    Sound(String),
    /// The file is no model that can be used.
    NoModel,
    /// Whisper did not work with it, and why.
    Model(String),
    /// The processor is too old.
    Processor,
    /// The caller stopped it.
    Stopped,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Sound(e) => write!(f, "the sound could not be read: {e}"),
            Error::NoModel => write!(
                f,
                "that file is no speech model: it has to be one of Whisper's, in whisper.cpp's format (ggml-….bin)"
            ),
            Error::Model(e) => write!(f, "the speech model did not work: {e}"),
            Error::Processor => write!(f, "this computer's processor has no AVX2, which speech to text needs"),
            Error::Stopped => write!(f, "it was stopped"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Io(e)
    }
}

/// A sound, read once from its beginning: one channel at [`RATE`].
pub trait Sound {
    /// Fills `out` with what comes next and says how much that is; 0 at the end.
    fn read(&mut self, out: &mut [f32]) -> Result<usize, Error>;
}

/// A sound in memory (tests).
pub struct Samples(Vec<f32>, usize);

impl Samples {
    pub fn new(samples: Vec<f32>) -> Samples {
        Samples(samples, 0)
    }
}

impl Sound for Samples {
    fn read(&mut self, out: &mut [f32]) -> Result<usize, Error> {
        let n = out.len().min(self.0.len() - self.1);
        out[..n].copy_from_slice(&self.0[self.1..self.1 + n]);
        self.1 += n;
        Ok(n)
    }
}

/// A word as a recogniser heard it, in seconds from the beginning of the sound it was given.
#[derive(Clone, Debug, PartialEq)]
pub struct HeardWord {
    pub from: f64,
    pub to: f64,
    pub text: String,
    /// From 0 to 1.
    pub confidence: f32,
    /// It is written to the one before without a space.
    pub glued: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heard {
    /// `en`, `de`, …, if it can tell.
    pub language: Option<String>,
    pub words: Vec<HeardWord>,
}

/// What turns up to 30 seconds of sound into words.
pub trait Recogniser: Send {
    /// `language`: the one that is spoken, if that is known. Ends soon with [`Error::Stopped`] once
    /// `stop` is set.
    fn hear(&mut self, sound: &[f32], language: Option<&str>, stop: &AtomicBool) -> Result<Heard, Error>;
}

/// What is heard in a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listened {
    pub language: Option<String>,
    pub words: Vec<Word>,
    /// Where something else is heard (laughter, music, a noise), ms.
    pub sounds: Vec<(u32, u32)>,
}

/// Hesitations heard on the second listen are taken for that from this confidence on.
const SURE: f32 = 0.3;
/// Shorter noises are not noted, ms.
const NOISE: u32 = 300;

/// The words of a sound. `tell` is given how far it is, in seconds, and what was heard so far.
pub fn transcribe(
    sound: &mut dyn Sound,
    with: &mut dyn Recogniser,
    language: Option<&str>,
    stop: &AtomicBool,
    tell: &mut dyn FnMut(f64, &Listened),
) -> Result<Listened, Error> {
    let mut packer = pack::Packer::new(sound);
    let mut out = Listened { language: language.map(str::to_string), ..Default::default() };
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Stopped);
        }
        let Some(piece) = packer.piece()? else { return Ok(out) };
        let heard = with.hear(&piece.sound, out.language.as_deref(), stop)?;
        let (mut new, unwritten) = words::placed(&heard.words, &piece);
        // Whisper leaves out most hesitations of somebody who speaks haltingly. Alone, it hears them.
        if let Some(rest) = piece.only(&unwritten) {
            let again = with.hear(&rest.sound, heard.language.as_deref().or(out.language.as_deref()), stop)?;
            let (more, _) = words::placed(&again.words, &rest);
            new.extend(more.into_iter().filter(|w| words::hesitation(&w.text) && w.confidence >= SURE));
            new.sort_by_key(|w| w.from);
        }
        for (a, b) in unwritten {
            let (a, b) = (piece.file_ms(a), piece.file_ms(b));
            if b >= a + NOISE && !new.iter().any(|w| w.from < b && w.to > a) {
                out.sounds.push((a, b));
            }
        }
        if out.language.is_none() && !new.is_empty() {
            out.language = heard.language;
        }
        let mut last = out.words.last().map_or(0, |w| w.to);
        for w in new {
            if w.from >= last {
                last = w.to;
                out.words.push(w);
            }
        }
        if out.words.len().max(out.sounds.len()) > words::MOST {
            return Err(Error::Sound(format!("there are more than {} words in it", words::MOST)));
        }
        tell(packer.done(), &out);
    }
}
