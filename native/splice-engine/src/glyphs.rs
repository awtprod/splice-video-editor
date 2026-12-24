//! Glyphs as pixels: outlines rasterised with anti-aliased edges, and the colour pictures of
//! emoji fonts (PNG strikes, and COLR's layered shapes with flat, linear, radial and sweep
//! fills).

use ab_glyph_rasterizer::{Rasterizer, point};
use skrifa::bitmap::{BitmapData, Origin};
use skrifa::color::{Brush, ColorGlyphFormat, ColorPainter, ColorStop, CompositeMode, Extend, Transform};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::types::BoundingBox;
use skrifa::{FontRef, GlyphId, MetadataProvider};

use crate::fonts::LoadedFont;

/// The largest side a colour glyph is drawn at; a larger one is this one enlarged.
const COLOUR_SIDE: usize = 640;
/// The most pixels a picture kept in a font has.
const MAX_STRIKE: usize = 2048 * 2048;
/// Shapes, nested clips and nested layers in one colour glyph.
const MAX_FILLS: usize = 1024;
const MAX_NESTED: usize = 12;

/// `x' = m[0]·x + m[1]·y + m[2]`, `y' = m[3]·x + m[4]·y + m[5]`.
type Map = [f32; 6];

fn apply(m: &Map, x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5])
}

/// `first`, then `m`.
fn after(m: &Map, first: &Map) -> Map {
    [
        m[0] * first[0] + m[1] * first[3],
        m[0] * first[1] + m[1] * first[4],
        m[0] * first[2] + m[1] * first[5] + m[2],
        m[3] * first[0] + m[4] * first[3],
        m[3] * first[1] + m[4] * first[4],
        m[3] * first[2] + m[4] * first[5] + m[5],
    ]
}

fn inverse(m: &Map) -> Option<Map> {
    let det = m[0] * m[4] - m[1] * m[3];
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let (a, b, d, e) = (m[4] / det, -m[1] / det, -m[3] / det, m[0] / det);
    Some([a, b, -(a * m[2] + b * m[5]), d, e, -(d * m[2] + e * m[5])])
}

#[derive(Clone, Copy, Debug)]
enum Curve {
    Line([f32; 4]),
    Quad([f32; 6]),
    Cubic([f32; 8]),
}

/// A glyph's outline in font units (y up).
#[derive(Clone, Debug, Default)]
pub(crate) struct Outline {
    curves: Vec<Curve>,
    /// Left, bottom, right and top of its points.
    bounds: Option<[f32; 4]>,
    last: (f32, f32),
    start: Option<(f32, f32)>,
}

impl Outline {
    fn grow(&mut self, x: f32, y: f32) {
        let b = self.bounds.get_or_insert([x, y, x, y]);
        *b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
    }
}

impl OutlinePen for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        self.grow(x, y);
        self.last = (x, y);
        self.start = Some((x, y));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.grow(x, y);
        self.curves.push(Curve::Line([self.last.0, self.last.1, x, y]));
        self.last = (x, y);
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.grow(cx, cy);
        self.grow(x, y);
        self.curves.push(Curve::Quad([self.last.0, self.last.1, cx, cy, x, y]));
        self.last = (x, y);
    }
    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        for (x, y) in [(ax, ay), (bx, by), (x, y)] {
            self.grow(x, y);
        }
        self.curves.push(Curve::Cubic([self.last.0, self.last.1, ax, ay, bx, by, x, y]));
        self.last = (x, y);
    }
    fn close(&mut self) {
        if let Some((x, y)) = self.start.take()
            && self.last != (x, y)
        {
            self.curves.push(Curve::Line([self.last.0, self.last.1, x, y]));
            self.last = (x, y);
        }
    }
}

/// A glyph's outline (`None`: it has none, as a space).
pub(crate) fn outline(font: &LoadedFont, id: GlyphId) -> Option<Outline> {
    outline_of(&font.font(), LocationRef::new(font.instance.coords()), id)
}

fn outline_of(font: &FontRef<'_>, at: LocationRef<'_>, id: GlyphId) -> Option<Outline> {
    let mut o = Outline::default();
    font.outline_glyphs().get(id)?.draw(DrawSettings::unhinted(Size::unscaled(), at), &mut o).ok()?;
    o.close();
    let b = o.bounds?;
    (b.iter().all(|v| v.is_finite()) && b[0] < b[2] && b[1] < b[3]).then_some(o)
}

