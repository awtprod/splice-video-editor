//! Titles: text rasterised on the CPU into a straight-alpha RGBA picture, laid out as the
//! reference export lays it out with FFmpeg's `drawtext` (`render_movie.py` `_titles`):
//!
//! * font size `round(H · size / 100)` pixels; up to 20 lines of up to 500 characters in all;
//!   blank lines keep their row but draw nothing;
//! * each line anchored at `W · x / 100` (left edge, centre or right edge by `align`), its
//!   ink box's top at `H · y / 100 + (row − (lines − 1)/2) · 1.2 · size − text_h / 2`;
//! * a black shadow 3 pixels right and down, always; a border of `trunc(strokeWidth · H / 180)`
//!   pixels in the stroke colour; then the fill.
//!
//! The size is the em, as FreeType takes it ([`em_scale`]), and each line is laid out in display
//! order by the Unicode bidirectional algorithm ([`visual_order`]), as `drawtext` does with
//! FriBidi.
//!
//! Glyphs come from the bundled fonts (DM Sans and IBM Plex Mono, SIL Open Font Licence, in
//! `assets/fonts` with their licences) through `ab_glyph`; the reference uses FreeType, so edge
//! pixels differ slightly (hinting and anti-aliasing), not positions or colours.

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};

use crate::plan::{Align, TitleStyle};

static DM_SANS: &[u8] = include_bytes!("../../../assets/fonts/dm-sans.ttf");
static PLEX_MONO: &[u8] = include_bytes!("../../../assets/fonts/plex-mono.ttf");

/// A rasterised title: `width`×`height` straight-alpha RGBA8 placed at (`x`, `y`) in sequence
/// pixels.
pub struct TitleImage {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// The font family was not one of the bundled ones and DM Sans was used.
    pub font_fallback: bool,
}

/// Whether a family is bundled.
pub fn has_font(family: &str) -> bool {
    matches!(family, "DM Sans" | "IBM Plex Mono")
}

fn font(family: &str) -> FontRef<'static> {
    let data = if family == "IBM Plex Mono" { PLEX_MONO } else { DM_SANS };
    FontRef::try_from_slice(data).expect("bundled font parses")
}

/// One line's coverage: `w`×`h` alpha (0–1) with the ink box's top-left at (0, 0).
struct Line {
    w: usize,
    h: usize,
    cov: Vec<f32>,
}

