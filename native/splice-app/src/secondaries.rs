//! The colour page's secondary corrections: the selected clip's list (add, duplicate, switch,
//! rename, reorder, remove) and the controls of the one that is open: what it selects (colour
//! ranges over a strip of what they are ranges of, and a window) and what it does there.
//!
//! What a correction is and does is the model's ([`splice_model::secondary`]) and the engine's
//! ([`splice_engine::secondary`]). A control being dragged shows on the program monitor at once
//! ([`SecondariesPanel::preview`]); letting go makes one edit (one undo step). The window's
//! handles, the eyedropper and "Show selection" are in [`crate::secondary_monitor`].

use egui::{Color32, Rect, RichText, Sense, Stroke, Ui, vec2};
use splice_model::schema::{Clip, Grade, Mask};
use splice_model::secondary::{self, Correction, Qualifier, Range, Secondary};
use splice_model::track::Target;
use splice_model::{ClipId, ValidProject};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::effects::{self, Drag, KEYS_W, MAX_POLYGON_POINTS, Part, labelled_from};
use crate::grade::{self, GradeCopy, Prop};
use crate::icons::{self, Icon};
use crate::number::ByHand as _;
use crate::secondary_monitor::Pick;
use crate::theme;

/// The panel's state.
#[derive(Default)]
pub struct SecondariesPanel {
    /// The correction whose controls are open.
    pub open: Option<u8>,
    /// "Show selection" is on.
    pub show: bool,
    /// The eyedropper waits for a click on the monitor.
    pub picking: Option<Pick>,
    /// A control or handle being dragged: the clip's grade as it is so far (on the monitor, not
    /// an edit yet).
    pub preview: Option<(ClipId, GradeCopy)>,
    cache: Option<(ValidProject, ClipId, GradeCopy, ValidProject)>,
    /// A window's handle being dragged.
    pub(crate) drag: Option<Drag>,
    /// The part of a range strip being dragged, with the range and the value under the pointer
    /// at its start.
    strip: Option<(&'static str, StripPart, Range, f64)>,
    /// A name being typed.
    name: Option<(ClipId, u8, String)>,
    /// The panel's right edge (rows are laid out to it, and never move it).
    right: f32,
    /// The open correction is new: its controls are scrolled to when they are first drawn.
    pub(crate) reveal: bool,
    /// What `show` and `picking` were chosen for.
    pub(crate) held: Option<(ClipId, u8)>,
    /// The list is unfolded (the window's handles show only then).
    pub(crate) unfolded: bool,
    /// The eyedropper's picture, and what it was made from.
    pub(crate) sample: Option<(ValidProject, ClipId, u8, ValidProject)>,
}

impl SecondariesPanel {
    /// Ends what belongs to the correction in hand (or to the sequence or project it is of): the
    /// drag, the eyedropper, "Show selection" and a name typed.
    pub(crate) fn let_go(&mut self) {
        self.name = None;
        self.preview = None;
        self.picking = None;
        self.show = false;
    }
}

/// A colour range's kind: (field, label, its top value, its widest softness, suffix).
type Kind = (&'static str, &'static str, f64, f64, &'static str);
const KINDS: [Kind; 3] = [
    ("hue", "Hue", 360.0, 180.0, "°"),
    // (Percent: the numbers beside the strip have no room to say so.)
    ("saturation", "Saturation", 100.0, 100.0, ""),
    ("luma", "Luma", 100.0, 100.0, ""),
];

fn range_of<'a>(q: &'a mut Qualifier, kind: &str) -> &'a mut Option<Range> {
    match kind {
        "hue" => &mut q.hue,
        "saturation" => &mut q.saturation,
        _ => &mut q.luma,
    }
}

/// A panel narrower than this has a row's parts below one another.
const NARROW: f32 = 230.0;

/// A range's low end, high end and softness.
type Ends = (f64, f64, f64);

/// The starting points: a name and the ranges it selects by (hue, saturation, luma). Ordinary
/// selections, to be adjusted to the picture.
pub const PRESETS: [(&str, [Ends; 3]); 3] = [
    ("Skin", [(6.0, 36.0, 12.0), (18.0, 65.0, 12.0), (12.0, 92.0, 10.0)]),
    ("Sky", [(190.0, 240.0, 15.0), (15.0, 100.0, 10.0), (25.0, 100.0, 15.0)]),
    ("Foliage", [(65.0, 150.0, 15.0), (18.0, 100.0, 10.0), (4.0, 85.0, 10.0)]),
];

/// A starting point's selection (`None`: there is none of that name).
pub fn preset(name: &str) -> Option<Qualifier> {
    let (_, [hue, saturation, luma]) = PRESETS.iter().find(|p| p.0 == name)?;
    let range = |(low, high, soft): &Ends| Some(Range::new(*low, *high, *soft));
    Some(Qualifier { hue: range(hue), saturation: range(saturation), luma: range(luma), ..Default::default() })
}

/// What a correction is called.
pub fn name_of(s: &Secondary) -> String {
    s.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| format!("Correction {}", s.id))
}

