//! Glyphs as pixels: outlines rasterised with anti-aliased edges, and the colour pictures of
//! emoji fonts (PNG strikes, and COLR's layered shapes with flat, linear, radial and sweep
//! fills). Each is given the most it may cost ([`crate::glyph_cost`]).

use ab_glyph_rasterizer::{Rasterizer, point};
use skrifa::bitmap::{BitmapData, Origin};
use skrifa::color::{Brush, ColorGlyphFormat, ColorPainter, ColorStop, CompositeMode, Extend, Transform};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlineGlyphCollection, OutlineGlyphFormat, OutlinePen};
use skrifa::raw::types::BoundingBox;
use skrifa::{FontRef, GlyphId, MetadataProvider};

use crate::fonts::LoadedFont;
use crate::glyph_cost;

/// The largest side a colour glyph is drawn at; a larger one is this one enlarged.
pub(crate) const COLOUR_SIDE: usize = 640;
/// The most pixels a picture kept in a font has.
const MAX_STRIKE: usize = 2048 * 2048;
/// What reading one of them costs a pixel, and drawing one of a colour glyph's.
const STRIKE_PIXEL: u64 = 16;
const PIXEL: u64 = 4;
/// Sizes a font keeps its pictures in.
const MAX_STRIKES: usize = 1024;
/// Layers on top of each other in one colour glyph.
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
    /// How far its lines go across and up and down, together.
    length: f64,
}

/// Why a glyph is not drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Missing {
    /// It has nothing to draw, as a space.
    Empty,
    /// It asks for more work than it may.
    TooMuch,
}

impl Outline {
    fn far(&mut self, points: &[(f32, f32)]) {
        let mut from = self.last;
        for to in points {
            self.length += f64::from((to.0 - from.0).abs()) + f64::from((to.1 - from.1).abs());
            from = *to;
        }
    }

    /// Its lines and curves, and how far they go (font units).
    pub fn work(&self) -> (usize, f64) {
        (self.curves.len(), self.length)
    }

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
        self.far(&[(x, y)]);
        self.curves.push(Curve::Line([self.last.0, self.last.1, x, y]));
        self.last = (x, y);
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.grow(cx, cy);
        self.grow(x, y);
        self.far(&[(cx, cy), (x, y)]);
        self.curves.push(Curve::Quad([self.last.0, self.last.1, cx, cy, x, y]));
        self.last = (x, y);
    }
    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        for (x, y) in [(ax, ay), (bx, by), (x, y)] {
            self.grow(x, y);
        }
        self.far(&[(ax, ay), (bx, by), (x, y)]);
        self.curves.push(Curve::Cubic([self.last.0, self.last.1, ax, ay, bx, by, x, y]));
        self.last = (x, y);
    }
    fn close(&mut self) {
        if let Some((x, y)) = self.start.take()
            && self.last != (x, y)
        {
            self.far(&[(x, y)]);
            self.curves.push(Curve::Line([self.last.0, self.last.1, x, y]));
            self.last = (x, y);
        }
    }
}

/// A glyph's outline, if it costs no more than `most`.
pub(crate) fn outline(font: &LoadedFont, id: GlyphId, most: u64) -> Result<Outline, Missing> {
    outline_of(&font.font(), LocationRef::new(font.instance.coords()), id, most).map(|(o, _)| o)
}