impl Outline {
    /// The whole pixels it covers under `m` (left, top, right, bottom).
    pub fn pixels(&self, m: &Map) -> [f32; 4] {
        let Some(b) = self.bounds else { return [0.0; 4] };
        let corners = [(b[0], b[1]), (b[2], b[1]), (b[0], b[3]), (b[2], b[3])].map(|(x, y)| apply(m, x, y));
        let fold = |f: fn(f32, f32) -> f32, k: fn(&(f32, f32)) -> f32| corners.iter().map(k).reduce(f).unwrap_or(0.0);
        [
            fold(f32::min, |c| c.0).floor(),
            fold(f32::min, |c| c.1).floor(),
            fold(f32::max, |c| c.0).ceil(),
            fold(f32::max, |c| c.1).ceil(),
        ]
    }

    /// Its coverage under `m`, a pixel at a time (whole pixel positions).
    pub fn draw(&self, m: &Map, mut pixel: impl FnMut(i64, i64, f32)) {
        let b = self.pixels(m);
        let (w, h) = ((b[2] - b[0]) as usize, (b[3] - b[1]) as usize);
        if w == 0 || h == 0 {
            return;
        }
        let mut r = Rasterizer::new(w, h);
        let at = |x: f32, y: f32| {
            let (x, y) = apply(m, x, y);
            point(x - b[0], y - b[1])
        };
        for c in &self.curves {
            match *c {
                Curve::Line(p) => r.draw_line(at(p[0], p[1]), at(p[2], p[3])),
                Curve::Quad(p) => r.draw_quad(at(p[0], p[1]), at(p[2], p[3]), at(p[4], p[5])),
                Curve::Cubic(p) => r.draw_cubic(at(p[0], p[1]), at(p[2], p[3]), at(p[4], p[5]), at(p[6], p[7])),
            }
        }
        let (x0, y0) = (b[0] as i64, b[1] as i64);
        r.for_each_pixel_2d(|x, y, c| pixel(x0 + i64::from(x), y0 + i64::from(y), c));
    }
}

/// A colour glyph: premultiplied R'G'B'A (0 to 1) and where it goes in ems from the glyph's
/// origin (left, top above the baseline, width, height).
pub(crate) struct Picture {
    pub w: usize,
    pub h: usize,
    pub px: Vec<[f32; 4]>,
    pub place: [f32; 4],
}

impl Picture {
    /// The colour at a point (0 to 1 across and down), for one of `step` of its own pixels:
    /// averaged when it is shrunk, interpolated when it is enlarged.
    pub fn at(&self, u: f32, v: f32, step: (f32, f32)) -> [f32; 4] {
        let axis = |t: f32, step: f32, n: usize| {
            let c = t * n as f32;
            let half = step.max(1.0) / 2.0;
            let (a, b) = (c - half, c + half);
            let first = a.floor().max(0.0) as usize;
            let last = (b.ceil().max(0.0) as usize).min(n);
            (a, b, first, last)
        };
        let (xa, xb, x0, x1) = axis(u, step.0, self.w);
        let (ya, yb, y0, y1) = axis(v, step.1, self.h);
        let mut sum = [0f32; 4];
        for y in y0..y1 {
            let wy = (yb.min(y as f32 + 1.0) - ya.max(y as f32)).max(0.0);
            for x in x0..x1 {
                let k = wy * (xb.min(x as f32 + 1.0) - xa.max(x as f32)).max(0.0);
                let p = self.px[y * self.w + x];
                for (s, p) in sum.iter_mut().zip(p) {
                    *s += p * k;
                }
            }
        }
        let area = (xb - xa) * (yb - ya);
        sum.map(|s| s / area)
    }
}

/// A glyph's colour picture for `px` pixels to the em (`None`: it has none).
pub(crate) fn picture(font: &LoadedFont, id: GlyphId, px: f32) -> Option<Picture> {
    let f = font.font();
    strike(&f, id, px).or_else(|| layered(&f, font, id, px))
}

