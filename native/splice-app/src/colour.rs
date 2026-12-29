//! The colour page: the selected clip's grade (basic controls, lift/gamma/gain/offset wheels,
//! curves, the curves over hue, brightness and saturation), its look LUT with intensity and a folder browser, bypass,
//! copy and paste, grade keyframes, and a before/after split on the program monitor.
//!
//! A control being dragged shows its grade on the program monitor at once
//! ([`ColourPage::preview`]) without an edit; releasing it makes one edit (one undo step).
//! Every change is a `splice-model` commit, so the model's limits (16 curve points, 16 grade
//! keyframe times, LUT samples) refuse a change with its own message.

use std::path::PathBuf;

use egui::{Color32, Pos2, Rect, RichText, Sense, Stroke, Ui, vec2};
use splice_model::grade::{CURVES, Curve};
use splice_model::schema::{Clip, ClipColor, Grade};
use splice_model::{ClipId, Time, ValidProject};

use crate::app::SpliceApp;
use crate::commands::{Command, KeyEdit};
use crate::grade::{self, GradeCopy, Group, PROPS, Prop};
use crate::number::ByHand as _;
use crate::theme;

/// The curve being edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CurveKind {
    #[default]
    Master,
    Red,
    Green,
    Blue,
    HueSat,
    /// One of `splice_model::grade::CURVES`.
    Of(usize),
}

impl CurveKind {
    pub const ALL: [CurveKind; 9] = [
        CurveKind::Master,
        CurveKind::Red,
        CurveKind::Green,
        CurveKind::Blue,
        CurveKind::HueSat,
        CurveKind::Of(0),
        CurveKind::Of(1),
        CurveKind::Of(2),
        CurveKind::Of(3),
    ];
    /// The model's description of a curve that reads a hue, brightness or saturation, but for hue
    /// against saturation.
    pub fn curve(self) -> Option<&'static Curve> {
        match self {
            CurveKind::Of(i) => CURVES.get(i),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            CurveKind::Master => "Master",
            CurveKind::Red => "Red",
            CurveKind::Green => "Green",
            CurveKind::Blue => "Blue",
            CurveKind::HueSat => "Hue vs sat",
            CurveKind::Of(0) => "Hue vs hue",
            CurveKind::Of(1) => "Hue vs bright",
            CurveKind::Of(2) => "Bright vs sat",
            CurveKind::Of(_) => "Sat vs sat",
        }
    }
    /// The project's name for an RGB curve.
    pub fn key(self) -> Option<&'static str> {
        match self {
            CurveKind::Master => Some("master"),
            CurveKind::Red => Some("red"),
            CurveKind::Green => Some("green"),
            CurveKind::Blue => Some("blue"),
            CurveKind::HueSat | CurveKind::Of(_) => None,
        }
    }
    fn colour(self) -> Color32 {
        match self {
            CurveKind::Master => Color32::from_gray(220),
            CurveKind::Red => Color32::from_rgb(232, 90, 90),
            CurveKind::Green => Color32::from_rgb(90, 200, 110),
            CurveKind::Blue => Color32::from_rgb(100, 140, 240),
            CurveKind::HueSat | CurveKind::Of(_) => Color32::from_rgb(240, 196, 60),
        }
    }
    /// What it does, for the button's tip.
    fn tip(self) -> &'static str {
        match self {
            CurveKind::Master | CurveKind::Red | CurveKind::Green | CurveKind::Blue => {
                "From left to right the picture's values, dark to bright; upwards what they become"
            }
            CurveKind::HueSat => "Make some colours stronger or weaker: the middle line changes nothing",
            CurveKind::Of(0) => "Turn some colours into others, up to half way round the colour circle",
            CurveKind::Of(1) => "Make some colours brighter or darker. Greys stay as they are",
            CurveKind::Of(2) => "Make the dark or the bright parts of the picture more or less colourful",
            CurveKind::Of(_) => "Make the pale or the strong colours more or less colourful",
        }
    }
    /// A point in words: "hue 210°, 1.25 ×".
    fn words(self, p: [f64; 2]) -> String {
        let hue = |x: f64| format!("hue {:.0}°", x * 360.0);
        match self.curve() {
            _ if self == CurveKind::HueSat => format!("{}, {:.2} ×", hue(p[0]), p[1]),
            Some(c) if c.changes == "degrees" => format!("{}, {:+.0}°", hue(p[0]), p[1]),
            Some(c) if c.is_hue => format!("{}, {:.2} ×", hue(p[0]), p[1]),
            Some(c) => format!("{} {:.2}, {:.2} ×", c.reads, p[0], p[1]),
            None => format!("{:.2} to {:.2}", p[0], p[1]),
        }
    }
}

