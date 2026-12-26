//! The bridge's side of the conversation: one library, one clip, any number of frames at once.

use std::io::BufWriter;
use std::path::Path;
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use splice_raw::bridge::wire::{self, Answer, Ask, MAX_PATH, PROTOCOL};

use crate::library::{self, Done, Library, Miss, SPARE};

type Out = (Answer, Vec<u8>);

/// Writes answers one after the other until nobody is left to give any.
fn write_all(out: std::fs::File, answers: Receiver<Out>) -> ! {
    let mut out = BufWriter::with_capacity(1 << 16, out);
    loop {
        let (answer, body) = match answers.recv_timeout(Duration::from_secs(2)) {
            Ok(a) => a,
            Err(RecvTimeoutError::Timeout) => {
                SPARE.clear();
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => library::leave(0),
        };
        if wire::write(&mut out, &answer, &body).is_err() {
            // Splice has gone.
            library::leave(0);
        }
        SPARE.give(body);
    }
}

/// `silent`: this library is known not to answer [`Library::load`]'s question.
pub fn serve(path: &Path, silent: bool) -> ExitCode {
    let out = match library::take_output() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("splice-braw: no output: {e}");
            return ExitCode::from(2);
        }
    };
    let (answer, answers) = channel::<Out>();
    let writer = std::thread::spawn(move || write_all(out, answers));
    let (done, finished) = channel::<Done>();
    let to = answer.clone();
    // Finished pictures come on the library's own threads, which only hand them over.
    std::thread::spawn(move || {
        for (id, r) in finished {
            let _ = to.send(match r {
                Ok(p) => {
                    let (index, width, height, unapplied) = (p.index, p.width, p.height, p.unapplied);
                    (Answer::Frame { id, index, width, height, unapplied }, p.rgba)
                }
                Err(Miss::Dropped) => (Answer::Dropped { id }, Vec::new()),
                Err(Miss::Failed(why)) => (Answer::Error { id, why }, Vec::new()),
            });
        }
    });
    let library = match Library::load(path, done, silent) {
        Ok(l) => l,
        Err(why) => {
            let _ = answer.send((Answer::Error { id: 0, why }, Vec::new()));
            drop(answer);
            // The writer still says why, then Splice closes the conversation.
            let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
            library::leave(3);
        }
    };
    let _ = answer.send((Answer::Ready { protocol: PROTOCOL, library: library.info.clone() }, Vec::new()));
    listen(&library, &answer);
    drop(writer);
    // Nothing waits for the library to end in order: its threads may be in the middle of a frame.
    library::leave(0)
}

/// Takes questions until the input closes.
fn listen(library: &Library, answer: &Sender<Out>) {
    let mut input = std::io::BufReader::new(std::io::stdin());
    let mut clip = None;
    loop {
        let room = |a: &Ask| if matches!(a, Ask::Open { .. }) { MAX_PATH } else { 0 };
        let (ask, body) = match wire::read::<Ask>(&mut input, room) {
            Ok(Some(a)) => a,
            Ok(None) => return,
            Err(e) => {
                eprintln!("splice-braw: a question it cannot use: {e}");
                return;
            }
        };
        let (id, said) = match ask {
            Ask::Open { id } => {
                let opened = match (&clip, wire::path_from(&body)) {
                    (None, Some(p)) => library.open(&p),
                    _ => Err("Only one clip can be opened, by its path.".into()),
                };
                match opened {
                    Ok(c) => {
                        let _ = answer.send((Answer::Clip { id, clip: c.info.clone() }, Vec::new()));
                        clip = Some(c);
                        continue;
                    }
                    Err(e) => (id, Err(e)),
                }
            }
            Ask::Frame { id, index, scale, look } => (
                id,
                clip.as_mut().ok_or_else(|| "No clip is open.".to_owned()).and_then(|c| c.ask(id, index, scale, &look)),
            ),
        };
        if let Err(why) = said {
            let _ = answer.send((Answer::Error { id, why }, Vec::new()));
        }
    }
}
