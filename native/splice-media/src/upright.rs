//! Pictures the right way up. A phone stores what it films as its sensor lies and says in the file
//! how that is to be turned (the display matrix). The decoder turns each picture as it comes out, in
//! its own format and without loss: nothing that follows (the monitors, the export, masks, what
//! follows and measures pictures, proxies) ever sees one that lies on its side.
//!
//! Only quarter turns are done, mirrored or not: no camera says anything else. What is left to do of
//! another angle is in [`crate::VideoFrame::orientation`].

use ffmpeg_next as ff;

use crate::color::ChromaLocation;
use crate::frame::{Border, CpuPicture, FieldOrder, Orientation, PixelLayout, ScanType};
use crate::{Error, Result, ffi};

/// How a file's pictures are turned to stand upright.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Turn {
    /// They are turned upside down first, as in a mirror below them. (A mirrored file's angle is that
    /// of its picture's horizontal, which this leaves as it is.)
    mirrored: bool,
    /// Then they are turned so many quarters against the clock.
    quarters: u8,
}

/// Most a file's angle is off a quarter, degrees (it is kept in 16.16 fixed point).
const NEAR: f64 = 0.01;
/// Samples on a side of the blocks a picture is turned in (they fit the processor's first cache).
const BLOCK: usize = 32;
/// Pictures of at least so many bytes are turned by [`THREADS`] threads.
const LARGE: usize = 2 << 20;
const THREADS: usize = 4;

impl Turn {
    /// `None`: they stand upright as they are, or are not turned by quarters.
    pub fn of(o: Orientation) -> Option<Turn> {
        let quarters = (o.rotation_ccw / 90.0).round();
        let turn = Turn { mirrored: o.hflip, quarters: quarters.rem_euclid(4.0) as u8 };
        ((o.rotation_ccw - quarters * 90.0).abs() < NEAR && turn != Turn::default()).then_some(turn)
    }

    /// Width and height change places.
    fn on_side(self) -> bool {
        self.quarters % 2 == 1
    }

    /// The size of a stored picture once it stands upright.
    pub fn size(self, (w, h): (u32, u32)) -> (u32, u32) {
        if self.on_side() { (h, w) } else { (w, h) }
    }

