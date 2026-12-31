//! A file's pictures for something that looks at them: small, R'G'B' in 8 bits, lying as they are
//! stored. A phone's lie on their side: [`Upright`] turns them for a net that knows the world the
//! right way up, and turns back what it says.

use std::path::Path;
use std::sync::Arc;

use splice_media::{Family, FieldOrder, FrameIndex, Matrix, Range, ScanType, VideoDecoder, VideoFrame, VideoOptions};
use splice_model::Time;

use super::{Data, Map, Shows, Span};

/// A picture, three bytes a sample, by rows. (Its code values as they are in the file: gamma, log
/// or HDR, whatever that has.)
#[derive(Clone, Debug, PartialEq)]
pub struct Rgb {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// How a file's pictures are to be turned to stand upright.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Upright {
    /// It is turned upside down first, as in a mirror below it. (A mirrored file's angle is that of its
    /// picture's horizontal, which this leaves as it is.)
    pub mirrored: bool,
    /// Then it is turned so many quarters against the clock.
    pub quarters: u8,
}

impl Upright {
    fn of(o: splice_media::Orientation) -> Upright {
        Upright { mirrored: o.hflip, quarters: (o.rotation_ccw / 90.0).round().rem_euclid(4.0) as u8 }
    }

    /// The width and height of a stored picture of that size, once it is upright. (And back.)
    pub fn size(self, (w, h): (u32, u32)) -> (u32, u32) {
        if self.quarters % 2 == 1 { (h, w) } else { (w, h) }
    }

    /// Where a place of the upright picture is in the stored one (samples; both of its size).
    fn stored(self, x: usize, y: usize, (w, h): (usize, usize)) -> (usize, usize) {
        let (x, y) = match self.quarters {
            0 => (x, y),
            1 => (w - 1 - y, x),
            2 => (w - 1 - x, h - 1 - y),
            _ => (y, h - 1 - x),
        };
        (x, if self.mirrored { h - 1 - y } else { y })
    }

    /// Where a place of the stored picture is in the upright one (fractions of width and height).
    pub fn place(self, (x, y): (f32, f32)) -> (f32, f32) {
        let y = if self.mirrored { 1.0 - y } else { y };
        match self.quarters {
            0 => (x, y),
            1 => (y, 1.0 - x),
            2 => (1.0 - x, 1.0 - y),
            _ => (1.0 - y, x),
        }
    }

    /// A stored picture, upright.
    pub fn turned(self, p: &Rgb) -> Rgb {
        let (width, height) = self.size((p.width, p.height));
        let size = (p.width as usize, p.height as usize);
        let mut data = Vec::with_capacity(p.data.len());
        for y in 0..height as usize {
            for x in 0..width as usize {
                let (x, y) = self.stored(x, y, size);
                data.extend_from_slice(&p.data[3 * (y * size.0 + x)..][..3]);
            }
        }
        Rgb { width, height, data }
    }

    /// The map of the upright picture as it is kept: lying as the stored one.
    pub fn back(self, map: &Map) -> Map {
        let size = (map.width, map.height);
        let data = match &map.data {
            Data::Depth(d) => Data::Depth(self.back_values(d, size)),
            Data::Subject(d) => Data::Subject(self.back_values(d, size)),
        };
        let (width, height) = self.size(size);
        Map { width, height, data }
    }

    /// Values of the upright picture of `size`, one a sample, in the stored picture's order.
    pub fn back_values<T: Copy + Default>(self, d: &[T], size: (u32, u32)) -> Vec<T> {
        let (width, height) = self.size(size);
        let (w, to) = (size.0 as usize, (width as usize, height as usize));
        let mut out = vec![T::default(); d.len()];
        for (i, v) in d.iter().enumerate() {
            let (x, y) = self.stored(i % w, i / w, to);
            out[y * to.0 + x] = *v;
        }
        out
    }
}

