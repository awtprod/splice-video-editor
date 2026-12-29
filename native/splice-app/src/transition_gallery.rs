//! Choosing a transition by eye: every kind in one window, the one under the pointer moving, for the
//! cut nearest the playhead or the one whose menu it was opened from; and which one the default key
//! adds.

use egui::{Color32, ColorImage, FontId, Id, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, vec2};
use serde::{Deserialize, Deserializer, Serialize};
use splice_engine::passage::{Kind, eased, smears};
use splice_model::ClipId;
use splice_model::edit::ops;
use splice_model::schema::{ClipKind, Transition};
use splice_model::transition::TransitionStyle;
use splice_render::passage::{Field, FieldEdge};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::dialogs::Dialog;
use crate::theme;
use crate::transition_look::{self, looks};
use crate::transitions::{TransitionEdit, shown};

/// The transition the default key adds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chosen {
    #[serde(rename = "type")]
    pub kind: Transition,
    pub style: TransitionStyle,
}

impl Default for Chosen {
    fn default() -> Chosen {
        Chosen { kind: Transition::Dissolve, style: TransitionStyle::default() }
    }
}

impl Chosen {
    /// Its name.
    pub fn name(&self) -> String {
        transition_look::name_of(&self.kind, &self.style)
    }

    /// Whether it can be one: a kind Splice makes, and no picture, which is in one project only.
    fn good(&self) -> Result<(), String> {
        if !matches!(self.kind, Transition::Dissolve | Transition::Wipe | Transition::Fade) {
            return Err("That is not a transition Splice adds.".into());
        }
        if self.style.motion() == "luma" {
            return Err("A wipe by a picture belongs to its project's picture: it cannot be the default.".into());
        }
        transition_look::allowed(&self.style)
    }
}

/// The default of a preferences file (a bad one is the plain one).
pub fn read<'de, D: Deserializer<'de>>(d: D) -> Result<Chosen, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value::<Chosen>(v).ok().filter(|c| c.good().is_ok()).unwrap_or_default())
}

/// The window's state.
pub struct Gallery {
    /// The clip that comes in at the cut.
    clip: ClipId,
    /// Which one is chosen.
    pick: usize,
    /// Each one's picture, about halfway; and the one that moves, with since when it does.
    still: Vec<TextureHandle>,
    moving: Option<(usize, f64, TextureHandle)>,
    error: Option<String>,
}

const TILE: egui::Vec2 = vec2(144.0, 81.0);
const SIZE: [usize; 2] = [128, 72];
const COLUMNS: usize = 5;
/// Seconds a preview takes, and rests before it goes again.
const TAKES: f64 = 1.1;
const RESTS: f64 = 0.5;

impl SpliceApp {
    /// Opens the window for the cut `clip` comes in at, else the selected transition's, else the
    /// one the default key would take.
    pub(crate) fn ask_transition(&mut self, clip: Option<ClipId>) -> Result<(), String> {
        let p = self.doc.project();
        let there = |id: &ClipId| p.clip(id).is_some_and(|c| c.kind != ClipKind::Audio);
        let clip = clip
            .or_else(|| self.joins.selected.clone().filter(there))
            .or_else(|| self.nearest_cut())
            .ok_or("There is no cut here to put a transition on: put the playhead near one, or right-click a clip.")?;
        let now = p.clip(&clip).and_then(|c| shown(p, c));
        let all = looks();
        let same = |l: &transition_look::Entry| now.as_ref().is_some_and(|s| s.is(&l.kind, &l.style()));
        let pick = all.iter().position(same).unwrap_or(0);
        self.dialog =
            Some(Dialog::Transition(Box::new(Gallery { clip, pick, still: Vec::new(), moving: None, error: None })));
        Ok(())
    }

    /// The clip that comes in at the cut nearest the playhead, on the selected clip's track or the
    /// first.
    fn nearest_cut(&self) -> Option<ClipId> {
        let p = self.doc.project();
        let track = self.transition_track(false).ok()?;
        let at = self.doc.editor.time;
        let cuts = p.clips.in_lane(track).filter(|c| c.kind != ClipKind::Title && ops::clip_before(p, c).is_some());
        cuts.min_by_key(|c| (c.start - at).abs()).map(|c| c.id.clone())
    }

