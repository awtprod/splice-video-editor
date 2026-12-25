//! Titles: text rasterised on the CPU into a straight-alpha RGBA picture, laid out as the
//! reference export lays it out with FFmpeg's `drawtext` (`render_movie.py` `_titles`):
//!
//! * font size `round(H · size / 100)` pixels, the em, as FreeType takes it; up to 20 lines of
//!   up to 500 characters in all; blank lines keep their row but draw nothing;
//! * each line anchored at `W · x / 100` (left edge, centre or right edge by `align`), its
//!   ink box's top at `H · y / 100 + (row − (lines − 1)/2) · 1.2 · size − text_h / 2`;
//! * a black shadow 3 pixels right and down; a border of `trunc(strokeWidth · H / 180)` pixels
//!   in the stroke colour; then the fill.
//!
//! Native adds what [`TitleLook`] says: other weights and slants, letter and line spacing, a
//! shadow of any colour, offset, softness and strength, and a box behind the lines. A title
//! without them is the reference's.
//!
//! A title whose lines have sizes of their own, and a caption ([`crate::captions`]), stand on
//! their baselines instead, one under the other by their sizes, so that a line's place does not
//! depend on its letters.
//!
//! The fonts are the computer's and the two bundled ones ([`crate::fonts`]), shaped by
//! `harfrust` ([`crate::text`]). `drawtext` uses FreeType, so edge pixels differ slightly
//! (hinting and anti-aliasing), not positions or colours.
//!
//! A picture has at most [`MAX_SIDE`] pixels a side and [`MAX_AREA`] in all, whatever the text,
//! the size and the frame: past that it is drawn smaller and enlarged where it is shown.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::fonts::{self, FaceStyle, Library};
use crate::glyph_cost;
use crate::glyphs::{self, Ask, Missing, Outline, Picture};
use crate::plan::{Align, Shadow, TitleLook, TitlePlan, TitleStyle};
use crate::text::{Faults, Glyph, Line, Shaper};
use crate::{Notice, NoticeKind};

/// The text drawn, in characters and lines.
pub const MAX_CHARS: usize = 500;
pub const MAX_LINES: usize = 20;
/// The largest side of a title's picture (what every GPU takes) and its most pixels.
pub const MAX_SIDE: u32 = 8192;
pub const MAX_AREA: u64 = 4096 * 4096;
/// The most pixels the different colour glyphs of a title are kept in, together.
const PICTURES: usize = 4096 * 4096;
/// The most pixels its glyphs are drawn on, together, each time a glyph is there (they can lie
/// on top of each other): past that it is drawn smaller and enlarged, as above.
pub(crate) const DRAWN: f64 = 512.0 * 1024.0 * 1024.0;
/// The most its glyphs may cost apart from that, each time.
pub(crate) const REPEATED: u64 = 1 << 30;
/// How far letters lean that are to be italic in a font without italics: 12 degrees, as most.
const SLANT: f32 = 0.2126;
/// Why a title is not drawn in its font, when that is it.
pub(crate) const TOO_MUCH: &str = "it asks for too much work to draw";
/// The reference's shadow, pixels.
const SHADOW: f64 = 3.0;
/// The room of a line that stands on its baseline, ems over and under the middle of its capitals
/// (1.2 in all, as the reference's captions have; more of it under them, for the letters that go
/// below the line).
const OVER: f64 = 0.56;
const UNDER: f64 = 0.64;

/// How the warning of a title drawn before the fonts were read begins.
const WAITING: &str = "the computer's fonts are still being read";

/// Whether a frame has a title that was drawn before the computer's fonts were read: it is to be
/// drawn again once they are.
pub fn waiting(notices: &[Notice]) -> bool {
    let of = |w: &str| w.strip_prefix(crate::captions::SAID).unwrap_or(w).starts_with(WAITING);
    notices.iter().any(|n| matches!(&n.kind, NoticeKind::Warning(w) if of(w)))
}

/// How long the monitor (which draws the title again when they are) and an export wait for the
/// computer's fonts, from when their reading began.
pub(crate) const MONITOR_WAIT: Duration = Duration::from_secs(5);
pub const EXPORT_WAIT: Duration = Duration::from_secs(180);

/// A rasterised title: `width`×`height` straight-alpha RGBA8 placed at (`x`, `y`), in pixels of
/// which there are `scale` to the sequence's one.
pub struct TitleImage {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub scale: f64,
    /// Where the text (and its box) is, for an interface: left, top, right and bottom in
    /// sequence pixels.
    pub ink: [f64; 4],
    /// The font family is not on this computer and DM Sans was used.
    pub font_fallback: bool,
    pub faults: Faults,
}

impl Faults {
    /// What to tell the user, for a title in `font` at `want`.
    pub fn notes(&self, font: &str, want: FaceStyle) -> Vec<String> {
        let used = fonts::BUNDLED[0];
        let mut out = Vec::new();
        if self.waiting {
            out.push(format!("{WAITING}; {used} is used"));
        } else if self.family {
            out.push(format!("font {font:?} is not available; {used} is used"));
        }
        if let Some(s) = self.style {
            out.push(format!("font {font:?} has no {}; its {} is used", want.name(), s.name()));
        }
        if let Some((want, used)) = self.line_style {
            out.push(format!("font {font:?} has no {}; its {} is used", want.name(), used.name()));
        }
        if let Some(why) = &self.unreadable {
            out.push(format!("font {font:?} could not be read ({why}); {used} is used"));
        }
        if self.characters {
            out.push("no font on this computer has some of this title's characters; boxes are drawn".into());
        }
        if self.cut {
            out.push("a caption is too long to show whole; its end is left out".into());
        }
        if self.heavy {
            out.push(
                "a font asks for too much work to draw some of this title's characters; they are plain or left out"
                    .into(),
            );
        }
        out
    }
}

/// A line in display order (`drawtext` with FriBidi: the Unicode bidirectional algorithm, a
/// left-to-right paragraph): right-to-left runs reversed in place, numbers kept left to right.
pub fn visual_order(text: &str) -> String {
    let info = unicode_bidi::BidiInfo::new(text, Some(unicode_bidi::Level::ltr()));
    if !info.has_rtl() {
        return text.to_string();
    }
    info.paragraphs.iter().map(|para| info.reorder_line(para, para.range.clone()).into_owned()).collect()
}

