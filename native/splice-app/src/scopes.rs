//! The scopes panel: waveform, RGB parade, vectorscope and histogram of the program frame,
//! counted on the GPU by `splice-render` from the monitor's own picture (the signal the export
//! writes) on the program's render thread, at most every
//! [`crate::engine::SCOPES_EVERY`] while playing. Trace brightness follows the reference's
//! `scopes.js`: the square root of a bin's share of its column (or of the picture).

use std::sync::Arc;

use egui::{Color32, ColorImage, Rect, RichText, Stroke, TextureHandle, TextureOptions, Ui, pos2, vec2};
use splice_render::ScopeData;

use crate::app::SpliceApp;
use crate::theme;

/// Which scope is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ScopeKind {
    #[default]
    Waveform,
    Parade,
    Vectorscope,
    Histogram,
}

impl ScopeKind {
    pub const ALL: [ScopeKind; 4] =
        [ScopeKind::Waveform, ScopeKind::Parade, ScopeKind::Vectorscope, ScopeKind::Histogram];
    pub fn label(self) -> &'static str {
        match self {
            ScopeKind::Waveform => "Waveform",
            ScopeKind::Parade => "Parade",
            ScopeKind::Vectorscope => "Vectorscope",
            ScopeKind::Histogram => "Histogram",
        }
    }
}

/// The panel's state.
#[derive(Default)]
pub struct ScopesView {
    pub kind: ScopeKind,
    texture: Option<(TextureHandle, ScopeKind, u64)>,
    /// The measurements drawn last (tests read them).
    pub data: Option<Arc<ScopeData>>,
    /// Measurements taken in since the panel opened.
    pub updates: u64,
    seen: u64,
}

fn trace(alpha: f32, c: [u8; 3]) -> Color32 {
    let a = alpha.clamp(0.0, 1.0);
    Color32::from_rgba_unmultiplied(c[0], c[1], c[2], (a * 255.0) as u8)
}

/// A waveform-like image: `columns × levels` counts, level 0 at the bottom.
fn column_image(
    counts: &[u32],
    columns: usize,
    levels: usize,
    per_column: f32,
    colour: [u8; 3],
    out: &mut ColorImage,
    x0: usize,
) {
    for c in 0..columns {
        for l in 0..levels {
            let n = counts[c * levels + l];
            if n == 0 {
                continue;
            }
            let a = 0.25 + 0.75 * (n as f32 / per_column.max(1.0) * 12.0).sqrt().min(1.0);
            let y = levels - 1 - l;
            out[(x0 + c, y)] = trace(a, colour);
        }
    }
}

/// The image of a scope (`None` for the histogram, which is drawn as lines).
pub fn image(d: &ScopeData, kind: ScopeKind) -> Option<ColorImage> {
    let (cols, levels) = (d.columns as usize, d.levels as usize);
    let per_column = d.samples as f32 / cols.max(1) as f32;
    match kind {
        ScopeKind::Waveform => {
            let mut img = ColorImage::filled([cols, levels], Color32::TRANSPARENT);
            column_image(&d.waveform, cols, levels, per_column, [140, 230, 150], &mut img, 0);
            Some(img)
        }
        ScopeKind::Parade => {
            let mut img = ColorImage::filled([cols * 3, levels], Color32::TRANSPARENT);
            let colours = [[235, 90, 90], [90, 220, 110], [110, 150, 245]];
            for (ch, colour) in colours.iter().enumerate() {
                column_image(&d.parade[ch], cols, levels, per_column, *colour, &mut img, ch * cols);
            }
            Some(img)
        }
        ScopeKind::Vectorscope => {
            let n = d.vector_cells as usize;
            let mut img = ColorImage::filled([n, n], Color32::TRANSPARENT);
            for row in 0..n {
                for col in 0..n {
                    let c = d.vector[row * n + col];
                    if c > 0 {
                        let a = 0.3 + 0.7 * (c as f32 / d.samples.max(1) as f32 * 60.0).sqrt().min(1.0);
                        img[(col, row)] = trace(a, [200, 240, 200]);
                    }
                }
            }
            Some(img)
        }
        ScopeKind::Histogram => None,
    }
}

