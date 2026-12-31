//! Audio for playback: a stream of samples at the output device's rate, positioned on the
//! picture's timeline.
//!
//! [`AudioReader::read`] fills a buffer with the samples for timeline samples `pos..pos+n` (at
//! the output rate), where sample 0 is the timeline origin (normally the first video frame):
//!
//! * **Start times are honoured.** Each stream's own start time places it: an audio stream that
//!   starts 579 ms after the picture reads as 579 ms of silence first; one that starts before
//!   it is read from the origin. Gaps between packets are silence; overlapping packets are
//!   trimmed. All of this happens on integer sample positions from exact timestamps
//!   ([`crate::AudioDecoder`]).
//! * **Sample-exact without resampling.** At the source rate the output is the decoded samples
//!   themselves.
//! * **Resampling** (another output rate) uses `rubato`'s synchronous FFT resampler at the exact
//!   rational ratio. Output sample `j` is the band-limited value at source position
//!   `j × in_rate / out_rate`: after a seek, input is fed from a position aligned to the ratio's
//!   period and early enough to fill the filter, and the resampler's delay is removed, so the
//!   position of every output sample is exact (not drifting, not offset by the filter).

use std::path::Path;

use audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Resampler};

use crate::audio::AudioDecoder;
use crate::frame::AudioBlock;
use crate::input::InputOptions;
use crate::time::Timestamp;
use crate::{Error, Result};

/// Input frames per resampler call.
const CHUNK: usize = 1024;

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Sound in blocks, from any sample on: a file's decoder, or samples kept in another way.
pub trait Samples: Send {
    /// What it is; its rate and channels are the same in every block.
    fn info(&self) -> &crate::AudioInfo;
    /// The next block starts at timeline sample `sample`, or at the first after it that there is.
    fn seek_sample(&mut self, sample: i64) -> Result<()>;
    /// The next block, or `None` at the end.
    fn next_block(&mut self) -> Result<Option<AudioBlock>>;
}

impl Samples for AudioDecoder {
    fn info(&self) -> &crate::AudioInfo {
        AudioDecoder::info(self)
    }
    fn seek_sample(&mut self, sample: i64) -> Result<()> {
        AudioDecoder::seek_sample(self, sample)
    }
    fn next_block(&mut self) -> Result<Option<AudioBlock>> {
        AudioDecoder::next_block(self)
    }
}

/// Continuous source samples (at the source rate, source channels) from a decoder, with
/// silence wherever the stream has none.
struct Source {
    dec: Box<dyn Samples>,
    channels: usize,
    /// Interleaved samples of source timeline samples `first..first + len`.
    buf: Vec<f32>,
    first: i64,
    /// The decoder has no more blocks.
    eof: bool,
    /// The timeline sample after the stream's last one, once the decoder has come to it.
    end: Option<i64>,
    /// A decoded block not yet (fully) placed, and how many of its frames are.
    pending: Option<(AudioBlock, usize)>,
}

impl Source {
    fn frames(&self) -> i64 {
        (self.buf.len() / self.channels) as i64
    }

    /// Restarts at source timeline sample `at`.
    fn seek(&mut self, at: i64) -> Result<()> {
        // Before the stream's start the decoder starts at its first sample, and `fill` puts
        // silence in front of it.
        self.dec.seek_sample(at)?;
        self.buf.clear();
        self.first = at;
        self.eof = false;
        self.end = None;
        self.pending = None;
        Ok(())
    }

    /// Makes `buf` hold at least `frames` frames from `first` (silence past the end), and no
    /// more than the larger of that and what it already held: a gap before the next block is
    /// filled only as far as asked, and the rest of a block waits in `pending`. Memory is
    /// bounded by the request, never by how far apart two blocks' timestamps are.
    fn fill(&mut self, frames: i64) -> Result<()> {
        while self.frames() < frames {
            let need = (frames - self.frames()) as usize;
            if self.eof && self.pending.is_none() {
                self.buf.resize(self.buf.len() + need * self.channels, 0.0);
                break;
            }
            let (block, used) = match self.pending.take() {
                Some(p) => p,
                None => match self.dec.next_block() {
                    Ok(Some(b)) => (b, 0),
                    Ok(None) => {
                        self.eof = true;
                        self.end = Some(self.first + self.frames());
                        continue;
                    }
                    // One bad packet: its samples become silence (the next block's position
                    // says how long the gap is).
                    Err(e) if !e.is_fatal() => continue,
                    Err(e) => return Err(e),
                },
            };
            let bc = block.channels.max(1) as usize;
            let end = self.first + self.frames();
            let mut at = used;
            let mut start = block.first_sample + used as i64;
            if start < end {
                // Overlap (or a block from before the position): keep only what is new.
                let skip = ((end - start) as usize).min(block.frames() - at);
                at += skip;
                start += skip as i64;
            }
            if at >= block.frames() {
                continue;
            }
            if start > end {
                // A gap: silence until the block, but only as much as is asked for.
                let gap = ((start - end) as usize).min(need);
                self.buf.resize(self.buf.len() + gap * self.channels, 0.0);
                if gap == need {
                    self.pending = Some((block, at));
                    break;
                }
                continue_with(self, block, at, need - gap, bc);
                continue;
            }
            continue_with(self, block, at, need, bc);
        }
        Ok(())
    }

