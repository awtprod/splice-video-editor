//! WAV files: a streaming writer (16- and 24-bit PCM, 32-bit float; `WAVE_FORMAT_EXTENSIBLE`
//! with a channel mask, so 5.1 reads back as 5.1) and a small reader for PCM and float WAVs.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::Error;
use crate::layout::Layout;

/// Sample encoding of a written WAV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    Pcm16,
    Pcm24,
    Float32,
}

impl SampleFormat {
    fn bytes(self) -> usize {
        match self {
            SampleFormat::Pcm16 => 2,
            SampleFormat::Pcm24 => 3,
            SampleFormat::Float32 => 4,
        }
    }

    /// `pcm16`, `pcm24`, `pcm32f` (the reference's `audioCodec` names).
    pub fn parse(s: &str) -> Option<SampleFormat> {
        Some(match s {
            "pcm16" => SampleFormat::Pcm16,
            "pcm24" => SampleFormat::Pcm24,
            "pcm32f" | "f32" => SampleFormat::Float32,
            _ => return None,
        })
    }
}

/// The channel mask FFmpeg reads as the layout's name.
fn mask(channels: usize) -> u32 {
    match Layout::from_channels(channels) {
        Some(Layout::Mono) => 0x4,
        Some(Layout::Stereo) => 0x3,
        Some(Layout::Surround51) => 0x3F,
        None => 0,
    }
}

/// Writes interleaved frames to a WAV, fixing the sizes on [`WavWriter::finish`].
pub struct WavWriter {
    out: BufWriter<File>,
    channels: usize,
    format: SampleFormat,
    frames: u64,
    buf: Vec<u8>,
}

impl WavWriter {
    pub fn create(path: &Path, rate: u32, channels: usize, format: SampleFormat) -> Result<WavWriter, Error> {
        let mut out = BufWriter::new(File::create(path)?);
        let bytes = format.bytes();
        let block = (channels * bytes) as u16;
        let mut h = Vec::with_capacity(80);
        h.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        h.extend_from_slice(&40u32.to_le_bytes());
        h.extend_from_slice(&0xFFFEu16.to_le_bytes());
        h.extend_from_slice(&(channels as u16).to_le_bytes());
        h.extend_from_slice(&rate.to_le_bytes());
        h.extend_from_slice(&(rate * block as u32).to_le_bytes());
        h.extend_from_slice(&block.to_le_bytes());
        h.extend_from_slice(&((bytes * 8) as u16).to_le_bytes());
        h.extend_from_slice(&22u16.to_le_bytes());
        h.extend_from_slice(&((bytes * 8) as u16).to_le_bytes());
        h.extend_from_slice(&mask(channels).to_le_bytes());
        // KSDATAFORMAT_SUBTYPE_PCM / _IEEE_FLOAT
        let sub: u16 = if format == SampleFormat::Float32 { 3 } else { 1 };
        h.extend_from_slice(&sub.to_le_bytes());
        h.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71]);
        h.extend_from_slice(b"data\0\0\0\0");
        out.write_all(&h)?;
        Ok(WavWriter { out, channels, format, frames: 0, buf: Vec::new() })
    }

    /// Appends planar frames (`frames` of each channel).
    pub fn write_planar(&mut self, data: &[Vec<f32>], frames: usize) -> Result<(), Error> {
        self.buf.clear();
        for i in 0..frames {
            for c in 0..self.channels {
                let x = data[c][i];
                match self.format {
                    SampleFormat::Float32 => self.buf.extend_from_slice(&x.to_le_bytes()),
                    SampleFormat::Pcm24 => {
                        // As FFmpeg converts float to s24: scale by 2^31, clip, keep the top 24 bits.
                        let v = (x as f64 * 2147483648.0).round().clamp(-2147483648.0, 2147483647.0) as i32;
                        let v = v >> 8;
                        self.buf.extend_from_slice(&v.to_le_bytes()[..3]);
                    }
                    SampleFormat::Pcm16 => {
                        let v = (x as f64 * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
                        self.buf.extend_from_slice(&v.to_le_bytes());
                    }
                }
            }
        }
        self.out.write_all(&self.buf)?;
        self.frames += frames as u64;
        Ok(())
    }

    /// Writes the sizes and closes the file.
    pub fn finish(mut self) -> Result<u64, Error> {
        let data = self.frames * (self.channels * self.format.bytes()) as u64;
        if data % 2 == 1 {
            self.out.write_all(&[0])?;
        }
        let riff = 4 + 48 + 8 + data + data % 2;
        let mut f = self.out.into_inner().map_err(|e| Error::Io(e.into_error()))?;
        f.seek(SeekFrom::Start(4))?;
        f.write_all(&(riff.min(u32::MAX as u64) as u32).to_le_bytes())?;
        f.seek(SeekFrom::Start(64))?;
        f.write_all(&(data.min(u32::MAX as u64) as u32).to_le_bytes())?;
        f.flush()?;
        Ok(self.frames)
    }
}