/// `name`, or where the clip has a correction of that name already, the next free number after it
/// ("Skin", "Skin 2", "Skin 3").
pub(crate) fn free_name(c: &Clip, name: &str) -> String {
    let taken = |n: &str| secondary::list(c).iter().any(|s| name_of(s) == n);
    if !taken(name) {
        return name.to_string();
    }
    let numbered = name.rsplit_once(' ').filter(|(_, n)| n.bytes().all(|b| b.is_ascii_digit()));
    let base = numbered.map_or(name, |(b, _)| b);
    // (Cut to leave room for the number; the model counts UTF-16.)
    let mut room = secondary::MAX_NAME - 3;
    let fits = |ch: &char| room.checked_sub(ch.len_utf16()).inspect(|left| room = *left).is_some();
    let base: String = base.chars().take_while(fits).collect();
    (2..).map(|n| format!("{base} {n}")).find(|n| !taken(n)).unwrap_or(base)
}

/// A correction's keyframe list as the interface names it ("Skin: hue shift"; `None`: the list is
/// not one of `c`'s corrections').
pub fn key_name(c: &Clip, key: &str) -> Option<String> {
    let (id, field) = secondary::parse_key(key)?;
    let label = grade::secondary_prop(id, field)?.label.to_lowercase();
    let part = if field.starts_with("window.") { "window " } else { "" };
    Some(format!("{}: {part}{label}", name_of(secondary::find(c, id)?)))
}

/// The part of a range strip a drag takes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum StripPart {
    Low,
    High,
    SoftLow,
    SoftHigh,
    All,
}

/// `v` on a tenth.
fn tenth(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// `r` with one part dragged from value `from` to `to` (values of the kind's scale).
fn drag_range(kind: Kind, r: &Range, part: StripPart, from: f64, to: f64) -> Range {
    let (name, _, top, softest, _) = kind;
    let hue = name == "hue";
    let mut out = r.clone();
    let soft = |d: f64| {
        let d = if hue { d.rem_euclid(360.0) } else { d };
        // (Dragged past its own end, the edge is hard: a hue's distance comes out as nearly all
        // the way round.)
        let d = if hue && d > 270.0 { 0.0 } else { d };
        Some(tenth(d.clamp(0.0, softest))).filter(|s| *s > 0.0)
    };
    match part {
        StripPart::Low => out.low = tenth(to.clamp(0.0, if hue { top } else { r.high })),
        StripPart::High => out.high = tenth(to.clamp(if hue { 0.0 } else { r.low }, top)),
        StripPart::SoftLow => out.soft = soft(r.low - to),
        StripPart::SoftHigh => out.soft = soft(to - r.high),
        StripPart::All if hue && (r.high - r.low).abs() >= top => {}
        StripPart::All if hue => {
            out.low = tenth((r.low + to - from).rem_euclid(360.0));
            out.high = tenth((r.high + to - from).rem_euclid(360.0));
        }
        StripPart::All => {
            let d = (to - from).clamp(-r.low, top - r.high);
            (out.low, out.high) = (tenth(r.low + d), tenth(r.high + d));
        }
    }
    out
}

/// A colour of hue `h` (turns), saturation and brightness.
fn hsv(h: f32, s: f32, v: f32) -> [f32; 3] {
    egui::ecolor::rgb_from_hsv((h, s, v))
}

fn colour32(rgb: [f32; 3]) -> Color32 {
    let c = rgb.map(|v| (v * 255.0).round() as u8);
    Color32::from_rgb(c[0], c[1], c[2])
}

/// A control's name for a screen reader, with its value (`text`: what it is called).
fn say(r: &egui::Response, role: egui::Role, value: f64, text: &str) {
    r.widget_info(|| {
        let mut i = egui::WidgetInfo::labeled(role, true, text);
        i.value = Some(value);
        i
    });
}

/// A check box that a screen reader calls `name`.
fn check(ui: &mut Ui, on: bool, text: &str, name: &str) -> Option<bool> {
    let mut v = on;
    let r = ui.checkbox(&mut v, text);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, v, name));
    r.changed().then_some(v)
}