/// Rasterises a plain title in the bundled fonts alone, as the reference export does: what they
/// lack is their empty box, not another font's glyph.
pub fn render(style: &TitleStyle, w: u32, h: u32) -> Option<TitleImage> {
    draw(
        &TitlePlan { style: style.clone(), look: TitleLook::default(), detail: 1, framed: false, caption: None },
        fonts::bundled(),
        w,
        h,
    )
    .ok()?
}

/// Rasterises a title for a `w`×`h` sequence (`None`: it draws nothing), waiting at most `wait`
/// for the computer's fonts when it needs them.
pub fn render_plan(plan: &TitlePlan, w: u32, h: u32, wait: Duration) -> Option<TitleImage> {
    let (library, waiting) = library_for(plan, wait);
    // A font the parser gives up on half way is one title in DM Sans, not a crash.
    let drawn = splice_render::catch_panic(|| Ok(draw(plan, library, w, h)));
    let why = match drawn {
        Ok(Ok(image)) => return image.map(|i| done(i, waiting)),
        Ok(Err(why)) => why,
        Err(e) => {
            log::warn!("a title could not be drawn in its own font: {e}");
            "the file is damaged"
        }
    };
    let mut image = draw(plan, fonts::bundled(), w, h).ok()??;
    image.faults.family = false;
    if fonts::BUNDLED.contains(&plan.style.font.as_str()) {
        // (Not its own font's doing: one that was to draw what it lacks.)
        image.faults.heavy = true;
    } else {
        image.faults.unreadable = Some(why.into());
    }
    Some(done(image, waiting))
}

fn done(mut image: TitleImage, waiting: bool) -> TitleImage {
    image.faults.waiting = waiting;
    image.font_fallback = image.faults.family || image.faults.unreadable.is_some();
    image
}

/// The fonts a title needs: the bundled ones when they have all of it, so that such a title
/// never waits; else the computer's, and whether they are still being read.
pub(crate) fn library_for(plan: &TitlePlan, wait: Duration) -> (Arc<Library>, bool) {
    let own = fonts::bundled();
    let pick = own.pick(&plan.style.font, FaceStyle::REGULAR);
    let text = plan.style.text.chars();
    if pick.family && text.into_iter().all(|c| c.is_whitespace() || c.is_control() || own.has(pick.face, c)) {
        return (own, false);
    }
    match fonts::fonts().wait(wait) {
        Some(l) => (l, false),
        None => (own, true),
    }
}

/// One line's ink: pixels from its left at the pen's origin (or the ink's, further left) and
/// its ink's top.
pub(crate) struct Ink<'a> {
    pub w: i64,
    pub h: i64,
    /// Where they are from: the pen's origin, and the line's ascent above its baseline.
    pub left: i64,
    pub top: i64,
    /// Glyphs with where their origin goes.
    outlines: Vec<(&'a Outline, [f32; 6])>,
    pictures: Vec<(&'a Picture, [f32; 4])>,
    /// The pixels drawn on.
    pub drawn: f64,
}

/// One glyph of a title, shared by every place it is at.
#[derive(Clone)]
pub(crate) enum Shape {
    /// Its unit in ems, and how far it leans to the right for its height.
    Outline(Arc<Outline>, f32, f32),
    Picture(Arc<Picture>),
}

/// The shapes of every different glyph of a title: each is read and drawn once, and may cost its
/// share of what they may cost together. An error says why the title's own font is no use.
pub(crate) fn shapes_of<'l>(
    lines: impl Iterator<Item = &'l Line>,
    shaper: &mut Shaper,
    px: f32,
    text: [f32; 3],
) -> Result<HashMap<Key, Option<Shape>>, &'static str> {
    let mut shapes = HashMap::new();
    let mut fresh = Vec::new();
    for g in lines.flat_map(|l| &l.glyphs) {
        shapes.entry(key(g)).or_insert_with(|| {
            fresh.push(g);
            None
        });
    }
    let most = glyph_cost::share(fresh.len());
    let colours = fresh.iter().filter(|g| g.font.colour).count();
    // (Twice the em at most: some are larger than it, and it is drawn at no more than `px`.)
    let side = ((PICTURES / colours.max(1)) as f64).sqrt().min(f64::from(px) * 2.0 + 16.0) as usize;
    let ask = Ask { px, side: side.min(glyphs::COLOUR_SIDE), text, most };
    for g in fresh {
        let picture = if g.font.colour { glyphs::picture(&g.font, g.id, ask) } else { Err(Missing::Empty) };
        let shape = match picture {
            Ok(p) => Some(Shape::Picture(Arc::new(p))),
            Err(why) => {
                shaper.faults.heavy |= why == Missing::TooMuch;
                match glyphs::outline(&g.font, g.id, most) {
                    Ok(o) => Some({
                        let slant = if g.slanted { SLANT } else { 0.0 };
                        Shape::Outline(Arc::new(o), 1.0 / g.font.units_per_em(), slant)
                    }),
                    Err(Missing::Empty) => None,
                    Err(Missing::TooMuch) if shaper.is_main(&g.font) => return Err(TOO_MUCH),
                    Err(Missing::TooMuch) => {
                        shaper.faults.heavy = true;
                        None
                    }
                }
            }
        };
        shapes.insert(key(g), shape);
    }
    Ok(shapes)
}

/// A glyph by its font (one in memory for the whole title) and number, and whether it leans.
type Key = (usize, u32, bool);

pub(crate) fn key(g: &Glyph) -> Key {
    (Arc::as_ptr(&g.font) as usize, g.id.to_u32(), g.slanted)
}

/// A line's glyphs as shapes, from which its ink at any size follows.
pub(crate) struct Shapes {
    pub ascent: f32,
    pub glyphs: Vec<(Shape, f32, f32)>,
}