/// A picture kept in the font.
fn strike(font: &FontRef<'_>, id: GlyphId, px: f32) -> Option<Picture> {
    let g = font.bitmap_strikes().glyph_for_size(Size::new(px), id)?;
    let BitmapData::Png(png) = g.data else { return None };
    let mut d = png::Decoder::new(std::io::Cursor::new(png));
    d.set_limits(png::Limits { bytes: 64 << 20 });
    d.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut r = d.read_info().ok()?;
    let mut buf = vec![0; r.output_buffer_size().filter(|n| *n <= 64 << 20)?];
    let info = r.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    if w * h > MAX_STRIKE {
        return None;
    }
    let n = info.color_type.samples();
    let alpha = |c: u8, a: u8| f32::from(c) * f32::from(a) / (255.0 * 255.0);
    let out: Vec<[f32; 4]> = buf[..info.buffer_size()]
        .chunks_exact(n)
        .map(|p| match *p {
            [r, g, b, a] => [alpha(r, a), alpha(g, a), alpha(b, a), f32::from(a) / 255.0],
            [l, a] => [alpha(l, a), alpha(l, a), alpha(l, a), f32::from(a) / 255.0],
            _ => [0.0; 4],
        })
        .collect();
    if w == 0 || h == 0 || out.len() != w * h || !(g.ppem_x > 0.0 && g.ppem_y > 0.0) {
        return None;
    }
    let upem = f32::from(font.metrics(Size::unscaled(), LocationRef::default()).units_per_em.max(1));
    let (sw, sh) = (w as f32 / g.ppem_x, h as f32 / g.ppem_y);
    let left = g.bearing_x / upem + g.inner_bearing_x / g.ppem_x;
    let mut top = g.bearing_y / upem + g.inner_bearing_y / g.ppem_y;
    if g.placement_origin == Origin::BottomLeft {
        top += sh;
    }
    let place = [left, top, sw, sh];
    place.iter().all(|v| v.is_finite() && v.abs() < 16.0).then_some(Picture { w, h, px: out, place })
}

/// COLR shapes, drawn.
fn layered(font: &FontRef<'_>, loaded: &LoadedFont, id: GlyphId, px: f32) -> Option<Picture> {
    let colours = font.color_glyphs();
    // The flat version when a font has both: what every other program shows of it.
    let glyph = colours.get_with_format(id, ColorGlyphFormat::ColrV0).or_else(|| colours.get(id))?;
    let at = LocationRef::new(loaded.instance.coords());
    let upem = f32::from(font.metrics(Size::unscaled(), at).units_per_em.max(1));
    // Room for the em and what hangs out of it.
    let b = glyph
        .bounding_box(at, Size::unscaled())
        .map(|b| [b.x_min, b.y_min, b.x_max, b.y_max])
        .filter(|b| b.iter().all(|v| v.is_finite() && v.abs() < upem * 8.0) && b[0] < b[2] && b[1] < b[3])
        .unwrap_or([-0.25 * upem, -0.5 * upem, 1.75 * upem, 1.25 * upem]);
    let (bw, bh) = (b[2] - b[0], b[3] - b[1]);
    let scale = (px / upem).min(COLOUR_SIDE as f32 / bw.max(bh)).max(1.0 / bw.max(bh));
    let (w, h) = ((bw * scale).ceil() as usize, (bh * scale).ceil() as usize);
    let palette: Vec<[f32; 4]> = font
        .color_palettes()
        .get(0)
        .map(|p| p.colors().iter().map(|c| [c.red, c.green, c.blue, c.alpha].map(|v| f32::from(v) / 255.0)).collect())
        .unwrap_or_default();
    let mut painter = Painter {
        font,
        at,
        palette,
        w,
        h,
        maps: vec![[scale, 0.0, -b[0] * scale, 0.0, -scale, b[3] * scale]],
        clips: Vec::new(),
        layers: vec![vec![[0.0; 4]; w * h]],
        fills: 0,
        broken: false,
    };
    glyph.paint(at, &mut painter).ok()?;
    if painter.broken || painter.layers.len() != 1 {
        return None;
    }
    let place = [b[0] / upem, b[3] / upem, w as f32 / scale / upem, h as f32 / scale / upem];
    Some(Picture { w, h, px: painter.layers.pop()?, place })
}

struct Painter<'a> {
    font: &'a FontRef<'a>,
    at: LocationRef<'a>,
    palette: Vec<[f32; 4]>,
    w: usize,
    h: usize,
    maps: Vec<Map>,
    /// Coverage so far, each with the ones before it.
    clips: Vec<Vec<f32>>,
    layers: Vec<Vec<[f32; 4]>>,
    fills: usize,
    /// More than a glyph has any business asking for: it is not drawn in colour.
    broken: bool,
}

