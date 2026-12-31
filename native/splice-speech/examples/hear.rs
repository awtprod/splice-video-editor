//! hear MODEL SOUND.f32 [LANGUAGE]: the words of a raw sound (32-bit float, 16 kHz, one channel), one
//! JSON line each, and how long it took. For measuring recognisers against known words.

use std::io::Read as _;
use std::sync::atomic::AtomicBool;

struct File(std::io::BufReader<std::fs::File>);

impl splice_speech::Sound for File {
    fn read(&mut self, out: &mut [f32]) -> Result<usize, splice_speech::Error> {
        for (i, s) in out.iter_mut().enumerate() {
            let mut b = [0u8; 4];
            if self.0.read_exact(&mut b).is_err() {
                return Ok(i);
            }
            *s = f32::from_le_bytes(b);
        }
        Ok(out.len())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let threads = std::env::var("THREADS").ok().and_then(|t| t.parse().ok());
    let began = std::time::Instant::now();
    let model = splice_speech::models::check(args[0].as_ref(), &AtomicBool::new(false), &mut |_| ())?;
    let mut with = splice_speech::whisper::Whisper::open(&model, threads, splice_speech::whisper::runs_here()?)?;
    eprintln!("model read in {:.1} s", began.elapsed().as_secs_f64());
    let mut sound = File(std::io::BufReader::new(std::fs::File::open(&args[1])?));
    let began = std::time::Instant::now();
    let language = args.get(2).map(String::as_str);
    let mut tell = |_: f64, _: &splice_speech::Listened| ();
    let got = splice_speech::transcribe(&mut sound, &mut with, language, &AtomicBool::new(false), &mut tell)?;
    eprintln!("{} words, {:?}, in {:.1} s", got.words.len(), got.language, began.elapsed().as_secs_f64());
    for w in got.words {
        println!("{}", serde_json::json!({ "from": w.from, "to": w.to, "text": w.text, "confidence": w.confidence }));
    }
    Ok(())
}
