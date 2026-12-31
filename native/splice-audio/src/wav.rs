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

/// The most sample data a RIFF WAV's 32-bit sizes can describe (RF64 is not written).
pub const MAX_DATA_BYTES: u64 = u32::MAX as u64 - 1024;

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
        WavWriter::create_with_mask(path, rate, channels, format, mask(channels))
    }

    /// A writer whose header names the speakers `speakers` (an FFmpeg/WAVE channel mask).
    pub fn create_with_mask(
        path: &Path,
        rate: u32,
        channels: usize,
        format: SampleFormat,
        speakers: u32,
    ) -> Result<WavWriter, Error> {
        WavWriter::on(File::create(path)?, rate, channels, format, speakers)
    }

    /// A writer into a new file: one that is there is refused, not written over.
    pub fn create_new(path: &Path, rate: u32, channels: usize, format: SampleFormat) -> Result<WavWriter, Error> {
        WavWriter::on(File::create_new(path)?, rate, channels, format, mask(channels))
    }

    fn on(file: File, rate: u32, channels: usize, format: SampleFormat, speakers: u32) -> Result<WavWriter, Error> {
        let mut out = BufWriter::new(file);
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
        h.extend_from_slice(&speakers.to_le_bytes());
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
        let block = (self.channels * self.format.bytes()) as u64;
        if (self.frames + frames as u64) * block > MAX_DATA_BYTES {
            return Err(Error::Invalid(format!(
                "A WAV file holds at most 4 GiB of samples ({} frames of this format); export a shorter range or as stems",
                MAX_DATA_BYTES / block
            )));
        }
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
        let mut f = self.out.into_inner().map_err(|e| Error::Io(e.into_error()))?;
        sizes(&mut f, data)?;
        Ok(self.frames)
    }

    /// Puts what was written so far on disk with its sizes, so the file is whole up to here
    /// whatever happens next (a recording).
    pub fn keep(&mut self) -> Result<(), Error> {
        self.out.flush()?;
        let data = self.frames * (self.channels * self.format.bytes()) as u64;
        let f = self.out.get_mut();
        let end = f.stream_position()?;
        if data % 2 == 1 {
            // (The sizes count it; the next samples go over it.)
            f.write_all(&[0])?;
        }
        sizes(f, data)?;
        f.seek(SeekFrom::Start(end))?;
        Ok(())
    }

    /// Frames written.
    pub fn frames(&self) -> u64 {
        self.frames
    }
}

/// The sizes in the header of a file with `data` bytes of samples.
fn sizes(f: &mut File, data: u64) -> Result<(), Error> {
    let riff = 4 + 48 + 8 + data + data % 2;
    f.seek(SeekFrom::Start(4))?;
    f.write_all(&(riff as u32).to_le_bytes())?;
    f.seek(SeekFrom::Start(64))?;
    f.write_all(&(data as u32).to_le_bytes())?;
    f.flush()?;
    Ok(())
}

/// A decoded WAV: planar `f32`.
pub struct Wav {
    pub rate: u32,
    pub data: Vec<Vec<f32>>,
}

/// Reads a whole PCM (8/16/24/32-bit) or float (32/64-bit) WAV into memory.
pub fn read(path: &Path) -> Result<Wav, Error> {
    let mut r = WavReader::open(path)?;
    let mut data = vec![Vec::new(); r.channels()];
    let mut buf = vec![vec![0f32; 65536]; r.channels()];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for (d, b) in data.iter_mut().zip(&buf) {
            d.extend_from_slice(&b[..n]);
        }
    }
    Ok(Wav { rate: r.rate(), data })
}

/// Reads a WAV a block at a time (a feature-length file is never in memory whole). Refuses
/// headers it does not understand (zero channels or bits, unknown encodings) with an error.
pub struct WavReader {
    file: std::io::BufReader<File>,
    rate: u32,
    channels: usize,
    format: u16,
    bits: u16,
    /// The speakers the file names (`WAVE_FORMAT_EXTENSIBLE`), when it does.
    mask: Option<u64>,
    /// Bytes of sample data, the offset of its first byte, and how many have been read.
    data_bytes: u64,
    data_start: u64,
    read_bytes: u64,
    raw: Vec<u8>,
}