/// The hues along the bottom of a curve that reads them.
fn hue_strip(painter: &egui::Painter, rect: Rect) {
    const STEPS: usize = 60;
    let top = rect.bottom() - 5.0;
    let mut mesh = egui::Mesh::default();
    for i in 0..=STEPS {
        let t = i as f32 / STEPS as f32;
        let colour: Color32 = egui::ecolor::Hsva::new(t.min(0.999), 0.75, 0.75, 1.0).into();
        let x = rect.left() + rect.width() * t;
        mesh.colored_vertex(Pos2::new(x, top), colour);
        mesh.colored_vertex(Pos2::new(x, rect.bottom()), colour);
        if i > 0 {
            let n = 2 * i as u32;
            mesh.add_triangle(n - 2, n - 1, n);
            mesh.add_triangle(n - 1, n, n + 1);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// A wheel: (label, field, neutral, range, how far the wheel's edge moves a channel).
pub type WheelDef = (&'static str, usize, f64, (f64, f64), f64);

/// The wheels.
pub const WHEELS: [WheelDef; 4] = [
    ("Lift", 0, 0.0, (-1.0, 1.0), 0.5),
    ("Gamma", 1, 0.0, (-1.0, 1.0), 0.5),
    ("Gain", 2, 1.0, (0.0, 4.0), 1.0),
    ("Offset", 3, 0.0, (-1.0, 1.0), 0.5),
];

/// A wheel's four values (r, g, b, master).
pub fn wheel(g: Option<&Grade>, which: usize) -> [f64; 4] {
    let n = WHEELS[which].2;
    let v = g.and_then(|g| match which {
        0 => g.lift,
        1 => g.gamma,
        2 => g.gain,
        _ => g.offset,
    });
    v.unwrap_or([n; 4])
}

/// Sets a wheel (stored as absent when neutral).
pub fn set_wheel(g: &mut Grade, which: usize, v: [f64; 4]) {
    let (n, (lo, hi)) = (WHEELS[which].2, WHEELS[which].3);
    let v = v.map(|x| x.clamp(lo, hi));
    let stored = v.iter().any(|x| (x - n).abs() > 1e-9).then_some(v);
    match which {
        0 => g.lift = stored,
        1 => g.gamma = stored,
        2 => g.gain = stored,
        _ => g.offset = stored,
    }
}

/// The directions of red, green and blue on a wheel (red up, as on a vectorscope's R target
/// side; green lower left; blue lower right), as screen vectors (y down).
const AXES: [(f32, f32); 3] = [(0.0, -1.0), (-0.866, 0.5), (0.866, 0.5)];

/// A wheel's point (unit disc, screen orientation) for its r, g, b about neutral.
pub fn wheel_point(v: [f64; 4], neutral: f64, reach: f64) -> egui::Vec2 {
    let mut p = egui::Vec2::ZERO;
    for (i, (x, y)) in AXES.iter().enumerate() {
        let c = ((v[i] - neutral) / reach) as f32;
        p += vec2(*x, *y) * c;
    }
    p * (2.0 / 3.0)
}

/// The r, g, b (about neutral) a wheel's point stands for: zero-sum, so the point moves colour
/// and not level (the master slider moves level).
pub fn wheel_rgb(p: egui::Vec2, reach: f64) -> [f64; 3] {
    let mut out = [0.0; 3];
    for (i, (x, y)) in AXES.iter().enumerate() {
        out[i] = f64::from(p.dot(vec2(*x, *y))) * reach;
    }
    out
}

/// The colour page's state.
#[derive(Default)]
pub struct ColourPage {
    /// What Copy grade took, and the file of the clip it is from ([`splice_model::track::footage`]).
    pub clipboard: Option<(GradeCopy, Option<String>)>,
    /// A control being dragged: the clip's grade as it is so far (on the monitor, not an edit
    /// yet).
    pub preview: Option<(ClipId, Option<ClipColor>)>,
    /// The project the preview was made from and the one it makes.
    preview_cache: Option<(ValidProject, ClipId, Option<ClipColor>, ValidProject)>,
    /// The before/after split's position (0..1 across the monitor), when on.
    pub split: Option<f32>,
    before_cache: Option<(ValidProject, ClipId, ValidProject)>,
    /// Auto balance and shot match.
    pub balance: crate::balance_ui::Balance,
    /// The name of a look being typed.
    pub naming: Option<crate::grade_looks::Naming>,
    /// The saved looks, once they have been read.
    pub(crate) looks: Option<Vec<crate::grade_looks::GradeLook>>,
    pub curve: CurveKind,
    /// The curve point being dragged.
    point: Option<usize>,
    /// The LUT folder being browsed, and its `.cube` files.
    pub lut_folder: Option<PathBuf>,
    pub luts: Vec<PathBuf>,
    pub lut_filter: String,
}

impl ColourPage {
    /// Lists the `.cube` files of a folder.
    pub fn browse(&mut self, dir: PathBuf) -> Result<(), String> {
        let rd = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut v: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cube")))
            .collect();
        v.sort();
        self.luts = v;
        self.lut_folder = Some(dir);
        Ok(())
    }
}

fn grade_of(c: Option<&ClipColor>) -> Grade {
    c.and_then(|c| c.grade.clone()).unwrap_or_default()
}

fn tidy_grade(g: Grade) -> Option<Grade> {
    (g != Grade::default()).then_some(g)
}

impl SpliceApp {
    /// The project the program monitor shows: the document's, with a dragged grade and a
    /// dragged effect or title applied.
    pub fn shown_project(&mut self) -> ValidProject {
        let graded = self.graded_project();
        let graded = self.raw_shown(graded);
        let graded = self.secondaries_shown(graded);
        let shown = self.effects_shown(graded);
        let shown = self.tracking_shown(shown);
        let shown = self.camera_shown(shown);
        let shown = self.subject_shown(shown);
        self.title_shown(shown)
    }

    /// The document's project with a dragged grade applied.
    fn graded_project(&mut self) -> ValidProject {
        let p = self.doc.project().clone();
        let Some((id, colour)) = self.colour.preview.clone() else {
            self.colour.preview_cache = None;
            return p;
        };
        if let Some((base, cid, ccol, made)) = &self.colour.preview_cache
            && ValidProject::ptr_eq(base, &p)
            && *cid == id
            && *ccol == colour
        {
            return made.clone();
        }
        let ctx =
            splice_model::edit::ops::Ctx { time: self.doc.editor.time, selected: None, linking: false, block: None };
        let made = match grade::edit_clip(&p, &id, ctx, |c| c.color = colour.clone()) {
            Ok(Some(v)) => v,
            _ => p.clone(),
        };
        self.colour.preview_cache = Some((p, id, colour, made.clone()));
        made
    }

    /// The project as it would be without the selected clip's grade (the split's "before").
    pub fn before_project(&mut self, shown: &ValidProject) -> Option<ValidProject> {
        self.colour.split?;
        let id = self.primary_clip()?;
        if let Some((base, cid, made)) = &self.colour.before_cache
            && ValidProject::ptr_eq(base, shown)
            && *cid == id
        {
            return Some(made.clone());
        }
        let ctx =
            splice_model::edit::ops::Ctx { time: self.doc.editor.time, selected: None, linking: false, block: None };
        if crate::finish_ui::hidden_by_colour(shown, shown.clip(&id)?) {
            return None;
        }
        let made = grade::edit_clip(shown, &id, ctx, crate::finish_ui::without_grade).ok().flatten()?;
        self.colour.before_cache = Some((shown.clone(), id, made.clone()));
        Some(made)
    }

    /// The selected clip (the one the inspector and colour page show).
    pub fn primary_clip(&self) -> Option<ClipId> {
        self.doc.editor.selected.clone().filter(|i| self.selection.contains(i))
    }

    /// The playhead in the clip's own time, on the frame.
    pub fn clip_local(&self, c: &Clip) -> Time {
        let p = self.doc.project();
        let t = p.frame_rate.frames(p.frame_rate.frame_floor(self.doc.editor.time));
        if t > c.start { t - c.start } else { Time::ZERO }
    }

    /// Whether the playhead is over the clip: only then does a change of an animated value have a
    /// place on the clip to set a keyframe at.
    pub fn playhead_over(&self, c: &Clip) -> bool {
        let t = self.doc.editor.time;
        t >= c.start && t < c.start + c.duration
    }

    /// Refuses a change that would set a keyframe on clip `id` while the playhead is not over it.
    pub(crate) fn refuse_keys_off_clip(&self, id: &ClipId, change: impl FnOnce(&mut Clip)) -> Result<(), String> {
        let Some(clip) = self.doc.project().clip(id) else { return Ok(()) };
        if self.playhead_over(clip) {
            return Ok(());
        }
        let mut after = (**clip).clone();
        change(&mut after);
        if grade::keys_written(clip, &after) { Err(grade::KEY_OFF_CLIP.into()) } else { Ok(()) }
    }

    fn colour_commit(&mut self, id: &ClipId, colour: Option<ClipColor>) {
        self.colour.preview = None;
        self.pending.push(Command::SetColour(id.clone(), colour.map(Box::new)));
    }

    /// The colour page panel.
    pub fn colour_ui(&mut self, ui: &mut Ui) {
        let p = self.doc.project().clone();
        let Some(id) = self.primary_clip() else {
            ui.label(RichText::new("Select a picture clip to grade it.").color(theme::MUTED));
            return;
        };
        let Some(clip) = p.clip(&id).cloned() else { return };
        if clip.kind == splice_model::schema::ClipKind::Audio {
            ui.label(RichText::new("Sound clips have no picture to grade.").color(theme::MUTED));
            return;
        }
        // What the controls show: the dragged grade while a control is held.
        let shown: Option<ClipColor> = match &self.colour.preview {
            Some((pid, c)) if *pid == id => c.clone(),
            _ => clip.color.clone(),
        };
        let mut drag: Option<Option<ClipColor>> = None;
        let mut commit: Option<Option<ClipColor>> = None;
        let bypass = shown.as_ref().and_then(|c| c.grade.as_ref()).and_then(|g| g.bypass).unwrap_or(false);
        let local = self.clip_local(&clip);
        ui.horizontal_wrapped(|ui| {
            let name = crate::roll_ui::short_name(&clip)
                .map(str::to_owned)
                .or_else(|| p.media_of(&clip).map(|m| m.name.clone()));
            ui.label(RichText::new(name.unwrap_or_else(|| "Clip".into())).strong());
            let mut b = bypass;
            if ui
                .checkbox(&mut b, "Bypass")
                .on_hover_text("Show the clip without its grade (the input LUT stays)")
                .changed()
            {
                let mut c = shown.clone().unwrap_or_default();
                let mut g = grade_of(Some(&c));
                g.bypass = b.then_some(true);
                c.grade = tidy_grade(g);
                commit = Some(grade::tidy(Some(c)));
            }
            if ui.button("Copy grade").clicked() {
                self.pending.push(Command::CopyGrade(id.clone()));
            }
            let paste = ui.add_enabled(self.colour.clipboard.is_some(), egui::Button::new("Paste grade"));
            if paste.clicked() {
                let targets: Vec<ClipId> = self.selection.iter().cloned().collect();
                self.pending.push(Command::PasteGrade(targets));
            }
            if ui.button("Reset grade").clicked() {
                self.colour.preview = None;
                self.pending.push(Command::ResetGrade(id.clone()));
            }
            let mut split = self.colour.split.is_some();
            if ui
                .checkbox(&mut split, "Before/after")
                .on_hover_text("Split the program monitor: graded left, ungraded right")
                .changed()
            {
                self.colour.split = split.then_some(0.5);
            }
        });
        self.grade_looks_ui(ui, &clip);
        // (On a line of its own: a slider does not wrap, it would widen the panel past its edge.)
        if let Some(s) = self.colour.split.as_mut() {
            ui.add(egui::Slider::new(s, 0.0..=1.0).show_value(false));
            if crate::finish_ui::hidden_by_colour(&p, &clip) {
                let why = "No \"before\" is shown: an adjustment clip above hides a part of this clip by its colours, \
                           and would not find them without the grade.";
                ui.add(egui::Label::new(RichText::new(why).color(theme::WARN)).wrap());
            }
        }
        ui.separator();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            self.raw_ui(ui, &id, true);
            self.colour_order_ui(ui, &clip);
            // Basic controls, keyframeable.
            egui::CollapsingHeader::new("Basic").default_open(true).show(ui, |ui| {
                if !self.is_adjustment(&clip) {
                    self.balance_ui(ui, &clip);
                }
                ui.spacing_mut().slider_width = (ui.available_width() - 250.0).clamp(80.0, 220.0);
                egui::Grid::new("colour-basic").num_columns(3).spacing([8.0, 4.0]).show(ui, |ui| {
                    for prop in PROPS.iter().filter(|p| p.group == Group::Grade) {
                        let mut v = grade::value_at(&clip, prop, local);
                        if let Some((pid, c)) = &self.colour.preview
                            && *pid == id
                            && !grade::animated(&clip, prop)
                        {
                            let mut tmp = (*clip).clone();
                            tmp.color = c.clone();
                            v = grade::static_value(&tmp, prop);
                        }
                        let l = ui.label(prop.label);
                        // An animated value is set by a keyframe at the playhead: off the clip there is none.
                        let off = grade::animated(&clip, prop) && !self.playhead_over(&clip);
                        let slider =
                            egui::Slider::new(&mut v, prop.min..=prop.max).by_hand(ui, prop.suffix).max_decimals(2);
                        let r =
                            ui.add_enabled(!off, slider).on_disabled_hover_text(grade::KEY_OFF_CLIP).labelled_by(l.id);
                        if r.double_clicked() {
                            self.pending.push(Command::Key {
                                clip: id.clone(),
                                prop: prop.name,
                                edit: KeyEdit::Value(prop.neutral),
                            });
                        } else if r.dragged() && !grade::animated(&clip, prop) {
                            let mut tmp = (*clip).clone();
                            tmp.color = shown.clone();
                            grade::set_static(&mut tmp, prop, v);
                            drag = Some(tmp.color);
                        } else if r.drag_stopped() || (r.changed() && !r.dragged()) {
                            self.colour.preview = None;
                            self.pending.push(Command::Key {
                                clip: id.clone(),
                                prop: prop.name,
                                edit: KeyEdit::Value(v),
                            });
                        }
                        // (Buttons that wrap keep their lines: in the row itself they would lie over the next one.)
                        ui.vertical(|ui| self.key_buttons(ui, &id, &clip, prop, local));
                        ui.end_row();
                    }
                });
            });
            egui::CollapsingHeader::new("Wheels").default_open(true).show(ui, |ui| {
                let g = grade_of(shown.as_ref());
                if let Some((g2, done)) = wheels_ui(ui, "colour-wheels", &g, None) {
                    let mut c = shown.clone().unwrap_or_default();
                    c.grade = tidy_grade(g2);
                    let c = grade::tidy(Some(c));
                    if done { commit = Some(c) } else { drag = Some(c) }
                }
                let mut pivot = g.pivot.unwrap_or(0.5);
                let r = ui.add(egui::Slider::new(&mut pivot, 0.05..=0.95).by_hand(ui, "").text("Contrast pivot"));
                if r.drag_stopped() || (r.changed() && !r.dragged()) {
                    let mut g2 = g.clone();
                    g2.pivot = ((pivot - 0.5).abs() > 1e-9).then_some(pivot);
                    let mut c = shown.clone().unwrap_or_default();
                    c.grade = tidy_grade(g2);
                    commit = Some(grade::tidy(Some(c)));
                }
            });
            egui::CollapsingHeader::new("Curves").default_open(true).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for k in CurveKind::ALL {
                        ui.selectable_value(&mut self.colour.curve, k, k.label()).on_hover_text(k.tip());
                    }
                });
                let g = grade_of(shown.as_ref());
                if let Some((points, done)) = self.curve_ui(ui, &g) {
                    let mut g2 = g.clone();
                    let kind = self.colour.curve;
                    match kind.key() {
                        None if let Some(c) = kind.curve() => {
                            if let Some(list) = g2.curve_mut(c.field) {
                                *list = (!points.is_empty()).then_some(points);
                            }
                        }
                        Some(key) => {
                            let mut curves = g2.curves.clone().unwrap_or_default();
                            if points.is_empty() {
                                curves.shift_remove(key);
                            } else {
                                curves.insert(key.to_string(), points);
                            }
                            g2.curves = (!curves.is_empty()).then_some(curves);
                        }
                        None => g2.hue_sat = (!points.is_empty()).then_some(points),
                    }
                    let mut c = shown.clone().unwrap_or_default();
                    c.grade = tidy_grade(g2);
                    let c = grade::tidy(Some(c));
                    if done { commit = Some(c) } else { drag = Some(c) }
                }
                ui.label(
                    RichText::new("Click to add a point, drag to move it, double-click to remove it.")
                        .small()
                        .color(theme::MUTED),
                );
            });
            self.secondaries_ui(ui, &clip);
            egui::CollapsingHeader::new("Look LUT").default_open(true).show(ui, |ui| {
                let lut = shown.as_ref().and_then(|c| c.lut.clone());
                ui.horizontal(|ui| {
                    ui.label(match &lut {
                        Some(l) => format!(
                            "{} ({}-point{})",
                            grade::lut_title(l),
                            l.size,
                            if l.curve.is_some() { ", 1D" } else { "" }
                        ),
                        None => "None".into(),
                    });
                    if ui.button("Choose LUT…").clicked() {
                        self.open_file_dialog(crate::dialogs::Purpose::Lut(id.clone()));
                    }
                    if ui.button("LUT folder…").clicked() {
                        self.open_folder_dialog(crate::dialogs::Purpose::LutFolder);
                    }
                    if lut.is_some() && ui.button("Remove").clicked() {
                        let mut c = shown.clone().unwrap_or_default();
                        c.lut = None;
                        c.lut_intensity = None;
                        commit = Some(grade::tidy(Some(c)));
                    }
                });
                if lut.is_some() {
                    let mut i = shown.as_ref().and_then(|c| c.lut_intensity).unwrap_or(100.0);
                    let r = ui.add(egui::Slider::new(&mut i, 0.0..=100.0).by_hand(ui, " %").text("Intensity"));
                    if r.changed() || r.drag_stopped() {
                        let mut c = shown.clone().unwrap_or_default();
                        c.lut_intensity = ((i - 100.0).abs() > 1e-9).then_some(i);
                        let c = grade::tidy(Some(c));
                        if r.dragged() && !r.drag_stopped() { drag = Some(c) } else { commit = Some(c) }
                    }
                }
                if let Some(dir) = self.colour.lut_folder.clone() {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(dir.display().to_string()).small().color(theme::MUTED));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.colour.lut_filter)
                                .hint_text("Filter")
                                .desired_width(120.0),
                        );
                    });
                    let filter = self.colour.lut_filter.to_lowercase();
                    egui::ScrollArea::vertical().id_salt("luts").max_height(140.0).show(ui, |ui| {
                        for path in self.colour.luts.clone() {
                            let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                            if !filter.is_empty() && !name.to_lowercase().contains(&filter) {
                                continue;
                            }
                            let on = lut.as_ref().is_some_and(|l| grade::lut_title(l) == name);
                            if ui.selectable_label(on, &name).clicked() {
                                self.pending.push(Command::LoadLut(id.clone(), path.clone()));
                            }
                        }
                        if self.colour.luts.is_empty() {
                            ui.label(RichText::new("No .cube files in this folder.").color(theme::MUTED));
                        }
                    });
                }
            });
            ui.separator();
            if ui
                .button("Effect controls…")
                .on_hover_text("Crop, masks, chroma key, blend mode and stabilisation")
                .clicked()
            {
                self.show_tab(crate::app::Tab::Effects);
            }
        });
        let dragging = drag.is_some();
        if let Some(c) = commit {
            self.colour_commit(&id, c);
        } else if let Some(c) = drag {
            self.colour.preview = Some((id.clone(), c));
        }
        if self.colour.preview.is_some() && !ui.ctx().input(|i| i.pointer.any_down()) && !dragging {
            // A drag that ended outside its control.
            self.colour.preview = None;
        }
    }

    /// Add or remove a key at the playhead, previous and next key, the stopwatch, and the
    /// easing of the key at the playhead.
    pub fn key_buttons(&mut self, ui: &mut Ui, id: &ClipId, clip: &Clip, prop: &'static Prop, local: Time) {
        let frame = self.doc.project().frame_rate.frame();
        let all = grade::together(prop);
        let label = if splice_model::pin::parse_key(prop.name).is_some() {
            "corners".into()
        } else if all.len() > 1 {
            "position".into()
        } else {
            prop.label.to_lowercase()
        };
        let animated = all.iter().any(|p| grade::animated(clip, p));
        let here = all.iter().find_map(|p| Some((*p, grade::key_index(clip, p, local, frame)?)));
        let next = |forward: bool| {
            let times = all.iter().filter_map(|p| grade::neighbour(clip, Some(p), local, forward, frame));
            if forward { times.min() } else { times.max() }
        };
        ui.horizontal_wrapped(|ui| {
            use crate::icons::{Icon, button};
            ui.spacing_mut().item_spacing.x = 2.0;
            let tip = if animated {
                format!("Stop animating {} (keeps the value at the playhead)", label)
            } else {
                format!("Animate {}", label)
            };
            if button(ui, Icon::Animate, &tip, animated).clicked() {
                self.pending.push(Command::Key {
                    clip: id.clone(),
                    prop: prop.name,
                    edit: KeyEdit::Animate(!animated),
                });
            }
            if animated {
                let tip = format!("Previous {} keyframe", label);
                if button(ui, Icon::PrevKey, &tip, false).clicked()
                    && let Some(t) = next(false)
                {
                    self.pending.push(Command::Seek(clip.start + t));
                }
                let (icon, tip) = if here.is_some() {
                    (Icon::Key, format!("Remove the {} keyframe at the playhead", label))
                } else {
                    (Icon::KeyEmpty, format!("Add a {} keyframe at the playhead", label))
                };
                if button(ui, icon, &tip, here.is_some()).clicked() {
                    let edit = if here.is_some() { KeyEdit::Remove } else { KeyEdit::Add };
                    self.pending.push(Command::Key { clip: id.clone(), prop: prop.name, edit });
                }
                let tip = format!("Next {} keyframe", label);
                if button(ui, Icon::NextKey, &tip, false).clicked()
                    && let Some(t) = next(true)
                {
                    self.pending.push(Command::Seek(clip.start + t));
                }
                if let Some((p, i)) = here {
                    let cur = grade::keys(clip, p)[i].interp.clone();
                    let label = grade::EASINGS.iter().find(|e| e.0 == cur.as_deref()).map_or("Linear", |e| e.1);
                    egui::ComboBox::from_id_salt(("easing", prop.name)).selected_text(label).width(96.0).show_ui(
                        ui,
                        |ui| {
                            for (name, l) in grade::EASINGS {
                                if ui.selectable_label(cur.as_deref() == name, l).clicked() {
                                    self.pending.push(Command::Key {
                                        clip: id.clone(),
                                        prop: prop.name,
                                        edit: KeyEdit::Easing(name.map(str::to_string)),
                                    });
                                }
                            }
                        },
                    );
                }
            }
        });
    }

    /// The curve editor. Returns the curve's new points and whether the change is finished.
    fn curve_ui(&mut self, ui: &mut Ui, g: &Grade) -> Option<(Vec<[f64; 2]>, bool)> {
        let kind = self.colour.curve;
        let of = kind.curve();
        // Those with a line in the middle that changes nothing; and those that read a hue.
        let flat = kind == CurveKind::HueSat || of.is_some();
        let hue = kind == CurveKind::HueSat || of.is_some_and(|c| c.is_hue);
        let mut points: Vec<[f64; 2]> = match (kind.key(), of) {
            (Some(k), _) => g.curves.as_ref().and_then(|c| c.get(k)).cloned().unwrap_or_default(),
            (_, Some(c)) => g.curve(c.field).cloned().unwrap_or_default(),
            _ => g.hue_sat.clone().unwrap_or_default(),
        };
        let side = ui.available_width().clamp(120.0, 260.0);
        let (rect, r) =
            ui.allocate_exact_size(vec2(side, side * if flat { 0.6 } else { 1.0 }), Sense::click_and_drag());
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, format!("Curve {}", kind.label())));
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 2.0, theme::PANEL2);
        for i in 1..4 {
            let f = i as f32 / 4.0;
            let gl = Stroke::new(1.0, Color32::from_gray(60));
            painter.line_segment([rect.lerp_inside(vec2(f, 0.0)), rect.lerp_inside(vec2(f, 1.0))], gl);
            painter.line_segment([rect.lerp_inside(vec2(0.0, f)), rect.lerp_inside(vec2(1.0, f))], gl);
        }
        if hue {
            hue_strip(&painter, rect);
        }
        // Screen <-> curve: y is output (0..1), a factor (0..2) or a turn of the hue.
        let (low, high) = of.map_or((0.0, if hue { 2.0 } else { 1.0 }), |c| (c.low, c.high));
        let neutral = of.map_or(1.0, |c| c.neutral);
        let to_screen = |p: [f64; 2]| rect.lerp_inside(vec2(p[0] as f32, 1.0 - ((p[1] - low) / (high - low)) as f32));
        let from_screen = |s: Pos2| {
            let v = (s - rect.min) / rect.size();
            [f64::from(v.x.clamp(0.0, 1.0)), low + f64::from((1.0 - v.y).clamp(0.0, 1.0)) * (high - low)]
        };
        // The drawn curve.
        let base: Vec<[f64; 2]> = if points.is_empty() {
            match (flat, hue) {
                (true, true) => vec![[0.0, neutral], [0.999, neutral]],
                (true, false) => vec![[0.0, neutral], [1.0, neutral]],
                _ => vec![[0.0, 0.0], [1.0, 1.0]],
            }
        } else {
            points.clone()
        };
        let shape: Vec<Pos2> = if let Some(f) = of.and_then(|c| splice_engine::colour::grade_curve(c, &points)) {
            // (More steps than the others: a turned hue may go from edge to edge.)
            (0..=128).map(|i| f64::from(i) / 128.0).map(|x| to_screen([x, f(x).clamp(low, high)])).collect()
        } else if flat || points.len() < 2 {
            base.iter().map(|p| to_screen(*p)).collect()
        } else {
            let f = splice_engine::colour::curve_function(Some(&points));
            (0..=64)
                .map(|i| {
                    let x = i as f64 / 64.0;
                    to_screen([x, f.as_ref().map_or(x, |f| f(x)).clamp(0.0, 1.0)])
                })
                .collect()
        };
        painter.add(egui::Shape::line(shape, Stroke::new(1.5, kind.colour())));
        for p in &points {
            painter.circle_filled(to_screen(*p), 4.0, kind.colour());
        }
        if flat && let Some(pos) = r.hover_pos().or(r.interact_pointer_pos()) {
            let at = self.colour.point.and_then(|i| points.get(i).copied()).unwrap_or_else(|| from_screen(pos));
            let font = egui::FontId::proportional(11.0);
            let corner = rect.left_top() + vec2(6.0, 4.0);
            painter.text(corner, egui::Align2::LEFT_TOP, kind.words(at), font, theme::MUTED);
        }
        let near = |pos: Pos2, pts: &[[f64; 2]]| pts.iter().position(|p| to_screen(*p).distance(pos) < 8.0);
        let mut changed = None;
        // (Where the button went down: a quick hand is past the point when the drag is one.)
        if r.drag_started()
            && let Some(pos) = ui.input(|i| i.pointer.press_origin())
        {
            self.colour.point = near(pos, &points);
        }
        if r.dragged()
            && let (Some(i), Some(pos)) = (self.colour.point, r.interact_pointer_pos())
            && i < points.len()
        {
            let mut v = from_screen(pos);
            // x stays strictly between the neighbours.
            let lo = if i > 0 { points[i - 1][0] + 1e-3 } else { 0.0 };
            let hi = if i + 1 < points.len() {
                points[i + 1][0] - 1e-3
            } else if hue {
                0.999
            } else {
                1.0
            };
            v[0] = v[0].clamp(lo, hi.max(lo));
            points[i] = v;
            changed = Some((points.clone(), false));
        }
        if r.drag_stopped() && self.colour.point.take().is_some() {
            changed = Some((points.clone(), true));
        }
        if r.double_clicked()
            && let Some(pos) = r.interact_pointer_pos()
            && let Some(i) = near(pos, &points)
        {
            points.remove(i);
            // One point of a channel's curve is refused by the model: it goes too.
            if points.len() < 2 && kind.key().is_some() {
                points.clear();
            }
            changed = Some((points.clone(), true));
        } else if r.clicked()
            && let Some(pos) = r.interact_pointer_pos()
            && near(pos, &points).is_none()
        {
            if points.len() >= 16 {
                self.notify_error("A curve has at most 16 points.");
            } else {
                let v = from_screen(pos);
                let mut pts = if points.is_empty() { base.clone() } else { points.clone() };
                let at = pts.partition_point(|p| p[0] < v[0]);
                let clash = pts.iter().any(|p| (p[0] - v[0]).abs() < 1e-3);
                if !clash && !(hue && v[0] >= 1.0) {
                    pts.insert(at, v);
                    changed = Some((pts, true));
                }
            }
        }
        changed
    }

    /// The program monitor's before/after split: draws the "before" picture over the right of
    /// the monitor rectangle, with the handle.
    pub fn draw_split(&mut self, ui: &mut Ui, rect: Rect) {
        let Some(s) = self.colour.split else { return };
        let Some(tex) = self.program.extra_view.texture_id.filter(|_| self.program.renderer.extra_ready()) else {
            return;
        };
        if self.program.aux_before.is_none() {
            return;
        }
        let x = rect.min.x + rect.width() * s;
        let right = Rect::from_min_max(egui::pos2(x, rect.min.y), rect.max);
        ui.painter().image(tex, right, Rect::from_min_max(egui::pos2(s, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
        ui.painter()
            .line_segment([egui::pos2(x, rect.min.y), egui::pos2(x, rect.max.y)], Stroke::new(2.0, theme::ACCENT));
        let handle = Rect::from_center_size(egui::pos2(x, rect.center().y), vec2(14.0, 40.0));
        let r = ui.interact(handle, egui::Id::unique("program-split-handle"), Sense::drag());
        ui.painter().rect_filled(handle, 3.0, theme::ACCENT);
        if r.dragged()
            && let Some(p) = r.interact_pointer_pos()
        {
            self.colour.split = Some(((p.x - rect.min.x) / rect.width()).clamp(0.0, 1.0));
        }
    }
}

/// The four wheels with their masters. Returns the changed grade and whether the change is
/// finished. With `name` each channel has a number of its own too, called after it for screen
/// readers (`name` "Skin": "Skin lift red"): the wheels are for a pointer.
pub(crate) fn wheels_ui(ui: &mut Ui, salt: &str, g: &Grade, name: Option<&str>) -> Option<(Grade, bool)> {
    let mut out = None;
    let per_row = ((ui.available_width() / 120.0).floor() as usize).clamp(1, 4);
    let size = ((ui.available_width() - 16.0 * per_row as f32) / per_row as f32).clamp(64.0, 120.0);
    egui::Grid::new(salt).num_columns(per_row).spacing([16.0, 8.0]).show(ui, |ui| {
        for (w, wdef) in WHEELS.iter().enumerate() {
            if w > 0 && w % per_row == 0 {
                ui.end_row();
            }
            ui.vertical(|ui| {
                ui.label(wdef.0);
                let v = wheel(Some(g), w);
                let mut set = |v: [f64; 4], done: bool| {
                    let mut g2 = g.clone();
                    set_wheel(&mut g2, w, v);
                    out = Some((g2, done));
                };
                if let Some((v, done)) = wheel_ui(ui, w, v, size) {
                    set(v, done);
                }
                let mut number = |ui: &mut Ui, i: usize| {
                    let (letter, channel) = [("R ", "red"), ("G ", "green"), ("B ", "blue"), ("Y ", "master")][i];
                    let mut m = v[i];
                    let r = ui.add(
                        egui::DragValue::new(&mut m)
                            .range(wdef.3.0..=wdef.3.1)
                            .speed(0.005)
                            .max_decimals(3)
                            .by_hand(ui, "")
                            .prefix(letter),
                    );
                    if let Some(name) = name {
                        let text = format!("{name} {} {channel}", wdef.0.to_lowercase());
                        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::SpinButton, true, &text));
                    }
                    if r.changed() || r.drag_stopped() {
                        let mut v = v;
                        v[i] = m;
                        set(v, !r.dragged() || r.drag_stopped());
                    }
                };
                number(ui, 3);
                if name.is_some() {
                    (0..3).for_each(|i| number(ui, i));
                }
            });
        }
    });
    out
}

