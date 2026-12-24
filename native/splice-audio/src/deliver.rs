//! The program mix as an encoder's sound: one implementation for every export (the
//! application's and `splice export`).
//!
//! [`program`] mixes a sequence's exported frames, measures and finishes them as asked
//! ([`crate::loudness::finish`]) and returns [`MixAudio`], which implements `splice-media`'s
//! `AudioSource`: sample 0 is the first exported frame, positions are export-relative, short
//! reads are looped, the end is padded with silence, planar becomes interleaved, and a mixing
//! error (an offline file, a source that cannot be decoded) fails the export.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use splice_media::encode::AudioSource;
use splice_model::Project;

use crate::loudness::{Normalization, Program, Run};
use crate::mixer::{Master, Mixer};
use crate::render::{Delivery, MixSource, PcmSource};
use crate::source::SourceProvider;
use crate::{Error, Plan};

/// The rate exports carry sound at.
pub const RATE: u32 = crate::DEFAULT_RATE;

/// How the program is delivered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Finishing {
    pub delivery: Delivery,
    /// Normalize to this integrated loudness (LUFS), gain only.
    pub loudness: Option<f64>,
    /// Hold true peaks under this (dBTP).
    pub ceiling: Option<f64>,
}

impl Default for Finishing {
    /// Stereo under -1 dBTP (the reference's default).
    fn default() -> Finishing {
        Finishing { delivery: Delivery::Stereo, loudness: None, ceiling: Some(-1.0) }
    }
}

/// A program ready for an encoder.
pub struct Delivered {
    pub source: Box<dyn AudioSource>,
    /// The loudness finish's report, when the program was measured.
    pub report: Option<serde_json::Value>,
    /// What the encoder was given, for [`Handed::warnings`] once the export is done.
    pub handed: Handed,
}

/// What an export handed to its encoder.
#[derive(Clone)]
pub struct Handed {
    /// The highest sample (its bits as `f32`; 1.0 is full scale).
    peak: Arc<AtomicU32>,
    /// A true-peak ceiling held it.
    limited: bool,
}

impl Handed {
    /// What to tell the user about the sound of a finished export: that it is silent, or that it
    /// clips and by how much.
    pub fn warnings(&self) -> Vec<String> {
        let peak = f32::from_bits(self.peak.load(Ordering::Relaxed));
        if peak == 0.0 {
            return vec![SILENT.into()];
        }
        if self.limited || peak <= 1.0 {
            return Vec::new();
        }
        let over = (20.0 * f64::from(peak).log10()).max(0.1);
        vec![format!(
            "The sound clips in the file: it goes up to {over:.1} dB over full scale. Lower it, or export with the \
             true-peak ceiling."
        )]
    }
}

/// What to tell the user about an export whose sound track came out silent.
const SILENT: &str = "The file's sound track is silent: nothing in the exported range makes a sound (no sound clips, or every track or clip is muted, off or turned down).";

/// The mix of `seq` for exported frames `[first, stop)`, measured and finished as asked. Setting
/// `cancel` stops the measuring with an error; `measuring` is called when it starts.
pub fn program(
    seq: &Project,
    (first, stop): (i64, i64),
    finishing: Finishing,
    provider: Arc<dyn SourceProvider>,
    cancel: &AtomicBool,
    measuring: impl FnOnce(),
) -> Result<Delivered, Error> {
    let plan = Arc::new(Plan::new(seq, &Default::default())?);
    let opts = finishing.delivery.mixer(RATE, Master::Full, RATE as usize);
    let fps = seq.frame_rate;
    let sample =
        |f: i64| crate::round_half_even(f as i128 * RATE as i128 * fps.den() as i128, fps.num() as i128) as i64;
    let (a, b) = (sample(first), sample(stop));
    let mut mix = MixSource::new(Mixer::new(plan.clone(), provider.clone(), opts.clone()), a, b);
    let (mut gain_db, mut runs, mut report) = (0.0, Vec::new(), None);
    if finishing.loudness.is_some() || finishing.ceiling.is_some() {
        measuring();
        let normalization = finishing.loudness.map(|target| Normalization { target, limit: false });
        let mut stoppable = Stoppable { mix: &mut mix, stop: cancel };
        let finish = crate::loudness::finish(&mut stoppable, finishing.ceiling, normalization)?;
        report = serde_json::to_value(&finish.report).ok();
        (gain_db, runs) = (finish.gain_db, finish.runs);
        mix = MixSource::new(Mixer::new(plan, provider, opts), a, b);
    }
    let source = MixAudio::new(mix, gain_db, runs);
    let handed = Handed { peak: source.peak.clone(), limited: finishing.ceiling.is_some() };
    Ok(Delivered { source: Box::new(source), report, handed })
}

