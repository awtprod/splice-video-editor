//! Where a layer lands: fit, scale, rotation and position as one affine map from source pixels
//! to output pixels, following the reference export's integer geometry at sequence size.
//!
//! The reference (`render_movie.py` `_fit_picture`, `_transform`):
//!
//! 1. **Fit** inside the frame (contain), both sides rounded down to even:
//!    `fw = even(min(W, round(H·iw/ih)))`, `fh = even(min(H, round(W·ih/iw)))`, centred with the
//!    left offset rounded down to even (4:2:2 chroma) and the top one down to a whole pixel.
//! 2. **Scale** the frame-sized layer to `even(W·s) × even(H·s)` about its centre.
//! 3. **Rotate** clockwise about the layer's centre.
//! 4. **Position**: the layer's left edge at `trunc((W − sw)/2 + W·x/100)` rounded down to even,
//!    its top at `trunc((H − sh)/2 + H·y/100)`.
//!
//! The engine keeps those integers (so edges land on the same pixels) but resamples once, from
//! the source straight to the output, instead of the reference's chain of scalers. A source's
//! pixel aspect ratio is honoured (the reference treats every source as square; see the
//! architecture document's divergences). When the output is not the sequence size (a monitor),
//! the map is scaled to it.

use splice_render::Affine;

use crate::plan::{CropValues, TransformValues};

fn even_floor(v: f64) -> f64 {
    (v / 2.0).floor() * 2.0
}

fn trunc_even(v: f64) -> f64 {
    // C's (int) cast, then `& ~1` (two's complement: down to even).
    let i = v.trunc() as i64;
    (i & !1) as f64
}

/// The fitted picture's size and offset inside a `w`×`h` frame, for a `iw`×`ih` source whose
/// samples are `par` wide (1 for square).
pub fn fit(iw: u32, ih: u32, par: f64, w: u32, h: u32) -> (f64, f64, f64, f64) {
    let (w, h) = (w as f64, h as f64);
    let dw = iw as f64 * par;
    let ih = ih as f64;
    let fw = even_floor(w.min((h * dw / ih).round())).max(2.0);
    let fh = even_floor(h.min((w * ih / dw).round())).max(2.0);
    let px = even_floor((w - fw) / 2.0);
    let py = ((h - fh) / 2.0).floor();
    (fw, fh, px, py)
}

/// The map from source pixels of an `iw`×`ih` picture to output pixels of an `ow`×`oh` target
/// showing a `w`×`h` sequence.
#[allow(clippy::too_many_arguments)]
pub fn layer_affine(iw: u32, ih: u32, par: f64, w: u32, h: u32, t: &TransformValues, ow: u32, oh: u32) -> Affine {
    let (fw, fh, px, py) = fit(iw, ih, par, w, h);
    let (wf, hf) = (w as f64, h as f64);
    // Source → fitted picture inside the frame-sized layer.
    let to_layer = Affine::scale(fw / iw as f64, fh / ih as f64).then(Affine::translate(px, py));
    let s = if t.scale.is_finite() { t.scale.clamp(0.01, 100.0) } else { 1.0 };
    let sw = (even_floor(wf * s)).max(2.0);
    let sh = (even_floor(hf * s)).max(2.0);
    let scaled = to_layer.then(Affine::scale(sw / wf, sh / hf));
    let dx = if t.x.is_finite() { t.x } else { 0.0 } * wf / 100.0;
    let dy = if t.y.is_finite() { t.y } else { 0.0 } * hf / 100.0;
    let placed = if t.rotation == 0.0 || !t.rotation.is_finite() {
        let ox = trunc_even((wf - sw) / 2.0 + dx);
        let oy = ((hf - sh) / 2.0 + dy).trunc();
        scaled.then(Affine::translate(ox, oy))
    } else {
        // About the scaled layer's centre, which lands at the frame centre plus the offset.
        let cx = trunc_even(wf / 2.0 + dx);
        let cy = (hf / 2.0 + dy).trunc();
        scaled
            .then(Affine::translate(-sw / 2.0, -sh / 2.0))
            .then(Affine::rotate(-t.rotation))
            .then(Affine::translate(cx, cy))
    };
    placed.then(output_map(w, h, ow, oh))
}

/// The map from source pixels to the sequence's for a picture that goes along with something
/// ([`crate::follow`]): not to whole pixels, as [`layer_affine`] puts one that the user placed.
pub fn moved_affine(iw: u32, ih: u32, par: f64, w: u32, h: u32, t: &TransformValues) -> Affine {
    let (fw, fh, px, py) = fit(iw, ih, par, w, h);
    Affine::scale(fw / f64::from(iw), fh / f64::from(ih)).then(Affine::translate(px, py)).then(title_affine(w, h, t))
}