/// A line of a title that stands still.
struct Row {
    /// `None`: it is blank.
    shapes: Option<Shapes>,
    /// Its size, of the title's.
    size: f64,
}

/// A title's lines.
struct Rows {
    rows: Vec<Row>,
    /// How high the capitals are in ems, when the lines stand on their baselines (`None`: each is
    /// centred on its ink, as the reference's).
    capitals: Option<f64>,
}

impl Shapes {
    fn of(line: &Line, ascent: f32, shapes: &HashMap<Key, Option<Shape>>) -> Shapes {
        let at = |g: &Glyph| Some((shapes.get(&key(g))?.clone()?, g.x as f32, g.y));
        Shapes { ascent, glyphs: line.glyphs.iter().filter_map(at).collect() }
    }

    /// What going through its glyphs costs at any size.
    pub(crate) fn cost(&self) -> u64 {
        let of = |s: &Shape| match s {
            Shape::Outline(o, ..) => o.work().0 as u64 * 32,
            Shape::Picture(p) => p.px.len() as u64 * 2,
        };
        self.glyphs.iter().map(|g| of(&g.0)).sum()
    }

    fn ink(&self, px: f32) -> Option<Ink<'_>> {
        self.ink_from(px, 0.0)
    }

    /// Its ink when the pen begins `from` pixels to the right of a whole one.
    pub(crate) fn ink_from(&self, px: f32, from: f32) -> Option<Ink<'_>> {
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let mut grow = |c: [f32; 4]| {
            b = [b[0].min(c[0]), b[1].min(c[1]), b[2].max(c[2]), b[3].max(c[3])];
        };
        let base = self.ascent * px;
        let (mut outlines, mut pictures, mut drawn) = (Vec::new(), Vec::new(), 0.0);
        let area = |c: [f32; 4]| f64::from(c[2] - c[0]) * f64::from(c[3] - c[1]);
        for (shape, x, y) in &self.glyphs {
            match shape {
                Shape::Outline(o, unit, slant) => {
                    let k = px * unit;
                    let m = [k, k * slant, x * px + from, 0.0, -k, base - y * px];
                    let c = o.pixels(&m);
                    grow(c);
                    drawn += area(c) + o.work().1 * f64::from(k);
                    outlines.push((&**o, m));
                }
                Shape::Picture(p) => {
                    let (left, top) = ((x + p.place[0]) * px + from, base - (y + p.place[1]) * px);
                    let r = [left, top, left + p.place[2] * px, top + p.place[3] * px];
                    grow([r[0].floor(), r[1].floor(), r[2].ceil(), r[3].ceil()]);
                    drawn += area(r) * 4.0;
                    pictures.push((&**p, r));
                }
            }
        }
        if b[0] > b[2] {
            return None;
        }
        // The ink box from the pen's origin (x 0) so advances before the first ink are kept, as
        // the reference measures it.
        let (x0, y0) = (b[0].min(0.0).floor(), b[1].floor());
        let (w, h) = ((b[2].ceil() - x0) as i64 + 1, (b[3].ceil() - y0) as i64 + 1);
        // Whole pixels, so a glyph's edges fall as they would at the pen's place.
        for (_, m) in &mut outlines {
            m[2] -= x0;
            m[5] -= y0;
        }
        for (_, r) in &mut pictures {
            *r = [r[0] - x0, r[1] - y0, r[2] - x0, r[3] - y0];
        }
        Some(Ink { w, h, left: x0 as i64, top: y0 as i64, outlines, pictures, drawn })
    }
}

/// Where everything goes at one size: whole pixels of the picture's scale.
pub(crate) struct Layout<'a> {
    pub lines: Vec<(i64, i64, Ink<'a>)>,
    /// The box behind the lines: left, top, right, bottom and the corners' radius.
    pub boxed: Option<[i64; 5]>,
    pub border: i64,
    pub shadow: Option<(i64, i64, f32)>,
    /// The picture's place: left, top, right, bottom.
    pub area: [i64; 4],
}

/// A shadow's offset and softness in pixels, and how far round the letters it and the outline of
/// `border` pixels reach.
pub(crate) fn shadow_of(look: &TitleLook, border: i64, fh: f64, scale: f64) -> (Option<(i64, i64, f32)>, i64) {
    let part = |percent: f64| fh * percent / 100.0;
    let shadow = look.shadow.as_ref().map(|s: &Shadow| {
        let off = |v: Option<f64>| v.map_or(SHADOW * scale, part).round() as i64;
        (off(s.x), off(s.y), part(s.blur) as f32)
    });
    let reach = shadow.map_or(0, |(x, y, blur)| x.abs().max(y.abs()) + soft_reach(blur));
    (shadow, border + reach + 2)
}