    /// The width of a sample against its height, once it is turned.
    pub fn aspect(self, a: crate::Rational) -> crate::Rational {
        if self.on_side() { a.recip().unwrap_or(a) } else { a }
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

    /// Where the chroma samples lie. (Of a picture with an odd side they are a pixel off, if it is
    /// turned about that side.)
    pub fn chroma(self, c: ChromaLocation) -> ChromaLocation {
        ChromaLocation::at(self.place(c.offsets()))
    }

    pub fn border(self, b: Border) -> Border {
        let (top, bottom) = if self.mirrored { (b.bottom, b.top) } else { (b.top, b.bottom) };
        // (Against the clock: the right side goes up.)
        let sides = [top, b.right, bottom, b.left];
        let at = |i: usize| sides[(i + usize::from(self.quarters)) % 4];
        Border { top: at(0), right: at(1), bottom: at(2), left: at(3) }
    }

    /// The rows of an interlaced picture that lies on its side are columns now: there are no fields.
    pub fn scan(self, s: ScanType) -> ScanType {
        let over = self.mirrored != (self.quarters == 2);
        match s {
            ScanType::Interlaced(_) if self.on_side() => ScanType::Progressive,
            ScanType::Interlaced(o) if over => ScanType::Interlaced(match o {
                FieldOrder::TopFirst => FieldOrder::BottomFirst,
                FieldOrder::BottomFirst => FieldOrder::TopFirst,
            }),
            ScanType::Field { top } if over => ScanType::Field { top: !top },
            s => s,
        }
    }

    /// The format of a turned picture: with chroma of half the width it is of half the height then.
    /// `None`: there is no such format.
    pub fn format(self, format: ff::format::Pixel, layout: &PixelLayout) -> Option<ff::format::Pixel> {
        use ff::format::Pixel as P;
        if !self.on_side() || layout.log2_chroma_w == layout.log2_chroma_h {
            return Some(format);
        }
        Some(match format {
            P::YUV422P => P::YUV440P,
            P::YUVJ422P => P::YUVJ440P,
            P::YUV422P10LE => P::YUV440P10LE,
            P::YUV422P12LE => P::YUV440P12LE,
            P::YUV440P => P::YUV422P,
            P::YUVJ440P => P::YUVJ422P,
            P::YUV440P10LE => P::YUV422P10LE,
            P::YUV440P12LE => P::YUV422P12LE,
            _ => return None,
        })
    }

    /// `picture` (`size`, laid out as `layout`) upright in a pooled buffer, in `format`.
    pub fn turned(
        self,
        picture: &CpuPicture,
        layout: &PixelLayout,
        format: ff::format::Pixel,
        size: (u32, u32),
    ) -> Result<ff::frame::Video> {
        let (w, h) = self.size(size);
        let mut out = ffi::frame_pool(format, w, h).map_err(Error::Decode)?.get().map_err(Error::Decode)?;
        let threads = if picture.byte_size() >= LARGE { THREADS } else { 1 };
        for (i, pl) in layout.planes.iter().enumerate() {
            let short = || Error::Unsupported(format!("plane {i} of a {}×{} frame is missing", size.0, size.1));
            let src = picture.plane(i).ok_or_else(short)?;
            let sample = usize::from(pl.channels) * usize::from(pl.bytes_per_sample);
            let (sw, sh) = (src.width() as usize, src.height() as usize);
            let (dw, dh) = if self.on_side() { (sh, sw) } else { (sw, sh) };
            let rows: Vec<&[u8]> = (0..src.height()).map(|y| src.row(y)).collect();
            if rows.iter().any(|r| r.len() < sw * sample) {
                return Err(short());
            }
            let stride = out.stride(i);
            let data = out.data_mut(i);
            if stride < dw * sample || data.len() < stride * (dh - 1) + dw * sample {
                return Err(short());
            }
            let plane = Plane { rows: &rows, size: (sw, sh), width: dw, stride };
            // (Whole blocks for each.)
            let per = dh.div_ceil(threads).next_multiple_of(BLOCK);
            let part = |(n, band): (usize, &mut [u8])| {
                let rows = per.min(dh - n * per);
                match sample {
                    1 => self.band::<1>(&plane, n * per, rows, band),
                    2 => self.band::<2>(&plane, n * per, rows, band),
                    4 => self.band::<4>(&plane, n * per, rows, band),
                    _ => self.band::<8>(&plane, n * per, rows, band),
                }
            };
            let bands = data.chunks_mut(stride * per).take(dh.div_ceil(per)).enumerate();
            if threads == 1 {
                bands.for_each(part);
            } else {
                std::thread::scope(|s| bands.for_each(|b| _ = s.spawn(|| part(b))));
            }
        }
        Ok(out)
    }

    /// Rows `from..from + rows` of an upright plane whose samples are `N` bytes.
    fn band<const N: usize>(self, p: &Plane<'_>, from: usize, rows: usize, out: &mut [u8]) {
        let (w, h) = p.size;
        // Where the upright picture's sample 0 is in the stored one, and which way a step across and
        // a step down lead there.
        let flip = |(x, y): (usize, usize)| (x, if self.mirrored { h - 1 - y } else { y });
        let at = |x: usize, y: usize| {
            flip(match self.quarters {
                0 => (x, y),
                1 => (w - 1 - y, x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (y, h - 1 - x),
            })
        };
        for top in (0..rows).step_by(BLOCK) {
            for left in (0..p.width).step_by(BLOCK) {
                let right = (left + BLOCK).min(p.width);
                for y in top..(top + BLOCK).min(rows) {
                    let to = out[y * p.stride..][left * N..right * N].as_chunks_mut::<N>().0;
                    if self.on_side() {
                        for (x, to) in (left..right).zip(to) {
                            let (sx, sy) = at(x, from + y);
                            to.copy_from_slice(&p.rows[sy][sx * N..][..N]);
                        }
                        continue;
                    }
                    let (sx, sy) = at(left, from + y);
                    let row = p.rows[sy].as_chunks::<N>().0;
                    if self.quarters == 0 {
                        to.copy_from_slice(&row[left..right]);
                    } else {
                        for (to, from) in to.iter_mut().zip(row[..=sx].iter().rev()) {
                            *to = *from;
                        }
                    }
                }
            }
        }
    }
}

/// A plane of the stored picture, and what it is written to.
struct Plane<'a> {
    rows: &'a [&'a [u8]],
    size: (usize, usize),
    /// Samples across the upright one, and the bytes from one row of it to the next.
    width: usize,
    stride: usize,
}