/// The program mix delivered to the encoder (see the module documentation).
pub struct MixAudio {
    mix: MixSource,
    channels: usize,
    runs: Vec<Run>,
    gain: f64,
    planar: Vec<Vec<f32>>,
    peak: Arc<AtomicU32>,
}

impl MixAudio {
    /// Delivers `mix` with a finish's gain (dB) and limiter envelope.
    pub fn new(mix: MixSource, gain_db: f64, runs: Vec<Run>) -> MixAudio {
        let channels = mix.layout().channels();
        let gain = if gain_db != 0.0 { 10f64.powf(gain_db / 20.0) } else { 1.0 };
        MixAudio { mix, channels, runs, gain, planar: vec![Vec::new(); channels], peak: Default::default() }
    }
}

impl AudioSource for MixAudio {
    fn rate(&self) -> u32 {
        PcmSource::rate(&self.mix)
    }

    fn channels(&self) -> u16 {
        self.channels as u16
    }

    fn read(&mut self, start: i64, out: &mut [f32]) -> splice_media::Result<()> {
        let ch = self.channels.max(1);
        let frames = out.len() / ch;
        let err = |e: Error| splice_media::Error::Unsupported(format!("sound: {e}"));
        let start = start.max(0) as u64;
        if self.mix.position() != start {
            self.mix.seek(start).map_err(err)?;
        }
        let unity = self.runs.is_empty() && self.gain == 1.0;
        let mut filled = 0;
        let mut peak = f32::from_bits(self.peak.load(Ordering::Relaxed));
        while filled < frames {
            for c in self.planar.iter_mut() {
                c.resize(frames - filled, 0.0);
            }
            let n = PcmSource::read(&mut self.mix, &mut self.planar).map_err(err)?;
            if n == 0 {
                break;
            }
            for i in 0..n {
                let g = if unity {
                    1.0
                } else {
                    crate::loudness::finished_gain(&self.runs, self.gain, start + (filled + i) as u64)
                };
                for c in 0..ch {
                    let x = self.planar[c][i] * g;
                    peak = peak.max(x.abs());
                    out[(filled + i) * ch + c] = x;
                }
            }
            filled += n;
        }
        self.peak.store(peak.to_bits(), Ordering::Relaxed);
        // Past the end of the mix: silence.
        out[filled * ch..].fill(0.0);
        Ok(())
    }
}

/// A program read for measuring that stops (with an error) once the export is cancelled.
struct Stoppable<'a> {
    mix: &'a mut MixSource,
    stop: &'a AtomicBool,
}

impl Program for Stoppable<'_> {
    fn channels(&self) -> usize {
        Program::channels(self.mix)
    }
    fn rate(&self) -> u32 {
        Program::rate(self.mix)
    }
    fn frames(&self) -> u64 {
        Program::frames(self.mix)
    }
    fn speakers(&self) -> Option<u64> {
        Program::speakers(self.mix)
    }
    fn rewind(&mut self) -> Result<(), Error> {
        Program::rewind(self.mix)
    }
    fn read(&mut self, out: &mut [Vec<f32>]) -> Result<usize, Error> {
        if self.stop.load(Ordering::Acquire) {
            return Err(Error::Invalid("cancelled".into()));
        }
        Program::read(self.mix, out)
    }
}
