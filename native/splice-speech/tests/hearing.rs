//! Hearing a sound from end to end: with a stand-in for the recogniser, and, where there is a model
//! file and a spoken clip (`SPLICE_SPEECH_MODEL`, `SPLICE_SPEECH_CLIP`: a raw sound, 32-bit float,
//! 16 kHz, one channel), with Whisper.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use splice_speech::{Error, Heard, HeardWord, RATE, Recogniser, Samples, transcribe};

/// Each word is a tone of its own pitch: this hears which, and says roughly when.
struct Tones {
    /// Pitches in Hz and what they say; what is said for a pitch not in it is left out.
    words: Vec<(f32, &'static str)>,
    /// How far its times are off, seconds.
    off: f64,
    asked: AtomicUsize,
}

/// The pitch of a step of 10 ms, from how often it crosses zero; `None` if it is quiet.
fn pitch(step: &[f32]) -> Option<f32> {
    let loud = step.iter().fold(0f32, |m, s| m.max(s.abs()));
    let crosses = step.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count();
    (loud > 0.02).then_some(crosses as f32 * 50.0)
}

impl Recogniser for Tones {
    fn hear(&mut self, sound: &[f32], _: Option<&str>, stop: &AtomicBool) -> Result<Heard, Error> {
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Stopped);
        }
        assert!(sound.len() <= RATE as usize * 30);
        let again = self.asked.fetch_add(1, Ordering::Relaxed) % 2 == 1;
        let mut out: Vec<HeardWord> = Vec::new();
        let mut on: Option<(f32, usize)> = None;
        for (i, s) in sound.chunks(RATE as usize / 100).chain([&[0f32; 160][..]]).enumerate() {
            let p = pitch(s);
            if on.is_some() && p.is_none() {
                let (p, from) = on.take().unwrap();
                let near = self.words.iter().min_by(|a, b| (a.0 - p).abs().total_cmp(&(b.0 - p).abs())).unwrap();
                // (Hesitations only when it hears nothing else, as Whisper does.)
                if near.1 != "?" && (near.1 != "um," || again) {
                    let (from, to) = (from as f64 / 100.0 + self.off, i as f64 / 100.0 + self.off);
                    out.push(HeardWord { from, to, text: near.1.into(), confidence: 0.9, glued: false });
                }
            } else if on.is_none() {
                on = p.map(|p| (p, i));
            }
        }
        Ok(Heard { language: Some("en".into()), words: out })
    }
}

const WORDS: [(f32, &str); 4] = [(300.0, "one"), (600.0, "two."), (1200.0, "um,"), (2400.0, "?")];

/// (from, to, pitch) as sound, over a little noise.
fn sound(tones: &[(f64, f64, f32)], secs: f64) -> Vec<f32> {
    (0..(secs * f64::from(RATE)) as usize)
        .map(|i| {
            let t = i as f64 / f64::from(RATE);
            let on = tones.iter().find(|w| t >= w.0 && t < w.1);
            on.map_or(0.0005, |w| 0.3 * (t * f64::from(w.2) * std::f64::consts::TAU).sin() as f32)
        })
        .collect()
}

#[test]
fn words_are_where_they_were_said_though_the_recogniser_is_off() {
    for off in [-0.08, 0.0, 0.08] {
        // Two words, a long silence, and a word far behind it.
        let s = sound(&[(2.0, 2.4, 300.0), (2.7, 3.2, 600.0), (90.0, 90.5, 300.0)], 95.0);
        let mut with = Tones { words: WORDS.to_vec(), off, asked: AtomicUsize::new(0) };
        let got = transcribe(&mut Samples::new(s), &mut with, None, &AtomicBool::new(false), &mut |_, _| ()).unwrap();
        let said: Vec<_> = got.words.iter().map(|w| (w.text.as_str(), w.from, w.to)).collect();
        assert_eq!(said, [("one", 2000, 2400), ("two.", 2700, 3200), ("one", 90_000, 90_500)], "off by {off}");
        assert_eq!(got.language.as_deref(), Some("en"));
    }
}