    /// Makes a transition the one Ctrl+D adds.
    pub(crate) fn set_default_transition(&mut self, kind: Transition, style: TransitionStyle) -> Result<(), String> {
        let chosen = Chosen { style: style.tidy(&kind).unwrap_or_default(), kind };
        chosen.good()?;
        self.prefs.default_transition = chosen;
        self.save_prefs();
        Ok(())
    }

    pub(crate) fn transition_dialog(&mut self, ctx: &egui::Context, mut g: Box<Gallery>, keep: &mut bool) -> Dialog {
        let all = looks();
        let pictures = transition_look::pictures(self.doc.project());
        if g.still.is_empty() {
            let still = |(i, l): (usize, &transition_look::Entry)| {
                // (A dip is all colour halfway.)
                let at = if l.kind == Transition::Fade { 0.36 } else { 0.5 };
                ctx.load_texture(format!("transition-{i}"), picture(&l.kind, &l.style(), at), Default::default())
            };
            g.still = all.iter().enumerate().map(still).collect();
        }
        let (now, enter) = ctx.input(|i| (i.time, i.key_pressed(egui::Key::Enter)));
        let step = ctx.input(|i| {
            use egui::Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
            let by = |k, n: isize| if i.key_pressed(k) { n } else { 0 };
            by(ArrowRight, 1) + by(ArrowLeft, -1) + by(ArrowDown, COLUMNS as isize) + by(ArrowUp, -(COLUMNS as isize))
        });
        g.pick = g.pick.checked_add_signed(step).filter(|n| *n < all.len()).unwrap_or(g.pick);
        let mut apply = enter;
        let outside = egui::Modal::new(Id::unique("transitions")).show(ctx, |ui| {
            ui.heading("Transitions");
            let p = self.doc.project().clone();
            let has = p.clip(&g.clip).and_then(|c| shown(&p, c));
            ui.label(
                RichText::new(match &has {
                    Some(s) => format!("The cut has: {}", s.name()),
                    None => "The cut has none yet.".into(),
                })
                .color(theme::MUTED),
            );
            ui.add_space(6.0);
            let mut hovered = None;
            egui::Grid::new("transition-tiles").spacing([8.0, 8.0]).show(ui, |ui| {
                for (i, l) in all.iter().enumerate() {
                    let default = self.prefs.default_transition.kind == l.kind
                        && self.prefs.default_transition.style.motion == l.style().motion
                        && self.prefs.default_transition.name() == transition_look::name_of(&l.kind, &l.style());
                    let (rect, r) = ui.allocate_exact_size(TILE + vec2(0.0, 18.0), Sense::click());
                    let name = if default { format!("{} (default)", l.label) } else { l.label.to_string() };
                    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, g.pick == i, &name));
                    let shows = Rect::from_min_size(rect.min, TILE);
                    if r.hovered() {
                        hovered = Some(i);
                    }
                    let moving = g.moving.as_ref().filter(|m| m.0 == i).map(|m| m.2.id());
                    let whole = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                    ui.painter().image(moving.unwrap_or(g.still[i].id()), shows, whole, Color32::WHITE);
                    let edge = if g.pick == i {
                        Stroke::new(2.0, theme::ACCENT)
                    } else if r.hovered() {
                        Stroke::new(1.0, theme::TEXT)
                    } else {
                        Stroke::new(1.0, Color32::from_white_alpha(40))
                    };
                    ui.painter().rect_stroke(shows, 2.0, edge, StrokeKind::Outside);
                    let at = shows.left_bottom() + vec2(1.0, 3.0);
                    ui.painter().text(at, egui::Align2::LEFT_TOP, name, FontId::proportional(12.0), theme::TEXT);
                    if r.clicked() {
                        g.pick = i;
                        g.error = None;
                    }
                    if r.double_clicked() {
                        apply = true;
                    }
                    if (i + 1) % COLUMNS == 0 {
                        ui.end_row();
                    }
                }
            });
            // The one under the pointer moves, else the chosen one.
            let (i, since) = match (&g.moving, hovered.unwrap_or(g.pick)) {
                (Some((i, since, _)), show) if *i == show => (show, *since),
                (_, show) => (show, now),
            };
            let t = ((now - since) % (TAKES + RESTS) / TAKES).min(1.0);
            let frame = picture(&all[i].kind, &all[i].style(), t);
            match &mut g.moving {
                Some(m) => {
                    (m.0, m.1) = (i, since);
                    m.2.set(frame, Default::default());
                }
                None => g.moving = Some((i, since, ctx.load_texture("transition-moving", frame, Default::default()))),
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
            ui.add_space(6.0);
            let l = &all[g.pick];
            let needs = l.motion == Some("luma") && pictures.is_empty();
            let text = if needs {
                "Import a picture for it first: its dark parts change over first, its light ones last."
            } else {
                transition_look::told(&l.kind, l.motion)
            };
            ui.add(egui::Label::new(RichText::new(text).color(theme::MUTED)).wrap());
            if let Some(e) = &g.error {
                ui.add(egui::Label::new(RichText::new(e).color(theme::WARN)).wrap());
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let ok = egui::Button::new(if has.is_some() { "Change to this" } else { "Add" });
                apply |= ui.add_enabled(!needs, ok).clicked();
                let r = ui.add_enabled(l.motion != Some("luma"), egui::Button::new("Make it the default"));
                let keys = self.keymap.keys_of(crate::keymap::Action::DefaultTransition);
                if r.on_hover_text(format!("What {keys} adds at the nearest cut")).clicked() {
                    let made = self.run(Command::SetDefaultTransition(l.kind.clone(), l.style()));
                    g.error = made.err();
                }
                if ui.button("Close").clicked() {
                    *keep = false;
                }
                if apply && !needs {
                    let mut style = l.style();
                    if l.motion == Some("luma") {
                        style.picture = pictures.first().map(|m| m.0.clone());
                    }
                    let e = Command::EditTransition(g.clip.clone(), TransitionEdit::Style(l.kind.clone(), style));
                    match self.run(e) {
                        Ok(()) => {
                            let _ = self.run(Command::SelectTransition(Some(g.clip.clone())));
                            *keep = false;
                        }
                        Err(e) => g.error = Some(e),
                    }
                }
            });
        });
        if outside.should_close() {
            *keep = false;
        }
        Dialog::Transition(g)
    }
}

