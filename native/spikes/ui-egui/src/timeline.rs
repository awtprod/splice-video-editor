//! The timeline panel: drawing and input plumbing. All editing logic is in `ui_common::editor`.

use egui::{
    Color32, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};
use ui_common::editor::{
    Button, CursorHint, Editor, HEADER_W, Mods, RULER_H, SCROLLBAR_H, TRACK_H,
};
use ui_common::model::{LABELS, TrackKind, thumb_color, timecode, waveform_peak};

fn label(i: u8, selected: bool) -> Color32 {
    let [r, g, b] = LABELS[i as usize % LABELS.len()];
    if selected {
        Color32::from_rgb(r / 2 + 128, g / 2 + 128, b / 2 + 128)
    } else {
        Color32::from_rgb(r, g, b)
    }
}

fn mods(m: egui::Modifiers) -> Mods {
    Mods {
        ctrl: m.command || m.ctrl,
        shift: m.shift,
        alt: m.alt,
    }
}

/// Draws the timeline and forwards input to the editor. Returns the panel rect.
pub fn show(ui: &mut Ui, ed: &mut Editor) -> Rect {
    let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    ed.set_size(rect.width(), rect.height());
    let local = |p: Pos2| (p.x - rect.min.x, p.y - rect.min.y);

    // ---- input ----
    let (pointer, wheel, zoom, m, pressed, released, mid_pressed, mid_released) = ui.input(|i| {
        (
            i.pointer.latest_pos(),
            i.smooth_scroll_delta,
            i.zoom_delta(),
            i.modifiers,
            i.pointer.primary_pressed(),
            i.pointer.primary_released(),
            i.pointer.button_pressed(egui::PointerButton::Middle),
            i.pointer.button_released(egui::PointerButton::Middle),
        )
    });
    if let Some(p) = pointer {
        let (x, y) = local(p);
        if !ed.is_dragging() && resp.contains_pointer() {
            if pressed {
                ed.pointer_down(x, y, Button::Primary, mods(m));
            } else if mid_pressed {
                ed.pointer_down(x, y, Button::Middle, mods(m));
            }
        }
        if ed.is_dragging() {
            ed.pointer_move(x, y);
            if released || mid_released {
                ed.pointer_up(x, y);
            }
        }
        if resp.hovered() {
            if zoom != 1.0 {
                ed.zoom_around(x, zoom as f64);
            } else if wheel != Vec2::ZERO {
                // egui reports wheel down as negative y; the editor wants pixels of travel.
                ed.wheel(x, -wheel.x, -wheel.y, mods(m));
            }
            ui.ctx().set_cursor_icon(match ed.cursor_hint(x, y) {
                CursorHint::Move => CursorIcon::Grab,
                CursorHint::ResizeHorizontal => CursorIcon::ResizeHorizontal,
                CursorHint::Crosshair => CursorIcon::Crosshair,
                CursorHint::Default => CursorIcon::Default,
            });
        }
    }

    // ---- drawing ----
    let painter = ui.painter_at(rect);
    let o = rect.min.to_vec2();
    let font = FontId::proportional(11.0);
    painter.rect_filled(rect, 0.0, Color32::from_gray(24));
    let tracks_clip = Rect::from_min_max(
        rect.min + vec2(0.0, RULER_H),
        rect.max - vec2(0.0, SCROLLBAR_H),
    );
    let tp = painter.with_clip_rect(tracks_clip);
    for tr in ed.visible_tracks() {
        let y = ed.track_y(tr);
        let row = Rect::from_min_size(pos2(0.0, y), vec2(ed.width, TRACK_H)).translate(o);
        tp.rect_filled(
            row,
            0.0,
            if tr % 2 == 0 {
                Color32::from_gray(30)
            } else {
                Color32::from_gray(34)
            },
        );
        let head = Rect::from_min_size(row.min, vec2(HEADER_W, TRACK_H));
        tp.rect_filled(head, 0.0, Color32::from_gray(44));
        tp.text(
            head.left_center() + vec2(8.0, 0.0),
            egui::Align2::LEFT_CENTER,
            &ed.tl.tracks[tr].name,
            font.clone(),
            Color32::from_gray(200),
        );
    }
    let clips_clip = Rect::from_min_max(
        rect.min + vec2(HEADER_W, RULER_H),
        rect.max - vec2(0.0, SCROLLBAR_H),
    );
    let cp = painter.with_clip_rect(clips_clip);
    let mut drawn = 0usize;
    ed.for_each_visible(|tr, c| {
        drawn += 1;
        let x0 = ed.x_of(c.start as f64).max(HEADER_W - 2.0);
        let x1 = ed.x_of(c.end() as f64).min(ed.width + 2.0);
        let y = ed.track_y(tr) + 1.0;
        let r =
            Rect::from_min_max(pos2(x0, y), pos2(x1.max(x0 + 1.0), y + TRACK_H - 2.0)).translate(o);
        let sel = ed.is_selected(c.id);
        cp.rect_filled(r, 2.0, label(c.label, sel).gamma_multiply(0.55));
        let w = r.width();
        if w > 6.0 {
            // Texture: thumbnails for video, a waveform for audio, drawn only in the visible part.
            let body = r.shrink2(vec2(1.0, 1.0));
            let vis = body.intersect(clips_clip);
            if ed.tl.tracks[tr].kind == TrackKind::Video {
                let cell = 40.0f32;
                let strip = Rect::from_min_max(
                    pos2(vis.min.x, body.min.y + 12.0),
                    pos2(vis.max.x, body.max.y),
                );
                let first = ((strip.min.x - r.min.x) / cell).floor() as i64;
                let mut cx = r.min.x + first as f32 * cell;
                let mut k = first;
                while cx < strip.max.x {
                    let [rr, gg, bb] = thumb_color(c.texture_seed, k + c.src_in / 60);
                    let cr = Rect::from_min_max(
                        pos2(cx.max(strip.min.x), strip.min.y),
                        pos2((cx + cell - 1.0).min(strip.max.x), strip.max.y),
                    );
                    cp.rect_filled(cr, 0.0, Color32::from_rgb(rr, gg, bb));
                    cx += cell;
                    k += 1;
                }
            } else {
                let mid = body.center().y + 4.0;
                let h = (body.height() - 12.0) * 0.5;
                let mut px = vis.min.x.floor();
                let col = label(c.label, sel).gamma_multiply(0.9);
                while px < vis.max.x {
                    let f = c.src_in + ((ed.frame_at(px - o.x) - c.start as f64).max(0.0)) as i64;
                    let a = waveform_peak(c.texture_seed, f) * h;
                    cp.line_segment(
                        [pos2(px, mid - a), pos2(px, mid + a)],
                        Stroke::new(1.0, col),
                    );
                    px += 2.0;
                }
            }
            if w > 24.0 {
                let tp = cp.with_clip_rect(r.intersect(clips_clip));
                tp.text(
                    pos2(r.min.x.max(clips_clip.min.x) + 4.0, r.min.y + 1.0),
                    egui::Align2::LEFT_TOP,
                    &c.name,
                    font.clone(),
                    Color32::WHITE,
                );
            }
            if w > 18.0 {
                let hc = Color32::from_white_alpha(if sel { 200 } else { 90 });
                cp.rect_filled(Rect::from_min_size(r.min, vec2(4.0, r.height())), 1.0, hc);
                cp.rect_filled(
                    Rect::from_min_size(pos2(r.max.x - 4.0, r.min.y), vec2(4.0, r.height())),
                    1.0,
                    hc,
                );
            }
        }
        if sel {
            cp.rect_stroke(r, 2.0, Stroke::new(1.5, Color32::WHITE), StrokeKind::Inside);
        }
    });
    ui.ctx()
        .data_mut(|d| d.insert_temp(egui::Id::unique("clips_drawn"), drawn));

    // Ruler with timecode at a spacing that suits the zoom.
    let ruler = Rect::from_min_size(rect.min, vec2(rect.width(), RULER_H));
    painter.rect_filled(ruler, 0.0, Color32::from_gray(40));
    let rp = painter.with_clip_rect(Rect::from_min_max(
        ruler.min + vec2(HEADER_W, 0.0),
        ruler.max,
    ));
    let steps = [
        1i64, 2, 5, 10, 30, 60, 120, 300, 600, 1800, 3600, 7200, 18000, 36000, 108000,
    ];
    let step = *steps
        .iter()
        .find(|&&s| s as f64 * ed.px_per_frame >= 90.0)
        .unwrap_or(&216000);
    let (a, b) = ed.visible_frames();
    let mut f = (a / step) * step;
    while f <= b {
        let x = ed.x_of(f as f64) + o.x;
        rp.line_segment(
            [pos2(x, ruler.max.y - 8.0), pos2(x, ruler.max.y)],
            Stroke::new(1.0, Color32::from_gray(160)),
        );
        rp.text(
            pos2(x + 3.0, ruler.min.y + 3.0),
            egui::Align2::LEFT_TOP,
            timecode(f),
            font.clone(),
            Color32::from_gray(190),
        );
        f += step;
    }
    for mk in &ed.tl.markers {
        if mk.frame < a || mk.frame > b {
            continue;
        }
        let x = ed.x_of(mk.frame as f64) + o.x;
        let col = label(mk.label, false);
        rp.add(egui::Shape::convex_polygon(
            vec![
                pos2(x - 5.0, ruler.max.y - 10.0),
                pos2(x + 5.0, ruler.max.y - 10.0),
                pos2(x, ruler.max.y),
            ],
            col,
            Stroke::NONE,
        ));
        cp.line_segment(
            [pos2(x, clips_clip.min.y), pos2(x, clips_clip.max.y)],
            Stroke::new(1.0, col.gamma_multiply(0.4)),
        );
    }
    if let Some(s) = ed.snapped_at {
        let x = ed.x_of(s as f64) + o.x;
        cp.line_segment(
            [pos2(x, clips_clip.min.y), pos2(x, clips_clip.max.y)],
            Stroke::new(1.0, Color32::YELLOW),
        );
    }
    if let Some((x0, y0, x1, y1)) = ed.rubber_rect() {
        let r = Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)).translate(o);
        cp.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(120, 160, 255, 40));
        cp.rect_stroke(
            r,
            0.0,
            Stroke::new(1.0, Color32::from_rgb(120, 160, 255)),
            StrokeKind::Inside,
        );
    }
    let px = ed.x_of(ed.tl.playhead as f64) + o.x;
    let pp = painter.with_clip_rect(Rect::from_min_max(rect.min + vec2(HEADER_W, 0.0), rect.max));
    pp.line_segment(
        [pos2(px, rect.min.y), pos2(px, rect.max.y - SCROLLBAR_H)],
        Stroke::new(1.5, Color32::from_rgb(255, 70, 70)),
    );
    pp.rect_filled(
        Rect::from_center_size(pos2(px, rect.min.y + 6.0), vec2(10.0, 12.0)),
        2.0,
        Color32::from_rgb(255, 70, 70),
    );

    // Scrollbar.
    let bar = Rect::from_min_max(
        pos2(rect.min.x + HEADER_W, rect.max.y - SCROLLBAR_H),
        rect.max,
    );
    painter.rect_filled(bar, 0.0, Color32::from_gray(36));
    let (tx, tw) = ed.thumb();
    painter.rect_filled(
        Rect::from_min_size(pos2(tx + o.x, bar.min.y + 2.0), vec2(tw, SCROLLBAR_H - 4.0)),
        4.0,
        Color32::from_gray(110),
    );
    rect
}
