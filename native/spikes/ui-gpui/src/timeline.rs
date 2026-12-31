//! The timeline panel: a `canvas` that builds a display list in prepaint (text is shaped
//! there) and paints quads and lines. All editing logic is in `ui_common::editor`.

use gpui::{
    App, Bounds, ContentMask, DispatchPhase, Entity, Font, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Rgba, ScrollEvent, ShapedLine, SharedString,
    Styled as _, TextAlign, TextRun, Window, canvas, fill, font, outline, point, px, size,
};
use ui_common::editor::{Button, Editor, HEADER_W, Mods, RULER_H, SCROLLBAR_H, TRACK_H};
use ui_common::model::{LABELS, TrackKind, thumb_color, timecode, waveform_peak};

use crate::Model;

fn rgb(r: u8, g: u8, b: u8) -> Hsla {
    Rgba {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
    .into()
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> Hsla {
    Rgba {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
    .into()
}

fn gray(v: u8) -> Hsla {
    rgb(v, v, v)
}

fn label(i: u8, selected: bool, dim: f32) -> Hsla {
    let [r, g, b] = LABELS[i as usize % LABELS.len()];
    let (r, g, b) = if selected {
        (r / 2 + 128, g / 2 + 128, b / 2 + 128)
    } else {
        (r, g, b)
    };
    let d = |v: u8| (v as f32 * dim) as u8;
    rgb(d(r), d(g), d(b))
}

fn mods(m: gpui::Modifiers) -> Mods {
    Mods {
        ctrl: m.control || m.platform,
        shift: m.shift,
        alt: m.alt,
    }
}

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Bounds<Pixels> {
    Bounds {
        origin: point(px(x0), px(y0)),
        size: size(px((x1 - x0).max(0.0)), px((y1 - y0).max(0.0))),
    }
}

/// What prepaint hands to paint: quads in panel coordinates and shaped text.
#[derive(Default)]
pub struct DisplayList {
    quads: Vec<(Bounds<Pixels>, Hsla, Layer)>,
    outlines: Vec<(Bounds<Pixels>, Hsla)>,
    text: Vec<(ShapedLine, Point<Pixels>, Bounds<Pixels>)>,
    pub clips_drawn: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Layer {
    Under,
    Over,
}

fn ui_font() -> Font {
    font(".SystemUIFont")
}

fn shape(window: &mut Window, s: impl Into<SharedString>, color: Hsla) -> ShapedLine {
    let s: SharedString = s.into();
    let run = TextRun {
        len: s.len(),
        font: ui_font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(s, px(11.0), &[run], None)
}

fn build(ed: &Editor, o: Point<Pixels>, window: &mut Window) -> DisplayList {
    let (ox, oy) = (f32::from(o.x), f32::from(o.y));
    let mut dl = DisplayList::default();
    let q = |dl: &mut DisplayList, b: Bounds<Pixels>, c: Hsla| dl.quads.push((b, c, Layer::Under));
    let (w, h) = (ed.width, ed.height);
    q(&mut dl, rect(ox, oy, ox + w, oy + h), gray(24));
    let tracks_clip = rect(ox, oy + RULER_H, ox + w, oy + h - SCROLLBAR_H);
    let clips_clip = rect(ox + HEADER_W, oy + RULER_H, ox + w, oy + h - SCROLLBAR_H);
    for tr in ed.visible_tracks() {
        let y = oy + ed.track_y(tr);
        q(
            &mut dl,
            rect(ox, y, ox + w, y + TRACK_H),
            gray(if tr % 2 == 0 { 30 } else { 34 }),
        );
        q(&mut dl, rect(ox, y, ox + HEADER_W, y + TRACK_H), gray(44));
        let t = shape(window, ed.tl.tracks[tr].name.clone(), gray(200));
        dl.text
            .push((t, point(px(ox + 8.0), px(y + 8.0)), tracks_clip));
    }
    ed.for_each_visible(|tr, c| {
        dl.clips_drawn += 1;
        let x0 = ox + ed.x_of(c.start as f64).max(HEADER_W - 2.0);
        let x1 = ox + ed.x_of(c.end() as f64).min(w + 2.0);
        let y = oy + ed.track_y(tr) + 1.0;
        let r = rect(x0, y, x1.max(x0 + 1.0), y + TRACK_H - 2.0);
        let sel = ed.is_selected(c.id);
        q(&mut dl, r, label(c.label, sel, 0.55));
        let cw = x1 - x0;
        if cw > 6.0 {
            let (vx0, vx1) = (x0.max(ox + HEADER_W) + 1.0, x1.min(ox + w) - 1.0);
            if ed.tl.tracks[tr].kind == TrackKind::Video {
                let cell = 40.0f32;
                let first = ((vx0 - x0) / cell).floor() as i64;
                let mut cx = x0 + first as f32 * cell;
                let mut k = first;
                while cx < vx1 {
                    let [rr, gg, bb] = thumb_color(c.texture_seed, k + c.src_in / 60);
                    q(
                        &mut dl,
                        rect(
                            cx.max(vx0),
                            y + 13.0,
                            (cx + cell - 1.0).min(vx1),
                            y + TRACK_H - 3.0,
                        ),
                        rgb(rr, gg, bb),
                    );
                    cx += cell;
                    k += 1;
                }
            } else {
                let mid = y + TRACK_H * 0.5 + 4.0;
                let hh = (TRACK_H - 14.0) * 0.5;
                let col = label(c.label, sel, 0.9);
                let mut px_ = vx0.floor();
                while px_ < vx1 {
                    let f = c.src_in + ((ed.frame_at(px_ - ox) - c.start as f64).max(0.0)) as i64;
                    let a = waveform_peak(c.texture_seed, f) * hh;
                    q(&mut dl, rect(px_, mid - a, px_ + 1.0, mid + a), col);
                    px_ += 2.0;
                }
            }
            if cw > 24.0 {
                let t = shape(window, c.name.clone(), gpui::white());
                let clip = r.intersect(&clips_clip);
                dl.text
                    .push((t, point(px(x0.max(ox + HEADER_W) + 4.0), px(y + 1.0)), clip));
            }
            if cw > 18.0 {
                let hc = rgba(255, 255, 255, if sel { 0.8 } else { 0.35 });
                dl.quads
                    .push((rect(x0, y, x0 + 4.0, y + TRACK_H - 2.0), hc, Layer::Over));
                dl.quads
                    .push((rect(x1 - 4.0, y, x1, y + TRACK_H - 2.0), hc, Layer::Over));
            }
        }
        if sel {
            dl.outlines.push((r, gpui::white()));
        }
    });

    // Ruler.
    dl.quads
        .push((rect(ox, oy, ox + w, oy + RULER_H), gray(40), Layer::Under));
    let ruler_clip = rect(ox + HEADER_W, oy, ox + w, oy + RULER_H);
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
        let x = ox + ed.x_of(f as f64);
        if x >= ox + HEADER_W {
            dl.quads.push((
                rect(x, oy + RULER_H - 8.0, x + 1.0, oy + RULER_H),
                gray(160),
                Layer::Over,
            ));
            let t = shape(window, timecode(f), gray(190));
            dl.text
                .push((t, point(px(x + 3.0), px(oy + 4.0)), ruler_clip));
        }
        f += step;
    }
    for mk in &ed.tl.markers {
        if mk.frame < a || mk.frame > b {
            continue;
        }
        let x = ox + ed.x_of(mk.frame as f64);
        if x < ox + HEADER_W {
            continue;
        }
        let col = label(mk.label, false, 1.0);
        dl.quads.push((
            rect(x - 4.0, oy + RULER_H - 10.0, x + 4.0, oy + RULER_H - 2.0),
            col,
            Layer::Over,
        ));
        dl.quads.push((
            rect(x, oy + RULER_H, x + 1.0, oy + h - SCROLLBAR_H),
            rgba(200, 200, 200, 0.15),
            Layer::Over,
        ));
    }
    if let Some(s) = ed.snapped_at {
        let x = ox + ed.x_of(s as f64);
        dl.quads.push((
            rect(x, oy + RULER_H, x + 1.0, oy + h - SCROLLBAR_H),
            rgb(255, 230, 0),
            Layer::Over,
        ));
    }
    if let Some((x0, y0, x1, y1)) = ed.rubber_rect() {
        let r = rect(ox + x0, oy + y0, ox + x1, oy + y1).intersect(&clips_clip);
        dl.quads.push((r, rgba(120, 160, 255, 0.16), Layer::Over));
        dl.outlines.push((r, rgb(120, 160, 255)));
    }
    let x = ox + ed.x_of(ed.tl.playhead as f64);
    if x >= ox + HEADER_W {
        dl.quads.push((
            rect(x - 0.75, oy, x + 0.75, oy + h - SCROLLBAR_H),
            rgb(255, 70, 70),
            Layer::Over,
        ));
        dl.quads.push((
            rect(x - 5.0, oy, x + 5.0, oy + 12.0),
            rgb(255, 70, 70),
            Layer::Over,
        ));
    }
    // Scrollbar.
    dl.quads.push((
        rect(ox + HEADER_W, oy + h - SCROLLBAR_H, ox + w, oy + h),
        gray(36),
        Layer::Over,
    ));
    let (tx, tw) = ed.thumb();
    dl.quads.push((
        rect(
            ox + tx,
            oy + h - SCROLLBAR_H + 2.0,
            ox + tx + tw,
            oy + h - 2.0,
        ),
        gray(110),
        Layer::Over,
    ));
    dl
}

/// The timeline element. Mouse handling is registered as window-level listeners during
/// paint, so a drag keeps working when the pointer leaves the panel (GPUI's element
/// listeners only fire while hovered).
pub fn timeline(model: Entity<Model>) -> impl gpui::IntoElement {
    let m2 = model.clone();
    canvas(
        move |bounds, window, cx| {
            model.update(cx, |m, _| {
                m.ed.set_size(f32::from(bounds.size.width), f32::from(bounds.size.height));
                m.ed_origin = bounds.origin;
            });
            let dl = build(&model.read(cx).ed, bounds.origin, window);
            model.update(cx, |m, _| m.clips_drawn = dl.clips_drawn);
            dl
        },
        move |bounds, dl, window, cx| {
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for (b, c, layer) in &dl.quads {
                    if *layer == Layer::Under {
                        window.paint_quad(fill(*b, *c));
                    }
                }
                for (line, at, clip) in &dl.text {
                    window.with_content_mask(Some(ContentMask { bounds: *clip }), |window| {
                        let _ = line.paint(*at, px(14.0), TextAlign::Left, None, window, cx);
                    });
                }
                for (b, c, layer) in &dl.quads {
                    if *layer == Layer::Over {
                        window.paint_quad(fill(*b, *c));
                    }
                }
                for (b, c) in &dl.outlines {
                    window.paint_quad(outline(*b, *c, gpui::BorderStyle::Solid));
                }
            });
            let local = move |p: Point<Pixels>| {
                (
                    f32::from(p.x - bounds.origin.x),
                    f32::from(p.y - bounds.origin.y),
                )
            };
            let m = m2.clone();
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || !bounds.contains(&ev.position) {
                    return;
                }
                let button = match ev.button {
                    MouseButton::Left => Button::Primary,
                    MouseButton::Middle => Button::Middle,
                    _ => return,
                };
                let (x, y) = local(ev.position);
                m.update(cx, |m, cx| {
                    m.ed.pointer_down(x, y, button, mods(ev.modifiers));
                    m.timeline_clicked = true;
                    cx.notify();
                });
                window.refresh();
            });
            let m = m2.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let (x, y) = local(ev.position);
                m.update(cx, |m, cx| {
                    if m.ed.is_dragging() {
                        m.ed.pointer_move(x, y);
                        cx.notify();
                    }
                });
                if bounds.contains(&ev.position) {
                    let hint = m.read(cx).ed.cursor_hint(x, y);
                    window.set_window_cursor_style(match hint {
                        ui_common::editor::CursorHint::Move => gpui::CursorStyle::OpenHand,
                        ui_common::editor::CursorHint::ResizeHorizontal => {
                            gpui::CursorStyle::ResizeLeftRight
                        }
                        ui_common::editor::CursorHint::Crosshair => gpui::CursorStyle::Crosshair,
                        ui_common::editor::CursorHint::Default => gpui::CursorStyle::Arrow,
                    });
                }
            });
            let m = m2.clone();
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let (x, y) = local(ev.position);
                m.update(cx, |m, cx| {
                    if m.ed.is_dragging() {
                        m.ed.pointer_up(x, y);
                        cx.notify();
                    }
                });
            });
            let m = m2.clone();
            window.on_mouse_event(move |ev: &ScrollEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble || !bounds.contains(&ev.position) {
                    return;
                }
                let d = ev.delta.pixel_delta(px(20.0));
                let (x, _) = local(ev.position);
                m.update(cx, |m, cx| {
                    m.ed.wheel(x, -f32::from(d.x), -f32::from(d.y), mods(ev.modifiers));
                    cx.notify();
                });
            });
            let _: &App = cx;
        },
    )
    .size_full()
}