#[test]
fn what_no_word_was_written_for_is_heard_again_and_other_sounds_are_noted() {
    let s = sound(&[(1.0, 1.4, 300.0), (1.7, 2.1, 1200.0), (2.5, 2.9, 600.0), (3.4, 5.0, 2400.0)], 8.0);
    let mut with = Tones { words: WORDS.to_vec(), off: 0.0, asked: AtomicUsize::new(0) };
    let got = transcribe(&mut Samples::new(s), &mut with, None, &AtomicBool::new(false), &mut |_, _| ()).unwrap();
    let said: Vec<_> = got.words.iter().map(|w| (w.text.as_str(), w.from, w.to)).collect();
    assert_eq!(said, [("one", 1000, 1400), ("um,", 1700, 2100), ("two.", 2500, 2900)]);
    assert_eq!(got.sounds, [(3400, 5000)], "laughter, say");
}

#[test]
fn silence_has_no_words_and_a_stop_is_heard() {
    let mut with = Tones { words: WORDS.to_vec(), off: 0.0, asked: AtomicUsize::new(0) };
    let quiet = vec![0f32; RATE as usize * 200];
    let got = transcribe(&mut Samples::new(quiet), &mut with, None, &AtomicBool::new(false), &mut |_, _| ()).unwrap();
    assert_eq!((got.words.len(), with.asked.load(Ordering::Relaxed)), (0, 0), "the recogniser is not even asked");
    let stop = AtomicBool::new(false);
    let s = sound(&(0..100).map(|i| (f64::from(i) * 2.0, f64::from(i) * 2.0 + 0.5, 300.0)).collect::<Vec<_>>(), 200.0);
    let mut heard = 0;
    let mut tell = |_: f64, l: &splice_speech::Listened| {
        heard = l.words.len();
        stop.store(true, Ordering::Relaxed);
    };
    let e = transcribe(&mut Samples::new(s), &mut with, None, &stop, &mut tell).unwrap_err();
    assert!(matches!(e, Error::Stopped) && heard > 0 && heard < 100, "{heard}");
}

#[cfg(feature = "whisper")]
mod whisper {
    use super::*;
    use splice_speech::whisper::{Header, Whisper};

    #[test]
    fn a_file_that_is_no_model_is_refused_before_it_is_read() {
        let d = std::env::temp_dir().join(format!("splice-no-model-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a.bin");
        for bytes in [&b"no"[..], &[0; 100], b"lmgg\x01\0\0\0\x01\0\0\0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"] {
            std::fs::write(&p, bytes).unwrap();
            assert!(matches!(Header::read(&p), Err(Error::NoModel)));
            assert!(Whisper::open(&p, None).is_err());
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// With a real model: the words of a real clip, nothing of silence and noise, and a stop within
    /// a moment.
    #[test]
    fn a_real_model_hears_a_real_clip() {
        let (Ok(model), Ok(clip)) = (std::env::var("SPLICE_SPEECH_MODEL"), std::env::var("SPLICE_SPEECH_CLIP")) else {
            eprintln!("skipped: SPLICE_SPEECH_MODEL and SPLICE_SPEECH_CLIP name no files");
            return;
        };
        let bytes = std::fs::read(clip).unwrap();
        let clip: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
        let mut with = Whisper::open(model.as_ref(), Some(4)).unwrap();
        let go = AtomicBool::new(false);
        let got = transcribe(&mut Samples::new(clip.clone()), &mut with, Some("en"), &go, &mut |_, _| ()).unwrap();
        println!("{}", splice_speech::find::text(&got.words));
        assert!(!got.words.is_empty() && got.words.windows(2).all(|w| w[0].to <= w[1].from));
        // Noise as loud as a bad room has no words.
        let mut x = 1u32;
        let mut noise = || {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 8) as f32 / (1 << 24) as f32 - 0.5
        };
        let room: Vec<f32> = (0..RATE as usize * 40).map(|_| noise() * 0.01).collect();
        let got = transcribe(&mut Samples::new(room), &mut with, Some("en"), &go, &mut |_, _| ()).unwrap();
        assert_eq!(got.words, []);
        // Stopped while it is at work.
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let (later, began) = (stop.clone(), std::time::Instant::now());
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            later.store(true, Ordering::Relaxed);
        });
        let e = transcribe(&mut Samples::new(clip), &mut with, Some("en"), &stop, &mut |_, _| ()).unwrap_err();
        println!("stopped {:.2} s after it was told to", began.elapsed().as_secs_f64() - 0.3);
        assert!(matches!(e, Error::Stopped));
        t.join().unwrap();
    }
}
