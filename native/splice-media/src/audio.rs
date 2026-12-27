//! Audio decoding to interleaved 32-bit float, placed on the media's timeline by sample index.
//!
//! Positions are integer sample counts at the stream's rate. A frame's first sample is its
//! timestamp minus the timeline origin, rescaled to 1/rate with integer rounding.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use ffmpeg_next as ff;
use serde::Serialize;

use crate::frame::AudioBlock;
use crate::input::{InputOptions, MediaInput};
use crate::time::{Rational, Timestamp};
use crate::{Error, Result};

#[derive(Clone, Debug, Serialize)]
pub struct AudioInfo {
    pub stream_index: usize,
    pub codec: String,
    pub rate: u32,
    pub channels: u16,
    pub sample_format: String,
    pub time_base: Rational,
    /// The timeline origin (sample 0).
    pub origin: Timestamp,
    /// Samples from the timeline origin to the audio stream's first sample (positive: audio
    /// starts after the origin).
    pub start_offset: i64,
    /// The speakers of its channels, as FFmpeg's channel mask (0: not told).
    pub speakers: u64,
}

pub struct AudioDecoder {
    input: MediaInput,
    stream: usize,
    decoder: ff::decoder::Audio,
    time_base: Rational,
    info: AudioInfo,
    eof_sent: bool,
    /// Samples (per channel) still to drop after a seek.
    trim_until: Option<i64>,
    /// Next expected first_sample when a frame has no timestamp.
    next_sample: i64,
    /// The previous block was decoded in sequence (not before a seek): `next_sample` is where
    /// it ended.
    continuing: bool,
    /// MOV/MP4 edits applied here, to the sample (see [`crate::mov`]); `None`: FFmpeg's.
    edits: Option<Vec<Segment>>,
    /// Media time (seconds) of the next sample when a frame has no timestamp (with edits).
    next_media: Rational,
    /// Blocks cut from one decoded frame at edit boundaries, not yet returned.
    pending: std::collections::VecDeque<AudioBlock>,
}

/// One non-empty edit: the media from `media_start` shown from `pres_start` for `duration`
/// (all in seconds, exactly).
#[derive(Clone, Copy, Debug)]
struct Segment {
    pres_start: Rational,
    media_start: Rational,
    duration: Rational,
}

/// The audio track's edits as segments, if the file is MOV/MP4 and they can be applied here
/// (rate 1 only).
fn edit_segments(path: &Path, stream: usize) -> Option<Vec<Segment>> {
    let tracks = crate::mov::read_tracks(path)?;
    let track = tracks.get(stream).filter(|t| &t.handler == b"soun" && !t.edits.is_empty())?;
    let movie = track.movie_timescale.max(1) as i64;
    let media = track.media_timescale.max(1) as i64;
    let mut pres = Rational::ZERO;
    let mut media_end = Rational::ZERO;
    let mut out = Vec::new();
    for e in &track.edits {
        let duration = Rational::new(e.duration.min(i64::MAX as u64) as i64, movie)?;
        if e.media_time < 0 {
            pres = pres + duration;
            continue;
        }
        if e.rate != 0x10000 {
            return None;
        }
        let media_start = Rational::new(e.media_time, media)?;
        // The sample mapper consumes source packets once, in order. Let the demuxer
        // perform the media seeks for overlapping, repeated or reordered segments.
        if media_start < media_end {
            return None;
        }
        media_end = media_start + duration;
        out.push(Segment { pres_start: pres, media_start, duration });
        pres = pres + duration;
    }
    (!out.is_empty()).then_some(out)
}

fn is_mov(input: &MediaInput) -> bool {
    input.format().name().split(',').any(|n| n == "mov" || n == "mp4")
}