/// The two pictures of a preview at a place in the frame (0..1 across, 0..1 down), as light: a day
/// and a night.
fn scene(night: bool, x: f64, y: f64) -> [f64; 3] {
    let disc = |cx: f64, cy: f64, r: f64| ((x - cx) * 16.0 / 9.0).hypot(y - cy) < r;
    let hill = |at: f64, tall: f64, off: f64| y > at + tall * (x * 7.0 + off).sin();
    let c: [f64; 3] = if night {
        let window = |n: f64| (x * n).fract() > 0.55 && (y * 14.0).fract() > 0.5;
        let roof = 0.45 + 0.35 * ((x * 9.0).floor() * 2.4).sin().abs();
        match () {
            () if y > roof && window(27.0) && ((x * 27.0).floor() * 7.0 + (y * 14.0).floor() * 5.0) % 3.0 > 0.5 => {
                [255.0, 205.0, 110.0]
            }
            () if y > roof => [20.0, 24.0, 46.0],
            () if disc(0.25, 0.25, 0.1) => [235.0, 235.0, 245.0],
            () => [36.0 + 40.0 * y, 30.0 + 20.0 * y, 88.0 + 50.0 * y],
        }
    } else {
        match () {
            () if hill(0.78, 0.07, 1.0) => [56.0, 112.0, 62.0],
            () if hill(0.62, 0.09, 4.0) => [108.0, 156.0, 112.0],
            () if disc(0.72, 0.3, 0.13) => [255.0, 240.0, 190.0],
            () => [96.0 + 110.0 * y, 164.0 + 60.0 * y, 226.0],
        }
    };
    c.map(|v| (v / 255.0).powf(2.4))
}