impl Painter<'_> {
    fn map(&self) -> Map {
        *self.maps.last().expect("the first is never taken")
    }

    fn colour(&self, index: u16, alpha: f32) -> [f32; 4] {
        // 0xFFFF is the text's own colour: black, as in the emoji fonts' own previews.
        let c = self.palette.get(usize::from(index)).copied().unwrap_or([0.0, 0.0, 0.0, 1.0]);
        [c[0], c[1], c[2], c[3] * alpha.clamp(0.0, 1.0)]
    }

    fn clip(&mut self, mut new: Vec<f32>) {
        if self.clips.len() >= MAX_NESTED {
            self.broken = true;
        }
        if let Some(below) = self.clips.last() {
            new.iter_mut().zip(below).for_each(|(n, b)| *n *= b);
        }
        self.clips.push(new);
    }

    /// The colour of a gradient at `t` along it.
    fn ramp(stops: &[(f32, [f32; 4])], t: f32, extend: Extend) -> [f32; 4] {
        let t = match extend {
            Extend::Repeat => t.rem_euclid(1.0),
            Extend::Reflect => 1.0 - (t.rem_euclid(2.0) - 1.0).abs(),
            _ => t.clamp(0.0, 1.0),
        };
        let i = stops.partition_point(|s| s.0 <= t);
        match (i.checked_sub(1).and_then(|i| stops.get(i)), stops.get(i)) {
            (Some(a), Some(b)) => {
                let k = if b.0 > a.0 { (t - a.0) / (b.0 - a.0) } else { 1.0 };
                std::array::from_fn(|n| a.1[n] + (b.1[n] - a.1[n]) * k)
            }
            (Some(s), None) | (None, Some(s)) => s.1,
            (None, None) => [0.0; 4],
        }
    }

    fn paint(&mut self, colour: impl Fn(f32, f32) -> Option<[f32; 4]>) {
        self.fills += 1;
        if self.fills > MAX_FILLS || self.broken {
            self.broken = true;
            return;
        }
        let Some(back) = inverse(&self.map()) else { return };
        let clip = self.clips.last();
        let Some(layer) = self.layers.last_mut() else { return };
        for (i, d) in layer.iter_mut().enumerate() {
            let cover = clip.map_or(1.0, |c| c[i]);
            if cover <= 0.0 {
                continue;
            }
            let (x, y) = apply(&back, (i % self.w) as f32 + 0.5, (i / self.w) as f32 + 0.5);
            let Some(c) = colour(x, y) else { continue };
            let a = c[3] * cover;
            for (k, d) in d.iter_mut().enumerate() {
                *d = if k < 3 { c[k] } else { 1.0 } * a + *d * (1.0 - a);
            }
        }
    }
}

