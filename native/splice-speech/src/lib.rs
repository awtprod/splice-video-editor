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
    /// The file is not one of the models that may be used ([`models::KNOWN`]).
    NoModel,
    /// It is as long as one of them, and is not that.
    Damaged,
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
                "that file is not one of the speech models Splice accepts: those of {}, unchanged, from ggml-tiny.bin to ggml-large-v3-turbo.bin, also the ones with -q5_0, -q5_1 or -q8_0 in their names",
                models::PLACE
            ),
            Error::Damaged => {
                write!(f, "the speech model's file is damaged or was changed: its checksum is not its publisher's")
            }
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

impl From<splice_models::Error> for Error {
    fn from(e: splice_models::Error) -> Error {
        use splice_models::Error as E;
        match e {
            E::Io(e) => Error::Io(e),
            E::NoModel => Error::NoModel,
            E::Damaged => Error::Damaged,
            E::Model(e) => Error::Model(e),
            E::Stopped => Error::Stopped,
            E::Gone => Error::Model(E::Gone.to_string()),
        }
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
    transcribe_up_to(words::MOST, sound, with, language, stop, tell)
}

fn transcribe_up_to(
    most: usize,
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
        if out.words.len().max(out.sounds.len()) > most {
            return Err(Error::Sound(format!("there are more than {most} words in it")));
        }
        tell(packer.done(), &out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Says the first of these for the whole sound, and the second for what is heard alone.
    struct Says(Vec<HeardWord>, Vec<HeardWord>);

    impl Recogniser for Says {
        fn hear(&mut self, _: &[f32], _: Option<&str>, _: &AtomicBool) -> Result<Heard, Error> {
            Ok(Heard { language: Some("en".into()), words: std::mem::take(&mut self.0) })
                .inspect(|_| self.0 = std::mem::take(&mut self.1))
        }
    }

    fn word(from: f64, to: f64, text: &str, confidence: f32) -> HeardWord {
        HeardWord { from, to, text: text.into(), confidence, glued: false }
    }

    /// Loud at these times, over a little noise.
    fn loud(at: &[(f64, f64)], secs: f64) -> Samples {
        let t = |i: usize| i as f64 / f64::from(RATE);
        let on = |t: f64| at.iter().any(|w| t >= w.0 && t < w.1);
        let s = |i| if on(t(i)) { 0.3 * (t(i) * 440.0 * std::f64::consts::TAU).sin() as f32 } else { 0.0005 };
        Samples::new((0..(secs * f64::from(RATE)) as usize).map(s).collect())
    }

    fn hear(most: usize, at: &[(f64, f64)], secs: f64, mut with: Says) -> Result<Listened, Error> {
        transcribe_up_to(most, &mut loud(at, secs), &mut with, None, &AtomicBool::new(false), &mut |_, _| ())
    }

    fn texts(l: &Listened) -> Vec<&str> {
        l.words.iter().map(|w| w.text.as_str()).collect()
    }

    #[test]
    fn a_second_listen_adds_only_hesitations_it_is_sure_of() {
        let at = [(0.2, 0.6), (1.0, 1.6)];
        let first = || vec![word(0.2, 0.6, "one", 0.9)];
        for (second, sure, want) in [
            ("um,", 0.9, vec!["one", "um,"]),
            ("um,", SURE - 0.05, vec!["one"]),
            // (Alone, it takes a noise for some word or other.)
            ("Thanks.", 0.9, vec!["one"]),
        ] {
            let heard = hear(99, &at, 1.8, Says(first(), vec![word(0.2, 0.8, second, sure)])).unwrap();
            assert_eq!(texts(&heard), want, "{second} {sure}");
            assert_eq!(heard.sounds.is_empty(), want.len() == 2, "{:?}", heard.sounds);
        }
    }

    #[test]
    fn a_word_where_nothing_is_heard_is_invented() {
        // (Beside loud words, for what is quiet by itself is not listened to at all.)
        let at = [(0.2, 0.6), (1.4, 1.8)];
        let said = vec![word(0.2, 0.6, "one", 0.9), word(0.85, 1.15, "Thanks.", 0.9), word(1.4, 1.8, "two", 0.9)];
        let heard = hear(99, &at, 2.0, Says(said, Vec::new())).unwrap();
        assert_eq!(texts(&heard), ["one", "two"]);
    }

    #[test]
    fn more_words_than_a_file_can_have_are_an_error() {
        let at = [(0.2, 0.6), (1.0, 1.4)];
        let said = || Says(vec![word(0.2, 0.6, "one", 0.9), word(1.0, 1.4, "two", 0.9)], Vec::new());
        assert_eq!(hear(2, &at, 1.6, said()).unwrap().words.len(), 2);
        assert!(hear(1, &at, 1.6, said()).unwrap_err().to_string().contains("more than 1 words"));
    }
}
