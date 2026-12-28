//! Whisper (whisper.cpp, on the processor alone) as a [`Recogniser`].

use std::ffi::c_void;
use std::path::Path;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use whisper_rs::{
    DtwMode, DtwModelPreset, DtwParameters, FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters,
    WhisperState,
};

use crate::{Error, Heard, HeardWord, RATE, Recogniser};

/// The most threads it takes. (Its threads wait for one another without sleeping: more of them than
/// the computer has free cores make it slower.)
const THREADS: usize = 8;

/// Its recogniser, with the model in memory.
pub struct Whisper {
    context: WhisperContext,
    state: WhisperState,
    threads: i32,
    timed: bool,
}

/// Whether this processor has what whisper.cpp was built for; if not, it would end the program.
pub fn runs_here() -> Result<(), Error> {
    #[cfg(target_arch = "x86_64")]
    {
        macro_rules! all { ($($f:tt),*) => { $(std::arch::is_x86_feature_detected!($f))&&* }; }
        if !all!("sse4.2", "avx", "avx2", "fma", "f16c", "bmi2") {
            return Err(Error::Processor);
        }
    }
    Ok(())
}

/// What a model's file says of itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// It knows other languages than English.
    pub many: bool,
    hears: u32,
    writes: u32,
}

impl Header {
    /// Reads the beginning of a model's file: whether it is one, before whisper.cpp takes it up.
    pub fn read(model: &Path) -> Result<Header, Error> {
        use std::io::Read as _;
        let mut b = [0u8; 48];
        std::fs::File::open(model)?.read_exact(&mut b).map_err(|_| Error::NoModel)?;
        let n = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().expect("four bytes"));
        // "ggml", the words, then of hearing: context, width, heads, layers; and of writing.
        let (words, hears, writes) = (n(1), n(5), n(9));
        let fair = (51_000..52_000).contains(&words) && n(2) == 1500 && n(6) == 448;
        if n(0) != 0x6767_6d6c || !fair || !(1..=64).contains(&hears) || !(1..=64).contains(&writes) {
            return Err(Error::NoModel);
        }
        Ok(Header { many: words >= 51_865, hears, writes })
    }

    /// The heads of the model that follow the sound word by word.
    fn times(self) -> Option<DtwModelPreset> {
        Some(match (self.hears, self.writes, self.many) {
            (4, 4, true) => DtwModelPreset::Tiny,
            (4, 4, false) => DtwModelPreset::TinyEn,
            (6, 6, true) => DtwModelPreset::Base,
            (6, 6, false) => DtwModelPreset::BaseEn,
            (12, 12, true) => DtwModelPreset::Small,
            (12, 12, false) => DtwModelPreset::SmallEn,
            (24, 24, true) => DtwModelPreset::Medium,
            (24, 24, false) => DtwModelPreset::MediumEn,
            (32, 4, true) => DtwModelPreset::LargeV3Turbo,
            _ => return None,
        })
    }
}

impl Whisper {
    /// Reads a model's file. `threads`: how many it may use (`None`: half of the computer's).
    pub fn open(model: &Path, threads: Option<usize>) -> Result<Whisper, Error> {
        runs_here()?;
        let header = Header::read(model)?;
        static QUIET: Once = Once::new();
        QUIET.call_once(whisper_rs::install_logging_hooks);
        let bad = |e: whisper_rs::WhisperError| Error::Model(e.to_string());
        let times = header.times();
        let timed = times.is_some();
        let mut p = WhisperContextParameters::default();
        // (The two do not go together.)
        p.use_gpu(false).flash_attn(!timed);
        if let Some(model_preset) = times {
            p.dtw_parameters(DtwParameters { mode: DtwMode::ModelPreset { model_preset }, ..Default::default() });
        }
        let context = WhisperContext::new_with_params(model, p).map_err(bad)?;
        let state = context.create_state().map_err(bad)?;
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        let threads = threads.unwrap_or(cores / 2).clamp(1, THREADS) as i32;
        Ok(Whisper { context, state, threads, timed })
    }
}

/// Asked by whisper.cpp between its steps.
unsafe extern "C" fn stopped(flag: *mut c_void) -> bool {
    // SAFETY: `flag` is the `AtomicBool` that `hear` borrows for as long as the call lasts.
    unsafe { &*flag.cast::<AtomicBool>() }.load(Ordering::Relaxed)
}

/// What is said to Whisper to have been said before: with hesitations in it, it writes those it
/// hears, which it leaves out otherwise.
fn before(language: Option<&str>) -> &'static str {
    match language {
        Some("en") | None => {
            "Um, so, uh, I was, um, thinking, you know, like, uh, hmm. Er, well, um, yeah, uh, I mean, ah, right."
        }
        Some("de") => "Ähm, also, äh, ich habe, ähm, gedacht, äh, hm. Ja, ähm, genau, äh.",
        Some("fr") => "Euh, donc, euh, je, euh, pensais, hum. Ben, euh, oui, euh, voilà.",
        Some("es") => "Eh, pues, eh, yo, em, pensaba, mmm. Este, eh, sí, em, bueno.",
        Some("it") => "Ehm, allora, eh, io, ehm, pensavo, mmm. Beh, ehm, sì, eh, ecco.",
        Some("pt") => "Ãh, então, é, eu, hum, pensava, ãh. Bem, é, sim, hum.",
        Some("nl") => "Eh, dus, uh, ik, ehm, dacht, uh, hm. Ja, ehm, nou, uh.",
        Some(_) => "",
    }
}