/// A preview of a transition `t` of the way through, as the engine draws it but small: in each of
/// the frame's pixels what [`splice_engine::passage`] says.
fn picture(kind: &Transition, style: &TransitionStyle, t: f64) -> ColorImage {
    let [w, h] = SIZE;
    let aspect = w as f64 / h as f64;
    let p = eased(Some(style), t);
    let does = Kind::of(kind, style, p).filter(|_| t > 0.0 && t < 1.0);
    let code = |light: [f64; 3]| light.map(|v| v.max(0.0).powf(1.0 / 2.4));
    let part = |a: [f64; 3], b: [f64; 3], w: f64| [0, 1, 2].map(|i| a[i] * (1.0 - w) + b[i] * w);
    let mut out = Vec::with_capacity(w * h);
    for (y, x) in (0..h).flat_map(|y| (0..w).map(move |x| (y, x))) {
        let at = [(x as f64 + 0.5) / w as f64, (y as f64 + 0.5) / h as f64];
        let (a, b) = (code(scene(false, at[0], at[1])), code(scene(true, at[0], at[1])));
        let c = match &does {
            Some(Kind::Edge(e)) => {
                let over = turned(e, at, aspect);
                part(part(a, e.colour, over[0]), b, over[1] / over[0].max(1e-9))
            }
            Some(Kind::Light(m)) => {
                let u = (at[0] - 0.5) * m.way[0] + (at[1] - 0.5) * m.way[1];
                let glow = (-((u - 1.5 * (p - 0.5) - 0.1 * (at[1] * 4.0 + p * 5.0).sin()) / 0.34).powi(2)).exp();
                let glow = glow * m.light * (std::f64::consts::PI * p).sin().powi(2);
                let mixed = part(scene(false, at[0], at[1]), scene(true, at[0], at[1]), p);
                let shine = |i: usize| m.colour[i].powf(2.4) * glow + [1.0, 0.86, 0.66][i] * (glow - 0.35).max(0.0);
                code([0, 1, 2].map(|i| mixed[i] + shine(i)))
            }
            Some(k) => {
                let sides = smears(k, p, 1.0 / 26.0, aspect).unwrap_or_default();
                let mut sum = [0.0; 3];
                for (night, steps) in sides.iter().enumerate() {
                    let s = steps.last().expect("at least one");
                    let from = [0, 1].map(|i| (at[i] - 0.5 - s.shift[i]) / s.scale + 0.5);
                    let both = if s.bell { 9 } else { 1 };
                    let (n, mut all, mut light) = (if s.bell { 9 } else { 15 }, 0.0, [0.0; 3]);
                    for (i, j) in (0..n).flat_map(|i| (0..both).map(move |j| (i, j))) {
                        let u = (f64::from(i) + 0.5) / f64::from(n) - 0.5;
                        let v = (f64::from(j) + 0.5) / f64::from(both) - 0.5;
                        let weigh = if s.bell { (-12.5 * (u * u + v * v)).exp() } else { 1.0 };
                        // (A blur's second step goes down: the first went as far across.)
                        let along = if s.bell {
                            [s.along[1] * v / aspect, s.along[1] * u]
                        } else {
                            [s.along[0] * u / aspect, s.along[1] * u]
                        };
                        let q = [0, 1].map(|i| from[i] + along[i] + (from[i] - 0.5) * s.outward * u);
                        all += weigh;
                        let inside = q.iter().all(|q| (0.0..1.0).contains(q));
                        if s.edge_goes_on || inside {
                            let c = scene(night == 1, q[0].clamp(0.0, 1.0), q[1].clamp(0.0, 1.0));
                            [0, 1, 2].iter().for_each(|i| light[*i] += c[*i] * weigh);
                        }
                    }
                    let c = code(light.map(|v| v / all));
                    [0, 1, 2].iter().for_each(|i| sum[*i] += c[*i] * s.weight);
                }
                sum
            }
            None => plain(kind, style, p, at, [a, b]),
        };
        let [r, g, b] = c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
        out.push(Color32::from_rgb(r, g, b));
    }
    ColorImage::new(SIZE, out)
}