fn layout<'a>(plan: &TitlePlan, text: &'a Rows, w: u32, h: u32, scale: f64) -> Option<Layout<'a>> {
    let (style, look) = (&plan.style, &plan.look);
    let (fw, fh) = (f64::from(w) * scale, f64::from(h) * scale);
    let mut px = (f64::from(h) * style.size / 100.0).round().max(1.0) * scale;
    let border = (style.stroke_width * fh / 180.0).trunc() as i64;
    let part = |percent: f64| fh * percent / 100.0;
    let around = look.boxed.as_ref().map_or(0.0, |b| part(b.padding) + border as f64);
    let n = text.rows.len() as f64;
    let (mut anchor, mut centre) = (fw * style.x / 100.0, fh * style.y / 100.0);
    if let Some(c) = &plan.caption {
        // Between the margins, smaller where that is not room enough; the box is part of it.
        let half = (n - 1.0) * look.line_spacing / 200.0;
        let edge = part(c.margin) + around;
        px = px.min((fh - 2.0 * edge) / (2.0 * half + OVER + UNDER)).max(1.0);
        centre = if c.top { edge + (half + OVER) * px } else { fh - edge - (half + UNDER) * px };
        let side = fw * (1.0 - crate::captions::WIDE) / 2.0 + around;
        anchor = match style.align {
            Align::Left => side,
            Align::Center => fw / 2.0,
            Align::Right => fw - side,
        };
    }
    let spacing = look.line_spacing / 100.0;
    let mut top = centre - text.rows.iter().map(|r| r.size).sum::<f64>() * px * spacing / 2.0;
    let mut lines = Vec::new();
    // The lines' own room, whatever their letters: what a box is drawn round.
    let mut room: Option<[f64; 4]> = None;
    for (row, line) in text.rows.iter().enumerate() {
        let (px, before) = (px * line.size, top);
        top += px * spacing;
        let Some(shapes) = &line.shapes else { continue };
        let Some(ink) = shapes.ink(px as f32) else { continue };
        let x = match style.align {
            Align::Left => anchor,
            Align::Center => anchor - ink.w as f64 / 2.0,
            Align::Right => anchor - ink.w as f64,
        };
        let (y, over, under) = match text.capitals {
            Some(capitals) => {
                let middle = (before + top) / 2.0;
                let y = middle + (capitals / 2.0 - f64::from(shapes.ascent)) * px + ink.top as f64;
                // (Its ink has a pixel to spare.)
                (y, (middle - OVER * px).min(y), (middle + UNDER * px).max(y + ink.h as f64 - 1.0))
            }
            None => {
                let middle = centre + (row as f64 - (n - 1.0) / 2.0) * px * look.line_spacing / 100.0;
                let half = (px / 2.0).max(ink.h as f64 / 2.0);
                (middle - ink.h as f64 / 2.0, middle - half, middle + half)
            }
        };
        let own = [x, over, x + ink.w as f64, under];
        room = Some(match room {
            Some(r) => [r[0].min(own[0]), r[1].min(own[1]), r[2].max(own[2]), r[3].max(own[3])],
            None => own,
        });
        lines.push((x.trunc() as i64, y.trunc() as i64, ink));
    }
    let room = room?;
    let boxed = look.boxed.as_ref().map(|b| {
        let pad = around;
        let r = [room[0] - pad, room[1] - pad, room[2] + pad, room[3] + pad].map(|v| v.round() as i64);
        let most = (r[2] - r[0]).min(r[3] - r[1]) / 2;
        [r[0], r[1], r[2], r[3], (part(b.radius).round() as i64).min(most)]
    });
    let (shadow, pad) = shadow_of(look, border, fh, scale);
    let mut area = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
    let boxes = lines.iter().map(|(x, y, i)| [x - pad, y - pad, x + i.w + pad, y + i.h + pad]);
    for b in boxes.chain(boxed.map(|b| [b[0] - 1, b[1] - 1, b[2] + 1, b[3] + 1])) {
        area = [area[0].min(b[0]), area[1].min(b[1]), area[2].max(b[2]), area[3].max(b[3])];
    }
    if plan.framed {
        area = [0, 0, fw.round() as i64, fh.round() as i64];
    }
    Some(Layout { lines, boxed, border, shadow, area })
}

/// Draws a title (`None`: there is nothing to draw). An error says why its own font is no use.
fn draw(plan: &TitlePlan, library: Arc<Library>, w: u32, h: u32) -> Result<Option<TitleImage>, &'static str> {
    let (style, look) = (&plan.style, &plan.look);
    let text: String = style.text.chars().take(MAX_CHARS).collect();
    if text.trim().is_empty() {
        return Ok(None);
    }
    let want = FaceStyle { weight: look.weight, italic: look.italic };
    let mut shaper = Shaper::new(library, &style.font, want, (look.letter_spacing / 100.0) as f32, &text);
    let capitals = (plan.caption.is_some() || !look.lines.is_empty()).then(|| f64::from(shaper.capitals()));
    // Each with its size, and where its face's line starts above the baseline.
    let mut shaped: Vec<(Option<Line>, f64, f32)> = Vec::new();
    if let Some(c) = &plan.caption {
        shaper.for_captions();
        let lines = crate::captions::broken(plan, c, &text, &mut shaper, w, h);
        shaped.extend(lines.into_iter().map(|l| (Some(l), 1.0, shaper.ascent())));
    }
    let lines = text.split('\n').take(if plan.caption.is_some() { 0 } else { MAX_LINES });
    for (i, l) in lines.map(|l| l.strip_suffix('\r').unwrap_or(l)).enumerate() {
        let own = look.lines.get(i).or(look.lines.last());
        if let Some(own) = own {
            shaper.face(FaceStyle { weight: own.weight, ..want });
        }
        let line = (!l.trim().is_empty()).then(|| shaper.line(l));
        shaped.push((line, own.map_or(1.0, |o| o.size / 100.0), shaper.ascent()));
    }
    let largest = shaped.iter().map(|l| l.1).fold(0.0, f64::max);
    let px = (f64::from(h) * style.size / 100.0 * largest * f64::from(plan.detail.max(1))) as f32;
    let all = shaped.iter().filter_map(|l| l.0.as_ref());
    let glyphs = shapes_of(all, &mut shaper, px, style.color.map(|c| f32::from(c) / 255.0))?;
    let row = |(line, size, ascent): (Option<Line>, f64, f32)| Row {
        shapes: line.map(|l| Shapes::of(&l, ascent, &glyphs)),
        size,
    };
    let rows = Rows { rows: shaped.into_iter().map(row).collect(), capitals };
    if rows.rows.iter().filter_map(|r| r.shapes.as_ref()).map(Shapes::cost).sum::<u64>() > REPEATED {
        return Err(TOO_MUCH);
    }
    Ok(picture(plan, &rows, shaper.faults, w, h))
}