/// And what it cost.
fn outline_of(font: &FontRef<'_>, at: LocationRef<'_>, id: GlyphId, most: u64) -> Result<(Outline, u64), Missing> {
    let cost = glyph_cost::outline(font, at.coords(), id, most).ok_or(Missing::TooMuch)?;
    let mut o = Outline::default();
    // (By name: a font's experimental `VARC` shapes are not counted, so not drawn.)
    let formats = [OutlineGlyphFormat::Glyf, OutlineGlyphFormat::Cff2, OutlineGlyphFormat::Cff];
    let glyphs =
        formats.into_iter().find_map(|f| OutlineGlyphCollection::with_format(font, f)).ok_or(Missing::Empty)?;
    let glyph = glyphs.get(id).ok_or(Missing::Empty)?;
    glyph.draw(DrawSettings::unhinted(Size::unscaled(), at), &mut o).map_err(|_| Missing::Empty)?;
    o.close();
    let b = o.bounds.ok_or(Missing::Empty)?;
    let drawn = b.iter().all(|v| v.is_finite()) && b[0] < b[2] && b[1] < b[3];
    if drawn { Ok((o, cost)) } else { Err(Missing::Empty) }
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

/// A colour glyph: premultiplied R'G'B'A and where it goes in ems from the glyph's
/// origin (left, top above the baseline, width, height).
pub(crate) struct Picture {
    pub w: usize,
    pub h: usize,
    pub px: Vec<[u8; 4]>,
    pub place: [f32; 4],
}

impl Picture {
    /// No larger than `side` either way.
    fn within(self, side: usize) -> Picture {
        let most = self.w.max(self.h);
        if most <= side {
            return self;
        }
        let of = |n: usize| (n * side / most).max(1);
        let (w, h) = (of(self.w), of(self.h));
        let step = (self.w as f32 / w as f32, self.h as f32 / h as f32);
        let px = (0..w * h)
            .map(|i| self.at(((i % w) as f32 + 0.5) / w as f32, ((i / w) as f32 + 0.5) / h as f32, step).map(level))
            .collect();
        Picture { w, h, px, place: self.place }
    }

    /// The colour (0 to 1) at a point (0 to 1 across and down), for one of `step` of its own pixels:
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
                    *s += f32::from(p) * k;
                }
            }
        }
        let area = (xb - xa) * (yb - ya) * 255.0;
        sum.map(|s| s / area)
    }
}

