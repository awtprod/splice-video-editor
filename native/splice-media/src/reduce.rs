//! Pictures at a half or a quarter of their size, for a monitor that plays at a reduced
//! resolution. Every sample is the mean of the 2×2 or 4×4 samples it covers, in the decoder's own
//! format, made by the thread that decodes: what follows (the frame cache, the copy to the GPU,
//! the composite) then handles a quarter or a sixteenth of the bytes.
//!
//! A reduced [`crate::VideoFrame`] says so ([`crate::VideoFrame::halvings`],
//! [`crate::VideoFrame::full`]), so whoever draws it places it exactly where the whole picture
//! would be.

use ffmpeg_next as ff;

use crate::frame::{CpuPicture, PixelLayout};
use crate::{Error, Result, ffi};

/// Pictures are not reduced below this many samples on their longer side.
pub const MIN_SIDE: u32 = 480;
/// Most times a picture is halved.
pub const MAX_HALVINGS: u8 = 2;

/// How many times a `w`×`h` picture is halved when `asked` for: fewer for a small one.
pub fn halvings(w: u32, h: u32, asked: u8) -> u8 {
    let mut n = asked.min(MAX_HALVINGS);
    while n > 0 && w.max(h).div_ceil(1 << n) < MIN_SIDE {
        n -= 1;
    }
    n
}

/// `picture` (`w`×`h`, in `format`) halved `n` times (1 or 2) into a pooled buffer.
pub(crate) fn reduce(
    picture: &CpuPicture,
    layout: &PixelLayout,
    format: ff::format::Pixel,
    (w, h): (u32, u32),
    n: u8,
) -> Result<ff::frame::Video> {
    let mut out = ffi::frame_pool(format, w.div_ceil(1 << n), h.div_ceil(1 << n))
        .map_err(Error::Decode)?
        .get()
        .map_err(Error::Decode)?;
    let by = 1u32 << n;
    for (i, pl) in layout.planes.iter().enumerate() {
        let short = || Error::Unsupported(format!("plane {i} of a {w}×{h} frame is missing"));
        let src = picture.plane(i).ok_or_else(short)?;
        let (channels, bytes) = (pl.channels as usize, pl.bytes_per_sample as usize);
        let width = src.width().div_ceil(by) as usize * channels * bytes;
        let stride = out.stride(i);
        let rows = src.height().div_ceil(by);
        let data = out.data_mut(i);
        for (y, dst) in data.chunks_mut(stride.max(1)).take(rows as usize).enumerate() {
            let dst = dst.get_mut(..width).ok_or_else(short)?;
            // Past the last row (an odd height) the last one stands in.
            let row = |k: u32| src.row((y as u32 * by + k).min(src.height() - 1));
            match (bytes, by) {
                (1, 2) => mean8([row(0), row(1)], dst, channels),
                (1, _) => mean8([row(0), row(1), row(2), row(3)], dst, channels),
                (_, 2) => mean16([row(0), row(1)], dst, channels),
                (_, _) => mean16([row(0), row(1), row(2), row(3)], dst, channels),
            }
        }
    }
    Ok(out)
}

/// One row of 8-bit samples from `N` rows, `N`×`N` samples each.
fn mean8<const N: usize>(rows: [&[u8]; N], dst: &mut [u8], channels: usize) {
    if channels == 1 {
        // The whole blocks, in a form the compiler turns into vector code.
        let whole = rows.iter().map(|r| r.len() / N).min().unwrap_or(0).min(dst.len());
        let blocks = rows.map(|r| &r.as_chunks::<N>().0[..whole]);
        for (x, d) in dst[..whole].iter_mut().enumerate() {
            let sum: u16 = blocks.iter().map(|b| b[x].iter().map(|&v| u16::from(v)).sum::<u16>()).sum();
            *d = ((sum + (N * N / 2) as u16) / (N * N) as u16) as u8;
        }
        edge(&rows, whole, dst.len(), 1, |r, x| u32::from(r[x]), |x, v| dst[x] = v as u8);
    } else {
        edge(&rows, 0, dst.len() / channels, channels, |r, x| u32::from(r[x]), |x, v| dst[x] = v as u8);
    }
}

/// As [`mean8`] for samples in 16-bit containers (little endian).
fn mean16<const N: usize>(rows: [&[u8]; N], dst: &mut [u8], channels: usize) {
    let rows = rows.map(|r| r.as_chunks::<2>().0);
    let dst = dst.as_chunks_mut::<2>().0;
    if channels == 1 {
        let whole = rows.iter().map(|r| r.len() / N).min().unwrap_or(0).min(dst.len());
        let blocks = rows.map(|r| &r.as_chunks::<N>().0[..whole]);
        for (x, d) in dst[..whole].iter_mut().enumerate() {
            let sum: u32 =
                blocks.iter().map(|b| b[x].iter().map(|v| u32::from(u16::from_le_bytes(*v))).sum::<u32>()).sum();
            *d = (((sum + (N * N / 2) as u32) / (N * N) as u32) as u16).to_le_bytes();
        }
        edge(
            &rows,
            whole,
            dst.len(),
            1,
            |r, x| u32::from(u16::from_le_bytes(r[x])),
            |x, v| dst[x] = (v as u16).to_le_bytes(),
        );
    } else {
        edge(
            &rows,
            0,
            dst.len() / channels,
            channels,
            |r, x| u32::from(u16::from_le_bytes(r[x])),
            |x, v| dst[x] = (v as u16).to_le_bytes(),
        );
    }
}

/// Positions `from..to` of a row: the last column stands in for what is past it (an odd width),
/// and packed channels are averaged on their own.
fn edge<T, const N: usize>(
    rows: &[&[T]; N],
    from: usize,
    to: usize,
    channels: usize,
    get: impl Fn(&[T], usize) -> u32,
    mut put: impl FnMut(usize, u32),
) {
    for x in from..to {
        for c in 0..channels {
            let mut sum = 0;
            for r in rows {
                let last = (r.len() / channels).saturating_sub(1);
                for k in 0..N {
                    sum += get(r, (x * N + k).min(last) * channels + c);
                }
            }
            put(x * channels + c, (sum + (N * N / 2) as u32) / (N * N) as u32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_pictures_are_reduced_less_or_not_at_all() {
        assert_eq!(halvings(3840, 2160, 2), 2);
        assert_eq!(halvings(1920, 1080, 2), 2);
        assert_eq!(halvings(1080, 1920, 2), 2, "a phone held upright");
        assert_eq!(halvings(1280, 720, 2), 1);
        assert_eq!(halvings(720, 576, 1), 0);
        assert_eq!(halvings(7680, 4320, 9), MAX_HALVINGS);
    }

    #[test]
    fn samples_are_means_with_the_edge_repeated() {
        let mut d = [0u8; 3];
        mean8([&[0, 4, 10, 20, 7], &[4, 8, 30, 40, 9]], &mut d, 1);
        assert_eq!(d, [4, 25, 8]);
        // Two channels side by side (NV12's CbCr) never mix.
        let mut d = [0u8; 4];
        mean8([&[0, 100, 4, 104, 8, 200], &[0, 100, 4, 104, 8, 200]], &mut d, 2);
        assert_eq!(d, [2, 102, 8, 200]);
        let row: Vec<u8> = [1000u16, 1001, 1002, 1005, 60000].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut d = [0u8; 4];
        mean16([&row, &row, &row, &row], &mut d, 1);
        assert_eq!([u16::from_le_bytes([d[0], d[1]]), u16::from_le_bytes([d[2], d[3]])], [1002, 60000]);
    }
}