fn picture(plan: &TitlePlan, text: &Rows, faults: Faults, w: u32, h: u32) -> Option<TitleImage> {
    let (style, look) = (&plan.style, &plan.look);
    let mut scale = f64::from(plan.detail.max(1));
    let mut laid = layout(plan, text, w, h, scale)?;
    // Smaller until it fits (rounding can leave it a little over the first time).
    for _ in 0..8 {
        let (aw, ah) = ((laid.area[2] - laid.area[0]).max(1) as f64, (laid.area[3] - laid.area[1]).max(1) as f64);
        let drawn: f64 = laid.lines.iter().map(|l| l.2.drawn).sum();
        let most = (MAX_AREA as f64 / (aw * ah)).min(DRAWN / drawn.max(1.0));
        let fit = (f64::from(MAX_SIDE) / aw.max(ah)).min(most.sqrt());
        if fit >= 1.0 {
            break;
        }
        scale *= fit * 0.995;
        laid = layout(plan, text, w, h, scale)?;
    }
    let (aw, ah) = (laid.area[2] - laid.area[0], laid.area[3] - laid.area[1]);
    if aw <= 0 || ah <= 0 || aw > i64::from(MAX_SIDE) || ah > i64::from(MAX_SIDE) {
        return None;
    }
    let mut ink = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    let own = laid.lines.iter().map(|(x, y, i)| [*x, *y, x + i.w, y + i.h]);
    for b in own.chain(laid.boxed.map(|b| [b[0], b[1], b[2], b[3]])) {
        let b = b.map(|v| v as f64 / scale);
        ink = [ink[0].min(b[0]), ink[1].min(b[1]), ink[2].max(b[2]), ink[3].max(b[3])];
    }
    Some(TitleImage {
        x: laid.area[0] as i32,
        y: laid.area[1] as i32,
        width: aw as u32,
        height: ah as u32,
        rgba: paint(style, look, &laid),
        scale,
        ink,
        font_fallback: false,
        faults,
    })
}

/// The picture: the box, the shadow, the outline and the letters, over one another.
pub(crate) fn paint(style: &TitleStyle, look: &TitleLook, laid: &Layout) -> Vec<u8> {
    let [x0, y0, x1, y1] = laid.area;
    let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let mut fill = vec![0f32; bw * bh];
    // Colour glyphs, drawn over the letters' fill (premultiplied).
    let mut colour: Option<Vec<[u8; 4]>> = None;
    let inside =
        |x: i64, y: i64| (x >= 0 && y >= 0 && x < bw as i64 && y < bh as i64).then(|| y as usize * bw + x as usize);
    for (lx, ly, ink) in &laid.lines {
        let (ox, oy) = (lx - x0, ly - y0);
        for (outline, m) in &ink.outlines {
            outline.draw(m, |x, y, c| {
                if let Some(i) = inside(ox + x, oy + y) {
                    fill[i] = (fill[i] + c).min(1.0);
                }
            });
        }
        for (picture, r) in &ink.pictures {
            let over = colour.get_or_insert_with(|| vec![[0; 4]; bw * bh]);
            let (w, h) = ((r[2] - r[0]).max(1e-3), (r[3] - r[1]).max(1e-3));
            let step = (picture.w as f32 / w, picture.h as f32 / h);
            for y in r[1].floor() as i64..r[3].ceil() as i64 {
                for x in r[0].floor() as i64..r[2].ceil() as i64 {
                    let Some(i) = inside(ox + x, oy + y) else { continue };
                    let (u, v) = ((x as f32 + 0.5 - r[0]) / w, (y as f32 + 0.5 - r[1]) / h);
                    let c = picture.at(u, v, step);
                    if c[3] > 0.0 {
                        let new: [f32; 4] =
                            std::array::from_fn(|k| c[k] + f32::from(over[i][k]) / 255.0 * (1.0 - c[3]));
                        fill[i] = fill[i].max(new[3].min(1.0));
                        over[i] = new.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
                    }
                }
            }
        }
    }
    let outline = if laid.border > 0 { Some(dilate(&fill, bw, bh, laid.border)) } else { None };
    let shape = outline.as_ref().unwrap_or(&fill);
    let shadow = laid.shadow.map(|(_, _, blur)| if blur > 0.0 { soften(shape, bw, bh, blur) } else { shape.clone() });
    let boxed = look.boxed.as_ref().zip(laid.boxed);
    let mut rgba = vec![0u8; bw * bh * 4];
    for y in 0..bh {
        for x in 0..bw {
            let i = y * bw + x;
            // Over-composite, bottom first (straight alpha).
            let mut c = [0f32; 3];
            let mut a = 0f32;
            let mut over = |col: [f32; 3], cov: f32| {
                if cov <= 0.0 {
                    return;
                }
                let na = cov + a * (1.0 - cov);
                for k in 0..3 {
                    c[k] = (col[k] * cov + c[k] * a * (1.0 - cov)) / na.max(1e-6);
                }
                a = na;
            };
            let rgb = |c: [u8; 3]| c.map(f32::from);
            if let Some((look, b)) = &boxed {
                over(rgb(look.color), rounded(b, x0 + x as i64, y0 + y as i64) * look.opacity as f32);
            }
            if let (Some(s), Some((sx, sy, _)), Some(look)) = (&shadow, laid.shadow, &look.shadow)
                && let Some(from) = inside(x as i64 - sx, y as i64 - sy)
            {
                over(rgb(look.color), s[from] * look.opacity as f32);
            }
            if let Some(o) = &outline {
                over(rgb(style.stroke_color), o[i]);
            }
            match colour.as_ref().map(|c| c[i].map(|v| f32::from(v) / 255.0)).filter(|c| c[3] > 0.0) {
                Some(p) => over([0, 1, 2].map(|k| (p[k] / p[3]).clamp(0.0, 1.0) * 255.0), p[3]),
                None => over(rgb(style.color), fill[i]),
            }
            rgba[i * 4..i * 4 + 4].copy_from_slice(&[
                c[0].round() as u8,
                c[1].round() as u8,
                c[2].round() as u8,
                (a * 255.0).round() as u8,
            ]);
        }
    }
    rgba
}

/// How much of pixel (`x`, `y`) a box with rounded corners covers.
fn rounded(&[x0, y0, x1, y1, r]: &[i64; 5], x: i64, y: i64) -> f32 {
    if x < x0 || y < y0 || x >= x1 || y >= y1 {
        return 0.0;
    }
    // How far into a corner's square the pixel's centre is.
    let into = |p: i64, lo: i64, hi: i64| {
        let c = p as f32 + 0.5;
        ((lo + r) as f32 - c).max(c - (hi - r) as f32).max(0.0)
    };
    let (dx, dy) = (into(x, x0, x1), into(y, y0, y1));
    if dx == 0.0 || dy == 0.0 {
        return 1.0;
    }
    (r as f32 + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0)
}