/// The scale for a `px`-pixel font as FreeType sizes it (`drawtext`'s `fontsize` is the em):
/// `ab_glyph`'s [`PxScale`] is the ascent-to-descent height instead, which for DM Sans is about
/// 1.3 em, so `PxScale::from(px)` drew titles about a quarter smaller than the reference.
pub fn em_scale(font: &FontRef<'_>, px: f32) -> PxScale {
    let em = font.units_per_em().unwrap_or(1000.0);
    PxScale::from(px * font.height_unscaled() / em)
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

fn rasterize_line(font: &FontRef<'_>, px: f32, text: &str) -> Option<Line> {
    let scale = em_scale(font, px);
    let scaled = font.as_scaled(scale);
    let mut glyphs = Vec::new();
    let mut caret = 0.0f32;
    let mut last = None;
    for ch in visual_order(text).chars() {
        let id = scaled.glyph_id(ch);
        if let Some(prev) = last {
            caret += scaled.kern(prev, id);
        }
        let g = id.with_scale_and_position(scale, ab_glyph::point(caret, scaled.ascent()));
        caret += scaled.h_advance(id);
        last = Some(id);
        glyphs.push(g);
    }
    let outlined: Vec<_> = glyphs.into_iter().filter_map(|g| font.outline_glyph(g)).collect();
    if outlined.is_empty() {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for g in &outlined {
        let b = g.px_bounds();
        x0 = x0.min(b.min.x);
        y0 = y0.min(b.min.y);
        x1 = x1.max(b.max.x);
        y1 = y1.max(b.max.y);
    }
    // The ink box from the pen's origin (x 0) so advances before the first ink are kept.
    let x0 = x0.min(0.0).floor();
    let y0 = y0.floor();
    let (w, h) = ((x1.ceil() - x0) as usize + 1, (y1.ceil() - y0) as usize + 1);
    let mut cov = vec![0f32; w * h];
    for g in &outlined {
        let b = g.px_bounds();
        let (ox, oy) = ((b.min.x - x0) as i64, (b.min.y - y0) as i64);
        g.draw(|gx, gy, c| {
            let (x, y) = (ox + gx as i64, oy + gy as i64);
            if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
                let i = y as usize * w + x as usize;
                cov[i] = (cov[i] + c).min(1.0);
            }
        });
    }
    // The reference measures the text from its pen origin to the end of its ink.
    Some(Line { w, h, cov })
}

/// A disc dilation of `cov` by `r` pixels (the border).
fn dilate(cov: &[f32], w: usize, h: usize, r: i64) -> Vec<f32> {
    if r <= 0 {
        return cov.to_vec();
    }
    let mut out = vec![0f32; w * h];
    let offsets: Vec<(i64, i64, f32)> = (-r - 1..=r + 1)
        .flat_map(|dy| (-r - 1..=r + 1).map(move |dx| (dx, dy)))
        .filter_map(|(dx, dy)| {
            let d = ((dx * dx + dy * dy) as f32).sqrt();
            let wgt = (r as f32 + 0.5 - d).clamp(0.0, 1.0);
            (wgt > 0.0).then_some((dx, dy, wgt))
        })
        .collect();
    for y in 0..h as i64 {
        for x in 0..w as i64 {
            let mut m = 0f32;
            for &(dx, dy, wgt) in &offsets {
                let (sx, sy) = (x + dx, y + dy);
                if sx >= 0 && sy >= 0 && (sx as usize) < w && (sy as usize) < h {
                    m = m.max(cov[sy as usize * w + sx as usize] * wgt);
                }
            }
            out[y as usize * w + x as usize] = m;
        }
    }
    out
}

/// Rasterises a title for a `w`×`h` sequence.
pub fn render(style: &TitleStyle, w: u32, h: u32) -> Option<TitleImage> {
    let font = font(&style.font);
    let px = (h as f64 * style.size / 100.0).round().max(1.0) as f32;
    let lines: Vec<&str> = style.text.split('\n').take(20).collect();
    let n = lines.len();
    let border = (style.stroke_width * h as f64 / 180.0).trunc() as i64;
    const SHADOW: i64 = 3;
    let pad = border + SHADOW + 2;
    struct Placed {
        x: i64,
        y: i64,
        line: Line,
    }
    let mut placed = Vec::new();
    for (row, text) in lines.iter().enumerate() {
        let text = text.strip_suffix('\r').unwrap_or(text);
        if text.trim().is_empty() {
            continue;
        }
        let Some(line) = rasterize_line(&font, px, text) else { continue };
        let anchor = w as f64 * style.x / 100.0;
        let x = match style.align {
            Align::Left => anchor,
            Align::Center => anchor - line.w as f64 / 2.0,
            Align::Right => anchor - line.w as f64,
        };
        let off = (row as f64 - (n as f64 - 1.0) / 2.0) * px as f64 * 1.2;
        let y = h as f64 * style.y / 100.0 + off - line.h as f64 / 2.0;
        placed.push(Placed { x: x.trunc() as i64, y: y.trunc() as i64, line });
    }
    if placed.is_empty() {
        return None;
    }
    let x0 = placed.iter().map(|p| p.x).min()? - pad;
    let y0 = placed.iter().map(|p| p.y).min()? - pad;
    let x1 = placed.iter().map(|p| p.x + p.line.w as i64).max()? + pad;
    let y1 = placed.iter().map(|p| p.y + p.line.h as i64).max()? + pad;
    let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    // Coverage of fill, border and shadow over the whole box.
    let mut fill = vec![0f32; bw * bh];
    for p in &placed {
        for y in 0..p.line.h {
            for x in 0..p.line.w {
                let (tx, ty) = ((p.x - x0) as usize + x, (p.y - y0) as usize + y);
                let i = ty * bw + tx;
                fill[i] = fill[i].max(p.line.cov[y * p.line.w + x]);
            }
        }
    }
    let outline = dilate(&fill, bw, bh, border);
    let mut rgba = vec![0u8; bw * bh * 4];
    for y in 0..bh {
        for x in 0..bw {
            let i = y * bw + x;
            // Shadow: the outlined text's shape, 3 pixels right and down, in black.
            let s = if x >= SHADOW as usize && y >= SHADOW as usize {
                outline[(y - SHADOW as usize) * bw + (x - SHADOW as usize)]
            } else {
                0.0
            };
            let (b, f) = (if border > 0 { outline[i] } else { 0.0 }, fill[i]);
            // Over-composite shadow, then border, then fill (straight alpha).
            let mut c = [0f32; 3];
            let mut a = 0f32;
            for (col, cov) in [([0u8, 0, 0], s), (style.stroke_color, b), (style.color, f)] {
                if cov <= 0.0 {
                    continue;
                }
                let na = cov + a * (1.0 - cov);
                for k in 0..3 {
                    c[k] = (col[k] as f32 * cov + c[k] * a * (1.0 - cov)) / na.max(1e-6);
                }
                a = na;
            }
            rgba[i * 4..i * 4 + 4].copy_from_slice(&[
                c[0].round() as u8,
                c[1].round() as u8,
                c[2].round() as u8,
                (a * 255.0).round() as u8,
            ]);
        }
    }
    Some(TitleImage {
        x: x0 as i32,
        y: y0 as i32,
        width: bw as u32,
        height: bh as u32,
        rgba,
        font_fallback: !has_font(&style.font),
    })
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
}