impl Recogniser for Whisper {
    fn hear(&mut self, sound: &[f32], language: Option<&str>, stop: &AtomicBool) -> Result<Heard, Error> {
        let many = self.context.is_multilingual();
        let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        let language = if many { language } else { Some("en") };
        p.set_n_threads(self.threads);
        p.set_language(Some(language.unwrap_or("auto")));
        p.set_token_timestamps(true);
        // (A mistake in one piece is not carried into the next.)
        p.set_no_context(true);
        p.set_print_progress(false);
        p.set_print_realtime(false);
        p.set_print_timestamps(false);
        let prompt = before(language);
        if !prompt.is_empty() {
            p.set_initial_prompt(prompt);
        }
        // SAFETY: `stop` lives until `full` returns, which is when `p` and the callback are gone.
        // (The crate's own safe form reads a boxed closure as another type.)
        unsafe {
            p.set_abort_callback(Some(stopped));
            p.set_abort_callback_user_data(std::ptr::from_ref(stop).cast_mut().cast());
        }
        // (It hears nothing in less than a second.)
        let mut long;
        let sound = if sound.len() < RATE as usize * 11 / 10 {
            long = sound.to_vec();
            long.resize(RATE as usize * 11 / 10, 0.0);
            &long[..]
        } else {
            sound
        };
        let done = self.state.full(p, sound);
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Stopped);
        }
        done.map_err(|e| Error::Model(e.to_string()))?;
        let mut words = Words::default();
        let last = self.context.token_eot();
        // Following the sound, a piece of a word is timed by where it ends: the next begins there. (What
        // is quiet between two words is taken up by the full stop or by the next word:
        // `words::placed` finds it.)
        let mut ended: Option<f64> = None;
        for s in self.state.as_iter() {
            let mut first = true;
            for i in 0..s.n_tokens() {
                let Some(t) = s.get_token(i).filter(|t| t.token_id() < last) else { continue };
                let d = t.token_data();
                let (from, to) = if self.timed && d.t_dtw >= 0 {
                    let to = d.t_dtw as f64 / 100.0;
                    let from = if first {
                        ended.unwrap_or(0.0).max(s.start_timestamp() as f64 / 100.0)
                    } else {
                        ended.unwrap_or(0.0)
                    };
                    (from.min(to), to)
                } else {
                    (d.t0 as f64 / 100.0, d.t1 as f64 / 100.0)
                };
                (ended, first) = (Some(to), false);
                words.add(t.to_bytes().unwrap_or_default(), from, to, d.p);
            }
        }
        let language = whisper_rs::get_lang_str(self.state.full_lang_id_from_state()).map(str::to_string);
        Ok(Heard { language, words: words.end() })
    }
}

/// Puts the pieces of words together that Whisper writes.
#[derive(Default)]
struct Words {
    out: Vec<HeardWord>,
    /// A character's first bytes, whose others come with the next piece.
    bytes: Vec<u8>,
    began: Option<f64>,
}

impl Words {
    fn add(&mut self, piece: &[u8], from: f64, to: f64, p: f32) {
        let from = *self.began.get_or_insert(from);
        self.bytes.extend_from_slice(piece);
        let text = match std::str::from_utf8(&self.bytes) {
            Ok(t) => t.to_string(),
            Err(e) if e.error_len().is_none() => return,
            Err(_) => String::from_utf8_lossy(&self.bytes).into_owned(),
        };
        self.bytes.clear();
        self.began = None;
        let spaced = text.starts_with(char::is_whitespace);
        let new = text.trim();
        if new.is_empty() {
            return;
        }
        let sounds = new.chars().any(char::is_alphanumeric);
        let alone = new.chars().next().is_some_and(crate::words::without_spaces);
        match self.out.last_mut() {
            // (A sign is written to the word before it, and has no sound of its own.)
            Some(w) if !sounds && !spaced => w.text.push_str(new),
            Some(w) if !spaced && !alone => {
                w.text.push_str(new);
                w.to = w.to.max(to);
                // (The least sure piece says how sure the word is.)
                w.confidence = w.confidence.min(p);
            }
            _ => self.out.push(HeardWord { from, to, text: new.into(), confidence: p, glued: !spaced }),
        }
    }

    fn end(mut self) -> Vec<HeardWord> {
        if let Some(w) = self.out.first_mut() {
            w.glued = false;
        }
        self.out
    }
}

#[cfg(test)]
mod tests {
    /// What `.cargo/config.toml` asks for: built for the machine it is built on, it would end the
    /// program on others; without AVX2 it would be many times slower.
    #[test]
    fn it_is_built_for_every_processor_with_avx2() {
        let has = whisper_rs::print_system_info();
        #[cfg(target_arch = "x86_64")]
        assert!(has.contains("AVX2 = 1") && !has.contains("AVX512 = 1"), "{has}");
        #[cfg(not(target_arch = "x86_64"))]
        let _ = has;
    }
}