/// A number a screen reader calls `name`, as wide whatever it says (nothing below it moves while
/// it is dragged): its new value and whether the change is finished.
fn number(
    ui: &mut Ui,
    width: f32,
    value: f64,
    bounds: (f64, f64),
    (prefix, suffix): (&str, &'static str),
    name: &str,
) -> Option<(f64, bool)> {
    let mut v = value;
    let edit = egui::DragValue::new(&mut v)
        .range(bounds.0..=bounds.1)
        .speed(0.25)
        .max_decimals(1)
        .prefix(prefix)
        .by_hand(ui, suffix)
        .update_while_editing(false);
    let r = ui.add_sized([width, 18.0], edit);
    say(&r, egui::Role::SpinButton, v, name);
    (r.changed() || r.drag_stopped()).then(|| (v, !r.dragged() || r.drag_stopped()))
}

impl SpliceApp {
    /// `shown` with a dragged correction applied.
    pub(crate) fn secondaries_shown(&mut self, shown: ValidProject) -> ValidProject {
        let Some((id, g)) = self.secondaries.preview.clone() else {
            self.secondaries.cache = None;
            return shown;
        };
        if let Some((base, cid, cg, made)) = &self.secondaries.cache
            && ValidProject::ptr_eq(base, &shown)
            && *cid == id
            && *cg == g
        {
            return made.clone();
        }
        let ctx =
            splice_model::edit::ops::Ctx { time: self.doc.editor.time, selected: None, linking: false, block: None };
        let made = match grade::edit_clip(&shown, &id, ctx, |c| grade::paste_grade(c, &g)) {
            Ok(Some(v)) => v,
            _ => shown.clone(),
        };
        self.secondaries.cache = Some((shown, id, g, made.clone()));
        made
    }

    /// The clip as the panel shows it: with a drag in progress applied.
    pub(crate) fn secondaries_clip(&self, c: &Clip) -> Clip {
        let mut c = c.clone();
        if let Some((id, g)) = &self.secondaries.preview
            && *id == c.id
        {
            grade::paste_grade(&mut c, g);
        }
        c
    }

    /// Shows `clip`'s grade on the monitor while a control is dragged, or makes it one edit when
    /// `done`.
    pub(crate) fn secondaries_change(&mut self, clip: &Clip, done: bool) {
        let g = grade::copy_grade(clip);
        if done {
            self.secondaries.preview = None;
            self.pending.push(Command::SetGrade(clip.id.clone(), Box::new(g)));
        } else {
            self.secondaries.preview = Some((clip.id.clone(), g));
        }
    }

    /// Changes correction `id` of `clip` with `f` ([`Self::secondaries_change`]).
    fn change_one(&mut self, clip: &Clip, id: u8, done: bool, f: impl FnOnce(&mut Secondary)) {
        let mut c = clip.clone();
        if let Some(s) = secondary::find_mut(&mut c, id) {
            f(s);
        }
        secondary::prune(&mut c);
        self.secondaries_change(&c, done);
    }

    /// The correction whose controls are open, if `clip` has it.
    pub fn open_secondary(&self, clip: &Clip) -> Option<u8> {
        self.secondaries.open.filter(|id| secondary::find(clip, *id).is_some())
    }

    /// The colour page's "Secondaries" group for `clip0` (as the project has it).
    pub(crate) fn secondaries_ui(&mut self, ui: &mut Ui, clip0: &Clip) {
        let clip = self.secondaries_clip(clip0);
        // (What is seen of the panel: a row that is too wide for it must not widen these.)
        let seen = ui.clip_rect().right();
        self.secondaries.right = ui.max_rect().right().min(seen);
        let count = secondary::list(&clip).len();
        let title = if count == 0 { "Secondaries".into() } else { format!("Secondaries  ·  {count}") };
        let shown = egui::CollapsingHeader::new(title).id_salt("secondaries").default_open(true).show(ui, |ui| {
            self.secondaries_add_ui(ui, &clip);
            let list = secondary::list(&clip).to_vec();
            for (n, s) in list.iter().enumerate() {
                self.secondary_row(ui, &clip, s, n, list.len());
            }
            if let Some(s) = self.open_secondary(&clip).and_then(|id| secondary::find(&clip, id)).cloned() {
                if std::mem::take(&mut self.secondaries.reveal) {
                    // (Only as far as it takes to see the first of them: the list stays in sight.)
                    let first = egui::vec2(1.0, (ui.clip_rect().height() * 0.6).min(200.0));
                    ui.scroll_to_rect(egui::Rect::from_min_size(ui.cursor().min, first), None);
                }
                ui.separator();
                ui.push_id(("secondary", s.id), |ui| self.secondary_controls(ui, clip0, &clip, &s));
            }
        });
        self.secondaries.unfolded = shown.body_returned.is_some();
        // A drag that ended outside its control.
        if !ui.ctx().input(|i| i.pointer.any_down()) {
            self.secondaries.preview = None;
            self.secondaries.strip = None;
        }
    }

    fn secondaries_add_ui(&mut self, ui: &mut Ui, clip: &Clip) {
        if secondary::list(clip).len() >= secondary::MAX {
            ui.add(egui::Label::new(RichText::new(secondary::full()).color(theme::MUTED)).wrap());
            return;
        }
        ui.horizontal_wrapped(|ui| {
            let whole = ("Correction", "Corrects the whole picture until you select a part of it");
            let ready = PRESETS.map(|p| (p.0, "A colour selection to start from: adjust it to the picture"));
            for (name, tip) in std::iter::once(whole).chain(ready) {
                if ui.button(format!("+ {name}")).on_hover_text(tip).clicked() {
                    let mut c = clip.clone();
                    let named = free_name(clip, if name == "Correction" { "Correction 1" } else { name });
                    let s = Secondary { name: Some(named), qualifier: preset(name), ..Default::default() };
                    self.secondary_added(&mut c, |c| secondary::add(c, s));
                }
            }
        });
    }

    /// Makes `add`'s new correction one edit and opens it.
    fn secondary_added(&mut self, c: &mut Clip, add: impl FnOnce(&mut Clip) -> Result<u8, String>) {
        match add(c) {
            Ok(id) => {
                self.secondaries.open = Some(id);
                self.secondaries.reveal = true;
                self.secondaries_change(c, true);
            }
            Err(why) => self.notify_error(why),
        }
    }

    /// A correction's line in the list.
    fn secondary_row(&mut self, ui: &mut Ui, clip: &Clip, s: &Secondary, at: usize, count: usize) {
        let name = name_of(s);
        let open = self.secondaries.open == Some(s.id);
        // (After the buttons, so that names of any length leave them in their columns; in a narrow
        // panel over them, with the whole width.)
        let narrow = self.secondaries.right - ui.cursor().min.x < NARROW;
        let label = |app: &mut Self, ui: &mut Ui| {
            let label = ui.add(egui::Button::selectable(open, &name).truncate());
            if label.on_hover_text("Show its controls").clicked() {
                app.secondaries.open = (!open).then_some(s.id);
            }
        };
        if narrow {
            label(self, ui);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (icon, tip) = if s.is_on() {
                (Icon::Eye, format!("Switch {name} off"))
            } else {
                (Icon::EyeOff, format!("Switch {name} on"))
            };
            if icons::button(ui, icon, &tip, false).clicked() {
                self.change_one(clip, s.id, true, |s| s.enabled = s.is_on().then_some(false));
            }
            for (icon, way, to) in
                [(Icon::Up, "up", at.checked_sub(1)), (Icon::Down, "down", Some(at + 1).filter(|t| *t < count))]
            {
                ui.add_enabled_ui(to.is_some(), |ui| {
                    if icons::button(ui, icon, &format!("Move {name} {way}"), false).clicked()
                        && let Some(to) = to
                    {
                        let mut c = clip.clone();
                        secondary::move_to(&mut c, s.id, to);
                        self.secondaries_change(&c, true);
                    }
                });
            }
            let copy = |ui: &mut Ui| icons::button(ui, Icon::Duplicate, &format!("Duplicate {name}"), false);
            if ui.add_enabled_ui(count < secondary::MAX, copy).inner.clicked() {
                let mut c = clip.clone();
                let named = free_name(clip, &name);
                self.secondary_added(&mut c, |c| {
                    let new = secondary::duplicate(c, s.id)?;
                    if let Some(s) = secondary::find_mut(c, new) {
                        s.name = Some(named);
                    }
                    Ok(new)
                });
            }
            if icons::button(ui, Icon::Remove, &format!("Remove {name}"), false).clicked() {
                let mut c = clip.clone();
                secondary::remove(&mut c, s.id);
                self.secondaries_change(&c, true);
                if open {
                    // The next one (of the last, the one before) is open then.
                    let left = secondary::list(&c);
                    self.secondaries.open = left.get(at).or(left.last()).map(|s| s.id);
                }
            }
            if !narrow {
                ui.add_space(4.0);
                label(self, ui);
            }
        });
    }

    /// The open correction's controls.
    fn secondary_controls(&mut self, ui: &mut Ui, clip0: &Clip, clip: &Clip, s: &Secondary) {
        ui.spacing_mut().item_spacing.y = 4.0;
        let name = name_of(s);
        ui.horizontal(|ui| {
            let l = ui.label("Name");
            let typing = self.secondaries.name.take().filter(|n| n.0 == clip.id && n.1 == s.id);
            let left = (self.secondaries.right - ui.cursor().min.x - 12.0).max(40.0);
            let mut text = typing.map_or_else(|| name.clone(), |n| n.2);
            let edit =
                egui::TextEdit::singleline(&mut text).char_limit(secondary::MAX_NAME).desired_width(left.min(160.0));
            let r = ui.add(edit).labelled_by(l.id);
            if r.lost_focus() {
                if text != name && !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    let text = text.trim().to_string();
                    self.change_one(clip, s.id, true, |s| s.name = Some(text).filter(|t| !t.is_empty()));
                }
            } else if r.has_focus() && text != name {
                self.secondaries.name = Some((clip.id.clone(), s.id, text));
            }
        });
        ui.label(RichText::new("Selection").strong());
        ui.horizontal_wrapped(|ui| {
            if let Some(on) = check(ui, s.invert == Some(true), "Invert", "Invert the selection") {
                self.change_one(clip, s.id, true, |s| s.invert = on.then_some(true));
            }
            ui.checkbox(&mut self.secondaries.show, "Show selection").on_hover_text(
                "The selected parts in colour and the rest grey, on the program monitor only (never exported)",
            );
        });
        self.qualifier_ui(ui, clip, s, &name);
        self.window_ui(ui, clip0, clip, s, &name);
        if let Some(c) = Self::hide_ui(ui, clip, s, &name) {
            self.secondaries_change(&c, true);
        }
        for field in ["mosaic", "blur"] {
            if let Some(p) = grade::secondary_prop(s.id, field) {
                self.secondary_value(ui, clip0, clip, p, (p.min, p.max), &name);
            }
        }
        Self::hide_notes(ui, clip, s);
        // (What hides the selection has a reset of its own: a colour put back must not uncover it.)
        let colour = |f: &str| !f.starts_with("window.") && !crate::finish_ui::hides(f);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Correction").strong());
            let own = |n: &str| secondary::parse_key(n).is_some_and(|(id, f)| id == s.id && colour(f));
            let keyed = clip.keyframes.iter().flatten().any(|(n, _)| own(n));
            let hidden = s.correction.as_ref().and_then(|c| {
                let c = Correction { mosaic: c.mosaic, blur: c.blur, ..Default::default() };
                (c != Correction::default()).then_some(c)
            });
            let r = ui.add_enabled(s.correction != hidden || keyed, egui::Button::new("Reset").small());
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Reset {name}'s correction")));
            if r.on_hover_text("Every value of the correction as it was; the selection stays").clicked() {
                let mut c = clip.clone();
                if let Some(s) = secondary::find_mut(&mut c, s.id) {
                    s.correction = hidden;
                }
                if let Some(k) = c.keyframes.as_mut() {
                    k.retain(|n, _| !own(n));
                }
                self.secondaries_change(&c, true);
            }
        });
        for (field, ..) in secondary::FIELDS.iter().filter(|f| colour(f.0)) {
            if let Some(p) = grade::secondary_prop(s.id, field) {
                self.secondary_value(ui, clip0, clip, p, (p.min, p.max), &name);
            }
        }
        let c = s.correction.clone().unwrap_or_default();
        let g = Grade { lift: c.lift, gamma: c.gamma, gain: c.gain, offset: c.offset, ..Default::default() };
        if let Some((g, done)) = crate::colour::wheels_ui(ui, "secondary-wheels", &g, Some(&name)) {
            self.change_one(clip, s.id, done, |s| {
                let c = Correction { lift: g.lift, gamma: g.gamma, gain: g.gain, offset: g.offset, ..c };
                s.correction = (c != Correction::default()).then_some(c);
            });
        }
    }

    /// A keyframeable value's row: slider and number (dragging previews), keyframe buttons.
    fn secondary_value(
        &mut self,
        ui: &mut Ui,
        clip0: &Clip,
        clip: &Clip,
        prop: &'static Prop,
        range: (f64, f64),
        name: &str,
    ) {
        let local = self.clip_local(clip0);
        let frame = self.doc.project().frame_rate.frame();
        // (The window's Y is keyframed with its X.)
        let keyed = grade::together(prop);
        let keys = keyed.first().is_some_and(|p| p.name == prop.name);
        let animated = keys && keyed.iter().any(|p| grade::animated(clip0, p));
        let right = self.secondaries.right;
        let field = secondary::parse_key(prop.name).map_or("", |k| k.1);
        let text = format!(
            "{name} {}{}",
            if field.starts_with("window.") { "window " } else { "" },
            prop.label.to_lowercase()
        );
        let mut v = grade::value_at(clip, prop, local);
        labelled_from(ui, right, prop.label, if animated { 0.0 } else { KEYS_W }, 110.0, |ui, part| {
            if part == Part::Keys {
                if keys && !animated {
                    self.key_buttons(ui, &clip0.id, clip0, prop, local);
                }
                return;
            }
            // An animated value is set by a keyframe at the playhead: off the clip there is none.
            let off = animated && !self.playhead_over(clip0);
            let slider = egui::Slider::new(&mut v, range.0..=range.1)
                .trailing_fill(true)
                .show_value(false)
                .clamping(egui::SliderClamping::Never);
            let bar = ui.add_enabled(!off, slider).on_disabled_hover_text(grade::KEY_OFF_CLIP);
            say(&bar, egui::Role::Slider, v, &text);
            let number = ui.add_enabled(
                !off,
                egui::DragValue::new(&mut v)
                    .range(prop.min..=prop.max)
                    .speed((range.1 - range.0) / 400.0)
                    .max_decimals(2)
                    .by_hand(ui, prop.suffix)
                    .update_while_editing(false),
            );
            say(&number, egui::Role::SpinButton, v, &text);
            let r = bar | number;
            let reset = r.double_clicked();
            if r.changed() || r.drag_stopped() || reset {
                let mut c = clip.clone();
                grade::set_value(&mut c, prop, local, if reset { prop.neutral } else { v }, frame);
                self.secondaries_change(&c, reset || !r.dragged() || r.drag_stopped());
            }
        });
        if animated {
            self.key_buttons(ui, &clip0.id, clip0, prop, local);
        }
    }

    /// The colour ranges: the eyedropper, a strip and numbers for each, and the clean-up.
    fn qualifier_ui(&mut self, ui: &mut Ui, clip: &Clip, s: &Secondary, name: &str) {
        ui.horizontal_wrapped(|ui| {
            let ways = [
                (Pick::Set, "Pick colour", "Click the monitor: the ranges are set round the colour there"),
                (
                    Pick::Add,
                    "Add colour",
                    "Click the monitor: the ranges grow to hold the colour there (Escape ends it)",
                ),
                (
                    Pick::Remove,
                    "Take colour out",
                    "Click the monitor: a range shrinks to leave out the colour there (Escape ends it)",
                ),
            ];
            for (pick, label, tip) in ways {
                let on = self.secondaries.picking == Some(pick);
                if ui.selectable_label(on, label).on_hover_text(tip).clicked() {
                    self.secondaries.picking = (!on).then_some(pick);
                    self.effects.picking = false;
                }
            }
        });
        let mut q = s.qualifier.clone().unwrap_or_default();
        let any = q.hue.is_some() || q.saturation.is_some() || q.luma.is_some();
        let tint = q.hue.as_ref().filter(|r| r.high - r.low < 360.0).map_or(0.0, |r| {
            let span = (r.high - r.low).rem_euclid(360.0);
            ((r.low + span / 2.0) / 360.0).fract() as f32
        });
        for kind in KINDS {
            let (field, label, top, softest, suffix) = kind;
            let mut change = None;
            let r = range_of(&mut q, field).clone();
            let ends = r.as_ref().map_or((0.0, 0.0, 0.0), |r| (r.low, r.high, r.soft.unwrap_or(0.0)));
            let hue = field == "hue";
            let parts = [
                ("from", "", ends.0, (0.0, if hue { top } else { ends.1 })),
                ("to", "", ends.1, (if hue { 0.0 } else { ends.0 }, top)),
                ("softness", "± ", ends.2, (0.0, softest)),
            ];
            let numbers = |ui: &mut Ui, width: f32, which: std::ops::Range<usize>| {
                let Some(r) = &r else { return None };
                let mut change = None;
                for i in which {
                    let (what, prefix, value, bounds) = parts[i];
                    let text = format!("{name} {} {what}", label.to_lowercase());
                    if let Some((v, done)) = number(ui, width, value, bounds, (prefix, suffix), &text) {
                        let mut r = r.clone();
                        match i {
                            0 => r.low = v,
                            1 => r.high = v,
                            _ => r.soft = (v > 0.0).then_some(v),
                        }
                        change = Some((Some(r), done));
                    }
                }
                change
            };
            // (In a narrow panel the softness is beside the name and the ends are under it.)
            let narrow = self.secondaries.right - ui.cursor().min.x < NARROW;
            ui.horizontal(|ui| {
                let start = ui.cursor().min.x;
                if let Some(on) = check(ui, r.is_some(), label, &format!("Select {name} by {}", label.to_lowercase())) {
                    change = Some((on.then(|| Range::new(0.0, top, 0.0)), true));
                }
                ui.add_space((start + 92.0 - ui.cursor().min.x).max(0.0));
                let which = if narrow { 2..3 } else { 0..3 };
                change = numbers(ui, self.number_width(ui, which.len()), which).or(change.take());
            });
            if narrow && r.is_some() {
                ui.horizontal(|ui| change = numbers(ui, self.number_width(ui, 2), 0..2).or(change.take()));
            }
            if let Some(r) = &r
                && let Some((r, done)) = self.strip_ui(ui, kind, r, tint, name)
            {
                change = Some((Some(r), done));
            }
            if let Some((r, done)) = change {
                self.change_one(clip, s.id, done, |s| {
                    let mut q = s.qualifier.take().unwrap_or_default();
                    *range_of(&mut q, field) = r;
                    // (Without a range the clean-up has nothing to clean.)
                    s.qualifier = (q.hue.is_some() || q.saturation.is_some() || q.luma.is_some()).then_some(q);
                });
            }
        }
        if !any {
            return;
        }
        let (black, white) = (q.black.unwrap_or(0.0), q.white.unwrap_or(100.0));
        let title = |ui: &mut Ui| {
            ui.label("Clean up").on_hover_text("Weak parts of the colour selection to none, strong ones to all");
        };
        let narrow = self.secondaries.right - ui.cursor().min.x < NARROW;
        if narrow {
            title(ui);
        }
        ui.horizontal(|ui| {
            if !narrow {
                let start = ui.cursor().min.x;
                title(ui);
                ui.add_space((start + 92.0 - ui.cursor().min.x).max(0.0));
            }
            let ends = [
                ("black", "B ", black, (0.0, (white - 1.0).max(0.0))),
                ("white", "W ", white, ((black + 1.0).min(100.0), 100.0)),
            ];
            let width = self.number_width(ui, 2);
            for (what, prefix, value, bounds) in ends {
                if let Some((v, done)) =
                    number(ui, width, value, bounds, (prefix, " %"), &format!("{name} clean up {what}"))
                {
                    self.change_one(clip, s.id, done, |s| {
                        if let Some(q) = s.qualifier.as_mut() {
                            if what == "black" {
                                q.black = (v > 0.0).then_some(v);
                            } else {
                                q.white = (v < 100.0).then_some(v);
                            }
                        }
                    });
                }
            }
        });
    }

    /// How wide each of `n` numbers may be in what is left of a row.
    fn number_width(&self, ui: &Ui, n: usize) -> f32 {
        let left = self.secondaries.right - ui.cursor().min.x;
        (left / n as f32 - ui.spacing().item_spacing.x).clamp(36.0, 80.0)
    }

    /// A range over a strip of what it is a range of: its ends, its soft edges and the whole of it
    /// can be dragged. Returns the changed range and whether the change is finished.
    /// (`tint`: the hue, in turns, a strip of saturations is drawn in.)
    fn strip_ui(&mut self, ui: &mut Ui, kind: Kind, r: &Range, tint: f32, name: &str) -> Option<(Range, bool)> {
        let (field, label, top, ..) = kind;
        let width = (self.secondaries.right - ui.cursor().min.x - 4.0).clamp(80.0, 420.0);
        let (all, resp) = ui.allocate_exact_size(vec2(width, 24.0), Sense::drag());
        let resp = resp.on_hover_text("Drag the ends, the soft edges (thin lines), or the whole range");
        let text = format!("{name} {} range", label.to_lowercase());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, &text));
        let rect = all.shrink2(vec2(5.0, 3.0));
        let hue = field == "hue";
        let x_of = |v: f64| rect.min.x + (v / top) as f32 * rect.width();
        let value = |x: f32| (f64::from((x - rect.min.x) / rect.width()) * top).clamp(0.0, top);
        // The strip, darker where the range (as the renderer has it) does not select.
        let only = {
            let mut q = Qualifier::default();
            *range_of(&mut q, field) = Some(r.clone());
            splice_engine::secondary::qualifier(&q)
        };
        let painter = ui.painter_at(all);
        let n = 120;
        for i in 0..n {
            let (a, b) = (i as f32 / n as f32, (i + 1) as f32 / n as f32);
            let t = (a + b) / 2.0;
            let shown = match field {
                "hue" => hsv(t, 1.0, 1.0),
                "saturation" => hsv(tint, t, 1.0),
                _ => [t; 3],
            };
            let m = only.as_ref().map_or(1.0, |q| q.matte(shown));
            let part =
                Rect::from_min_max(rect.lerp_inside(vec2(a, 0.0)), rect.lerp_inside(vec2(b, 1.0)) + vec2(0.5, 0.0));
            painter.rect_filled(part, 0.0, colour32(shown.map(|v| v * (0.18 + 0.72 * m))));
        }
        let soft = r.soft.unwrap_or(0.0);
        let wrap = |v: f64| {
            if hue { if (0.0..=360.0).contains(&v) { v } else { v.rem_euclid(360.0) } } else { v.clamp(0.0, top) }
        };
        let marks = [
            (StripPart::Low, r.low),
            (StripPart::High, r.high),
            (StripPart::SoftLow, wrap(r.low - soft)),
            (StripPart::SoftHigh, wrap(r.high + soft)),
        ];
        for (part, v) in marks {
            let x = x_of(v);
            let end = matches!(part, StripPart::Low | StripPart::High);
            if !end && soft == 0.0 {
                continue;
            }
            for (w, c) in [(if end { 5.0 } else { 3.0 }, Color32::BLACK), (if end { 3.0 } else { 1.0 }, Color32::WHITE)]
            {
                painter.line_segment([egui::pos2(x, all.min.y), egui::pos2(x, all.max.y)], Stroke::new(w, c));
            }
        }
        if resp.drag_started()
            && let Some(p) = ui.input(|i| i.pointer.press_origin()).or_else(|| resp.interact_pointer_pos())
        {
            let near = |part: StripPart, v: f64| (part, (x_of(v) - p.x).abs());
            let ends = [near(StripPart::Low, r.low), near(StripPart::High, r.high)];
            let (part, d) =
                if ends[0].1 < ends[1].1 || (ends[0].1 == ends[1].1 && p.x < x_of(r.low)) { ends[0] } else { ends[1] };
            // (The soft edges are taken where they stand apart from the ends.)
            let edge = marks[2..].iter().map(|(part, v)| near(*part, *v)).min_by(|a, b| a.1.total_cmp(&b.1));
            let edge = edge.filter(|e| soft > 0.0 && e.1 < 6.0 && e.1 < d);
            let part = edge.map_or(if d < 8.0 { part } else { StripPart::All }, |e| e.0);
            self.secondaries.strip = Some((field, part, r.clone(), value(p.x)));
        }
        let (f, part, start, from) = self.secondaries.strip.clone()?;
        let p = resp.interact_pointer_pos()?;
        if f != field {
            return None;
        }
        let done = resp.drag_stopped();
        if done {
            self.secondaries.strip = None;
        }
        (resp.dragged() || done).then(|| (drag_range(kind, &start, part, from, value(p.x)), done))
    }

    /// The window: its shape, whether it is on and inverted, and its values.
    fn window_ui(&mut self, ui: &mut Ui, clip0: &Clip, clip: &Clip, s: &Secondary, name: &str) {
        let shapes = [
            ("", "None"),
            ("rectangle", "Rectangle"),
            ("ellipse", "Ellipse"),
            ("polygon", "Polygon"),
            ("depth", "Depth"),
            ("subject", "Magic mask"),
        ];
        let shape = s.window.as_ref().map_or("", |w| w.shape.as_str());
        ui.horizontal_wrapped(|ui| {
            let mut to = None;
            let label = shapes.iter().find(|x| x.0 == shape).map_or(shape, |x| x.1);
            let room = self.secondaries.right - ui.cursor().min.x - 64.0;
            let shape_box = egui::ComboBox::from_label("Window").width(room.clamp(60.0, 100.0));
            shape_box.selected_text(label).show_ui(ui, |ui| {
                let of_picture = splice_model::maps::has_picture(self.doc.project(), clip0);
                for (value, label) in shapes.into_iter().filter(|s| of_picture || !splice_model::maps::is_shape(s.0)) {
                    if ui.selectable_label(shape == value, label).clicked() && shape != value {
                        to = Some(value);
                    }
                }
            });
            if let Some(to) = to {
                self.change_one(clip, s.id, true, |s| s.window = reshape(s.window.take(), to));
                if to == splice_model::maps::SUBJECT {
                    let tool = Some((clip0.id.clone(), Target::Window(s.id)));
                    self.pending.push(Command::Subject(crate::subject::SubjectEdit::Tool(tool)));
                }
            }
            let Some(w) = &s.window else { return };
            let set = |app: &mut Self, f: &dyn Fn(&mut Mask)| {
                app.change_one(clip, s.id, true, |s| {
                    if let Some(w) = s.window.as_mut() {
                        f(w);
                    }
                });
            };
            if let Some(on) = check(ui, w.enabled != Some(false), "On", &format!("{name} window on")) {
                set(self, &|w| w.enabled = (!on).then_some(false));
            }
            if let Some(on) = check(ui, w.invert == Some(true), "Outside", &format!("{name} outside the window")) {
                set(self, &|w| w.invert = on.then_some(true));
            }
            if w.shape == "polygon" {
                let count = w.points.as_ref().map_or(0, Vec::len);
                let more = ui.add_enabled(count < MAX_POLYGON_POINTS, egui::Button::new("Add corner"));
                if more.on_hover_text("A corner halfway along the longest side").clicked() {
                    set(self, &|w| w.points.iter_mut().for_each(effects::add_corner));
                }
                let fewer = ui.add_enabled(count > 3, egui::Button::new("Remove corner"));
                if fewer.on_hover_text("Remove the last corner").clicked() {
                    set(self, &|w| w.points.iter_mut().for_each(|p| p.truncate(p.len() - 1)));
                }
            }
        });
        let Some(window) = &s.window else { return };
        match window.is_map() {
            true => self.map_ui(ui, &clip0.id, Target::Window(s.id)),
            false => self.track_ui(ui, &clip0.id, Target::Window(s.id)),
        }
        for (field, range) in effects::mask_sliders(&window.shape) {
            if let Some(p) = grade::secondary_prop(s.id, &format!("window.{field}")) {
                self.secondary_value(ui, clip0, clip, p, range, name);
            }
        }
        if window.is_map() {
            return;
        }
        ui.add(
            egui::Label::new(
                RichText::new("Its handles are on the program monitor, as a mask's. To limit the whole grade of an adjustment clip, use the clip's masks (Effect controls) instead.")
                    .small()
                    .color(theme::MUTED),
            )
            .wrap(),
        );
    }
}