/// `cov` grown by a disc of `r` pixels (the outline): at each pixel the largest of `cov · w`
/// around it, where `w` is 1 to `r − 0.5` away and falls to 0 at `r + 0.5`.
///
/// Most pixels are settled by how far the nearest ink is; the search over the disc's rim is only
/// for the outline's own edge.
fn dilate(cov: &[f32], w: usize, h: usize, r: i64) -> Vec<f32> {
    let rim = r as f32 + 0.5;
    // Rounding leaves traces of ink beside a letter and its inside a little short of 1; hairlines
    // reach much less.
    let any = nearest(cov, w, h, r + 2, |c| c > 1.0 / 512.0);
    let most = cov.iter().copied().fold(0.0, f32::max);
    let full = nearest(cov, w, h, r + 2, |c| c >= most * 0.99);
    let mut offsets: Vec<(f32, i64, i64, f32)> = (-r - 1..=r + 1)
        .flat_map(|dy| (-r - 1..=r + 1).map(move |dx| (dx, dy)))
        .filter_map(|(dx, dy)| {
            let d = ((dx * dx + dy * dy) as f32).sqrt();
            let wgt = (rim - d).clamp(0.0, 1.0);
            (wgt > 0.0).then_some((d, dx, dy, wgt))
        })
        .collect();
    offsets.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = vec![0f32; w * h];
    for (i, out) in out.iter_mut().enumerate() {
        if any[i] >= rim {
            continue;
        }
        if full[i] <= r as f32 - 0.5 {
            *out = most;
            continue;
        }
        let (x, y) = ((i % w) as i64, (i / w) as i64);
        // Nothing nearer than the nearest ink.
        let first = offsets.partition_point(|o| o.0 < any[i] - 0.01);
        let mut m = 0f32;
        for &(_, dx, dy, wgt) in &offsets[first..] {
            if wgt <= m {
                break;
            }
            let (sx, sy) = (x + dx, y + dy);
            if sx >= 0 && sy >= 0 && (sx as usize) < w && (sy as usize) < h {
                m = m.max(cov[sy as usize * w + sx as usize] * wgt);
            }
        }
        *out = m;
    }
    out
}

/// How far each pixel is from the nearest one `of` picks, in pixels (at most about `limit`, for
/// anything further): a pass down the columns, then the nearest of them along each row.
fn nearest(cov: &[f32], w: usize, h: usize, limit: i64, of: impl Fn(f32) -> bool) -> Vec<f32> {
    let far = limit as i32;
    let mut column = vec![far; w * h];
    for x in 0..w {
        let mut d = far;
        for y in 0..h {
            let i = y * w + x;
            d = if of(cov[i]) { 0 } else { (d + 1).min(far) };
            column[i] = d;
        }
        let mut d = far;
        for y in (0..h).rev() {
            let i = y * w + x;
            d = column[i].min((d + 1).min(far));
            column[i] = d;
        }
    }
    let mut out = vec![far as f32; w * h];
    // The lower envelope of the columns' parabolas (Felzenszwalb and Huttenlocher).
    let (mut at, mut from) = (vec![0usize; w], vec![0f32; w + 1]);
    for y in 0..h {
        let row = &column[y * w..(y + 1) * w];
        let high = |x: usize| (row[x] as f32).powi(2) + (x as f32).powi(2);
        let mut k: Option<usize> = None;
        for (q, d) in row.iter().enumerate() {
            if *d >= far {
                continue;
            }
            let meet = |p: usize| (high(q) - high(p)) / (2.0 * (q as f32 - p as f32));
            let mut top = k;
            while let Some(t) = top
                && t > 0
                && meet(at[t]) <= from[t]
            {
                top = Some(t - 1);
            }
            let n = match top {
                Some(0) if meet(at[0]) <= from[0] => 0,
                Some(t) => {
                    from[t + 1] = meet(at[t]);
                    t + 1
                }
                None => 0,
            };
            if n == 0 {
                from[0] = f32::NEG_INFINITY;
            }
            at[n] = q;
            k = Some(n);
        }
        let Some(last) = k else { continue };
        let mut t = 0;
        for x in 0..w {
            while t < last && from[t + 1] < x as f32 {
                t += 1;
            }
            let dx = x as f32 - at[t] as f32;
            out[y * w + x] = dx.hypot(row[at[t]] as f32);
        }
    }
    out
}

/// The box blurs that stand in for a Gaussian of a softness: three of this radius.
fn soft_radius(blur: f32) -> i64 {
    (blur / 2.0).round() as i64
}

/// How far a softened shape spreads.
fn soft_reach(blur: f32) -> i64 {
    if blur > 0.0 { 3 * soft_radius(blur) + 1 } else { 0 }
}