/// A mix, a dip, a hard wipe, a push or a slide.
fn plain(kind: &Transition, style: &TransitionStyle, p: f64, at: [f64; 2], [a, b]: [[f64; 3]; 2]) -> [f64; 3] {
    match kind {
        Transition::Fade => {
            let through = style.color().map(|c| f64::from(c) / 255.0);
            let (own, left) = if p < 0.5 { (a, 1.0 - 2.0 * p) } else { (b, 2.0 * p - 1.0) };
            [0, 1, 2].map(|i| own[i] * left + through[i] * (1.0 - left))
        }
        Transition::Wipe => {
            let look = |night, dx: f64| scene(night, (at[0] + dx).clamp(0.0, 1.0), at[1]).map(|v| v.powf(1.0 / 2.4));
            let moves = style.motion();
            match at[0] < p {
                true if moves != "wipe" => look(true, 1.0 - p),
                true => b,
                false if moves == "push" => look(false, -p),
                false => a,
            }
        }
        _ => [0, 1, 2].map(|i| a[i] * (1.0 - p) + b[i] * p),
    }
}

/// How much of the outgoing side is gone at a place, and how much of the incoming one is there.
fn turned(e: &FieldEdge, at: [f64; 2], aspect: f64) -> [f64; 2] {
    let d = [at[0] - 0.5, at[1] - 0.5];
    let far = (aspect / 2.0).hypot(0.5);
    // When it changes over, and the frame's height in that.
    let (f, high) = match e.field {
        Field::Straight(way) => (d[0] * way[0] + d[1] * way[1] + 0.5, if way[0] != 0.0 { 1.0 / aspect } else { 1.0 }),
        Field::Iris => ((d[0] * aspect).hypot(d[1]) / far, 1.0 / far),
        Field::Box => (2.0 * d[0].abs().max(d[1].abs()), 2.0 / aspect),
        Field::Clock => (((d[0] * aspect).atan2(-d[1]) / std::f64::consts::TAU).rem_euclid(1.0), 1.0),
        // (The user's own picture: here one of soft clouds.)
        Field::Map => (
            0.5 + 0.25 * (at[0] * 13.0 + 3.0 * (at[1] * 5.0).sin()).sin()
                + 0.25 * (at[1] * 9.0 + 2.0 * (at[0] * 8.0).cos()).sin(),
            1.0,
        ),
    };
    let f = if e.back { 1.0 - f } else { f };
    let soft = (e.softness * high).max(0.012);
    let border = e.border * high;
    let gone = e.progress * (1.0 + soft + border) - soft / 2.0;
    [gone, gone - border].map(|g| ((g - f) / soft + 0.5).clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every one begins with the one scene, ends with the other and is neither halfway.
    #[test]
    fn a_preview_goes_from_the_one_to_the_other() {
        let (none, all) = (looks().remove(0), looks());
        let ends = [0.0, 1.0].map(|t| picture(&none.kind, &none.style(), t).pixels);
        for l in all {
            let at = |t| picture(&l.kind, &l.style(), t).pixels;
            assert!(at(0.0) == ends[0] && at(1.0) == ends[1], "{}", l.label);
            let half = at(0.5);
            for end in &ends {
                let other = half.iter().zip(end).filter(|(a, b)| a != b).count();
                assert!(other > half.len() / 10, "{}: {other}", l.label);
            }
        }
    }

    #[test]
    fn a_default_no_file_would_take_is_the_plain_one() {
        let of = |v| read(v).unwrap();
        assert_eq!(of(serde_json::json!({"type": "wipe", "style": {"motion": "iris"}})).name(), "Round iris");
        for bad in [
            serde_json::json!(null),
            serde_json::json!({"type": "wipe", "style": {"motion": "luma"}}),
            serde_json::json!({"type": "native", "style": {}}),
            serde_json::json!({"type": "wipe", "style": {"softness": 900}}),
        ] {
            assert_eq!(of(bad.clone()), Chosen::default(), "{bad}");
        }
    }
}