/// A window of another shape (`""`: none), where the old one was.
fn reshape(old: Option<Mask>, shape: &str) -> Option<Mask> {
    if shape.is_empty() {
        return None;
    }
    let new = effects::new_mask(shape);
    let Some(old) = old else { return Some(new) };
    if splice_model::maps::is_shape(shape) || old.is_map() {
        return Some(crate::maps_ui::reshaped(old, new));
    }
    // (A polygon's corners are percentages of its size, a box's size is its own.)
    let sized = shape != "polygon" && old.shape != "polygon";
    let (width, height) = if sized { (old.width, old.height) } else { (new.width, new.height) };
    Some(Mask { shape: new.shape, width, height, points: new.points, ..old })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(name: &str) -> Kind {
        *KINDS.iter().find(|k| k.0 == name).unwrap()
    }

    /// The colours of a printed test chart (published sRGB values): each starting point selects
    /// its own wholly and none of the others'.
    #[test]
    fn starting_points_select_what_they_are_named_after() {
        let patches = [
            ("Skin", [115.0, 82.0, 68.0]),
            ("Skin", [194.0, 150.0, 130.0]),
            ("Sky", [98.0, 122.0, 157.0]),
            ("Foliage", [87.0, 108.0, 67.0]),
        ];
        for (name, ..) in PRESETS {
            let q = splice_engine::secondary::qualifier(&preset(name).unwrap()).unwrap();
            for (patch, rgb) in patches {
                let m = q.matte(rgb.map(|v: f32| v / 255.0));
                assert_eq!(m, if patch == name { 1.0 } else { 0.0 }, "{name} on {patch} {rgb:?}");
            }
            assert_eq!(q.matte([0.5; 3]), 0.0, "{name} leaves grey alone");
        }
    }

    #[test]
    fn a_taken_name_gets_the_next_number() {
        let project = serde_json::json!({"name": "n", "width": 64, "height": 36, "fps": 24,
            "media": [{"id": "m", "name": "m", "src": "m.mov", "type": "video", "duration": 2}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]});
        let made = splice_model::migrate::import_reference(&project, Default::default()).expect("a project").project;
        let mut c = made.clips.iter().next().map(|c| (**c).clone()).expect("a clip");
        let long = "\u{1f33f}".repeat(30);
        for (name, want) in [
            ("Skin", "Skin".into()),
            ("Skin", "Skin 2".into()),
            ("Skin 2", "Skin 3".into()),
            ("Correction 1", "Correction 1".to_string()),
            ("Correction 1", "Correction 2".into()),
            (long.as_str(), long.clone()),
            (long.as_str(), format!("{} 2", "\u{1f33f}".repeat(28))),
        ] {
            let free = free_name(&c, name);
            assert_eq!(free, want);
            assert!(free.encode_utf16().count() <= secondary::MAX_NAME);
            secondary::add(&mut c, Secondary { name: Some(free), ..Default::default() }).unwrap();
        }
    }

    #[test]
    fn a_dragged_range_stays_one() {
        let sat = Range::new(20.0, 60.0, 10.0);
        let d = |r: &Range, k: &str, part, from, to| {
            let r = drag_range(kind(k), r, part, from, to);
            (r.low, r.high, r.soft.unwrap_or(0.0))
        };
        // An end stops at the other; the whole stops at the strip's ends and keeps its width.
        assert_eq!(d(&sat, "saturation", StripPart::Low, 20.0, 90.0), (60.0, 60.0, 10.0));
        assert_eq!(d(&sat, "saturation", StripPart::High, 60.0, 0.0), (20.0, 20.0, 10.0));
        assert_eq!(d(&sat, "saturation", StripPart::All, 40.0, 100.0), (60.0, 100.0, 10.0));
        assert_eq!(d(&sat, "saturation", StripPart::SoftHigh, 70.0, 85.0), (20.0, 60.0, 25.0));
        assert_eq!(d(&sat, "saturation", StripPart::SoftLow, 10.0, 30.0), (20.0, 60.0, 0.0));
        // A hue goes on round through red.
        let red = Range::new(350.0, 20.0, 10.0);
        assert_eq!(d(&red, "hue", StripPart::All, 0.0, 15.0), (5.0, 35.0, 10.0));
        assert_eq!(d(&red, "hue", StripPart::All, 10.0, 0.0), (340.0, 10.0, 10.0));
        assert_eq!(d(&red, "hue", StripPart::SoftLow, 340.0, 330.0), (350.0, 20.0, 20.0));
        assert_eq!(d(&red, "hue", StripPart::SoftHigh, 30.0, 15.0), (350.0, 20.0, 0.0));
        assert_eq!(d(&Range::new(0.0, 360.0, 0.0), "hue", StripPart::All, 100.0, 120.0), (0.0, 360.0, 0.0));
    }
}
