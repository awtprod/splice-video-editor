//! Where the others are, on the timeline: their playheads, the clips they have selected, and what
//! somebody has taken on.

use std::collections::HashMap;

use egui::{Align2, Color32, FontId, Painter, Rect, Stroke, StrokeKind, pos2, vec2};
use splice_together::words::Who;

use super::Shared;
use crate::app::SpliceApp;
use crate::theme;
use crate::timeline::{HEADER_W, RULER_H};

/// The members' colours: none is the playhead's, or that of a warning.
const COLOURS: [Color32; 7] = [
    Color32::from_rgb(0x5c, 0xb3, 0xff),
    Color32::from_rgb(0xff, 0x8c, 0xc8),
    Color32::from_rgb(0xff, 0xcb, 0x57),
    Color32::from_rgb(0xa9, 0x95, 0xff),
    Color32::from_rgb(0x55, 0xdb, 0xc8),
    Color32::from_rgb(0xff, 0x80, 0x80),
    Color32::from_rgb(0xd0, 0xd8, 0xe8),
];

/// The colour of a member.
pub fn colour(who: Who) -> Color32 {
    COLOURS[who as usize % COLOURS.len()]
}

/// What the others have to do with the clips of the open sequence.
#[derive(Default)]
pub(crate) struct Marked {
    selected: HashMap<String, Color32>,
    claimed: HashMap<String, Color32>,
}

impl Marked {
    /// Marks clip `id`, drawn as `body`.
    pub(crate) fn draw(&self, painter: &Painter, id: &str, body: Rect) {
        if let Some(c) = self.claimed.get(id) {
            let edge = Rect::from_min_size(body.min, vec2(body.width(), 3.0_f32.min(body.height())));
            painter.rect_filled(edge, 0.0, *c);
        }
        if let Some(c) = self.selected.get(id) {
            painter.rect_stroke(body, 2.0, Stroke::new(1.5, *c), StrokeKind::Inside);
        }
    }
}

impl SpliceApp {
    pub(crate) fn marked_by_others(&self) -> Marked {
        let Some(at) = &self.together.at else { return Marked::default() };
        let mut out = Marked::default();
        for m in at.others().filter(|m| Shared::is_in(&m.place.nests, &self.doc.nests)) {
            out.selected.extend(m.place.clips.iter().map(|id| (id.clone(), colour(m.id))));
        }
        for c in &at.claims {
            out.claimed.extend(c.clips.iter().map(|id| (id.clone(), colour(c.who))));
        }
        out
    }

    /// The stretches that somebody has taken on, and the others' playheads with their names.
    pub(crate) fn draw_others(&self, painter: &Painter, rect: Rect) {
        let Some(at) = &self.together.at else { return };
        let tracks = Rect::from_min_max(rect.min + vec2(HEADER_W, 0.0), rect.max);
        let painter = painter.with_clip_rect(tracks.intersect(painter.clip_rect()));
        let x = |t| self.timeline.x_of(t) + rect.min.x;
        for c in at.claims.iter().filter(|c| Shared::is_in(&c.nests, &self.doc.nests)) {
            if let Some((from, to)) = c.span {
                let y = rect.min.y + RULER_H;
                let band = Rect::from_min_max(pos2(x(from), y - 3.0), pos2(x(to), y));
                painter.rect_filled(band, 0.0, colour(c.who));
                let below = Rect::from_min_max(pos2(x(from), y), pos2(x(to), rect.max.y));
                painter.rect_filled(below, 0.0, colour(c.who).gamma_multiply(0.06));
            }
        }
        let mut here: Vec<_> = at.others().filter(|m| Shared::is_in(&m.place.nests, &self.doc.nests)).collect();
        here.sort_by_key(|m| m.place.time);
        let mut free = f32::NEG_INFINITY;
        for m in here {
            let (x, c) = (x(m.place.time), colour(m.id));
            if !(tracks.min.x..=tracks.max.x).contains(&x) {
                continue;
            }
            painter.line_segment([pos2(x, rect.min.y + 12.0), pos2(x, rect.max.y)], Stroke::new(1.0, c));
            let name = painter.layout_no_wrap(m.name.clone(), FontId::proportional(10.0), theme::BG);
            let flag = Rect::from_min_size(pos2(x, rect.min.y + 11.0), name.size() + vec2(6.0, 1.0));
            // (Names that would lie on one another: the line is there, and the window says who.)
            if flag.min.x >= free {
                painter.rect_filled(flag, 2.0, c);
                painter.galley(flag.min + vec2(3.0, 0.5), name, theme::BG);
                free = flag.max.x + 2.0;
            } else {
                painter.text(pos2(x, rect.min.y + 11.0), Align2::CENTER_TOP, "•", FontId::proportional(10.0), c);
            }
        }
    }
}
