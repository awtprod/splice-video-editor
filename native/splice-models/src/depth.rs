//! How far away everything in a picture is, with Depth Anything V2 Small. Pictures in, maps out.
//!
//! The net gives one number a place: larger is nearer, the farthest about 0, on a scale of its own in
//! every picture. It is a *disparity*, which goes with one over the distance.

mod steady;

pub use steady::{Steady, crisp, range};

use crate::{Checked, Error, In, Net};

/// The pack its file is in, and the file.
pub const PACK: &str = "depth";
pub const FILE: &str = "model.onnx";
/// Counts up when the same picture gives something else.
pub const VERSION: u32 = 1;

/// The net sees squares of so many samples.
const PATCH: u32 = 14;
/// The shorter side of what it is given: what it was trained with.
const SHORT: u32 = 518;
/// The longest side, for very wide pictures.
const LONG: u32 = 3 * SHORT;

const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const SPREAD: [f32; 3] = [0.229, 0.224, 0.225];

/// The net.
pub struct Depth(Net);

/// The size the net is given a picture of `width` / `height` = `aspect` in.
pub fn size(aspect: f64) -> (u32, u32) {
    sized(aspect, SHORT)
}

#[doc(hidden)]
pub fn sized(aspect: f64, short: u32) -> (u32, u32) {
    let aspect = if aspect.is_finite() { aspect.clamp(0.01, 100.0) } else { 1.0 };
    let long = f64::from(short) * aspect.max(1.0 / aspect);
    let long = ((long / f64::from(PATCH)).round() as u32 * PATCH).min(LONG);
    if aspect >= 1.0 { (long, short) } else { (short, long) }
}

impl Depth {
    pub fn open(file: &Checked, threads: usize) -> Result<Depth, Error> {
        Ok(Depth(Net::open(file, threads)?))
    }

    /// The disparities of a picture of `width`×`height` samples ([`size`]), three bytes each.
    pub fn of(&self, rgb: &[u8], width: u32, height: u32) -> Result<Vec<f32>, Error> {
        let (w, h) = (width as usize, height as usize);
        let fits = |n: u32| n > 0 && n.is_multiple_of(PATCH) && n <= LONG;
        if !fits(width) || !fits(height) || rgb.len() != 3 * w * h {
            return Err(Error::Model(format!("a picture of {width}×{height} with {} bytes", rgb.len())));
        }
        let mut planes = Vec::with_capacity(rgb.len());
        for c in 0..3 {
            planes.extend(rgb.iter().skip(c).step_by(3).map(|v| (f32::from(*v) / 255.0 - MEAN[c]) / SPREAD[c]));
        }
        let out = self.0.run(&[("pixel_values", In::f32(&planes, &[1, 3, h, w]))], &["predicted_depth"])?;
        let out = out.into_iter().next().map(|o| o.data).unwrap_or_default();
        if out.len() != w * h || out.iter().any(|v| !v.is_finite()) {
            return Err(Error::Model("the depth net gave no map of the picture".into()));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_given_in_whole_squares_and_its_own_shape() {
        assert_eq!(size(16.0 / 9.0), (924, 518));
        assert_eq!(size(9.0 / 16.0), (518, 924));
        assert_eq!(size(1.0), (518, 518));
        for a in [2.39, 0.42, 20.0, 0.0, f64::NAN] {
            let (w, h) = size(a);
            assert!(w % PATCH == 0 && h % PATCH == 0 && w.max(h) <= LONG && w.min(h) == SHORT, "{a}: {w}×{h}");
        }
    }

    /// With the model at hand (`SPLICE_MODELS`: the folder of packs): a floor of tiles that goes away
    /// is nearest at the bottom.
    #[test]
    fn a_floor_goes_away() {
        let Some(all) = std::env::var_os("SPLICE_MODELS") else { return };
        let pack = crate::packs::named(PACK).unwrap();
        let file = pack.checked(all.as_ref(), FILE, &std::sync::atomic::AtomicBool::new(false)).unwrap();
        let net = Depth::open(&file, 4).unwrap();
        let (w, h) = (308, 308);
        let tile = |i: u32| {
            let (x, y) = ((i % w) as f32 / w as f32 - 0.5, (i / w) as f32 / h as f32 - 0.35);
            if y <= 0.01 {
                return [170, 200, 230];
            }
            let odd = ((x / y * 3.0 + 100.0) as i32 + (1.2 / y) as i32) % 2 == 0;
            if odd { [200, 190, 170] } else { [70, 60, 60] }
        };
        let rgb: Vec<u8> = (0..w * h).flat_map(tile).collect();
        let d = net.of(&rgb, w, h).unwrap();
        let row = |y: u32| d[(y * w) as usize..((y + 1) * w) as usize].iter().sum::<f32>() / w as f32;
        let rows = [130, 170, 220, 300].map(row);
        assert!(rows.windows(2).all(|r| r[0] < r[1]) && row(20) < rows[1], "{rows:?}, the sky {}", row(20));
        assert!(net.of(&rgb, w, h - 1).is_err() && net.of(&rgb[3..], w, h).is_err());
    }
}