    /// Drops frames before `at` (keeps the rest).
    fn consume_to(&mut self, at: i64) {
        let n = (at - self.first).clamp(0, self.frames()) as usize;
        self.buf.drain(..n * self.channels);
        self.first += n as i64;
    }
}

/// Appends up to `need` frames of `block` from frame `at`, keeping the rest pending.
fn continue_with(src: &mut Source, block: AudioBlock, at: usize, need: usize, bc: usize) {
    let take = (block.frames() - at).min(need);
    let samples = &block.samples[at * bc..(at + take) * bc];
    if bc == src.channels {
        src.buf.extend_from_slice(samples);
    } else {
        // A mid-stream channel-count change: map by index, silence for missing ones.
        for frame in samples.chunks_exact(bc) {
            for c in 0..src.channels {
                src.buf.push(frame.get(c).copied().unwrap_or(0.0));
            }
        }
    }
    if at + take < block.frames() {
        src.pending = Some((block, at + take));
    }
}

struct Resampling {
    rs: Fft<f32>,
    /// Source samples per period of the ratio, and output samples per period.
    in_period: i64,
    out_period: i64,
    /// Output-rate timeline sample of the next resampler output frame (delay included: the
    /// first `delay` outputs after a restart are before this point).
    next_out: i64,
    /// Output frames still to drop after a restart (the filter's delay plus alignment).
    drop: usize,
    /// Source timeline sample of the next input frame.
    next_in: i64,
    out: Vec<f32>,
}

/// Reads one audio stream as a continuous signal at the output rate on the picture's timeline.
pub struct AudioReader {
    src: Source,
    in_rate: u32,
    out_rate: u32,
    resampling: Option<Resampling>,
    /// Output-rate timeline sample of the next frame `read` returns.
    pos: i64,
    /// Resampled frames ready, starting at `pos`.
    ready: Vec<f32>,
}

impl AudioReader {
    /// Opens the best audio stream of `path`, read at `out_rate`. `origin` is the timeline
    /// origin (the first video frame); `None` uses the audio stream's own start.
    pub fn open(path: impl AsRef<Path>, origin: Option<Timestamp>, out_rate: u32) -> Result<AudioReader> {
        Self::open_with(path, origin, out_rate, &InputOptions::default())
    }

    pub fn open_with(
        path: impl AsRef<Path>,
        origin: Option<Timestamp>,
        out_rate: u32,
        options: &InputOptions,
    ) -> Result<AudioReader> {
        Self::of(Box::new(AudioDecoder::open_with(path, origin, options)?), out_rate)
    }

    /// Reads other samples as a file's sound is read.
    pub fn of(dec: Box<dyn Samples>, out_rate: u32) -> Result<AudioReader> {
        let in_rate = dec.info().rate;
        let channels = dec.info().channels.max(1) as usize;
        if out_rate == 0 {
            return Err(Error::Unsupported("output rate 0".into()));
        }
        let resampling = if in_rate == out_rate {
            None
        } else {
            let rs = Fft::<f32>::new(in_rate as usize, out_rate as usize, CHUNK, channels, FixedSync::Input)
                .map_err(|e| Error::Unsupported(format!("resampler {in_rate} → {out_rate} Hz: {e}")))?;
            let g = gcd(in_rate as u64, out_rate as u64) as i64;
            Some(Resampling {
                rs,
                in_period: in_rate as i64 / g,
                out_period: out_rate as i64 / g,
                next_out: 0,
                drop: 0,
                next_in: 0,
                out: Vec::new(),
            })
        };
        let src = Source { dec, channels, buf: Vec::new(), first: 0, eof: false, end: None, pending: None };
        let mut r = AudioReader { src, in_rate, out_rate, resampling, pos: 0, ready: Vec::new() };
        r.seek(0)?;
        Ok(r)
    }

    pub fn channels(&self) -> u16 {
        self.src.channels as u16
    }

    pub fn source_rate(&self) -> u32 {
        self.in_rate
    }

    pub fn rate(&self) -> u32 {
        self.out_rate
    }

    pub fn is_resampling(&self) -> bool {
        self.resampling.is_some()
    }

