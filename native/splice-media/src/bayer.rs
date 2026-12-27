//! Bayer pictures from FFmpeg: Apple ProRes RAW (FFmpeg's `prores_raw` decoder), which Splice
//! develops on the GPU as the reference develops it (`raw_decode._decode_prores_raw`). The
//! frame layouts the rest of this crate handles exclude Bayer formats on purpose; this is the
//! one path that reads them, into plain 16-bit planes.

use std::path::Path;

use ffmpeg_next as ff;

use crate::input::InputOptions;
use crate::video::ThreadKind;
use crate::{Error, Result};

/// One decoded Bayer picture.
#[derive(Clone, Debug)]
pub struct BayerFrame {
    pub width: u32,
    pub height: u32,
    /// Colour at each 2×2 position: 0 R, 1 G, 2 B.
    pub cfa: [u8; 4],
    /// `width × height` 16-bit samples, row-major.
    pub data: Vec<u16>,
    /// The frame's number from the start of the stream.
    pub frame_number: u64,
}

/// What a Bayer stream holds.
#[derive(Clone, Debug)]
pub struct BayerInfo {
    pub width: u32,
    pub height: u32,
    /// Frames per second.
    pub rate: (i32, i32),
    pub frames: u64,
}

fn cfa_of(p: ff::format::Pixel) -> Option<[u8; 4]> {
    use ff::format::Pixel as P;
    Some(match p {
        P::BAYER_RGGB16LE | P::BAYER_RGGB16BE | P::BAYER_RGGB8 => [0, 1, 1, 2],
        P::BAYER_BGGR16LE | P::BAYER_BGGR16BE | P::BAYER_BGGR8 => [2, 1, 1, 0],
        P::BAYER_GRBG16LE | P::BAYER_GRBG16BE | P::BAYER_GRBG8 => [1, 0, 2, 1],
        P::BAYER_GBRG16LE | P::BAYER_GBRG16BE | P::BAYER_GBRG8 => [1, 2, 0, 1],
        _ => return None,
    })
}

fn bits_of(p: ff::format::Pixel) -> (usize, bool) {
    use ff::format::Pixel as P;
    match p {
        P::BAYER_RGGB8 | P::BAYER_BGGR8 | P::BAYER_GRBG8 | P::BAYER_GBRG8 => (1, false),
        P::BAYER_RGGB16BE | P::BAYER_BGGR16BE | P::BAYER_GRBG16BE | P::BAYER_GBRG16BE => (2, true),
        _ => (2, false),
    }
}

/// The video stream's size, rate and frame count.
pub fn info(path: &Path) -> Result<BayerInfo> {
    crate::init();
    let input = crate::input::open(path, &InputOptions::default())?;
    let st = input.streams().best(ff::media::Type::Video).ok_or(Error::NoVideo)?;
    let rate = st.avg_frame_rate();
    let rate =
        if rate.numerator() > 0 && rate.denominator() > 0 { (rate.numerator(), rate.denominator()) } else { (24, 1) };
    let params = st.parameters();
    // SAFETY: `params` borrows the stream's codec parameters, valid while `input` lives.
    let (w, h) = unsafe { ((*params.as_ptr()).width, (*params.as_ptr()).height) };
    let frames = if st.frames() > 0 {
        st.frames() as u64
    } else {
        let tb = st.time_base();
        let secs = st.duration() as f64 * tb.numerator() as f64 / tb.denominator().max(1) as f64;
        (secs * rate.0 as f64 / rate.1 as f64).round().max(1.0) as u64
    };
    Ok(BayerInfo { width: w.max(0) as u32, height: h.max(0) as u32, rate, frames })
}