fn level(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// How a colour glyph is asked for.
#[derive(Clone, Copy)]
pub(crate) struct Ask {
    /// Pixels to the em.
    pub px: f32,
    /// The most pixels its picture has either way.
    pub side: usize,
    /// The colour of the text, which a layer can ask for.
    pub text: [f32; 3],
    /// What it may cost.
    pub most: u64,
}

/// A glyph's colour picture.
pub(crate) fn picture(font: &LoadedFont, id: GlyphId, ask: Ask) -> Result<Picture, Missing> {
    let f = font.font();
    match strike(&f, id, ask) {
        Err(Missing::Empty) => {}
        drawn => return drawn.map(|p| p.within(ask.side)),
    }
    // One with too many large layers for its share is drawn smaller rather than not at all.
    layered(&f, font, id, ask).or_else(|why| match why {
        Missing::TooMuch => layered(&f, font, id, Ask { side: (ask.side / 4).max(16), ..ask }),
        Missing::Empty => Err(why),
    })
}

/// A picture kept in the font.
fn strike(font: &FontRef<'_>, id: GlyphId, ask: Ask) -> Result<Picture, Missing> {
    let strikes = font.bitmap_strikes();
    if strikes.len() > MAX_STRIKES {
        return Err(Missing::Empty);
    }
    let g = strikes.glyph_for_size(Size::new(ask.px), id).ok_or(Missing::Empty)?;
    let BitmapData::Png(png) = g.data else { return Err(Missing::Empty) };
    let mut d = png::Decoder::new(std::io::Cursor::new(png));
    d.set_limits(png::Limits { bytes: 64 << 20 });
    d.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut r = d.read_info().map_err(|_| Missing::Empty)?;
    let (w, h) = (r.info().width as usize, r.info().height as usize);
    if w == 0 || h == 0 {
        return Err(Missing::Empty);
    }
    let area = w.saturating_mul(h);
    if area > MAX_STRIKE || area as u64 * STRIKE_PIXEL > ask.most {
        return Err(Missing::TooMuch);
    }
    let mut buf = vec![0; r.output_buffer_size().filter(|n| *n <= 64 << 20).ok_or(Missing::TooMuch)?];
    let info = r.next_frame(&mut buf).map_err(|_| Missing::Empty)?;
    let n = info.color_type.samples();
    let alpha = |c: u8, a: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
    let px: Vec<[u8; 4]> = buf[..info.buffer_size()]
        .chunks_exact(n)
        .map(|p| match *p {
            [r, g, b, a] => [alpha(r, a), alpha(g, a), alpha(b, a), a],
            [l, a] => [alpha(l, a), alpha(l, a), alpha(l, a), a],
            _ => [0; 4],
        })
        .collect();
    if px.len() != w * h || !(g.ppem_x > 0.0 && g.ppem_y > 0.0) {
        return Err(Missing::Empty);
    }
    let upem = f32::from(font.metrics(Size::unscaled(), LocationRef::default()).units_per_em.max(1));
    let (sw, sh) = (w as f32 / g.ppem_x, h as f32 / g.ppem_y);
    let left = g.bearing_x / upem + g.inner_bearing_x / g.ppem_x;
    let mut top = g.bearing_y / upem + g.inner_bearing_y / g.ppem_y;
    if g.placement_origin == Origin::BottomLeft {
        top += sh;
    }
    let place = [left, top, sw, sh];
    let near = place.iter().all(|v| v.is_finite() && v.abs() < 16.0);
    if near { Ok(Picture { w, h, px, place }) } else { Err(Missing::Empty) }
}

/// COLR shapes, drawn.
fn layered(font: &FontRef<'_>, loaded: &LoadedFont, id: GlyphId, ask: Ask) -> Result<Picture, Missing> {
    let colours = font.color_glyphs();
    // The flat version when a font has both: what every other program shows of it.
    let glyph = colours.get_with_format(id, ColorGlyphFormat::ColrV0).or_else(|| colours.get(id));
    let glyph = glyph.ok_or(Missing::Empty)?;
    let walk = glyph_cost::colour(font, id, ask.most).ok_or(Missing::TooMuch)?;
    let at = LocationRef::new(loaded.instance.coords());
    let upem = f32::from(font.metrics(Size::unscaled(), at).units_per_em.max(1));
    // Room for the em and what hangs out of it.
    let b = glyph
        .bounding_box(at, Size::unscaled())
        .map(|b| [b.x_min, b.y_min, b.x_max, b.y_max])
        .filter(|b| b.iter().all(|v| v.is_finite() && v.abs() < upem * 8.0) && b[0] < b[2] && b[1] < b[3])
        .unwrap_or([-0.25 * upem, -0.5 * upem, 1.75 * upem, 1.25 * upem]);
    let (bw, bh) = (b[2] - b[0], b[3] - b[1]);
    let scale = (ask.px / upem).min(ask.side as f32 / bw.max(bh)).max(1.0 / bw.max(bh));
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
        text: ask.text,
        w,
        h,
        maps: vec![[scale, 0.0, -b[0] * scale, 0.0, -scale, b[3] * scale]],
        clips: Vec::new(),
        layers: vec![vec![[0.0; 4]; w * h]],
        left: ask.most.saturating_sub(walk),
        broken: false,
    };
    let walked = glyph.paint(at, &mut painter);
    if painter.broken {
        return Err(Missing::TooMuch);
    }
    walked.map_err(|_| Missing::Empty)?;
    let (Some(top), true) = (painter.layers.pop(), painter.layers.is_empty()) else { return Err(Missing::Empty) };
    let place = [b[0] / upem, b[3] / upem, w as f32 / scale / upem, h as f32 / scale / upem];
    Ok(Picture { w, h, px: top.into_iter().map(|p| p.map(level)).collect(), place })
}

/// What a clip lets through: coverage in a rectangle of the picture, nothing outside it.
struct Clip {
    /// Left, top, right, bottom.
    at: [usize; 4],
    cover: Vec<f32>,
}

struct Painter<'a> {
    font: &'a FontRef<'a>,
    at: LocationRef<'a>,
    palette: Vec<[f32; 4]>,
    /// The text's own colour.
    text: [f32; 3],
    w: usize,
    h: usize,
    maps: Vec<Map>,
    /// Coverage so far, each with the ones before it.
    clips: Vec<Clip>,
    layers: Vec<Vec<[f32; 4]>>,
    /// What it may still cost.
    left: u64,
    /// More than a glyph has any business asking for: it is not drawn in colour.
    broken: bool,
}