    /// The decoder's stream facts (start offset, codec, ...).
    pub fn info(&self) -> &crate::AudioInfo {
        self.src.dec.info()
    }

    /// Frames buffered at the source rate (diagnostics and tests: bounded by the reads made).
    #[doc(hidden)]
    pub fn buffered_frames(&self) -> usize {
        self.src.buf.len() / self.src.channels.max(1)
    }

    /// The output-rate timeline sample the next `read` starts at.
    pub fn position(&self) -> i64 {
        self.pos
    }

    /// The output delay the resampler adds and this reader removes, in output frames.
    pub fn resampler_delay(&self) -> usize {
        self.resampling.as_ref().map_or(0, |r| r.rs.output_delay())
    }

    /// Positions the next `read` at output-rate timeline sample `sample`.
    pub fn seek(&mut self, sample: i64) -> Result<()> {
        self.pos = sample;
        self.ready.clear();
        match &mut self.resampling {
            None => self.src.seek(sample),
            Some(r) => {
                r.rs.reset();
                // Start on a period boundary, early enough for the filter's delay and its
                // left half to see real input: then output frame k after the delay is exactly
                // timeline sample start_out + k.
                let delay = r.rs.output_delay() as i64;
                let lead = (2 * delay + CHUNK as i64) / r.out_period + 2;
                let period = sample.div_euclid(r.out_period) - lead;
                let start_out = period * r.out_period;
                let start_in = period * r.in_period;
                r.next_in = start_in;
                r.next_out = start_out - delay;
                r.drop = (sample - r.next_out) as usize;
                r.out.clear();
                self.src.seek(start_in)
            }
        }
    }

    /// The sample (at the output rate) the stream's sound ends at, once a read has come to it: from
    /// there on `read` gives silence that is not in the file.
    pub fn sound_end(&self) -> Option<i64> {
        let end = i128::from(self.src.end?) * i128::from(self.out_rate);
        i64::try_from((end + i128::from(self.in_rate) - 1).div_euclid(i128::from(self.in_rate))).ok()
    }

    /// Fills `out` (interleaved, [`AudioReader::channels`] per frame) with the next samples and
    /// advances. Always fills the whole buffer: silence before the stream starts and after it
    /// ends. Returns whether any of it was past the stream's end (not: whether the file is read to
    /// its end, which a resampler is well before the last of its sound comes out).
    pub fn read(&mut self, out: &mut [f32]) -> Result<bool> {
        let ch = self.src.channels;
        let frames = out.len() / ch;
        match &mut self.resampling {
            None => {
                let src = &mut self.src;
                src.fill(self.pos - src.first + frames as i64)?;
                let at = (self.pos - src.first) as usize * ch;
                out[..frames * ch].copy_from_slice(&src.buf[at..at + frames * ch]);
                self.pos += frames as i64;
                src.consume_to(self.pos);
            }
            Some(r) => {
                while self.ready.len() < frames * ch {
                    let need = r.rs.input_frames_next();
                    self.src.fill(r.next_in - self.src.first + need as i64)?;
                    let at = (r.next_in - self.src.first) as usize * ch;
                    let input = &self.src.buf[at..at + need * ch];
                    let out_max = r.rs.output_frames_max();
                    r.out.resize(out_max * ch, 0.0);
                    let adapter_in = InterleavedSlice::new(input, ch, need)
                        .map_err(|e| Error::Unsupported(format!("resampler input: {e:?}")))?;
                    let mut adapter_out = InterleavedSlice::new_mut(&mut r.out, ch, out_max)
                        .map_err(|e| Error::Unsupported(format!("resampler output: {e:?}")))?;
                    let (used, made) =
                        r.rs.process_into_buffer(&adapter_in, &mut adapter_out, None)
                            .map_err(|e| Error::Unsupported(format!("resampler: {e}")))?;
                    r.next_in += used as i64;
                    r.next_out += made as i64;
                    self.src.consume_to(r.next_in);
                    let skip = r.drop.min(made);
                    r.drop -= skip;
                    self.ready.extend_from_slice(&r.out[skip * ch..made * ch]);
                }
                out[..frames * ch].copy_from_slice(&self.ready[..frames * ch]);
                self.ready.drain(..frames * ch);
                self.pos += frames as i64;
            }
        }
        let (now, end) = (i128::from(self.pos) * i128::from(self.in_rate), self.src.end);
        Ok(end.is_some_and(|end| now > i128::from(end) * i128::from(self.out_rate)))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ratio_periods() {
        assert_eq!(super::gcd(44100, 48000), 300);
        assert_eq!(44100 / 300, 147);
        assert_eq!(48000 / 300, 160);
    }
}