/// A decoded WAV: planar `f32`.
pub struct Wav {
    pub rate: u32,
    pub data: Vec<Vec<f32>>,
}

/// Reads a PCM (8/16/24/32-bit) or float (32/64-bit) WAV.
pub fn read(path: &Path) -> Result<Wav, Error> {
    let mut bytes = Vec::new();
    File::open(path)?.read_to_end(&mut bytes)?;
    let bad = || Error::Invalid(format!("{}: not a WAV file this reader understands", path.display()));
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(bad());
    }
    let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let mut at = 12;
    let (mut format, mut channels, mut rate, mut bits) = (0u16, 0usize, 0u32, 0u16);
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32_at(&bytes, at + 4) as usize;
        let body = at + 8;
        if id == b"fmt " && body + 16 <= bytes.len() {
            format = u16_at(&bytes, body);
            channels = u16_at(&bytes, body + 2) as usize;
            rate = u32_at(&bytes, body + 4);
            bits = u16_at(&bytes, body + 14);
            if format == 0xFFFE && body + 26 <= bytes.len() {
                format = u16_at(&bytes, body + 24);
            }
        } else if id == b"data" {
            if channels == 0 {
                return Err(bad());
            }
            let end = (body + size).min(bytes.len());
            let raw = &bytes[body..end];
            let width = (bits as usize).div_ceil(8);
            let frames = raw.len() / (width * channels);
            let mut data = vec![Vec::with_capacity(frames); channels];
            for f in 0..frames {
                for (c, d) in data.iter_mut().enumerate() {
                    let i = (f * channels + c) * width;
                    let s = &raw[i..i + width];
                    let v = match (format, bits) {
                        (3, 32) => f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                        (3, 64) => f64::from_le_bytes(s.try_into().map_err(|_| bad())?) as f32,
                        (1, 8) => (s[0] as f32 - 128.0) / 128.0,
                        (1, 16) => i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0,
                        (1, 24) => (i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) as f32 / 8388608.0,
                        (1, 32) => (i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64 / 2147483648.0) as f32,
                        _ => return Err(bad()),
                    };
                    d.push(v);
                }
            }
            return Ok(Wav { rate, data });
        }
        at = body + size + size % 2;
    }
    Err(bad())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_float_and_24_bit() {
        let dir = std::env::temp_dir().join(format!("splice-audio-wav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let data = vec![vec![0.5f32, -0.25, 0.0, 1.0], vec![0.1, 0.2, -0.3, -1.0]];
        for format in [SampleFormat::Float32, SampleFormat::Pcm24, SampleFormat::Pcm16] {
            let p = dir.join(format!("{format:?}.wav"));
            let mut w = WavWriter::create(&p, 48000, 2, format).unwrap();
            w.write_planar(&data, 4).unwrap();
            w.finish().unwrap();
            let back = read(&p).unwrap();
            assert_eq!(back.rate, 48000);
            for c in 0..2 {
                for i in 0..4 {
                    let tol = match format {
                        SampleFormat::Float32 => 0.0,
                        SampleFormat::Pcm24 => 2e-7,
                        SampleFormat::Pcm16 => 4e-5,
                    };
                    assert!((back.data[c][i] - data[c][i]).abs() <= tol, "{format:?}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
