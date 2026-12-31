//! # splice-audio
//!
//! Splice's sound (phase 4 of `docs/native/architecture.md`): the mix of a `splice-model`
//! sequence, sample-exact at any position, rendered offline for export or played in real time
//! through an audio device.
//!
//! - [`plan`]: a sequence as mix events, one per audible clip: placement to the sample, gain
//!   (clip volume and keyframes, track fader and automation, fades, crossfades and dips), pan,
//!   channel mapping, speed, clip effects; track and master settings; mute and solo.
//! - [`mixer`]: pulls the mix for any range of output samples, at any rate and in any
//!   [`layout::Layout`], block by block, from [`source::SourceProvider`]s.
//! - [`dsp`]: EQ (RBJ cookbook biquads), compressor and gate (feed-forward, after Giannoulis,
//!   Massberg and Reiss 2012), de-noise, and the reference's time-stretch (WSOLA) and
//!   varispeed. Each module states where its maths comes from.
//! - [`loudness`]: BS.1770 / EBU R128 measurement, normalization and the true-peak limiter.
//! - [`level`]: the volume and boost that bring clips to a loudness or a peak.
//! - [`duck`]: volume automation that turns a track down while there is speech on another.
//! - [`render`]: offline render of a program, stems and track isolations to WAV, and the pull
//!   API an encoder reads ([`render::PcmSource`]).
//! - `deliver`: the finished program as the sound of an export (`media` feature).
//! - [`record`]: an input device to a 48 kHz, 24-bit WAV, with the time each sample was taken.
//! - [`realtime`]: playback through a device ([`realtime::Engine`]): a lock-free device
//!   callback that never allocates, a clock for the picture to follow, scrub, shuttle rates and
//!   meters.
//!
//! The mixer itself needs no FFmpeg: sources come from a [`source::SourceProvider`]. With the
//! `media` feature (default) [`source::MediaProvider`] decodes files through `splice-media`.

// DSP loops index several parallel channel buffers by the same sample index.
#![allow(clippy::needless_range_loop)]

pub mod clock;
#[cfg(feature = "media")]
pub mod deliver;
pub mod dsp;
pub mod duck;
pub mod follow;
pub mod layout;
pub mod level;
pub mod loudness;
pub mod mixer;
#[cfg(feature = "media")]
pub mod parts;
pub mod plan;
pub mod realtime;
pub mod record;
pub mod render;
pub mod source;
pub mod wav;

pub use layout::Layout;
pub use mixer::{Mixer, MixerOptions};
pub use plan::Plan;

/// Errors from planning, rendering and output.
#[derive(Debug)]
pub enum Error {
    /// A setting or project value the mixer refuses, with the reference's message.
    Invalid(String),
    /// A source could not be opened or read.
    Source(String),
    /// Writing or reading a file.
    Io(std::io::Error),
    /// The audio device.
    Device(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Invalid(m) | Error::Source(m) | Error::Device(m) => f.write_str(m),
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Io(e)
    }
}

/// The rate the reference renders at, and the default.
pub const DEFAULT_RATE: u32 = 48000;

/// Python's `round` on an exact rational `num / den` (`den > 0`): to nearest, ties to even.
pub fn round_half_even(num: i128, den: i128) -> i128 {
    let q = num.div_euclid(den);
    let r = num.rem_euclid(den);
    match (2 * r).cmp(&den) {
        std::cmp::Ordering::Less => q,
        std::cmp::Ordering::Greater => q + 1,
        std::cmp::Ordering::Equal => {
            if q % 2 == 0 {
                q
            } else {
                q + 1
            }
        }
    }
}

/// A timeline time as the sample at `rate` it starts on (ties to even, as the reference's
/// `round((start) * 48000)` on its seconds).
pub fn time_to_sample(t: splice_model::Time, rate: u32) -> i64 {
    round_half_even(t.ticks() as i128 * rate as i128, splice_model::time::TICKS_PER_SECOND as i128) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_ties_to_even() {
        assert_eq!(round_half_even(5, 2), 2);
        assert_eq!(round_half_even(7, 2), 4);
        assert_eq!(round_half_even(-5, 2), -2);
        assert_eq!(round_half_even(-7, 2), -4);
        assert_eq!(round_half_even(11, 4), 3);
    }
}
