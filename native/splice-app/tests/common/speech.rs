//! Speech without a model: every word is a tone of its own pitch, and a stand-in for the recogniser
//! hears which.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use splice_app::app::SpliceApp;
use splice_speech::{Error, Heard, HeardWord, Recogniser};

/// The words and their pitches, Hz. ("?" is a noise that is no word.)
pub const WORDS: [(&str, u32); 12] = [
    ("Water", 400),
    ("the", 700),
    ("plants", 1000),
    ("every", 1300),
    ("morning.", 1600),
    ("Um,", 1900),
    ("Zara", 2200),
    ("likes", 2500),
    ("good", 2800),
    ("soil.", 3100),
    ("you_know,", 3400),
    ("?", 5200),
];

/// Where the words of `text` are: 0.3 s each and 0.1 s apart from 0.5 s on; a number is a pause, `you_know,` two words.
pub fn times(text: &str) -> Vec<(f64, u32)> {
    let (mut at, mut out) = (0.5, Vec::new());
    for w in text.split(' ') {
        if let Ok(pause) = w.parse::<f64>() {
            at += pause;
            continue;
        }
        let f = WORDS.iter().find(|x| x.0 == w).unwrap_or_else(|| panic!("{w}")).1;
        out.push((at, f));
        at += 0.4;
    }
    out
}

/// A film (or a sound, by its name) that says `text`.
pub fn says(file: &Path, text: &str) {
    let words = times(text);
    let long = words.last().map_or(1.0, |w| w.0 + 1.3);
    let parts: Vec<String> =
        words.iter().map(|(at, f)| format!("0.3*sin(2*PI*{f}*t)*between(t\\,{at:.3}\\,{:.3})", at + 0.299)).collect();
    let sound = format!("aevalsrc='{}':s=48000:d={long}", parts.join("+"));
    let picture = format!("testsrc2=s=320x180:r=25:d={long}");
    let out = file.to_str().unwrap();
    if file.extension().is_some_and(|e| e == "wav") {
        splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", &sound, "-c:a", "pcm_s16le", out]);
    } else {
        #[rustfmt::skip]
        splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", &sound, "-c:v", "libx264",
            "-pix_fmt", "yuv420p", "-c:a", "pcm_s16le", "-shortest", out]);
    }
}

/// Hears the tones.
pub struct Tones(pub Arc<AtomicUsize>);

impl Recogniser for Tones {
    fn hear(&mut self, sound: &[f32], _: Option<&str>, stop: &AtomicBool) -> Result<Heard, Error> {
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Stopped);
        }
        self.0.fetch_add(1, Ordering::Relaxed);
        let mut words = Vec::new();
        let mut on: Option<usize> = None;
        for (i, s) in sound.chunks(160).chain([&[0f32; 160][..]]).enumerate() {
            let loud = s.iter().fold(0f32, |m, s| m.max(s.abs())) > 0.05;
            match (on, loud) {
                (None, true) => on = Some(i),
                (Some(from), false) => {
                    on = None;
                    let tone =
                        &sound[(from + 2) * 160..(i.saturating_sub(2) * 160).clamp((from + 2) * 160, sound.len())];
                    let crosses = tone.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count();
                    let pitch = crosses as f64 * 8000.0 / tone.len().max(1) as f64;
                    let near = |w: &&(&str, u32)| (f64::from(w.1) - pitch).abs() as u64;
                    let word = WORDS.iter().min_by_key(near).unwrap().0;
                    if word == "?" {
                        continue;
                    }
                    let (from, to) = (from as f64 / 100.0, i as f64 / 100.0);
                    // (Whisper gives each word its own time.)
                    let n = word.split('_').count() as f64;
                    for (k, w) in word.split('_').enumerate() {
                        let part = |k: f64| from + (to - from) * k / n;
                        let (from, to) = (part(k as f64), part(k as f64 + 1.0));
                        words.push(HeardWord { from, to, text: w.into(), confidence: 0.9, glued: false });
                    }
                }
                _ => {}
            }
        }
        Ok(Heard { language: Some("en".into()), words })
    }
}

/// The application hears tones instead of speech; how often it did.
pub fn hears_tones(app: &mut SpliceApp) -> Arc<AtomicUsize> {
    let n = Arc::new(AtomicUsize::new(0));
    let count = n.clone();
    app.speech.hears =
        Some(Arc::new(move |_: &Path, _: &AtomicBool| Ok(Box::new(Tones(count.clone())) as Box<dyn Recogniser>)));
    n
}

/// A film that says `text`, in `dir`.
pub fn film(dir: &Path, name: &str, text: &str) -> PathBuf {
    let f = dir.join(name);
    says(&f, text);
    f
}