impl WavReader {
    pub fn open(path: &Path) -> Result<WavReader, Error> {
        let bad =
            |why: &str| Error::Invalid(format!("{}: not a WAV file this reader understands ({why})", path.display()));
        let mut file = std::io::BufReader::new(File::open(path)?);
        let mut head = [0u8; 12];
        file.read_exact(&mut head).map_err(|_| bad("too short"))?;
        if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
            return Err(bad("no RIFF/WAVE header"));
        }
        let (mut format, mut channels, mut rate, mut bits) = (0u16, 0usize, 0u32, 0u16);
        let mut mask = None;
        let file_len = file.get_ref().metadata()?.len();
        let mut at: u64 = 12;
        loop {
            let mut chunk = [0u8; 8];
            if file.read_exact(&mut chunk).is_err() {
                return Err(bad("no data chunk"));
            }
            let size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as u64;
            let body = at + 8;
            if &chunk[0..4] == b"fmt " {
                if !(16..=1024).contains(&size) {
                    return Err(bad("format chunk size"));
                }
                let mut f = vec![0u8; size as usize];
                file.read_exact(&mut f).map_err(|_| bad("short format chunk"))?;
                format = u16::from_le_bytes([f[0], f[1]]);
                channels = u16::from_le_bytes([f[2], f[3]]) as usize;
                rate = u32::from_le_bytes([f[4], f[5], f[6], f[7]]);
                bits = u16::from_le_bytes([f[14], f[15]]);
                if format == 0xFFFE && f.len() >= 26 {
                    let m = u32::from_le_bytes([f[20], f[21], f[22], f[23]]) as u64;
                    mask = (m != 0).then_some(m);
                    format = u16::from_le_bytes([f[24], f[25]]);
                }
                if size % 2 == 1 {
                    file.seek_relative(1)?;
                }
            } else if &chunk[0..4] == b"data" {
                let supported = matches!((format, bits), (3, 32) | (3, 64) | (1, 8) | (1, 16) | (1, 24) | (1, 32));
                if channels == 0 || rate == 0 {
                    return Err(bad("no channels or no sample rate"));
                }
                if !supported {
                    return Err(bad(&format!("encoding {format} with {bits} bits per sample")));
                }
                let frame = channels as u64 * (bits as u64 / 8);
                let present = file_len.saturating_sub(body);
                // A streamed or still-recording WAV declares its data as 0xFFFFFFFF: the samples
                // run to the end of the file (a chunk after them included, as FFmpeg and the
                // reference read it), and a last frame cut short is left out. A data size of 0 is
                // an empty chunk, unless the RIFF size is unknown too (0xFFFFFFFF or 0): a
                // recorder that never went back to fill in either.
                let riff = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
                let streamed = size == u32::MAX as u64 || (size == 0 && present > 0 && (riff == u32::MAX || riff == 0));
                let size = if streamed { present - present % frame } else { size };
                if !size.is_multiple_of(frame) {
                    return Err(bad("its sample data ends in the middle of a frame"));
                }
                if present < size {
                    return Err(Error::Invalid(format!(
                        "{}: the file is incomplete: its header declares {} frames, it holds {}",
                        path.display(),
                        size / frame,
                        present / frame
                    )));
                }
                return Ok(WavReader {
                    file,
                    rate,
                    channels,
                    format,
                    bits,
                    mask,
                    data_bytes: size,
                    data_start: body,
                    read_bytes: 0,
                    raw: Vec::new(),
                });
            } else {
                file.seek_relative((size + size % 2) as i64)?;
            }
            at = body.checked_add(size + size % 2).ok_or_else(|| bad("chunk sizes"))?;
        }
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Frames in the file.
    pub fn frames(&self) -> u64 {
        self.data_bytes / (self.channels as u64 * (self.bits as u64 / 8))
    }

    /// Back to the first frame.
    pub fn rewind(&mut self) -> Result<(), Error> {
        self.file.seek(SeekFrom::Start(self.data_start))?;
        self.read_bytes = 0;
        Ok(())
    }

    /// Fills up to `out[c].len()` frames of each channel; returns how many (0 at the end).
    pub fn read(&mut self, out: &mut [Vec<f32>]) -> Result<usize, Error> {
        let width = self.bits as usize / 8;
        let frame = width * self.channels;
        let want = out.iter().map(Vec::len).min().unwrap_or(0).min(65536);
        let left = ((self.data_bytes - self.read_bytes) / frame as u64) as usize;
        let n = want.min(left);
        if n == 0 || out.len() < self.channels {
            return Ok(0);
        }
        self.raw.resize(n * frame, 0);
        let got = read_full(&mut self.file, &mut self.raw)?;
        if got < self.raw.len() {
            return Err(Error::Invalid(format!(
                "the WAV file ended early: {} frames read of the {} its header declares",
                self.read_bytes / frame as u64 + (got / frame) as u64,
                self.frames()
            )));
        }
        let n = got / frame;
        self.read_bytes += (n * frame) as u64;
        for f in 0..n {
            for (c, o) in out.iter_mut().enumerate().take(self.channels) {
                let i = f * frame + c * width;
                let s = &self.raw[i..i + width];
                o[f] = match (self.format, self.bits) {
                    (3, 32) => f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                    (3, 64) => f64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]) as f32,
                    (1, 8) => (s[0] as f32 - 128.0) / 128.0,
                    (1, 16) => i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0,
                    (1, 24) => (i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) as f32 / 8388608.0,
                    _ => (i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64 / 2147483648.0) as f32,
                };
            }
        }
        Ok(n)
    }
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> Result<usize, Error> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..])? {
            0 => break,
            k => got += k,
        }
    }
    Ok(got)
}