/// One wheel: drag inside to move its colour (Shift: finer), double-click to reset. Returns
/// the new values and whether the change is finished.
fn wheel_ui(ui: &mut Ui, which: usize, v: [f64; 4], size: f32) -> Option<([f64; 4], bool)> {
    let (neutral, reach) = (WHEELS[which].2, WHEELS[which].4);
    let (rect, r) = ui.allocate_exact_size(vec2(size, size), Sense::click_and_drag());
    let c = rect.center();
    let radius = size / 2.0 - 3.0;
    let painter = ui.painter_at(rect);
    // A hue ring.
    for i in 0..48 {
        let a0 = i as f32 / 48.0 * std::f32::consts::TAU;
        let a1 = (i + 1) as f32 / 48.0 * std::f32::consts::TAU;
        let dir = vec2(a0.cos(), a0.sin());
        let rgb = wheel_rgb(dir, 1.0);
        let col = Color32::from_rgb(
            (128.0 + rgb[0] * 127.0).clamp(0.0, 255.0) as u8,
            (128.0 + rgb[1] * 127.0).clamp(0.0, 255.0) as u8,
            (128.0 + rgb[2] * 127.0).clamp(0.0, 255.0) as u8,
        );
        painter.line_segment(
            [c + vec2(a0.cos(), a0.sin()) * radius, c + vec2(a1.cos(), a1.sin()) * radius],
            Stroke::new(3.0, col),
        );
    }
    painter.circle_filled(c, radius - 3.0, Color32::from_gray(34));
    painter.line_segment([c - vec2(6.0, 0.0), c + vec2(6.0, 0.0)], Stroke::new(1.0, Color32::from_gray(90)));
    painter.line_segment([c - vec2(0.0, 6.0), c + vec2(0.0, 6.0)], Stroke::new(1.0, Color32::from_gray(90)));
    let p = wheel_point(v, neutral, reach);
    let dot = c + p * (radius - 3.0);
    painter.circle_stroke(dot, 5.0, Stroke::new(2.0, Color32::WHITE));
    if r.double_clicked() {
        return Some(([neutral, neutral, neutral, v[3]], true));
    }
    if r.dragged() {
        let fine = if ui.input(|i| i.modifiers.shift) { 0.25 } else { 1.0 };
        let d = r.drag_delta() / (radius - 3.0) * fine;
        let mut np = p + d;
        if np.length() > 1.0 {
            np = np.normalized();
        }
        let rgb = wheel_rgb(np, reach);
        return Some(([neutral + rgb[0], neutral + rgb[1], neutral + rgb[2], v[3]], false));
    }
    if r.drag_stopped() {
        return Some((v, true));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_point_and_colour_round_trip() {
        let v = [0.1, -0.05, -0.05, 0.0];
        let p = wheel_point(v, 0.0, 0.5);
        let rgb = wheel_rgb(p, 0.5);
        for i in 0..3 {
            assert!((rgb[i] - v[i]).abs() < 1e-6, "{rgb:?}");
        }
        // Red is up.
        assert!(p.y < 0.0 && p.x.abs() < 1e-6);
    }
}