impl SpliceApp {
    /// The scopes panel.
    pub fn scopes_ui(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            for k in ScopeKind::ALL {
                ui.selectable_value(&mut self.scopes.kind, k, k.label());
            }
            if let Some(note) = self.scopes_proxies() {
                ui.label(RichText::new(note).small().color(theme::WARN));
            }
        });
        if self.selection_shown().is_some() {
            let note = RichText::new("Selection view").color(theme::ACCENT);
            ui.label(note).on_hover_text(
                "The scopes measure the monitor, and that shows what a correction selects, with the rest grey",
            );
        }
        if let Some((d, seen)) = self.program.renderer.scopes()
            && seen != self.scopes.seen
        {
            self.scopes.seen = seen;
            self.scopes.updates += 1;
            self.scopes.data = Some(d);
        }
        let Some(d) = self.scopes.data.clone() else {
            ui.label(
                RichText::new(if self.gpu.is_some() { "Measuring…" } else { "Scopes need a GPU." }).color(theme::MUTED),
            );
            return;
        };
        let kind = self.scopes.kind;
        let stale = self.scopes.texture.as_ref().is_none_or(|(_, k, s)| *k != kind || *s != self.scopes.updates);
        if stale && let Some(img) = image(&d, kind) {
            let t = ui.ctx().load_texture("scope", img, TextureOptions::LINEAR);
            self.scopes.texture = Some((t, kind, self.scopes.updates));
        }
        let avail = ui.available_size() - vec2(0.0, 18.0);
        let size = if kind == ScopeKind::Vectorscope {
            let s = avail.x.min(avail.y).max(64.0);
            vec2(s, s)
        } else {
            vec2(avail.x.max(64.0), avail.y.max(48.0))
        };
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::from_rgb(10, 12, 11));
        let grid = Stroke::new(1.0, Color32::from_gray(52));
        let legal = Stroke::new(1.0, Color32::from_rgb(200, 150, 40));
        match kind {
            ScopeKind::Waveform | ScopeKind::Parade | ScopeKind::Histogram => {
                if let Some((t, _, _)) = &self.scopes.texture
                    && kind != ScopeKind::Histogram
                {
                    painter.image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                }
                if kind == ScopeKind::Histogram {
                    let colours = [
                        Color32::from_rgb(235, 90, 90),
                        Color32::from_rgb(90, 220, 110),
                        Color32::from_rgb(110, 150, 245),
                        Color32::from_gray(220),
                    ];
                    let peak = d.histogram.iter().flat_map(|h| h.iter().copied()).max().unwrap_or(1).max(1) as f32;
                    for (ch, h) in d.histogram.iter().enumerate() {
                        let pts: Vec<egui::Pos2> = h
                            .iter()
                            .enumerate()
                            .map(|(i, c)| {
                                let x = rect.min.x + rect.width() * i as f32 / (h.len().max(2) - 1) as f32;
                                let y = rect.max.y - rect.height() * (*c as f32 / peak).sqrt();
                                pos2(x, y)
                            })
                            .collect();
                        painter.add(egui::Shape::line(pts, Stroke::new(1.0, colours[ch])));
                    }
                } else {
                    for f in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
                        let y = rect.max.y - rect.height() * f;
                        painter.line_segment([pos2(rect.min.x, y), pos2(rect.max.x, y)], grid);
                        painter.text(
                            pos2(rect.min.x + 2.0, y - 1.0),
                            egui::Align2::LEFT_BOTTOM,
                            format!("{}", (f * 100.0) as i32),
                            egui::FontId::monospace(9.0),
                            Color32::from_gray(120),
                        );
                    }
                    for code in [16.0f32, 235.0] {
                        let y = rect.max.y - rect.height() * code / 255.0;
                        let mut x = rect.min.x;
                        while x < rect.max.x {
                            painter.line_segment([pos2(x, y), pos2((x + 4.0).min(rect.max.x), y)], legal);
                            x += 8.0;
                        }
                    }
                    if kind == ScopeKind::Parade {
                        for i in 1..3 {
                            let x = rect.min.x + rect.width() * i as f32 / 3.0;
                            painter.line_segment([pos2(x, rect.min.y), pos2(x, rect.max.y)], grid);
                        }
                    }
                }
            }
            ScopeKind::Vectorscope => {
                if let Some((t, _, _)) = &self.scopes.texture {
                    painter.image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                }
                let c = rect.center();
                let r = rect.width() / 2.0;
                painter.circle_stroke(c, r * 0.98, grid);
                painter.line_segment([pos2(rect.min.x, c.y), pos2(rect.max.x, c.y)], grid);
                painter.line_segment([pos2(c.x, rect.min.y), pos2(c.x, rect.max.y)], grid);
                // 75 % colour bar targets, on the scope's ±0.55 range.
                for (name, rgb) in [
                    ("R", [0.75, 0.0, 0.0]),
                    ("G", [0.0, 0.75, 0.0]),
                    ("B", [0.0, 0.0, 0.75]),
                    ("Cy", [0.0, 0.75, 0.75]),
                    ("Mg", [0.75, 0.0, 0.75]),
                    ("Yl", [0.75, 0.75, 0.0]),
                ] {
                    let y = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
                    let cb = (rgb[2] - y) / 1.8556;
                    let cr = (rgb[0] - y) / 1.5748;
                    let p = c + vec2(cb as f32 / 0.55 * r, -(cr as f32) / 0.55 * r);
                    painter.rect_stroke(Rect::from_center_size(p, vec2(8.0, 8.0)), 0.0, grid, egui::StrokeKind::Middle);
                    painter.text(
                        p + vec2(6.0, -6.0),
                        egui::Align2::LEFT_BOTTOM,
                        name,
                        egui::FontId::monospace(9.0),
                        Color32::from_gray(140),
                    );
                }
            }
        }
        let over = d.over.iter().any(|v| *v > 0) || d.under.iter().any(|v| *v > 0);
        ui.label(
            RichText::new(if over {
                format!(
                    "{} samples · above 100 %: R {} G {} B {} · below 0: R {} G {} B {}",
                    d.samples, d.over[0], d.over[1], d.over[2], d.under[0], d.under[1], d.under[2]
                )
            } else {
                format!("{} samples", d.samples)
            })
            .small()
            .color(if over { theme::WARN } else { theme::MUTED }),
        );
    }
}