impl crate::loudness::Program for WavReader {
    fn channels(&self) -> usize {
        self.channels
    }
    fn rate(&self) -> u32 {
        self.rate
    }
    fn frames(&self) -> u64 {
        WavReader::frames(self)
    }
    fn rewind(&mut self) -> Result<(), Error> {
        WavReader::rewind(self)
    }
    fn read(&mut self, out: &mut [Vec<f32>]) -> Result<usize, Error> {
        WavReader::read(self, out)
    }
    fn speakers(&self) -> Option<u64> {
        self.mask
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_kept_while_it_is_written_is_whole() {
        let p = std::env::temp_dir().join(format!("splice-audio-wav-kept-{}.wav", std::process::id()));
        let mut w = WavWriter::create(&p, 48000, 1, SampleFormat::Pcm24).unwrap();
        for n in 1..=4usize {
            w.write_planar(&[vec![0.25 * n as f32 - 0.01]], 1).unwrap();
            w.keep().unwrap();
            let bytes = std::fs::read(&p).unwrap();
            let riff = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
            assert_eq!(bytes.len(), riff as usize + 8, "{n} samples of 3 bytes");
            assert_eq!(read(&p).unwrap().data[0].len(), n);
        }
        w.finish().unwrap();
        let back = read(&p).unwrap();
        assert!((0..4).all(|i| (back.data[0][i] - (0.25 * (i + 1) as f32 - 0.01)).abs() < 2e-7), "{:?}", back.data);
        std::fs::remove_file(&p).unwrap();
    }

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

    /// A streamed WAV (data size 0xFFFFFFFF, or 0 with the RIFF size also unknown) is read to the end of the
    /// file, a last frame cut short left out (it was refused as incomplete).
    #[test]
    fn streamed_wavs_are_read_to_the_end_of_the_file() {
        let dir = std::env::temp_dir().join(format!("splice-audio-streamwav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("streamed.wav");
        let mut w = WavWriter::create(&p, 48000, 2, SampleFormat::Pcm16).unwrap();
        w.write_planar(&[vec![0.25; 48000], vec![-0.25; 48000]], 48000).unwrap();
        w.finish().unwrap();
        use std::io::{Seek, SeekFrom, Write};
        for (riff, declared, tail) in [
            (68 - 8 + 48000 * 4, u32::MAX, 0usize),
            (68 - 8 + 48000 * 4, u32::MAX, 3),
            (u32::MAX, u32::MAX, 0),
            (0, 0, 0),
            (0, 0, 1),
            (u32::MAX, 0, 0),
        ] {
            let mut f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            f.set_len(68 + 48000 * 4).unwrap();
            f.seek(SeekFrom::Start(4)).unwrap();
            f.write_all(&riff.to_le_bytes()).unwrap();
            f.seek(SeekFrom::Start(64)).unwrap();
            f.write_all(&declared.to_le_bytes()).unwrap();
            // A last block cut short: part of a frame after the whole ones.
            f.seek(SeekFrom::End(0)).unwrap();
            f.write_all(&vec![0u8; tail]).unwrap();
            drop(f);
            let r = WavReader::open(&p).unwrap_or_else(|e| panic!("{declared:#x} +{tail}: {e}"));
            assert_eq!(r.frames(), 48000, "{declared:#x} +{tail}");
            let back = read(&p).unwrap();
            assert_eq!(back.data[0].len(), 48000);
            assert!((back.data[0][47999] - 0.25).abs() < 1e-3 && (back.data[1][0] + 0.25).abs() < 1e-3);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A data chunk that declares zero bytes is empty, even with a chunk after it; a
    /// streamed one (0xFFFFFFFF) runs to the end of the file, a chunk after it included, as
    /// FFmpeg reads it (a known divergence, see the architecture notes).
    #[test]
    fn a_zero_length_data_chunk_is_empty_and_a_streamed_one_runs_to_the_end() {
        let dir = std::env::temp_dir().join(format!("splice-audio-zerowav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("zero.wav");
        // Mono PCM16, then a 12-byte JUNK chunk after the data.
        let wav = |data_size: u32, samples: &[i16]| {
            let mut fmt = Vec::new();
            fmt.extend_from_slice(&1u16.to_le_bytes());
            fmt.extend_from_slice(&1u16.to_le_bytes());
            fmt.extend_from_slice(&48000u32.to_le_bytes());
            fmt.extend_from_slice(&96000u32.to_le_bytes());
            fmt.extend_from_slice(&2u16.to_le_bytes());
            fmt.extend_from_slice(&16u16.to_le_bytes());
            let mut body = b"WAVEfmt ".to_vec();
            body.extend_from_slice(&16u32.to_le_bytes());
            body.extend_from_slice(&fmt);
            body.extend_from_slice(b"data");
            body.extend_from_slice(&data_size.to_le_bytes());
            for s in samples {
                body.extend_from_slice(&s.to_le_bytes());
            }
            body.extend_from_slice(b"JUNK");
            body.extend_from_slice(&4u32.to_le_bytes());
            body.extend_from_slice(&[0u8; 4]);
            let mut out = b"RIFF".to_vec();
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&body);
            out
        };
        std::fs::write(&p, wav(0, &[])).unwrap();
        assert_eq!(WavReader::open(&p).unwrap().frames(), 0, "zero means zero");
        std::fs::write(&p, wav(4, &[1000, -1000])).unwrap();
        assert_eq!(WavReader::open(&p).unwrap().frames(), 2, "the declared size ends the samples");
        std::fs::write(&p, wav(u32::MAX, &[1000, -1000])).unwrap();
        assert_eq!(WavReader::open(&p).unwrap().frames(), 8, "streamed: to the end of the file, as FFmpeg");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn incomplete_files_are_errors_not_shorter_programs() {
        let dir = std::env::temp_dir().join(format!("splice-audio-truncwav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("full.wav");
        let mut w = WavWriter::create(&p, 48000, 2, SampleFormat::Pcm16).unwrap();
        w.write_planar(&[vec![0.1; 4 * 48000], vec![0.1; 4 * 48000]], 4 * 48000).unwrap();
        w.finish().unwrap();
        assert_eq!(WavReader::open(&p).unwrap().frames(), 4 * 48000);
        // Keep the header and the first second only.
        let header = 68u64;
        let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        f.set_len(header + 48000 * 4).unwrap();
        drop(f);
        let err = WavReader::open(&p).err().expect("refused").to_string();
        assert!(err.contains("incomplete") && err.contains("192000") && err.contains("48000"), "{err}");
        // A data chunk that ends inside a frame.
        let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        use std::io::{Seek, SeekFrom, Write};
        let mut f = f;
        f.seek(SeekFrom::Start(64)).unwrap();
        f.write_all(&(48000u32 * 4 - 1).to_le_bytes()).unwrap();
        drop(f);
        assert!(WavReader::open(&p).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_reader_keeps_the_speakers_a_file_names() {
        use crate::loudness::Program;
        let dir = std::env::temp_dir().join(format!("splice-audio-maskwav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("21.wav");
        let mut w = WavWriter::create_with_mask(&p, 48000, 3, SampleFormat::Float32, 0xB).unwrap();
        w.write_planar(&[vec![0.0; 10], vec![0.0; 10], vec![0.0; 10]], 10).unwrap();
        w.finish().unwrap();
        assert_eq!(WavReader::open(&p).unwrap().speakers(), Some(0xB));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn malformed_headers_are_errors_not_panics() {
        let dir = std::env::temp_dir().join(format!("splice-audio-badwav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A valid layout with 2 channels and 0 bits per sample (divided by zero once).
        let mut h = Vec::new();
        h.extend_from_slice(b"RIFF\x2c\0\0\0WAVEfmt \x10\0\0\0");
        h.extend_from_slice(&1u16.to_le_bytes());
        h.extend_from_slice(&2u16.to_le_bytes());
        h.extend_from_slice(&48000u32.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes());
        h.extend_from_slice(b"data\x08\0\0\0");
        h.extend_from_slice(&[0u8; 8]);
        let p = dir.join("zero-bits.wav");
        std::fs::write(&p, &h).unwrap();
        assert!(read(&p).is_err());
        std::fs::write(&p, b"RIFF").unwrap();
        assert!(read(&p).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