/// Decodes `count` pictures from frame `start` (numbered from the stream's first timestamp at
/// its frame rate).
pub fn decode(path: &Path, start: u64, count: u64) -> Result<Vec<BayerFrame>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    crate::init();
    let mut input = crate::input::open(path, &InputOptions::default())?;
    let (stream, tb, rate, first_pts) = {
        let st = input.streams().best(ff::media::Type::Video).ok_or(Error::NoVideo)?;
        let rate = st.avg_frame_rate();
        let rate =
            if rate.numerator() > 0 { (rate.numerator() as i64, rate.denominator().max(1) as i64) } else { (24, 1) };
        let tb = st.time_base();
        if tb.numerator() <= 0 || tb.denominator() <= 0 {
            return Err(Error::Unsupported("zero time base".into()));
        }
        let first = Some(st.start_time()).filter(|t| *t != ff::ffi::AV_NOPTS_VALUE).unwrap_or(0);
        (st.index(), (tb.numerator() as i64, tb.denominator() as i64), rate, first)
    };
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    let mut decoder = crate::video::open_decoder(&input, stream, None, threads, ThreadKind::Frame, 0, false, false)?;
    // Frame n starts at first_pts + n / rate (in the stream's time base).
    let pts_of =
        |n: i64| first_pts + (n as i128 * rate.1 as i128 * tb.1 as i128 / (rate.0 as i128 * tb.0 as i128)) as i64;
    let number_of = |pts: i64| {
        let t = (pts - first_pts) as i128 * tb.0 as i128 * rate.0 as i128;
        let d = tb.1 as i128 * rate.1 as i128;
        ((t + d / 2) / d).max(0) as u64
    };
    if start > 0 {
        input.arm();
        // Intra-only: the nearest picture at or before the start is the start itself.
        // `seek` takes AV_TIME_BASE (microsecond) units.
        let target = pts_of(start as i64);
        let us = (target as i128 * tb.0 as i128 * 1_000_000 / tb.1 as i128) as i64;
        let _ = input.seek(us, ..us + 1);
        decoder.flush();
    }
    let mut out = Vec::new();
    let mut eof = false;
    loop {
        let mut frame = ff::frame::Video::empty();
        match decoder.receive_frame(&mut frame) {
            Ok(()) => {
                let n = number_of(frame.timestamp().or(frame.pts()).unwrap_or(first_pts));
                if n < start {
                    continue;
                }
                let cfa = cfa_of(frame.format()).ok_or_else(|| {
                    Error::Unsupported(format!(
                        "{:?} is not a Bayer picture (ProRes RAW decodes to Bayer)",
                        frame.format()
                    ))
                })?;
                let (bytes, be) = bits_of(frame.format());
                let (w, h) = (frame.width() as usize, frame.height() as usize);
                let stride = frame.stride(0);
                let plane = frame.data(0);
                let mut data = Vec::with_capacity(w * h);
                for y in 0..h {
                    let row = plane
                        .get(y * stride..y * stride + w * bytes)
                        .ok_or(Error::Unsupported("short Bayer row".into()))?;
                    if bytes == 1 {
                        data.extend(row.iter().map(|&v| (v as u16) << 8 | v as u16));
                    } else {
                        data.extend(row.as_chunks::<2>().0.iter().map(|c| {
                            if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }
                        }));
                    }
                }
                out.push(BayerFrame { width: w as u32, height: h as u32, cfa, data, frame_number: n });
                if out.len() as u64 >= count {
                    return Ok(out);
                }
                continue;
            }
            Err(ff::Error::Eof) => return Ok(out),
            Err(ff::Error::Other { errno }) if errno == ff::ffi::EAGAIN => {}
            Err(e) => return Err(Error::Decode(e)),
        }
        if eof {
            return Ok(out);
        }
        input.arm();
        let mut packet = ff::Packet::empty();
        match packet.read(&mut input) {
            Ok(()) if packet.stream() == stream => {
                decoder.send_packet(&packet).map_err(Error::Decode)?;
            }
            Ok(()) | Err(ff::Error::InvalidData) => {}
            Err(ff::Error::Eof) => {
                let _ = decoder.send_eof();
                eof = true;
            }
            Err(e) => return Err(crate::input::map_err(e)),
        }
    }
}
