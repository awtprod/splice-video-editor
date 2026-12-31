//! Icons drawn with the painter (egui's bundled fonts have no transport or track symbols).

use egui::{Color32, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, pos2, vec2};

use crate::theme;

/// The icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    GoIn,
    StepBack,
    Reverse,
    Play,
    Pause,
    Forward,
    StepForward,
    GoOut,
    MarkIn,
    MarkOut,
    Lock,
    Sync,
    Eye,
    EyeOff,
    Select,
    Razor,
    Link,
    Folder,
    Sound,
    Picture,
    /// A keyframe at the playhead.
    Key,
    /// No keyframe at the playhead.
    KeyEmpty,
    PrevKey,
    NextKey,
    /// Animate a property (the stopwatch).
    Animate,
    /// Earlier and later in a list.
    Up,
    Down,
    Duplicate,
    Remove,
}

fn tri(p: &Painter, a: Pos2, b: Pos2, c: Pos2, color: Color32) {
    p.add(Shape::convex_polygon(vec![a, b, c], color, Stroke::NONE));
}

/// Draws an icon centred in `r`.
pub fn paint(p: &Painter, r: Rect, icon: Icon, color: Color32) {
    let c = r.center();
    let s = r.height().min(r.width()) * 0.32;
    let line = Stroke::new(1.5, color);
    let right = |x: f32| tri(p, pos2(x - s * 0.8, c.y - s), pos2(x - s * 0.8, c.y + s), pos2(x + s * 0.6, c.y), color);
    let left = |x: f32| tri(p, pos2(x + s * 0.8, c.y - s), pos2(x + s * 0.8, c.y + s), pos2(x - s * 0.6, c.y), color);
    let bar = |x: f32| p.line_segment([pos2(x, c.y - s), pos2(x, c.y + s)], Stroke::new(2.0, color));
    match icon {
        Icon::Play => right(c.x + s * 0.1),
        Icon::Pause => {
            bar(c.x - s * 0.45);
            bar(c.x + s * 0.45);
        }
        Icon::Forward => {
            right(c.x - s * 0.5);
            right(c.x + s * 0.7);
        }
        Icon::Reverse => {
            left(c.x + s * 0.5);
            left(c.x - s * 0.7);
        }
        Icon::Up | Icon::Down => {
            let y = if icon == Icon::Up { -s * 0.7 } else { s * 0.7 };
            tri(p, c + vec2(-s * 0.9, -y), c + vec2(s * 0.9, -y), c + vec2(0.0, y), color);
        }
        Icon::Duplicate => {
            for d in [-0.35, 0.35] {
                let r = Rect::from_center_size(c + vec2(s * d, s * d), vec2(s * 1.4, s * 1.4));
                p.rect_stroke(r, 1.0, line, egui::StrokeKind::Middle);
            }
        }
        Icon::Remove => {
            let d = s * 0.8;
            p.line_segment([c + vec2(-d, -d), c + vec2(d, d)], line);
            p.line_segment([c + vec2(-d, d), c + vec2(d, -d)], line);
        }
        Icon::StepForward => {
            right(c.x - s * 0.2);
            bar(c.x + s * 0.8);
        }
        Icon::StepBack => {
            left(c.x + s * 0.2);
            bar(c.x - s * 0.8);
        }
        Icon::GoIn => {
            bar(c.x - s);
            left(c.x + s * 0.1);
            left(c.x + s * 1.0);
        }
        Icon::GoOut => {
            right(c.x - s * 0.1);
            right(c.x - s * 1.0);
            bar(c.x + s);
        }
        Icon::MarkIn | Icon::MarkOut => {
            let x = if icon == Icon::MarkIn { c.x - s * 0.4 } else { c.x + s * 0.4 };
            let d = if icon == Icon::MarkIn { s * 0.8 } else { -s * 0.8 };
            p.line_segment([pos2(x + d, c.y - s), pos2(x, c.y - s)], line);
            p.line_segment([pos2(x, c.y - s), pos2(x, c.y + s)], line);
            p.line_segment([pos2(x, c.y + s), pos2(x + d, c.y + s)], line);
        }
        Icon::Lock => {
            let body = Rect::from_center_size(c + vec2(0.0, s * 0.35), vec2(s * 1.6, s * 1.1));
            p.rect_filled(body, 1.0, color);
            p.circle_stroke(c - vec2(0.0, s * 0.35), s * 0.55, line);
        }
        Icon::Sync => {
            p.line_segment([pos2(c.x - s, c.y - s * 0.35), pos2(c.x + s, c.y - s * 0.35)], line);
            tri(
                p,
                pos2(c.x + s * 1.1, c.y - s * 0.35),
                pos2(c.x + s * 0.5, c.y - s * 0.75),
                pos2(c.x + s * 0.5, c.y + s * 0.05),
                color,
            );
            p.line_segment([pos2(c.x - s, c.y + s * 0.45), pos2(c.x + s, c.y + s * 0.45)], line);
            tri(
                p,
                pos2(c.x - s * 1.1, c.y + s * 0.45),
                pos2(c.x - s * 0.5, c.y + s * 0.05),
                pos2(c.x - s * 0.5, c.y + s * 0.85),
                color,
            );
        }
        Icon::Eye | Icon::EyeOff => {
            let pts: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let t = i as f32 / 16.0 * std::f32::consts::TAU;
                    pos2(c.x + s * 1.2 * t.cos(), c.y + s * 0.65 * t.sin())
                })
                .collect();
            p.add(Shape::closed_line(pts, line));
            p.circle_filled(c, s * 0.35, color);
            if icon == Icon::EyeOff {
                p.line_segment([pos2(c.x - s, c.y + s), pos2(c.x + s, c.y - s)], Stroke::new(2.0, color));
            }
        }
        Icon::Select => tri(
            p,
            pos2(c.x - s * 0.6, c.y - s),
            pos2(c.x - s * 0.6, c.y + s * 0.8),
            pos2(c.x + s * 0.7, c.y + s * 0.2),
            color,
        ),
        Icon::Razor => {
            p.circle_stroke(pos2(c.x - s * 0.6, c.y + s * 0.6), s * 0.35, line);
            p.circle_stroke(pos2(c.x + s * 0.6, c.y + s * 0.6), s * 0.35, line);
            p.line_segment([pos2(c.x - s * 0.4, c.y + s * 0.3), pos2(c.x + s * 0.5, c.y - s)], line);
            p.line_segment([pos2(c.x + s * 0.4, c.y + s * 0.3), pos2(c.x - s * 0.5, c.y - s)], line);
        }
        Icon::Link => {
            p.circle_stroke(pos2(c.x - s * 0.45, c.y), s * 0.5, line);
            p.circle_stroke(pos2(c.x + s * 0.45, c.y), s * 0.5, line);
        }
        Icon::Folder => {
            p.rect_filled(Rect::from_min_size(pos2(c.x - s, c.y - s * 0.9), vec2(s * 0.9, s * 0.5)), 1.0, color);
            p.rect_filled(Rect::from_min_max(pos2(c.x - s, c.y - s * 0.55), pos2(c.x + s, c.y + s * 0.8)), 1.0, color);
        }
        Icon::Sound => {
            p.circle_filled(pos2(c.x - s * 0.4, c.y + s * 0.55), s * 0.38, color);
            p.line_segment([pos2(c.x - s * 0.05, c.y + s * 0.55), pos2(c.x - s * 0.05, c.y - s)], line);
            p.line_segment([pos2(c.x - s * 0.05, c.y - s), pos2(c.x + s * 0.7, c.y - s * 0.6)], line);
        }
        Icon::Key | Icon::KeyEmpty => {
            let pts = vec![pos2(c.x, c.y - s), pos2(c.x + s, c.y), pos2(c.x, c.y + s), pos2(c.x - s, c.y)];
            if icon == Icon::Key {
                p.add(Shape::convex_polygon(pts, color, Stroke::NONE));
            } else {
                p.add(Shape::closed_line(pts, line));
            }
        }
        Icon::PrevKey => {
            left(c.x - s * 0.2);
            bar(c.x - s * 0.9);
        }
        Icon::NextKey => {
            right(c.x + s * 0.2);
            bar(c.x + s * 0.9);
        }
        Icon::Animate => {
            p.circle_stroke(c + vec2(0.0, s * 0.15), s * 0.85, line);
            p.line_segment([c + vec2(0.0, s * 0.15), c + vec2(0.0, -s * 0.45)], line);
            p.line_segment([c + vec2(-s * 0.3, -s * 1.05), c + vec2(s * 0.3, -s * 1.05)], line);
        }
        Icon::Picture => {
            let r2 = Rect::from_center_size(c, vec2(s * 2.0, s * 1.5));
            p.rect_stroke(r2, 1.0, line, egui::StrokeKind::Inside);
            tri(
                p,
                pos2(r2.min.x + 2.0, r2.max.y - 2.0),
                pos2(c.x, c.y - s * 0.2),
                pos2(c.x + s * 0.5, r2.max.y - 2.0),
                color,
            );
        }
    }
}

/// A small button showing an icon, with a tooltip that also names it for screen readers.
pub fn button(ui: &mut Ui, icon: Icon, tip: &str, active: bool) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(26.0, 22.0), Sense::click());
    let resp = resp.on_hover_text(tip);
    let tip = tip.to_string();
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, resp.enabled(), &tip));
    let hovered = resp.hovered();
    let fill = if active {
        theme::ACCENT_DARK
    } else if hovered {
        theme::PANEL2
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(r, 3.0, fill);
    let color = if active || hovered { theme::ACCENT } else { theme::TEXT };
    paint(ui.painter(), r.shrink(2.0), icon, color);
    resp
}
