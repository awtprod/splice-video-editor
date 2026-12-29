//! Fetching a model's file. How the network is asked is the caller's: this says what is asked for, and
//! takes what comes.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::Error;
use crate::files::{ModelFile, STOPPED};

/// What came of a request.
pub struct Answer {
    pub status: u16,
    /// Its `content-range`, if it has one.
    pub range: String,
    pub body: Box<dyn Read>,
}

/// Brings `file` into `folder`, unless the right one is there. `ask` asks `host` for it, from a byte
/// on (0: for all of it). `tell` is given how many bytes are there.
pub fn fetch(
    file: &ModelFile,
    folder: &Path,
    host: &str,
    ask: &mut dyn FnMut(u64) -> Result<Answer, String>,
    stop: &AtomicBool,
    tell: &mut dyn FnMut(u64),
) -> Result<(), String> {
    // (Of two windows only one, or they would write into one file.)
    let alone = file.alone(folder)?;
    match alone.is_right(stop) {
        Ok(true) => return Ok(()),
        // (Nothing is asked for any more.)
        Err(Error::Stopped) => return Err(STOPPED.into()),
        _ => {}
    }
    if stop.load(Ordering::Relaxed) {
        return Err(STOPPED.into());
    }
    let begun = alone.begun();
    let mut answer = ask(begun)?;
    let from = match answer.status {
        200 => 0,
        // (It goes on where it was asked to, or what comes would not fit.)
        206 if answer.range.starts_with(&format!("bytes {begun}-")) => begun,
        206 => return Err(format!("{host} did not go on where it was asked to. Fetch the model again.")),
        s => return Err(format!("{host} did not give the model ({s}). Try again later.")),
    };
    alone.receive(from, &mut answer.body, stop, tell).map(drop)
}