impl ColorPainter for Painter<'_> {
    fn push_transform(&mut self, t: Transform) {
        let m = after(&self.map(), &[t.xx, t.xy, t.dx, t.yx, t.yy, t.dy]);
        // (Nested deeper than the parser itself allows is not possible.)
        self.maps.push(m);
    }

    fn pop_transform(&mut self) {
        if self.maps.len() > 1 {
            self.maps.pop();
        }
    }

    fn push_clip_glyph(&mut self, id: GlyphId) {
        let mut cover = vec![0f32; self.w * self.h];
        let m = self.map();
        if let Some(o) = outline_of(self.font, self.at, id) {
            let b = o.pixels(&m);
            let room = COLOUR_SIDE as f32 * 4.0;
            // (A shape far larger than the glyph's own box is not rasterised.)
            if b[2] - b[0] <= room && b[3] - b[1] <= room && b.iter().all(|v| v.abs() <= room * 4.0) {
                let (w, h) = (self.w as i64, self.h as i64);
                o.draw(&m, |x, y, c| {
                    if (0..w).contains(&x) && (0..h).contains(&y) {
                        cover[(y * w + x) as usize] = c.min(1.0);
                    }
                });
            }
        }
        self.clip(cover);
    }

    fn push_clip_box(&mut self, b: BoundingBox<f32>) {
        let cover = match inverse(&self.map()) {
            Some(back) => (0..self.w * self.h)
                .map(|i| {
                    let (x, y) = apply(&back, (i % self.w) as f32 + 0.5, (i / self.w) as f32 + 0.5);
                    f32::from(u8::from(x >= b.x_min && x <= b.x_max && y >= b.y_min && y <= b.y_max))
                })
                .collect(),
            None => vec![0.0; self.w * self.h],
        };
        self.clip(cover);
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn fill(&mut self, brush: Brush<'_>) {
        let stops = |of: &[ColorStop]| -> Vec<(f32, [f32; 4])> {
            of.iter().map(|s| (s.offset, self.colour(s.palette_index, s.alpha))).collect()
        };
        match brush {
            Brush::Solid { palette_index, alpha } => {
                let c = self.colour(palette_index, alpha);
                self.paint(|_, _| Some(c));
            }
            Brush::LinearGradient { p0, p1, color_stops, extend } => {
                let s = stops(color_stops);
                let (dx, dy) = (p1.x - p0.x, p1.y - p0.y);
                let len = (dx * dx + dy * dy).max(1e-12);
                self.paint(|x, y| Some(Self::ramp(&s, ((x - p0.x) * dx + (y - p0.y) * dy) / len, extend)));
            }
            Brush::RadialGradient { c0, r0, c1, r1, color_stops, extend } => {
                let s = stops(color_stops);
                let (cx, cy, dr) = (c1.x - c0.x, c1.y - c0.y, r1 - r0);
                let a = cx * cx + cy * cy - dr * dr;
                // The largest circle between the two that passes through the point.
                self.paint(|x, y| {
                    let (px, py) = (x - c0.x, y - c0.y);
                    let b = px * cx + py * cy + r0 * dr;
                    let c = px * px + py * py - r0 * r0;
                    let found = if a.abs() < 1e-6 {
                        [if b.abs() < 1e-12 { return None } else { c / (2.0 * b) }, f32::NAN]
                    } else {
                        let d = (b * b - a * c).max(0.0).sqrt();
                        let (p, q) = ((b + d) / a, (b - d) / a);
                        [p.max(q), p.min(q)]
                    };
                    let t = found.into_iter().find(|t| t.is_finite() && r0 + t * dr >= 0.0)?;
                    Some(Self::ramp(&s, t, extend))
                });
            }
            Brush::SweepGradient { c0, start_angle, end_angle, color_stops, extend } => {
                let s = stops(color_stops);
                let span = if (end_angle - start_angle).abs() < 1e-6 { 360.0 } else { end_angle - start_angle };
                self.paint(|x, y| {
                    let angle = (y - c0.y).atan2(x - c0.x).to_degrees().rem_euclid(360.0);
                    Some(Self::ramp(&s, (angle - start_angle) / span, extend))
                });
            }
        }
    }

    fn push_layer(&mut self, _: CompositeMode) {
        if self.layers.len() >= MAX_NESTED {
            self.broken = true;
        }
        self.layers.push(if self.broken { Vec::new() } else { vec![[0.0; 4]; self.w * self.h] });
    }

    fn pop_layer_with_mode(&mut self, mode: CompositeMode) {
        if self.layers.len() < 2 {
            return;
        }
        let top = self.layers.pop().unwrap_or_default();
        let Some(below) = self.layers.last_mut() else { return };
        for (d, s) in below.iter_mut().zip(top) {
            let (sa, da) = (s[3], d[3]);
            // Porter and Duff's; the rest (rare in emoji) lay over.
            let (fs, fd) = match mode {
                CompositeMode::Clear => (0.0, 0.0),
                CompositeMode::Src => (1.0, 0.0),
                CompositeMode::Dest => (0.0, 1.0),
                CompositeMode::DestOver => (1.0 - da, 1.0),
                CompositeMode::SrcIn => (da, 0.0),
                CompositeMode::DestIn => (0.0, sa),
                CompositeMode::SrcOut => (1.0 - da, 0.0),
                CompositeMode::DestOut => (0.0, 1.0 - sa),
                CompositeMode::SrcAtop => (da, 1.0 - sa),
                CompositeMode::DestAtop => (1.0 - da, sa),
                CompositeMode::Xor => (1.0 - da, 1.0 - sa),
                CompositeMode::Plus => (1.0, 1.0),
                _ => (1.0, 1.0 - sa),
            };
            for (d, s) in d.iter_mut().zip(s) {
                *d = (s * fs + *d * fd).min(1.0);
            }
        }
    }
}