/// `cov` softened over about `blur` pixels.
fn soften(cov: &[f32], w: usize, h: usize, blur: f32) -> Vec<f32> {
    let r = soft_radius(blur) as usize;
    let mut a = cov.to_vec();
    if r == 0 {
        return a;
    }
    let mut line = vec![0f32; w.max(h)];
    let span = (2 * r + 1) as f64;
    let mut pass = |a: &mut [f32], start: usize, step: usize, n: usize| {
        for (k, l) in line[..n].iter_mut().enumerate() {
            *l = a[start + k * step];
        }
        let mut sum: f64 = line[..n.min(r)].iter().map(|v| f64::from(*v)).sum();
        for k in 0..n {
            if k + r < n {
                sum += f64::from(line[k + r]);
            }
            a[start + k * step] = (sum / span).clamp(0.0, 1.0) as f32;
            if k >= r {
                sum -= f64::from(line[k - r]);
            }
        }
    };
    for _ in 0..3 {
        (0..h).for_each(|y| pass(&mut a, y * w, 1, w));
        (0..w).for_each(|x| pass(&mut a, x, w, h));
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(text: &str) -> TitleStyle {
        TitleStyle {
            text: text.into(),
            font: "DM Sans".into(),
            size: 10.0,
            color: [255, 0, 0],
            x: 50.0,
            y: 50.0,
            align: Align::Center,
            stroke_width: 0.0,
            stroke_color: [0, 0, 0],
        }
    }

    #[test]
    fn a_title_is_centred_where_its_style_says() {
        let img = render(&style("HELLO"), 1920, 1080).unwrap();
        // The ink is centred on (960, 540) to within the shadow and padding.
        let (mut sx, mut sy, mut n) = (0.0, 0.0, 0.0);
        for y in 0..img.height as usize {
            for x in 0..img.width as usize {
                let p = &img.rgba[(y * img.width as usize + x) * 4..][..4];
                if p[0] > 200 && p[3] > 200 {
                    sx += (img.x + x as i32) as f64;
                    sy += (img.y + y as i32) as f64;
                    n += 1.0;
                }
            }
        }
        assert!(n > 1000.0, "{n}");
        assert!((sx / n - 960.0).abs() < 12.0 && (sy / n - 540.0).abs() < 12.0, "{} {}", sx / n, sy / n);
    }

    #[test]
    fn blank_titles_draw_nothing_and_rows_keep_their_place() {
        assert!(render(&style("  \n "), 1920, 1080).is_none());
        let one = render(&style("A"), 1920, 1080).unwrap();
        let two = render(&style("\nA"), 1920, 1080).unwrap();
        // The second row is 1.2 × 108 px below the block's centre: 0.6 × 108 lower than alone.
        assert!(((two.y - one.y) as f64 - 64.8).abs() <= 1.0, "{} {}", one.y, two.y);
    }

    #[test]
    fn a_title_of_an_older_project_is_drawn_as_it_was() {
        // The boxes the rasteriser before other fonts and shaping made for these.
        let fixed = TitleStyle {
            font: "IBM Plex Mono".into(),
            size: 9.0,
            y: 78.0,
            stroke_width: 8.0,
            ..style("The quick brown fox\njumps over fi")
        };
        let i = render(&fixed, 1920, 1080).unwrap();
        assert_eq!((i.x, i.y, i.width, i.height), (356, 684, 1207, 316));
        // DM Sans stands on the same rows; its letters are kerned as the reference's are, whose
        // ink is 353 pixels wide here (374 with the padding before).
        let i = render(&TitleStyle { size: 8.0, y: 78.0, ..style("Your title") }, 1920, 1080).unwrap();
        assert_eq!((i.y, i.height), (803, 77));
        let inked = |x: u32| {
            (0..i.height).any(|y| {
                let p = &i.rgba[((y * i.width + x) * 4) as usize..][..4];
                p[0] > 64 && p[3] > 128
            })
        };
        let (first, last) = ((0..i.width).find(|x| inked(*x)), (0..i.width).rfind(|x| inked(*x)));
        let wide = last.unwrap() - first.unwrap() + 1;
        assert!((352..=354).contains(&wide), "{wide}");
    }

    #[test]
    fn a_title_has_a_bounded_picture_whatever_it_asks() {
        let long = "W".repeat(64 * 1024);
        let tall = "W\n".repeat(400);
        for (text, size, w, h) in [(&long, 100.0, 7680, 4320), (&long, 2.0, 3840, 2160), (&tall, 100.0, 7680, 4320)] {
            let shadow = Shadow { x: Some(20.0), y: Some(20.0), blur: 20.0, color: [0; 3], opacity: 1.0 };
            let boxed = crate::plan::Boxed { color: [0; 3], opacity: 1.0, padding: 20.0, radius: 20.0 };
            let look =
                TitleLook { shadow: Some(shadow), boxed: Some(boxed), letter_spacing: 100.0, ..Default::default() };
            let plan = TitlePlan {
                style: TitleStyle { size, stroke_width: 8.0, ..style(text) },
                look,
                detail: 4,
                framed: false,
                caption: None,
            };
            let i = draw(&plan, fonts::bundled(), w, h).unwrap().unwrap();
            assert!(i.width <= MAX_SIDE && i.height <= MAX_SIDE, "{}x{}", i.width, i.height);
            assert!(u64::from(i.width) * u64::from(i.height) <= MAX_AREA, "{}x{}", i.width, i.height);
            assert!(i.scale < 1.0 && i.ink.iter().all(|v| v.is_finite()));
        }
    }

    #[test]
    fn an_outline_is_a_disc_round_the_ink() {
        // The straightforward definition, against the one that skips what is settled.
        let (w, h, r) = (40usize, 30usize, 5i64);
        let mut cov = vec![0f32; w * h];
        for (i, c) in cov.iter_mut().enumerate() {
            let k = (i * 7919) % 101;
            *c = if k < 3 {
                1.0
            } else if k < 6 {
                k as f32 / 8.0
            } else {
                0.0
            };
        }
        let fast = dilate(&cov, w, h, r);
        for y in 0..h as i64 {
            for x in 0..w as i64 {
                let mut m = 0f32;
                for sy in 0..h as i64 {
                    for sx in 0..w as i64 {
                        let d = (((sx - x).pow(2) + (sy - y).pow(2)) as f32).sqrt();
                        m = m.max(cov[sy as usize * w + sx as usize] * (r as f32 + 0.5 - d).clamp(0.0, 1.0));
                    }
                }
                let f = fast[y as usize * w + x as usize];
                assert!((f - m).abs() < 1e-3, "{x},{y}: {f} {m}");
            }
        }
    }

    fn plan(text: &str, size: f64) -> TitlePlan {
        TitlePlan {
            style: TitleStyle { size, ..style(text) },
            look: TitleLook::default(),
            detail: 1,
            framed: false,
            caption: None,
        }
    }

    #[test]
    fn what_could_not_be_drawn_as_asked_is_said() {
        let said = |f: Faults| f.notes("Some Sans", FaceStyle::REGULAR).join("; ");
        assert_eq!(said(Faults::default()), "");
        assert!(said(Faults { heavy: true, ..Default::default() }).contains("too much work"));
        assert!(said(Faults { characters: true, ..Default::default() }).contains("boxes are drawn"));
        let bold = FaceStyle { weight: 700, italic: false };
        let line = said(Faults { line_style: Some((bold, FaceStyle::REGULAR)), ..Default::default() });
        assert!(line.contains("no Bold") && line.contains("Regular is used"), "{line}");
    }

    #[test]
    fn a_soft_shadow_is_whole() {
        let shadow = Shadow { x: Some(0.0), y: Some(0.0), blur: 6.0, color: [0; 3], opacity: 1.0 };
        let look = TitleLook { shadow: Some(shadow), ..Default::default() };
        let i = draw(&TitlePlan { look, ..plan("H", 20.0) }, fonts::bundled(), 640, 360).unwrap().unwrap();
        let (w, h) = (i.width as usize, i.height as usize);
        let alpha = |x: usize, y: usize| i.rgba[(y * w + x) * 4 + 3];
        let edge = (0..w).flat_map(|x| [alpha(x, 0), alpha(x, h - 1)]);
        let edge = edge.chain((0..h).flat_map(|y| [alpha(0, y), alpha(w - 1, y)])).max().unwrap();
        assert!(edge <= 1, "it has faded out before the picture ends: {edge}");
        assert!((0..w).any(|x| (1..100).contains(&alpha(x, h / 2))), "it is soft");
    }

    #[test]
    fn a_glyph_is_kept_once_however_often_it_is_there() {
        let text = "😀".repeat(400);
        let mut shaper = Shaper::new(fonts::testing(), "DM Sans", FaceStyle::REGULAR, 0.0, &text);
        let lines = [Some(shaper.line(&text))];
        let made = shapes_of(lines.iter().flatten(), &mut shaper, 1000.0, [1.0; 3]).unwrap();
        assert_eq!(made.len(), 1);
        let shapes = Shapes::of(lines[0].as_ref().unwrap(), 1.0, &made);
        assert_eq!(shapes.glyphs.len(), 400);
        let Some(Some(Shape::Picture(one))) = made.values().next() else { panic!("a picture") };
        assert!(shapes.glyphs.iter().all(|g| matches!(&g.0, Shape::Picture(p) if Arc::ptr_eq(p, one))));
        assert!(one.w.max(one.h) <= glyphs::COLOUR_SIDE && one.w * one.h <= PICTURES);
        // Drawing refers to it too.
        let ink = shapes.ink(30.0).unwrap();
        assert!(ink.pictures.iter().all(|p| std::ptr::eq(p.0, &**one)));
    }

    #[test]
    fn letters_on_top_of_each_other_are_drawn_smaller_when_there_are_too_many() {
        // As a font can place them: 3000 of one letter at one place.
        let mut shaper = Shaper::new(fonts::bundled(), "DM Sans", FaceStyle::REGULAR, 0.0, "W");
        let mut lines = [Some(shaper.line("W"))];
        let made = shapes_of(lines.iter().flatten(), &mut shaper, 1000.0, [1.0; 3]).unwrap();
        let line = lines[0].take().unwrap();
        let one = Shapes::of(&line, 1.0, &made);
        let pile = Shapes { ascent: 1.0, glyphs: vec![one.glyphs[0].clone(); 3000] };
        let drawn = |s: f64| pile.ink(2000.0 * s as f32).unwrap().drawn;
        assert!(drawn(1.0) > DRAWN * 4.0);
        let i = picture(
            &plan("W", 100.0),
            &Rows { rows: vec![Row { shapes: Some(pile), size: 1.0 }], capitals: None },
            Faults::default(),
            3840,
            2000,
        )
        .unwrap();
        let pile = Shapes { ascent: 1.0, glyphs: vec![one.glyphs[0].clone(); 3000] };
        assert!(i.scale < 0.6 && pile.ink(2000.0 * i.scale as f32).unwrap().drawn <= DRAWN * 1.01, "{}", i.scale);
        assert!(i.scale > 0.1, "no smaller than it has to be: {}", i.scale);
    }

    #[test]
    fn an_ordinary_emoji_is_whole_among_five_hundred_others() {
        // (What it costs is its size and shape, not where its layers lie.)
        let l = fonts::testing();
        let font = l.load(l.pick("Splice Test Emoji", FaceStyle::REGULAR).face, FaceStyle::REGULAR).unwrap();
        let id = skrifa::MetadataProvider::charmap(&font.font()).map('😀').unwrap();
        let ask = Ask { px: 700.0, side: 183, text: [1.0; 3], most: glyph_cost::share(MAX_CHARS) };
        let Ok(p) = glyphs::picture(&font, id, ask) else { panic!("a picture") };
        assert!(p.w.max(p.h) > 180, "{}x{}", p.w, p.h);
    }

    #[test]
    fn a_layer_can_have_the_text_s_own_colour() {
        // The test emoji's first layer in the "text" colour (0xFFFF).
        let l = fonts::testing();
        let own = l.load(l.pick("Splice Test Emoji", FaceStyle::REGULAR).face, FaceStyle::REGULAR).unwrap();
        let id = skrifa::MetadataProvider::charmap(&own.font()).map('😀').unwrap();
        // COLR version 0: one glyph of one layer.
        let mut colr = vec![0, 0, 0, 1, 0, 0, 0, 14, 0, 0, 0, 20, 0, 1];
        colr.extend((id.to_u32() as u16).to_be_bytes());
        colr.extend([0, 0, 0, 1, 0, 2, 0xff, 0xff]);
        let font = fonts::loaded_with("emoji-colr.ttf", &[(b"COLR", colr)]);
        let ask = Ask { px: 64.0, side: 128, text: [1.0, 0.5, 0.0], most: glyph_cost::GLYPH };
        let Ok(p) = glyphs::picture(&font, id, ask) else { panic!("a picture") };
        let solid: Vec<[u8; 4]> = p.px.iter().copied().filter(|c| c[3] == 255).collect();
        // (An edge that is all but whole may come out one level darker.)
        let odd = solid.iter().find(|c| c[0] < 254 || !(127..=128).contains(&c[1]) || c[2] != 0);
        assert!(solid.len() > 100 && odd.is_none(), "{} {odd:?}", solid.len());
    }
}