/// A file being read.
pub struct Frames {
    decoder: VideoDecoder,
    index: Arc<FrameIndex>,
    start: Time,
    /// The frame the decoder gives next.
    next: usize,
    /// The whole picture's size and display aspect; the size of what it decodes.
    pub size: (u32, u32),
    pub aspect: f64,
    /// How its pictures stand upright.
    pub upright: Upright,
    decoded: (u32, u32),
}

impl Frames {
    /// Opens `path` (the file itself, not a proxy) for pictures of about `wide` samples across: no
    /// more is decoded than is needed for that.
    pub fn open(path: &Path, wide: u32) -> Result<Frames, String> {
        let failed = |e: String| format!("{}: {e}", path.display());
        if splice_raw::vendor::detect(path).is_some() {
            return Err(super::RAW.into());
        }
        // (Half the machine's threads: something may be playing.)
        let threads = Some(VideoOptions::threads_for(2));
        let open = |reduce| {
            let options = VideoOptions { threads, reduce, ..Default::default() };
            let mut d = VideoDecoder::open(path, &options).map_err(|e| failed(e.to_string()))?;
            if d.index().is_empty() {
                return Err(failed("it has no pictures".into()));
            }
            let frame = d.seek_frame(0).map_err(|e| failed(e.to_string()))?;
            Ok((d, frame))
        };
        let (mut decoder, mut frame) = open(0)?;
        let interlaced = matches!(frame.scan, ScanType::Interlaced(_));
        let halvings = (frame.width / wide.max(1)).max(1).ilog2().min(splice_media::reduce::MAX_HALVINGS.into()) as u8;
        // (Halving mixes the fields.)
        if halvings > 0 && !interlaced {
            (decoder, frame) = open(halvings)?;
        }
        let par = frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
        let (w, h) = frame.full;
        Ok(Frames {
            index: decoder.index().clone(),
            start: decoder.info().start_offset.to_time_nearest().unwrap_or(Time::ZERO),
            upright: Upright::of(decoder.info().orientation),
            decoder,
            next: 1,
            size: (w, h),
            aspect: f64::from(w) * par / f64::from(h.max(1)),
            decoded: (frame.width, frame.height),
        })
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// The first and last frame that is shown.
    pub fn shown(&self, by: &Shows) -> (usize, usize) {
        let all = by.times(None).map(|t| super::number(&self.index, self.start, t));
        all.fold((usize::MAX, 0), |(a, b), n| (a.min(n), b.max(n)))
    }

    /// The frame a click is in ([`super::click_time`]).
    pub fn at(&self, time: i64) -> usize {
        super::number(&self.index, self.start, (splice_model::track::time_of(time), false))
    }

    /// The times at which frame `n` is shown.
    pub fn span(&self, n: usize) -> Span {
        super::span(&self.index, self.start, n)
    }

    /// Frame `n`, `width`×`height` samples of it.
    pub fn read(&mut self, n: usize, width: u32, height: u32) -> Result<Rgb, String> {
        let mut frame = None;
        if self.next == n {
            frame = self.decoder.next_frame().map_err(|e| e.to_string())?.filter(|f| f.frame_number == n as u64);
        }
        let frame = match frame {
            Some(f) => f,
            None => self.decoder.seek_frame(n as u64).map_err(|e| e.to_string())?,
        };
        self.next = n + 1;
        // A file whose pictures change size part-way is done up to there, not across.
        if (frame.width, frame.height) != self.decoded {
            return Err("the picture changes size here".into());
        }
        rgb(&frame, width, height)
    }
}

/// `frame` made `width`×`height`: each sample is the mean of what it covers (or, of a smaller
/// frame, lies between its samples).
pub(super) fn rgb(frame: &VideoFrame, width: u32, height: u32) -> Result<Rgb, String> {
    let frame = &frame.to_cpu().map_err(|e| e.to_string())?;
    let (w, h) = (width as usize, height as usize);
    let layout = &frame.layout;
    let colour = &frame.color;
    let gbr = layout.family == Family::Yuv && colour.matrix == Matrix::Rgb;
    let grey = layout.family == Family::Gray;
    // The components that make R, G and B (or Y, Cb and Cr).
    let which = if gbr {
        [2, 0, 1]
    } else if grey {
        [0; 3]
    } else {
        [0, 1, 2]
    };
    let yuv = layout.family == Family::Yuv && !gbr;
    let mut channels = [Vec::new(), Vec::new(), Vec::new()];
    let unread = || "its pictures cannot be read here".to_string();
    for (k, (out, c)) in channels.iter_mut().zip(which).enumerate() {
        if grey && k > 0 {
            continue;
        }
        let c = *layout.components.get(c).ok_or_else(unread)?;
        *out = plane(frame, c, w, h).ok_or_else(unread)?;
        let most = ((1u64 << c.depth) - 1) as f32;
        let unit = 2f32.powi(i32::from(c.depth) - 8);
        let chroma = yuv && k > 0;
        let (zero, one) = match (colour.range, chroma) {
            (Range::Limited, false) => (16.0 * unit, 219.0 * unit),
            (Range::Limited, true) => (128.0 * unit, 224.0 * unit),
            (Range::Full, false) => (0.0, most),
            (Range::Full, true) => (128.0 * unit, most),
        };
        out.iter_mut().for_each(|v| *v = (*v - zero) / one);
    }
    let (kr, kb) = colour.matrix.coefficients().unwrap_or((0.2126, 0.0722));
    let (kr, kb) = (kr as f32, kb as f32);
    let byte = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    let mut data = Vec::with_capacity(3 * w * h);
    for i in 0..w * h {
        let a = channels[0][i];
        data.extend(if grey {
            [byte(a); 3]
        } else {
            let (b, c) = (channels[1][i], channels[2][i]);
            if yuv {
                let (red, blue) = (a + 2.0 * (1.0 - kr) * c, a + 2.0 * (1.0 - kb) * b);
                [red, (a - kr * red - kb * blue) / (1.0 - kr - kb), blue].map(byte)
            } else {
                [a, b, c].map(byte)
            }
        });
    }
    Ok(Rgb { width, height, data })
}

/// Which samples of `n` each of `to` covers, and how much of each.
fn covers(n: usize, to: usize) -> Vec<(usize, Vec<f32>)> {
    let by = n as f64 / to as f64;
    let one = |i: usize| {
        if by <= 1.0 {
            // Between the middles of two.
            let at = ((i as f64 + 0.5) * by - 0.5).clamp(0.0, (n - 1) as f64);
            let first = (at as usize).min(n.saturating_sub(2));
            let part = (at - first as f64) as f32;
            return (first, if n > 1 { vec![1.0 - part, part] } else { vec![1.0] });
        }
        let (a, b) = (i as f64 * by, ((i + 1) as f64 * by).min(n as f64));
        let last = (b.ceil() as usize).min(n);
        let first = (a as usize).min(last - 1);
        let much = |k: usize| (((k + 1) as f64).min(b) - (k as f64).max(a)).max(0.0) / (b - a);
        (first, (first..last).map(|k| much(k) as f32).collect())
    };
    (0..to).map(one).collect()
}

/// One component of a picture, `w`×`h` samples of it.
fn plane(frame: &VideoFrame, c: splice_media::Component, w: usize, h: usize) -> Option<Vec<f32>> {
    let layout = frame.layout.planes.get(c.plane as usize)?;
    let plane = frame.plane(c.plane as usize)?;
    let (pw, ph) =
        (frame.width.div_ceil(1 << layout.log2_w) as usize, frame.height.div_ceil(1 << layout.log2_h) as usize);
    // Of an interlaced frame the rows of the field that is shown first.
    let field = match frame.scan {
        ScanType::Interlaced(FieldOrder::TopFirst) if ph > 1 => Some(0),
        ScanType::Interlaced(FieldOrder::BottomFirst) if ph > 1 => Some(1),
        _ => None,
    };
    let (rows, row_of): (usize, Box<dyn Fn(usize) -> usize>) = match field {
        Some(f) => ((ph - f).div_ceil(2), Box::new(move |y| 2 * y + f)),
        None => (ph, Box::new(|y| y)),
    };
    let (across, down) = (covers(pw, w), covers(rows, h));
    let (step, at) = (layout.channels as usize, c.channel as usize);
    let (bytes, shift, mask) = (layout.bytes_per_sample as usize, c.shift, (1u32 << c.depth) - 1);
    let mut lines: std::collections::VecDeque<(usize, Vec<f32>)> = Default::default();
    let mut out = vec![0f32; w * h];
    for (row, (first, much)) in out.chunks_mut(w).zip(&down) {
        while lines.front().is_some_and(|(y, _)| y < first) {
            lines.pop_front();
        }
        for (k, much) in much.iter().enumerate() {
            let y = first + k;
            if lines.back().is_none_or(|(last, _)| *last < y) {
                let data = plane.row(row_of(y) as u32);
                let one = |x: usize| -> Option<f32> {
                    let i = (x * step + at) * bytes;
                    let raw = match bytes {
                        2 => u32::from(u16::from_le_bytes([*data.get(i)?, *data.get(i + 1)?])),
                        _ => u32::from(*data.get(i)?),
                    };
                    Some(((raw >> shift) & mask) as f32)
                };
                let line: Option<Vec<f32>> = across
                    .iter()
                    .map(|(x, much)| much.iter().enumerate().try_fold(0.0, |s, (k, m)| Some(s + one(x + k)? * m)))
                    .collect();
                lines.push_back((y, line?));
            }
            let (_, line) = lines.iter().find(|(l, _)| *l == y)?;
            row.iter_mut().zip(line).for_each(|(o, v)| *o += v * much);
        }
    }
    Some(out)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The index of a file with these pictures, on a clock that counts `clock` in a second.
    pub fn index(clock: i64, pts: Vec<i64>) -> FrameIndex {
        FrameIndex {
            pts,
            covered: Vec::new(),
            keyframes: Vec::new(),
            time_base: splice_media::Rational::new(1, clock).unwrap(),
            missing_timestamps: 0,
            leading_dropped: 0,
            numbering: splice_media::Numbering::OutputOrder,
            source: splice_media::IndexSource::Container,
            build_time: Default::default(),
            cached: false,
            packet_pictures: Vec::new(),
            packet_marks: Default::default(),
            early: Vec::new(),
        }
    }

    #[test]
    fn a_picture_is_turned_upright_and_its_map_back() {
        // A picture of three by two, by its samples' numbers.
        let stored = Rgb { width: 3, height: 2, data: (0..6).flat_map(|i| [i; 3]).collect() };
        let numbers = |p: &Rgb| p.data.chunks(3).map(|c| c[0]).collect::<Vec<_>>();
        let of = |rotation_ccw: f64, hflip: bool| Upright::of(splice_media::Orientation { rotation_ccw, hflip });
        for (upright, size, want) in [
            (of(0.0, false), (3, 2), [0, 1, 2, 3, 4, 5]),
            (of(90.0, false), (2, 3), [2, 5, 1, 4, 0, 3]),
            (of(180.0, false), (3, 2), [5, 4, 3, 2, 1, 0]),
            (of(-90.0, false), (2, 3), [3, 0, 4, 1, 5, 2]),
            (of(0.0, true), (3, 2), [3, 4, 5, 0, 1, 2]),
            (of(90.0, true), (2, 3), [5, 2, 4, 1, 3, 0]),
        ] {
            let p = upright.turned(&stored);
            assert_eq!(((p.width, p.height), numbers(&p)), (size, want.to_vec()), "{upright:?}");
            assert_eq!(upright.size((3, 2)), size);
            let seen = Map { width: size.0, height: size.1, data: Data::Subject(numbers(&p)) };
            let back = upright.back(&seen);
            assert_eq!((back.width, back.height, back.data), (3, 2, Data::Subject((0..6).collect())), "{upright:?}");
        }
    }
}