/// Opens `path` for its sound: the stream `wanted`, or the best one.
///
/// FFmpeg's probe decodes pictures until it knows all about them. Nothing of that is asked here, and
/// it takes half a second for a film in 4K H.264, for every clip whose sound begins. So a film whose
/// header describes its streams (MOV/MP4) is probed without the decoders for pictures. (Anything else
/// is opened once, the ordinary way.) Which of
/// several streams is the best one depends on what the probe saw of each: that is found out the
/// ordinary way, once for a file.
fn open_sound(
    path: &Path,
    options: &InputOptions,
    wanted: Option<usize>,
    extra: &[(&str, &str)],
) -> Result<(MediaInput, usize)> {
    use crate::index_cache::FileIdentity;
    static BEST: Mutex<Option<HashMap<FileIdentity, usize>>> = Mutex::new(None);
    let open = |extra: &[(&str, &str)]| {
        crate::input::open_with_options(path, options, &crate::input::Interrupter::default(), extra)
    };
    // (Read before it is opened: what is found out must not be kept under a file that replaces it now.)
    let id = if wanted.is_none() { crate::video::identity_of(path) } else { None };
    if !options.whole_probe && crate::mov::begins_as_one(path) {
        let mut extra = extra.to_vec();
        // (And without the pictures it reads to guess their rate.)
        extra.extend([("codec_whitelist", crate::ffi::sound_decoders()), ("fpsprobesize", "0")]);
        let input = open(&extra)?;
        let sounds = || input.streams().filter(|s| s.parameters().medium() == ff::media::Type::Audio);
        let known = || BEST.lock().ok()?.as_ref()?.get(&id?).copied();
        let stream = match (wanted, sounds().count()) {
            (None, 0) if is_mov(&input) => return Err(Error::NoAudio),
            (Some(i), _) => Some(i),
            (None, 1) => sounds().next().map(|s| s.index()),
            (None, _) => known(),
        };
        // (Where the first packet was needed to know the start, there may have been none yet.)
        let told = |i: usize| input.stream(i).is_some_and(|s| s.start_time() != ff::ffi::AV_NOPTS_VALUE);
        if let Some(i) = stream.filter(|&i| is_mov(&input) && told(i)) {
            return Ok((input, i));
        }
    }
    let input = open(extra)?;
    let stream = match wanted {
        Some(i) => i,
        None => input.streams().best(ff::media::Type::Audio).ok_or(Error::NoAudio)?.index(),
    };
    if let (Some(id), Ok(mut best)) = (id, BEST.lock()) {
        best.get_or_insert_default().insert(id, stream);
    }
    Ok((input, stream))
}

impl AudioDecoder {
    /// Opens the best audio stream. `origin` is the timeline origin, normally the first video
    /// frame ([`crate::VideoInfo::start`]); `None` uses the audio stream's own first timestamp.
    pub fn open(path: impl AsRef<Path>, origin: Option<Timestamp>) -> Result<AudioDecoder> {
        Self::open_with(path, origin, &InputOptions::default())
    }

    pub fn open_with(
        path: impl AsRef<Path>,
        origin: Option<Timestamp>,
        options: &InputOptions,
    ) -> Result<AudioDecoder> {
        Self::open_stream(path, origin, options, None)
    }

    /// Opens the audio stream with this index in the file (`None`: the best one).
    pub(crate) fn open_stream(
        path: impl AsRef<Path>,
        origin: Option<Timestamp>,
        options: &InputOptions,
        wanted: Option<usize>,
    ) -> Result<AudioDecoder> {
        crate::init();
        let path = path.as_ref();
        crate::redact::remember(path);
        let (mut input, mut stream) = open_sound(path, options, wanted, &[])?;
        // MOV/MP4 edit lists are applied here, to the sample: FFmpeg applies them to whole
        // packets (up to a packet early or late for audio). Reopen without FFmpeg's handling.
        let edits = if is_mov(&input) { edit_segments(path, stream) } else { None };
        if edits.is_some() {
            (input, stream) = open_sound(path, options, Some(stream), &[("ignore_editlist", "1")])?;
        }
        crate::ffi::read_only(&mut input, stream);
        let st = input.stream(stream).ok_or(Error::NoAudio)?;
        let ff_tb = st.time_base();
        let time_base = Rational::from_ff(ff_tb).ok_or(Error::Unsupported("zero audio time base".into()))?;
        let mut ctx = ff::codec::Context::from_parameters(st.parameters())?;
        ctx.set_time_base(ff_tb);
        let mut decoder = ctx.decoder();
        // FFmpeg 8.1 decoders drop frame timestamps unless pkt_timebase is set.
        decoder.set_packet_time_base(ff_tb);
        let decoder = decoder.audio()?;
        let stream_start = match &edits {
            // The presentation starts where the first segment does (after any empty edits).
            Some(segs) => {
                Timestamp::new(segs[0].pres_start.checked_div(time_base).map_or(0, |t| t.mul_int_round(1)), time_base)
            }
            None => {
                Timestamp::new(if st.start_time() == ff::ffi::AV_NOPTS_VALUE { 0 } else { st.start_time() }, time_base)
            }
        };
        let origin = origin.unwrap_or(stream_start);
        let rate = decoder.rate().max(1);
        let info = AudioInfo {
            stream_index: stream,
            codec: decoder.codec().map(|c| c.name().to_string()).unwrap_or_default(),
            rate,
            channels: decoder.channels(),
            sample_format: format!("{:?}", decoder.format()),
            time_base,
            origin,
            start_offset: stream_start.since(origin).mul_int_round(rate as i64),
            speakers: decoder.channel_layout().bits(),
        };
        Ok(AudioDecoder {
            input,
            stream,
            decoder,
            time_base,
            info,
            eof_sent: false,
            trim_until: None,
            next_sample: 0,
            continuing: false,
            edits,
            next_media: Rational::ZERO,
            pending: Default::default(),
        })
    }