/// Where a title's frame lands in the sequence's: scaled and turned about its centre, then moved.
/// Not to whole pixels, as a picture is: slow type that steps is seen to.
pub fn title_affine(w: u32, h: u32, t: &TransformValues) -> Affine {
    let finite = |v: f64, d: f64| if v.is_finite() { v } else { d };
    let (scale, turn) = (finite(t.scale, 1.0).clamp(0.01, 100.0), finite(t.rotation, 0.0));
    let (dx, dy) = (finite(t.x, 0.0) * f64::from(w) / 100.0, finite(t.y, 0.0) * f64::from(h) / 100.0);
    if scale == 1.0 && turn == 0.0 {
        return Affine::translate(dx, dy);
    }
    let (cx, cy) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
    Affine::translate(-cx, -cy)
        .then(Affine::scale(scale, scale))
        .then(Affine::rotate(-turn))
        .then(Affine::translate(cx + dx, cy + dy))
}

/// The map from sequence pixels to the output: identity at sequence size, else the sequence
/// frame fitted (centred) in the output.
pub fn output_map(w: u32, h: u32, ow: u32, oh: u32) -> Affine {
    if (w, h) == (ow, oh) {
        return Affine::IDENTITY;
    }
    Affine::fit(w, h, 1.0, ow, oh)
}

/// A crop as a rectangle in source pixels.
pub fn crop_rect(iw: u32, ih: u32, c: &CropValues) -> splice_render::Rect {
    let (w, h) = (iw as f64, ih as f64);
    splice_render::Rect { x0: c.left * w, y0: c.top * h, x1: (1.0 - c.right) * w, y1: (1.0 - c.bottom) * h }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_matches_the_reference_integers() {
        assert_eq!(fit(1920, 1080, 1.0, 1920, 1080), (1920.0, 1080.0, 0.0, 0.0));
        assert_eq!(fit(1280, 720, 1.0, 1920, 1080), (1920.0, 1080.0, 0.0, 0.0));
        // 4:3 pillarboxed: 1440 wide, 240 each side.
        assert_eq!(fit(640, 480, 1.0, 1920, 1080), (1440.0, 1080.0, 240.0, 0.0));
        // Odd results go down to even; the offset to even.
        let (fw, fh, px, _) = fit(1000, 750, 1.0, 1918, 1080);
        assert_eq!((fw, fh, px), (1440.0, 1080.0, 238.0));
        // Letterboxed 2.39:1.
        let (fw, fh, px, py) = fit(2048, 858, 1.0, 1920, 1080);
        assert_eq!((fw, fh, px, py), (1920.0, 804.0, 0.0, 138.0));
    }

    #[test]
    fn scale_and_position_land_on_whole_pixels() {
        let t = TransformValues { scale: 0.5, x: 10.0, y: -10.0, rotation: 0.0 };
        let a = layer_affine(1920, 1080, 1.0, 1920, 1080, &t, 1920, 1080);
        // 960×540 layer at (480 + 192, 270 − 108).
        assert_eq!(a.apply(0.0, 0.0), (672.0, 162.0));
        assert_eq!(a.apply(1920.0, 1080.0), (672.0 + 960.0, 162.0 + 540.0));
        // Negative offsets truncate towards zero, then round down to even.
        let t = TransformValues { scale: 1.0, x: -0.05, y: 0.0, rotation: 0.0 };
        let a = layer_affine(1920, 1080, 1.0, 1920, 1080, &t, 1920, 1080);
        assert_eq!(a.apply(0.0, 0.0).0, 0.0);
        let t = TransformValues { scale: 1.0, x: -0.1, y: 0.0, rotation: 0.0 };
        let a = layer_affine(1920, 1080, 1.0, 1920, 1080, &t, 1920, 1080);
        assert_eq!(a.apply(0.0, 0.0).0, -2.0);
    }

    #[test]
    fn rotation_is_clockwise_about_the_centre() {
        let t = TransformValues { scale: 1.0, x: 0.0, y: 0.0, rotation: 90.0 };
        let a = layer_affine(1920, 1080, 1.0, 1920, 1080, &t, 1920, 1080);
        let (cx, cy) = a.apply(960.0, 540.0);
        assert!((cx - 960.0).abs() < 1e-9 && (cy - 540.0).abs() < 1e-9);
        // The top-left corner goes to the top-right of the rotated picture (clockwise).
        let (x, y) = a.apply(0.0, 0.0);
        assert!((x - (960.0 + 540.0)).abs() < 1e-9 && (y - (540.0 - 960.0)).abs() < 1e-9, "{x} {y}");
    }

    #[test]
    fn monitor_output_scales_the_whole_frame() {
        let a = layer_affine(1920, 1080, 1.0, 1920, 1080, &TransformValues::IDENTITY, 960, 540);
        assert_eq!(a.apply(1920.0, 1080.0), (960.0, 540.0));
    }
}