impl Painter<'_> {
    fn map(&self) -> Map {
        *self.maps.last().expect("the first is never taken")
    }

    /// Whether there is work left for `cost` more.
    fn afford(&mut self, cost: u64) -> bool {
        match self.left.checked_sub(cost) {
            Some(left) if !self.broken => self.left = left,
            _ => self.broken = true,
        }
        !self.broken
    }

    fn colour(&self, index: u16, alpha: f32) -> [f32; 4] {
        // 0xFFFF is the text's own colour.
        let text = [self.text[0], self.text[1], self.text[2], 1.0];
        let c = if index == 0xffff { text } else { self.palette.get(usize::from(index)).copied().unwrap_or(text) };
        [c[0], c[1], c[2], c[3] * alpha.clamp(0.0, 1.0)]
    }

    /// The picture's part that can be drawn in now.
    fn open(&self) -> [usize; 4] {
        self.clips.last().map_or([0, 0, self.w, self.h], |c| c.at)
    }

    /// The part of it a shape from (`x0`, `y0`) to (`x1`, `y1`) can cover.
    fn part(&self, [x0, y0, x1, y1]: [f32; 4]) -> [usize; 4] {
        let open = self.open();
        // (Rust turns what is out of range into the nearest number, and NaN into 0.)
        let at = [x0.floor() as usize, y0.floor() as usize, x1.ceil() as usize, y1.ceil() as usize];
        let (x, y) = (at[0].clamp(open[0], open[2]), at[1].clamp(open[1], open[3]));
        [x, y, at[2].clamp(x, open[2]), at[3].clamp(y, open[3])]
    }

    /// Adds a clip that covers `at` as `of` says, within the ones before it.
    fn clip(&mut self, at: [usize; 4], mut cover: Vec<f32>) {
        if let Some(below) = self.clips.last() {
            let (w, wide) = (at[2] - at[0], below.at[2] - below.at[0]);
            for (i, c) in cover.iter_mut().enumerate() {
                let (x, y) = (at[0] + i % w - below.at[0], at[1] + i / w - below.at[1]);
                *c *= below.cover[y * wide + x];
            }
        }
        self.clips.push(Clip { at, cover });
    }

    /// One that lets nothing through.
    fn shut(&mut self) {
        let [x, y, ..] = self.open();
        self.clips.push(Clip { at: [x, y, x, y], cover: Vec::new() });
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

    fn paint(&mut self, stops: usize, colour: impl Fn(f32, f32) -> Option<[f32; 4]>) {
        let [x0, y0, x1, y1] = self.open();
        let area = ((x1 - x0) * (y1 - y0)) as u64;
        // (A gradient's place is worked out, and then looked for among its colours.)
        let each = if stops == 0 { PIXEL } else { PIXEL * (3 + u64::from(stops.ilog2())) };
        if !self.afford(area * each) {
            return;
        }
        let Some(back) = inverse(&self.map()) else { return };
        let clip = self.clips.last();
        let Some(layer) = self.layers.last_mut() else { return };
        for y in y0..y1 {
            for x in x0..x1 {
                let cover = clip.map_or(1.0, |c| c.cover[(y - y0) * (x1 - x0) + x - x0]);
                if cover <= 0.0 {
                    continue;
                }
                let (u, v) = apply(&back, x as f32 + 0.5, y as f32 + 0.5);
                let Some(c) = colour(u, v) else { continue };
                let a = c[3] * cover;
                for (k, d) in layer[y * self.w + x].iter_mut().enumerate() {
                    *d = if k < 3 { c[k] } else { 1.0 } * a + *d * (1.0 - a);
                }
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
        if self.broken {
            return self.shut();
        }
        let m = self.map();
        let o = match outline_of(self.font, self.at, id, self.left) {
            Ok((o, cost)) => {
                self.afford(cost);
                o
            }
            Err(why) => {
                self.broken |= why == Missing::TooMuch;
                return self.shut();
            }
        };
        let b = o.pixels(&m);
        let room = COLOUR_SIDE as f32 * 4.0;
        // (A shape far larger than the glyph's own box is not rasterised.)
        if !(b[2] - b[0] <= room && b[3] - b[1] <= room && b.iter().all(|v| v.abs() <= room * 4.0)) {
            return self.shut();
        }
        // (How much longer a line gets at most; where it goes, the third and the last, is no part of it.)
        let steep = [m[0], m[1], m[3], m[4]].into_iter().map(f32::abs).fold(0.0, f32::max);
        let drawn = f64::from((b[2] - b[0]) * (b[3] - b[1])) + o.length * f64::from(steep);
        let at = self.part(b);
        let [x0, y0, x1, y1] = at;
        let (w, h) = (x1 - x0, y1 - y0);
        if !self.afford(drawn as u64 * PIXEL + (w * h) as u64 * PIXEL) || w == 0 || h == 0 {
            return self.shut();
        }
        let mut cover = vec![0f32; w * h];
        o.draw(&m, |x, y, c| {
            let (x, y) = (x - x0 as i64, y - y0 as i64);
            if (0..w as i64).contains(&x) && (0..h as i64).contains(&y) {
                cover[y as usize * w + x as usize] = c.min(1.0);
            }
        });
        self.clip(at, cover);
    }

    fn push_clip_box(&mut self, b: BoundingBox<f32>) {
        let m = self.map();
        let Some(back) = inverse(&m) else { return self.shut() };
        let corners = [(b.x_min, b.y_min), (b.x_max, b.y_min), (b.x_min, b.y_max), (b.x_max, b.y_max)];
        let corners = corners.map(|(x, y)| apply(&m, x, y));
        let most = |f: fn(f32, f32) -> f32, k: fn(&(f32, f32)) -> f32| corners.iter().map(k).reduce(f).unwrap_or(0.0);
        let at = self.part([
            most(f32::min, |c| c.0),
            most(f32::min, |c| c.1),
            most(f32::max, |c| c.0),
            most(f32::max, |c| c.1),
        ]);
        let (w, h) = (at[2] - at[0], at[3] - at[1]);
        if !self.afford((w * h) as u64 * PIXEL) || w == 0 || h == 0 {
            return self.shut();
        }
        let cover = (0..w * h)
            .map(|i| {
                let (x, y) = apply(&back, (at[0] + i % w) as f32 + 0.5, (at[1] + i / w) as f32 + 0.5);
                f32::from(u8::from(x >= b.x_min && x <= b.x_max && y >= b.y_min && y <= b.y_max))
            })
            .collect();
        self.clip(at, cover);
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
                self.paint(0, |_, _| Some(c));
            }
            Brush::LinearGradient { p0, p1, color_stops, extend } => {
                let s = stops(color_stops);
                let (dx, dy) = (p1.x - p0.x, p1.y - p0.y);
                let len = (dx * dx + dy * dy).max(1e-12);
                self.paint(s.len(), |x, y| Some(Self::ramp(&s, ((x - p0.x) * dx + (y - p0.y) * dy) / len, extend)));
            }
            Brush::RadialGradient { c0, r0, c1, r1, color_stops, extend } => {
                let s = stops(color_stops);
                let (cx, cy, dr) = (c1.x - c0.x, c1.y - c0.y, r1 - r0);
                let a = cx * cx + cy * cy - dr * dr;
                // The largest circle between the two that passes through the point.
                self.paint(s.len(), |x, y| {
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
                self.paint(s.len(), |x, y| {
                    let angle = (y - c0.y).atan2(x - c0.x).to_degrees().rem_euclid(360.0);
                    Some(Self::ramp(&s, (angle - start_angle) / span, extend))
                });
            }
        }
    }

    fn push_layer(&mut self, _: CompositeMode) {
        // (Made, and laid over the one below when it is done.)
        let room = self.layers.len() < MAX_NESTED && self.afford((self.w * self.h) as u64 * PIXEL * 2);
        self.broken |= !room;
        self.layers.push(if room { vec![[0.0; 4]; self.w * self.h] } else { Vec::new() });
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