    /// What each of its channels is.
    pub(crate) fn channel_layout(&self) -> ff::ChannelLayout {
        self.decoder.channel_layout()
    }

    pub fn info(&self) -> &AudioInfo {
        &self.info
    }

    /// Timeline sample of a timestamp in the stream time base: (pts × tb − origin) × rate,
    /// exactly, rounded to the nearest sample.
    fn sample_of(&self, pts: i64, rate: u32) -> i64 {
        Timestamp::new(pts, self.time_base).since(self.info.origin).mul_int_round(rate as i64)
    }

    /// The next decoded block, or `None` at the end. A packet that fails to decode comes back
    /// as [`Error::Decode`]; the next call continues after it.
    pub fn next_block(&mut self) -> Result<Option<AudioBlock>> {
        loop {
            if let Some(b) = self.pending.pop_front() {
                return Ok(Some(b));
            }
            let mut frame = ff::frame::Audio::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    if self.edits.is_some() {
                        self.place_with_edits(&frame);
                        continue;
                    }
                    if let Some(block) = self.make_block(&frame) {
                        return Ok(Some(block));
                    }
                    continue;
                }
                Err(ff::Error::Eof) => return Ok(None),
                Err(ff::Error::Other { errno }) if errno == ff::ffi::EAGAIN => {}
                Err(e) => return Err(Error::Decode(e)),
            }
            if self.eof_sent {
                return Ok(None);
            }
            loop {
                self.input.arm();
                // A fresh packet per read: av_read_frame does not unref the packet it fills,
                // so reusing one leaks every video packet skipped here.
                let mut packet = ff::Packet::empty();
                match packet.read(&mut self.input) {
                    Ok(()) => {
                        if packet.stream() == self.stream {
                            match self.decoder.send_packet(&packet) {
                                Ok(()) | Err(ff::Error::Eof) => break,
                                Err(e) => return Err(Error::Decode(e)),
                            }
                        }
                    }
                    Err(ff::Error::Eof) => {
                        self.decoder.send_eof()?;
                        self.eof_sent = true;
                        break;
                    }
                    Err(ff::Error::InvalidData) => return Err(Error::Decode(ff::Error::InvalidData)),
                    Err(e) => return Err(crate::input::map_err(e)),
                }
            }
        }
    }

    /// Positions at project time `time` on this decoder's timeline (0 = its origin), rounded to
    /// the nearest sample (halves upwards; exact when `time` is on the sample grid). Returns the
    /// sample the next block starts at.
    pub fn seek_time(&mut self, time: crate::Time) -> Result<i64> {
        let rate = self.info.rate.max(1);
        let sample = time.snap_to_samples(rate).to_samples(rate).unwrap_or(0);
        self.seek_sample(sample)?;
        Ok(sample)
    }

    /// Positions so that the next block starts exactly at timeline sample `sample` (or at the
    /// first sample after it that exists).
    pub fn seek_sample(&mut self, sample: i64) -> Result<()> {
        let rate = self.info.rate as i64;
        self.pending.clear();
        // Half a second early (codec priming, packet granularity), then trim to the sample.
        let early = Rational::new(sample - rate / 2, rate).unwrap_or(Rational::ZERO);
        let mut at = self.info.origin.time() + early;
        if let Some(segs) = &self.edits {
            // Presentation time → media time: in the segment showing it, or the next one.
            let seg = segs.iter().rev().find(|s| s.pres_start <= at).or(segs.first()).copied();
            if let Some(seg) = seg {
                let into = if at > seg.pres_start { at - seg.pres_start } else { Rational::ZERO };
                at = seg.media_start + into.min(seg.duration);
            }
        }
        let ts = at.checked_div(self.time_base).map(|t| t.mul_int_floor(1)).unwrap_or(i64::MIN / 2);
        self.input.arm();
        let _ = crate::ffi::seek_stream(&mut self.input, self.stream, ts, crate::ffi::SEEK_BACKWARD).or_else(|_| {
            crate::ffi::seek_stream(&mut self.input, self.stream, i64::MIN / 2, crate::ffi::SEEK_BACKWARD)
        });
        self.decoder.flush();
        self.eof_sent = false;
        self.continuing = false;
        self.trim_until = Some(sample);
        Ok(())
    }

    /// Cuts a decoded frame at the edit boundaries and queues each piece at its presentation
    /// position, to the sample.
    fn place_with_edits(&mut self, frame: &ff::frame::Audio) {
        let Some(segs) = self.edits.clone() else { return };
        let channels = frame.channels().max(1);
        let n = frame.samples() as i64;
        let rate = frame.rate().max(1) as i64;
        let m0 = match frame.timestamp().or(frame.pts()) {
            Some(p) => Rational::from_int(p) * self.time_base,
            None => self.next_media,
        };
        self.next_media = m0 + Rational::new(n, rate).unwrap_or(Rational::ZERO);
        let samples = interleave(frame, channels as usize, n as usize);
        let ch = channels as usize;
        let origin = self.info.origin.time();
        for seg in segs {
            // Frame samples [i0, i1) fall in this segment's media range.
            let lo = Rational::from_int(rate) * (seg.media_start - m0);
            let hi = Rational::from_int(rate) * (seg.media_start + seg.duration - m0);
            let i0 = lo.mul_int_round(1).clamp(0, n);
            let i1 = hi.mul_int_round(1).clamp(0, n);
            if i1 <= i0 {
                continue;
            }
            let media_i0 = m0 + Rational::new(i0, rate).unwrap_or(Rational::ZERO);
            let pres = seg.pres_start + (media_i0 - seg.media_start);
            let first = (pres - origin).mul_int_round(rate);
            let mut block = AudioBlock {
                samples: samples[i0 as usize * ch..i1 as usize * ch].to_vec(),
                channels,
                rate: rate as u32,
                first_sample: first,
            };
            if let Some(t) = self.trim_until {
                let end = first + (i1 - i0);
                if end <= t {
                    continue;
                }
                if first < t {
                    block.samples.drain(..(t - first) as usize * ch);
                    block.first_sample = t;
                }
            }
            self.pending.push_back(block);
        }
        if !self.pending.is_empty() {
            self.trim_until = None;
        }
    }

    fn make_block(&mut self, frame: &ff::frame::Audio) -> Option<AudioBlock> {
        let channels = frame.channels().max(1);
        let n = frame.samples();
        let rate = frame.rate().max(1);
        let first = match frame.timestamp().or(frame.pts()) {
            // A container whose timestamps are coarser than a sample (Matroska's 1 ms ticks are
            // 48 samples at 48 kHz) rounds each packet's position: a block within one tick of
            // where the previous one ended is contiguous with it, not a gap or an overlap.
            Some(p) => {
                let at = self.sample_of(p, rate);
                let tick = (self.time_base * Rational::from_int(rate as i64)).mul_int_round(1).max(1);
                if self.continuing && tick > 1 && (at - self.next_sample).abs() <= tick { self.next_sample } else { at }
            }
            None => self.next_sample,
        };
        self.continuing = true;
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
