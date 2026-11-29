//! Audio decoding to interleaved 32-bit float, placed on the media's timeline by sample index.

use std::path::Path;

use ffmpeg_next as ff;
use serde::Serialize;

use crate::frame::AudioBlock;
use crate::{Error, Result};

#[derive(Clone, Debug, Serialize)]
pub struct AudioInfo {
    pub stream_index: usize,
    pub codec: String,
    pub rate: u32,
    pub channels: u16,
    pub sample_format: String,
    /// Seconds from the timeline origin to the audio stream's first sample (positive: audio
    /// starts after the origin).
    pub start_offset: f64,
}

pub struct AudioDecoder {
    input: ff::format::context::Input,
    stream: usize,
    decoder: ff::decoder::Audio,
    time_base: ff::Rational,
    /// Timeline origin in seconds on the container clock.
    origin: f64,
    info: AudioInfo,
    eof_sent: bool,
    /// Samples (per channel) still to drop after a seek.
    trim_until: Option<i64>,
    /// Next expected first_sample when a frame has no timestamp.
    next_sample: i64,
}

impl AudioDecoder {
    /// Opens the best audio stream. `origin` is the timeline origin in seconds on the container
    /// clock (normally the first video frame's presentation time); `None` uses the audio
    /// stream's own first timestamp.
    pub fn open(path: impl AsRef<Path>, origin: Option<f64>) -> Result<AudioDecoder> {
        crate::init();
        let input = ff::format::input(&path)?;
        let st = input.streams().best(ff::media::Type::Audio).ok_or(Error::NoAudio)?;
        let stream = st.index();
        let time_base = st.time_base();
        let mut ctx = ff::codec::Context::from_parameters(st.parameters())?;
        ctx.set_time_base(time_base);
        let mut decoder = ctx.decoder();
        // FFmpeg 8.1 decoders drop frame timestamps unless pkt_timebase is set.
        decoder.set_packet_time_base(time_base);
        let decoder = decoder.audio()?;
        let stream_start = if st.start_time() == ff::ffi::AV_NOPTS_VALUE {
            0.0
        } else {
            st.start_time() as f64 * f64::from(time_base)
        };
        let origin = origin.unwrap_or(stream_start);
        let info = AudioInfo {
            stream_index: stream,
            codec: decoder.codec().map(|c| c.name().to_string()).unwrap_or_default(),
            rate: decoder.rate(),
            channels: decoder.channels(),
            sample_format: format!("{:?}", decoder.format()),
            start_offset: stream_start - origin,
        };
        Ok(AudioDecoder {
            input,
            stream,
            decoder,
            time_base,
            origin,
            info,
            eof_sent: false,
            trim_until: None,
            next_sample: 0,
        })
    }

    pub fn info(&self) -> &AudioInfo {
        &self.info
    }

    /// The next decoded block, or `None` at the end.
    pub fn next_block(&mut self) -> Result<Option<AudioBlock>> {
        loop {
            let mut frame = ff::frame::Audio::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    if let Some(block) = self.make_block(&frame) {
                        return Ok(Some(block));
                    }
                    continue;
                }
                Err(ff::Error::Eof) => return Ok(None),
                Err(ff::Error::Other { errno }) if errno == ff::ffi::EAGAIN => {}
                Err(e) => return Err(e.into()),
            }
            if self.eof_sent {
                return Ok(None);
            }
            let mut packet = ff::Packet::empty();
            loop {
                match packet.read(&mut self.input) {
                    Ok(()) => {
                        if packet.stream() == self.stream {
                            self.decoder.send_packet(&packet)?;
                            break;
                        }
                    }
                    Err(ff::Error::Eof) => {
                        self.decoder.send_eof()?;
                        self.eof_sent = true;
                        break;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }

    /// Positions so that the next block starts exactly at timeline sample `sample` (or at the
    /// first sample after it that exists).
    pub fn seek_sample(&mut self, sample: i64) -> Result<()> {
        let rate = self.info.rate as f64;
        let seconds = self.origin + sample as f64 / rate - 0.5;
        let ts = (seconds / f64::from(self.time_base)).floor() as i64;
        let _ = crate::ffi::seek_stream(&mut self.input, self.stream, ts, crate::ffi::SEEK_BACKWARD).or_else(|_| {
            crate::ffi::seek_stream(&mut self.input, self.stream, i64::MIN / 2, crate::ffi::SEEK_BACKWARD)
        });
        self.decoder.flush();
        self.eof_sent = false;
        self.trim_until = Some(sample);
        Ok(())
    }

    fn make_block(&mut self, frame: &ff::frame::Audio) -> Option<AudioBlock> {
        let channels = frame.channels().max(1);
        let n = frame.samples();
        let rate = frame.rate().max(1);
        let first = match frame.timestamp().or(frame.pts()) {
            Some(p) => {
                let secs = p as f64 * f64::from(self.time_base) - self.origin;
                (secs * rate as f64).round() as i64
            }
            None => self.next_sample,
        };
        self.next_sample = first + n as i64;
        let mut samples = interleave(frame, channels as usize, n);
        let mut first_sample = first;
        if let Some(t) = self.trim_until {
            if first + n as i64 <= t {
                return None;
            }
            if first < t {
                let drop = (t - first) as usize * channels as usize;
                samples.drain(..drop);
                first_sample = t;
            }
            self.trim_until = None;
        }
        Some(AudioBlock { samples, channels, rate, first_sample })
    }
}

/// Interleaved f32 from any FFmpeg sample format. Integer formats map to [-1, 1) exactly
/// (24-bit samples carried in 32 bits fit the float mantissa).
fn interleave(frame: &ff::frame::Audio, channels: usize, n: usize) -> Vec<f32> {
    use ff::format::Sample as S;
    use ff::format::sample::Type as T;
    let mut out = vec![0f32; n * channels];
    let planar = frame.is_planar();
    let read = |c: usize, i: usize, size: usize| -> &[u8] {
        let (plane, at) = if planar { (c, i * size) } else { (0, (i * channels + c) * size) };
        &frame.data(plane)[at..at + size]
    };
    let conv: &dyn Fn(&[u8]) -> f32 = match frame.format() {
        S::U8(_) => &|b: &[u8]| (b[0] as f32 - 128.0) / 128.0,
        S::I16(_) => &|b: &[u8]| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
        S::I32(_) => &|b: &[u8]| (i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64 / 2147483648.0) as f32,
        S::I64(_) => {
            &|b: &[u8]| (i64::from_le_bytes(b.try_into().unwrap_or([0; 8])) as f64 / 9.223372036854776e18) as f32
        }
        S::F32(_) => &|b: &[u8]| f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        S::F64(_) => &|b: &[u8]| f64::from_le_bytes(b.try_into().unwrap_or([0; 8])) as f32,
        S::None => return out,
    };
    let size = match frame.format() {
        S::U8(_) => 1,
        S::I16(_) => 2,
        S::I32(_) | S::F32(_) => 4,
        S::I64(_) | S::F64(_) => 8,
        S::None => 1,
    };
    let _ = T::Packed;
    for i in 0..n {
        for c in 0..channels {
            out[i * channels + c] = conv(read(c, i, size));
        }
    }
    out
}
