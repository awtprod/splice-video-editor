//! The effect controls panel: a clip's crop, masks, chroma key, blend mode and stabilisation, as
//! the reference lays them out (`effects-ui.js`), and their handles on the program monitor.
//!
//! - **Panel** (top to bottom, the reference's order): bypass and reset; crop; masks; chroma key;
//!   blend mode; stabilisation. Adjustment clips have crop and masks only (in frame
//!   coordinates: a window on their grade). Every change is one edit (undo, save); a slider or a
//!   handle being dragged shows on the monitor and becomes one edit when it is let go.
//! - **Keyframes**: crop and mask values have the inspector's keyframe buttons (`mask.N.*`
//!   names the N-th mask, as the reference numbers them). A dragged handle or slider of an
//!   animated value moves the key at the playhead (one is added there); it never starts an
//!   animation by itself (`effects-ui.js` `setKey`).
//! - **Monitor**: the mask being edited shows its outline and handles over the picture: the
//!   centre moves it, the corners size it (both axes, about the centre), the stem rotates it,
//!   a polygon's corners move; beyond the reference, a feather handle (right of the mask) and an
//!   expansion handle (below it) drag those two values. The eyedropper samples the clip's own
//!   picture (without its grade and effects, as the reference re-renders it), a 3 × 3 average;
//!   the matte view shows the clip's alpha (crop, masks, key, opacity) as grey, on the monitor
//!   only.
//! - **Stabilisation**: analyses run in the background on the engine's analysis API
//!   (`splice_engine::stabilize::Stabilizer`), with progress and cancel; an analysis is kept on
//!   disk by its file's identity and range, so a reopened project uses it without analysing
//!   again. Smoothed or tripod (locked to the first frame), smoothing, largest shift, zoom and
//!   automatic zoom.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::{Color32, Pos2, Rect, Sense, Shape, Stroke, Ui, vec2};
use splice_engine::stabilize::{self, Stabilizer, Status};
use splice_model::ValidProject;
use splice_model::schema::{ChromaKey, Clip, ClipKind, Crop, Effects, Keyframes, Mask, Stabilize};
use splice_model::{ClipId, Time};
use splice_render::Affine;

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::grade::{self, Prop};
use crate::theme;

/// The blend modes in the reference's order (`effects.js` `BLEND_MODES`): (name, label).
pub const BLEND_MODES: [(&str, &str); 10] = [
    ("normal", "Normal"),
    ("multiply", "Multiply"),
    ("screen", "Screen"),
    ("overlay", "Overlay"),
    ("add", "Add"),
    ("darken", "Darken"),
    ("lighten", "Lighten"),
    ("softLight", "Soft light"),
    ("hardLight", "Hard light"),
    ("difference", "Difference"),
];

/// A chroma key value's field.
type KeyField = fn(&mut ChromaKey) -> &mut Option<f64>;
/// A stabilisation setting's field.
type StabiliseField = fn(&mut Stabilize) -> &mut Option<f64>;

/// A value row's label width, and the stopwatch's.
const LABEL_W: f32 = 104.0;
const KEYS_W: f32 = 34.0;

/// The most corners a polygon mask has (`effects.js` `MAX_POLYGON_POINTS`).
pub const MAX_POLYGON_POINTS: usize = 16;

/// The monitor overlay's colour (`effects.css`).
const OVERLAY: Color32 = Color32::from_rgb(0xf5, 0xd7, 0x6e);
/// How near (points) the pointer must be to take a handle.
const GRAB: f32 = 9.0;
/// The rotate stem's length, picture heights (`effects-ui.js`).
const STEM: f64 = 0.08;

/// What an effect edit replaces on a clip: its effects and its keyframes (removing a mask
/// renumbers the later masks' keyframes, so both change together).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ClipFx {
    pub effects: Option<Effects>,
    pub keyframes: Option<Keyframes>,
}

impl ClipFx {
    pub fn of(c: &Clip) -> ClipFx {
        ClipFx { effects: c.effects.clone(), keyframes: c.keyframes.clone() }
    }

    /// Puts these effects and keyframes on `c` (empty effects are no effects).
    pub fn apply(&self, c: &mut Clip) {
        c.effects = self.effects.clone().filter(|e| *e != Effects::default());
        c.keyframes = self.keyframes.clone().filter(|k| !k.is_empty());
    }

    /// A copy of `c` with these effects and keyframes.
    fn on(&self, c: &Clip) -> Clip {
        let mut c = c.clone();
        self.apply(&mut c);
        c
    }
}

/// A handle of the mask being edited.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Handle {
    Move,
    Rotate,
    /// A corner: the signs of its x and y in the mask's own space.
    Size(f64, f64),
    /// A polygon's corner.
    Point(usize),
    Feather,
    Expansion,
}

/// A handle being dragged: the clip as it was when the drag started.
struct Drag {
    clip: ClipId,
    mask: usize,
    handle: Handle,
    start: ClipFx,
}

/// An analysis being cancelled (cancelling waits for the job, so it runs off the interface).
type Cancelling = Arc<Mutex<HashSet<String>>>;

/// The effect controls panel's state.
#[derive(Default)]
pub struct EffectsPanel {
    /// The mask whose handles show on the monitor.
    pub mask: Option<usize>,
    /// The eyedropper is waiting for a click on the monitor.
    pub picking: bool,
    /// The selected clip's alpha matte on the monitor.
    pub matte: bool,
    /// A control or handle being dragged: the clip's effects as they are so far (on the monitor,
    /// not an edit yet).
    pub preview: Option<(ClipId, ClipFx)>,
    cache: Option<(ValidProject, ClipId, ClipFx, ValidProject)>,
    drag: Option<Drag>,
    /// The analyses (created on first use, on the stabilisation store).
    stabilizer: Option<Arc<Stabilizer>>,
    cancelling: Cancelling,
    /// The colour the eyedropper took last (`#rrggbb`).
    pub picked: Option<String>,
    /// The interface, to redraw when a cancel has finished.
    repaint: Option<egui::Context>,
    /// The panel's right edge (rows are laid out to it).
    panel_right: f32,
    /// The eyedropper's picture project, and what it was made from.
    sample_cache: Option<(ValidProject, ClipId, ValidProject)>,
}

/// Where a clip's picture lands on the program monitor at the playhead: picture UV (0..1 across
/// its own width and height) to screen points, and back. Adjustment clips use the frame.
#[derive(Clone, Copy, Debug)]
pub struct PictureMap {
    to_screen: Affine,
    to_picture: Affine,
    /// Picture width over height (the mask's own space is in picture heights).
    pub aspect: f64,
}

fn apply(a: &Affine, x: f64, y: f64) -> (f64, f64) {
    (a.a * x + a.b * y + a.c, a.d * x + a.e * y + a.f)
}

fn inverse(a: &Affine) -> Option<Affine> {
    let det = a.a * a.e - a.b * a.d;
    if det.abs() < 1e-12 {
        return None;
    }
    let (ia, ib, id, ie) = (a.e / det, -a.b / det, -a.d / det, a.a / det);
    Some(Affine { a: ia, b: ib, c: -(ia * a.c + ib * a.f), d: id, e: ie, f: -(id * a.c + ie * a.f) })
}

impl PictureMap {
    pub fn screen(&self, u: f64, v: f64) -> Pos2 {
        let (x, y) = apply(&self.to_screen, u, v);
        Pos2::new(x as f32, y as f32)
    }

    pub fn picture(&self, p: Pos2) -> (f64, f64) {
        apply(&self.to_picture, f64::from(p.x), f64::from(p.y))
    }
}

/// A mask's values at one time (keyframes applied), in the project's units.
#[derive(Clone, Debug, PartialEq)]
pub struct MaskAt {
    pub shape: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub rotation: f64,
    pub feather: f64,
    pub expansion: f64,
    pub points: Vec<[f64; 2]>,
}

impl MaskAt {
    pub fn of(c: &Clip, n: usize, local: Time) -> Option<MaskAt> {
        let m = c.effects.as_ref()?.masks.as_ref()?.get(n)?;
        let v = |field: &str| grade::mask_prop(n, field).map_or(0.0, |p| grade::value_at(c, p, local));
        Some(MaskAt {
            shape: m.shape.clone(),
            x: v("x"),
            y: v("y"),
            width: v("width"),
            height: v("height"),
            rotation: v("rotation"),
            feather: v("feather"),
            expansion: v("expansion"),
            points: m.points.clone().unwrap_or_default(),
        })
    }

    fn rot(&self) -> (f64, f64) {
        let a = self.rotation.to_radians();
        (a.cos(), a.sin())
    }

    /// The mask's own space (picture heights, rotated with it) to picture UV.
    fn to_uv(&self, aspect: f64, qx: f64, qy: f64) -> (f64, f64) {
        let (c, s) = self.rot();
        let (px, py) = (c * qx - s * qy, s * qx + c * qy);
        (self.x / 100.0 + px / aspect, self.y / 100.0 + py)
    }

    /// Picture UV to the mask's own space (`effects.js` `maskCoverage`).
    fn local(&self, aspect: f64, u: f64, v: f64) -> (f64, f64) {
        let (c, s) = self.rot();
        let (px, py) = ((u - self.x / 100.0) * aspect, v - self.y / 100.0);
        (c * px + s * py, -s * px + c * py)
    }

    /// Half the box's width and height in the mask's own space.
    fn half(&self, aspect: f64) -> (f64, f64) {
        (self.width / 200.0 * aspect, self.height / 200.0)
    }

    /// A polygon corner in the mask's own space.
    fn corner(&self, aspect: f64, p: [f64; 2]) -> (f64, f64) {
        (p[0] / 100.0 * self.width / 100.0 * aspect, p[1] / 100.0 * self.height / 100.0)
    }

    /// The outline in the mask's own space.
    fn outline(&self, aspect: f64) -> Vec<(f64, f64)> {
        let (hx, hy) = self.half(aspect);
        match self.shape.as_str() {
            "ellipse" => (0..64)
                .map(|i| {
                    let t = i as f64 / 64.0 * std::f64::consts::TAU;
                    (hx * t.cos(), hy * t.sin())
                })
                .collect(),
            "polygon" => self.points.iter().map(|p| self.corner(aspect, *p)).collect(),
            _ => vec![(-hx, -hy), (hx, -hy), (hx, hy), (-hx, hy)],
        }
    }

    /// How far the outline reaches right and down (for the feather and expansion handles).
    fn reach(&self, aspect: f64) -> (f64, f64) {
        if self.shape == "polygon" {
            let o = self.outline(aspect);
            (o.iter().map(|p| p.0).fold(0.0, f64::max), o.iter().map(|p| p.1).fold(0.0, f64::max))
        } else {
            self.half(aspect)
        }
    }

    /// Every handle and where it is, in the mask's own space.
    fn handles(&self, aspect: f64) -> Vec<(Handle, (f64, f64))> {
        let (hx, hy) = self.half(aspect);
        let mut v = vec![(Handle::Move, (0.0, 0.0)), (Handle::Rotate, (0.0, -hy - STEM))];
        if self.shape == "polygon" {
            for (i, p) in self.points.iter().enumerate() {
                v.push((Handle::Point(i), self.corner(aspect, *p)));
            }
        } else {
            for (sx, sy) in [(1.0, 1.0), (-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0)] {
                v.push((Handle::Size(sx, sy), (sx * hx, sy * hy)));
            }
        }
        let (rx, ry) = self.reach(aspect);
        let (e, f) = (self.expansion / 100.0, self.feather / 100.0);
        v.push((Handle::Feather, (rx + e + f + 0.02, 0.0)));
        v.push((Handle::Expansion, (0.0, ry + e)));
        v
    }
}

/// The new masks' values (`effects-ui.js` `addMask`): a box half the picture, feather 2.
pub fn new_mask(shape: &str) -> Mask {
    let polygon = shape == "polygon";
    Mask {
        shape: shape.into(),
        x: None,
        y: None,
        width: polygon.then_some(100.0),
        height: polygon.then_some(100.0),
        rotation: None,
        feather: Some(2.0),
        expansion: None,
        opacity: None,
        invert: None,
        enabled: None,
        points: polygon.then(|| vec![[-25.0, -25.0], [25.0, -25.0], [30.0, 20.0], [-20.0, 25.0]]),
        extra: Default::default(),
    }
}

/// Removes mask `n` and renumbers the later masks' keyframes (`effects-ui.js` `removeMask`).
pub fn remove_mask(fx: &mut ClipFx, n: usize) {
    if let Some(m) = fx.effects.as_mut().and_then(|e| e.masks.as_mut())
        && n < m.len()
    {
        m.remove(n);
        if m.is_empty()
            && let Some(e) = fx.effects.as_mut()
        {
            e.masks = None;
        }
    }
    if let Some(k) = fx.keyframes.as_mut() {
        let old = std::mem::take(k);
        for (name, list) in old {
            let mut parts = name.splitn(3, '.');
            let renamed = match (parts.next(), parts.next().and_then(|i| i.parse::<usize>().ok()), parts.next()) {
                (Some("mask"), Some(i), Some(_)) if i == n => None,
                (Some("mask"), Some(i), Some(field)) if i > n => Some(format!("mask.{}.{field}", i - 1)),
                _ => Some(name),
            };
            if let Some(name) = renamed {
                k.insert(name, list);
            }
        }
    }
}

/// Every effect gone, with its keyframes (the ramp's `speed` and the other keys stay:
/// `effects-ui.js` "Reset effects").
pub fn reset_effects(fx: &mut ClipFx) {
    let speed_audio = fx.effects.as_ref().and_then(|e| e.speed_audio.clone());
    fx.effects = speed_audio.map(|s| Effects { speed_audio: Some(s), ..Default::default() });
    if let Some(k) = fx.keyframes.as_mut() {
        k.retain(|name, _| !(name.starts_with("crop.") || name.starts_with("mask.")));
    }
}

/// The key colour as `#rrggbb` from signal R'G'B' codes.
pub fn hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

/// `#rrggbb` as codes (green when it is not one).
pub fn parse_hex(s: &str) -> [u8; 3] {
    let h = s.trim_start_matches('#');
    let c = |i: usize| h.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok());
    match (h.len(), c(0), c(2), c(4)) {
        (6, Some(r), Some(g), Some(b)) => [r, g, b],
        _ => [0, 255, 0],
    }
}

/// The signal code a monitor display code shows (the monitor shows what a BT.1886 display
/// shows of the signal, encoded as sRGB).
pub fn signal_code(display: f64) -> f64 {
    let e = (display / 255.0).clamp(0.0, 1.0);
    let l = if e <= 0.04045 { e / 12.92 } else { ((e + 0.055) / 1.055).powf(2.4) };
    l.powf(1.0 / 2.4) * 255.0
}

/// The source range a clip shows, `[in, out)` in source seconds (what an analysis covers).
pub fn clip_source_range(c: &Clip) -> (f64, f64) {
    let start = c.source_in.as_secs_f64();
    let d = c.duration.as_secs_f64();
    let ramp: Option<Vec<splice_model::edit::curves::Point>> = c
        .keyframes
        .as_ref()
        .and_then(|k| k.get("speed"))
        .filter(|k| k.len() >= 2)
        .map(|k| k.iter().map(splice_model::edit::curves::Point::of).collect());
    let span = match ramp {
        Some(points) => splice_model::edit::curves::ramp_source(&points, d),
        None => d * c.speed.unwrap_or(1.0),
    };
    (start, start + span)
}

/// The stabilisation status as the panel words it.
pub enum StabiliseState {
    None,
    Running(f64),
    Done(String),
    /// The analysis is for another range or another file (trimmed, relinked, replaced).
    Stale,
    Failed(String),
}

impl SpliceApp {
    /// Where stabilisation analyses are kept (the engine's store, by file identity and range).
    pub fn stabilize_store(&self) -> PathBuf {
        self.config_dir.join("stabilize")
    }

    fn stabilizer(&mut self) -> Arc<Stabilizer> {
        let root = self.stabilize_store();
        self.effects.stabilizer.get_or_insert_with(|| Stabilizer::new(stabilize::Store::new(root))).clone()
    }

    /// The selected clip's media file (the original's path).
    fn clip_path(&self, c: &Clip) -> Option<PathBuf> {
        let m = self.doc.project().media_of(c)?;
        self.resolve_media(m).map(|f| f.path)
    }

    /// Whether the clip is an adjustment layer.
    pub fn is_adjustment(&self, c: &Clip) -> bool {
        self.doc.project().media_of(c).is_some_and(|m| m.adjustment == Some(true))
    }

    /// The project the program monitor shows, with a dragged effect applied (on `shown`).
    pub fn effects_shown(&mut self, shown: ValidProject) -> ValidProject {
        let Some((id, fx)) = self.effects.preview.clone() else {
            self.effects.cache = None;
            return shown;
        };
        if let Some((base, cid, cfx, made)) = &self.effects.cache
            && ValidProject::ptr_eq(base, &shown)
            && *cid == id
            && *cfx == fx
        {
            return made.clone();
        }
        let ctx =
            splice_model::edit::ops::Ctx { time: self.doc.editor.time, selected: None, linking: false, block: None };
        let made = match grade::edit_clip(&shown, &id, ctx, |c| fx.apply(c)) {
            Ok(Some(v)) => v,
            _ => shown.clone(),
        };
        self.effects.cache = Some((shown, id, fx, made.clone()));
        made
    }

    /// The clip's picture on the monitor's `rect` at the playhead (`None`: not on screen).
    pub fn picture_map(&self, project: &ValidProject, id: &ClipId, rect: Rect) -> Option<PictureMap> {
        let p: &splice_model::schema::Project = project;
        let frame = p.frame_rate.frame_floor(self.doc.editor.time);
        let plan = splice_engine::plan_frame(p, frame, splice_engine::Strictness::Monitor).ok()?;
        let layer = plan.layers().find(|l| &l.clip == id)?;
        let (w, h) = (p.width, p.height);
        let (iw, ih) = match &layer.content {
            splice_engine::plan::Content::Adjustment => (w, h),
            _ => {
                let c = p.clip(id)?;
                let m = p.media_of(c)?;
                let probed = self.probed.get(&m.id);
                let dim = |k: &str, v: Option<u32>, fallback: u32| {
                    v.filter(|v| *v > 0)
                        .or_else(|| m.extra.get(k).and_then(|v| v.as_u64()).map(|v| v as u32))
                        .unwrap_or(fallback)
                };
                (dim("width", probed.map(|i| i.width), w), dim("height", probed.map(|i| i.height), h))
            }
        };
        let to_frame = splice_engine::geometry::layer_affine(iw, ih, 1.0, w, h, &layer.transform, w, h);
        let sx = f64::from(rect.width()) / f64::from(w);
        let sy = f64::from(rect.height()) / f64::from(h);
        let to_screen = Affine::scale(f64::from(iw), f64::from(ih))
            .then(to_frame)
            .then(Affine::scale(sx, sy))
            .then(Affine::translate(f64::from(rect.min.x), f64::from(rect.min.y)));
        Some(PictureMap { to_screen, to_picture: inverse(&to_screen)?, aspect: f64::from(iw) / f64::from(ih) })
    }

    /// The clip the effect controls show (a picture clip that is selected).
    pub fn effects_clip(&self) -> Option<Arc<Clip>> {
        let id = self.primary_clip()?;
        self.doc.project().clip(&id).cloned().filter(|c| c.kind != ClipKind::Audio)
    }

    /// The clip as the panel shows it: with a drag in progress applied.
    fn fx_clip(&self, c: &Clip) -> Clip {
        match &self.effects.preview {
            Some((id, fx)) if *id == c.id => fx.on(c),
            _ => c.clone(),
        }
    }

    /// Shows `fx` on the monitor while a control is dragged, or makes it one edit when `done`.
    fn fx_change(&mut self, id: &ClipId, fx: ClipFx, done: bool) {
        if done {
            self.effects.preview = None;
            self.pending.push(Command::SetFx(id.clone(), Box::new(fx)));
        } else {
            self.effects.preview = Some((id.clone(), fx));
        }
    }

    /// The effect controls panel.
    pub fn effects_ui(&mut self, ui: &mut Ui) {
        self.effects.repaint = Some(ui.ctx().clone());
        let Some(clip0) = self.effects_clip() else {
            self.effects.picking = false;
            ui.label(egui::RichText::new("Select a picture clip to see its effects.").color(theme::MUTED));
            return;
        };
        if clip0.kind == ClipKind::Title {
            ui.label(egui::RichText::new("Titles have no effects.").color(theme::MUTED));
            return;
        }
        let clip = self.fx_clip(&clip0);
        let adjustment = self.is_adjustment(&clip);
        let id = clip.id.clone();
        let fx = ClipFx::of(&clip);
        let e = clip.effects.clone().unwrap_or_default();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            self.effects.panel_right = ui.max_rect().right();
            // Slider rails (and check boxes) that show at any value.
            ui.visuals_mut().widgets.inactive.bg_fill = theme::LINE;
            ui.horizontal(|ui| {
                let mut bypass = e.bypass == Some(true);
                if ui.checkbox(&mut bypass, "Bypass effects").changed() {
                    let mut f = fx.clone();
                    f.effects.get_or_insert_with(Default::default).bypass = bypass.then_some(true);
                    self.fx_change(&id, f, true);
                }
                if ui.button("Reset effects").on_hover_text("Remove every effect from this clip").clicked() {
                    let mut f = fx.clone();
                    reset_effects(&mut f);
                    self.effects.mask = None;
                    self.fx_change(&id, f, true);
                }
            });
            ui.separator();
            self.crop_ui(ui, &clip, &fx);
            self.masks_ui(ui, &clip, &fx, adjustment);
            if !adjustment {
                self.key_ui(ui, &clip, &fx);
                self.blend_ui(ui, &clip, &fx);
                self.stabilise_ui(ui, &clip, &fx);
            }
        });
    }

    /// A keyframeable value's row: slider (dragging previews), keyframe buttons.
    fn fx_value_row(
        &mut self,
        ui: &mut Ui,
        clip: &Clip,
        fx: &ClipFx,
        prop: &'static Prop,
        range: (f64, f64),
        step: f64,
    ) {
        let local = self.clip_local(clip);
        let frame = self.doc.project().frame_rate.frame();
        let shown = fx.on(clip);
        let mut v = grade::value_at(&shown, prop, local);
        // The keyframe buttons wrap below the slider when the panel is narrow (an animated value
        // has four and the easing).
        // Widths from the panel's (a row wider than the panel would widen every row after it).
        let row = (self.effects.panel_right - ui.cursor().min.x).max(LABEL_W + 120.0);
        let animated = grade::animated(clip, prop);
        let mut keys = false;
        ui.horizontal(|ui| {
            ui.add_sized([LABEL_W, 18.0], egui::Label::new(prop.label).truncate());
            let gaps = 4.0 * ui.spacing().item_spacing.x;
            // Beside the slider: its value, and the stopwatch unless animated (the keyframe
            // buttons then go below).
            let after = 70.0 + if animated { 0.0 } else { KEYS_W };
            ui.spacing_mut().slider_width = (row - LABEL_W - after - gaps).clamp(40.0, 260.0);
            let r = ui.add(
                egui::Slider::new(&mut v, range.0..=range.1)
                    .trailing_fill(true)
                    .step_by(step)
                    .suffix(prop.suffix)
                    .clamping(egui::SliderClamping::Never),
            );
            if r.changed() || r.drag_stopped() {
                let mut c = shown.clone();
                grade::set_value(&mut c, prop, local, v, frame);
                let done = r.drag_stopped() || (r.changed() && !r.dragged());
                self.fx_change(&clip.id, ClipFx::of(&c), done);
            }
            keys = true;
            if !animated && let Some(base) = self.doc.project().clip(&clip.id).cloned() {
                self.key_buttons(ui, &clip.id, &base, prop, local);
            }
        });
        if keys && animated {
            ui.horizontal(|ui| {
                // Indented a little: four buttons and the easing fit a narrow panel.
                ui.add_space(24.0);
                if let Some(base) = self.doc.project().clip(&clip.id).cloned() {
                    self.key_buttons(ui, &clip.id, &base, prop, local);
                }
            });
        }
    }

    fn group(ui: &mut Ui, title: &str, badge: Option<String>, open: bool, body: impl FnOnce(&mut Ui)) {
        let head = match badge {
            Some(b) => format!("{title}  ·  {b}"),
            None => title.to_string(),
        };
        egui::CollapsingHeader::new(head).id_salt(("fx", title)).default_open(open).show(ui, body);
    }

    fn crop_ui(&mut self, ui: &mut Ui, clip: &Clip, fx: &ClipFx) {
        let e = clip.effects.clone().unwrap_or_default();
        let on = e.crop.as_ref().is_some_and(|c| c.enabled != Some(false));
        Self::group(ui, "Crop", e.crop.is_some().then(|| "on".to_string()), false, |ui| {
            let mut checked = on;
            if ui.checkbox(&mut checked, "Crop").changed() {
                let mut f = fx.clone();
                let ef = f.effects.get_or_insert_with(Default::default);
                let crop = ef.crop.get_or_insert_with(Crop::default);
                crop.enabled = (!checked).then_some(false);
                self.fx_change(&clip.id, f, true);
            }
            if e.crop.is_some() {
                for name in grade::CROP_FIELDS {
                    let Some(p) = grade::prop_named(name) else { continue };
                    let max = if name == "crop.feather" { 50.0 } else { 100.0 };
                    self.fx_value_row(ui, clip, fx, p, (0.0, max), 1.0);
                }
            }
        });
    }

    fn masks_ui(&mut self, ui: &mut Ui, clip: &Clip, fx: &ClipFx, adjustment: bool) {
        let masks = clip.effects.as_ref().and_then(|e| e.masks.clone()).unwrap_or_default();
        let badge = (!masks.is_empty()).then(|| masks.len().to_string());
        let open = self.effects.mask.is_some();
        Self::group(ui, "Masks", badge, open, |ui| {
            if masks.len() < grade::MAX_MASKS {
                ui.horizontal(|ui| {
                    for (shape, label) in
                        [("rectangle", "+ Rectangle"), ("ellipse", "+ Ellipse"), ("polygon", "+ Polygon")]
                    {
                        if ui.button(label).clicked() {
                            let mut f = fx.clone();
                            f.effects
                                .get_or_insert_with(Default::default)
                                .masks
                                .get_or_insert_with(Vec::new)
                                .push(new_mask(shape));
                            self.effects.mask = Some(masks.len());
                            self.fx_change(&clip.id, f, true);
                        }
                    }
                });
            } else {
                ui.label(egui::RichText::new("A clip has at most 8 masks.").color(theme::MUTED));
            }
            for (n, m) in masks.iter().enumerate() {
                ui.horizontal_wrapped(|ui| {
                    let editing = self.effects.mask == Some(n);
                    let label = format!("Mask {} · {}", n + 1, m.shape);
                    if ui
                        .selectable_label(editing, label)
                        .on_hover_text("Show this mask's handles on the monitor")
                        .clicked()
                    {
                        self.effects.mask = if editing { None } else { Some(n) };
                    }
                    let mut enabled = m.enabled != Some(false);
                    if ui.checkbox(&mut enabled, "On").changed() {
                        let mut f = fx.clone();
                        if let Some(mm) = f.effects.as_mut().and_then(|e| e.masks.as_mut()).and_then(|v| v.get_mut(n)) {
                            mm.enabled = (!enabled).then_some(false);
                        }
                        self.fx_change(&clip.id, f, true);
                    }
                    let mut invert = m.invert == Some(true);
                    if ui.checkbox(&mut invert, "Invert").changed() {
                        let mut f = fx.clone();
                        if let Some(mm) = f.effects.as_mut().and_then(|e| e.masks.as_mut()).and_then(|v| v.get_mut(n)) {
                            mm.invert = invert.then_some(true);
                        }
                        self.fx_change(&clip.id, f, true);
                    }
                    if ui.button("Remove").on_hover_text(format!("Remove mask {}", n + 1)).clicked() {
                        let mut f = fx.clone();
                        remove_mask(&mut f, n);
                        self.effects.mask = None;
                        self.fx_change(&clip.id, f, true);
                    }
                });
                if self.effects.mask == Some(n) {
                    let ranges = [
                        (-20.0, 120.0),
                        (-20.0, 120.0),
                        (0.0, 200.0),
                        (0.0, 200.0),
                        (-360.0, 360.0),
                        (0.0, 50.0),
                        (-50.0, 50.0),
                        (0.0, 100.0),
                    ];
                    for ((field, ..), range) in grade::MASK_FIELDS.iter().zip(ranges) {
                        if let Some(p) = grade::mask_prop(n, field) {
                            let step = if *field == "rotation" { 1.0 } else { 0.5 };
                            self.fx_value_row(ui, clip, fx, p, range, step);
                        }
                    }
                    if m.shape == "polygon" {
                        let count = m.points.as_ref().map_or(0, Vec::len);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(count < MAX_POLYGON_POINTS, egui::Button::new("Add corner"))
                                .on_hover_text("A corner halfway along the longest side")
                                .clicked()
                            {
                                let mut f = fx.clone();
                                if let Some(pts) = f
                                    .effects
                                    .as_mut()
                                    .and_then(|e| e.masks.as_mut())
                                    .and_then(|v| v.get_mut(n))
                                    .and_then(|m| m.points.as_mut())
                                {
                                    add_corner(pts);
                                }
                                self.fx_change(&clip.id, f, true);
                            }
                            if ui
                                .add_enabled(count > 3, egui::Button::new("Remove corner"))
                                .on_hover_text("Remove the last corner")
                                .clicked()
                            {
                                let mut f = fx.clone();
                                if let Some(pts) = f
                                    .effects
                                    .as_mut()
                                    .and_then(|e| e.masks.as_mut())
                                    .and_then(|v| v.get_mut(n))
                                    .and_then(|m| m.points.as_mut())
                                {
                                    pts.pop();
                                }
                                self.fx_change(&clip.id, f, true);
                            }
                        });
                    }
                }
            }
            let help = if adjustment {
                "Drag the handles on the monitor: the centre moves, corners size, the stem rotates, polygon corners move, the right handle feathers, the lower one expands. On an adjustment clip the masks limit its grade (a power window)."
            } else {
                "Drag the handles on the monitor: the centre moves, corners size, the stem rotates, polygon corners move, the right handle feathers, the lower one expands."
            };
            ui.add(egui::Label::new(egui::RichText::new(help).color(theme::MUTED)).wrap());
        });
    }

    fn key_ui(&mut self, ui: &mut Ui, clip: &Clip, fx: &ClipFx) {
        let key = clip.effects.as_ref().and_then(|e| e.key.clone());
        let on = key.as_ref().is_some_and(|k| k.enabled != Some(false));
        Self::group(ui, "Chroma key", key.is_some().then(|| "on".to_string()), self.effects.picking, |ui| {
            let mut checked = on;
            if ui.checkbox(&mut checked, "Chroma key").changed() {
                let mut f = fx.clone();
                let ef = f.effects.get_or_insert_with(Default::default);
                let k = ef.key.get_or_insert_with(|| ChromaKey { color: Some("#00ff00".into()), ..Default::default() });
                k.enabled = (!checked).then_some(false);
                self.fx_change(&clip.id, f, true);
            }
            let k = key.clone().unwrap_or_default();
            ui.horizontal(|ui| {
                ui.label("Key colour");
                let c = parse_hex(k.color.as_deref().unwrap_or("#00ff00"));
                let mut col = Color32::from_rgb(c[0], c[1], c[2]);
                if egui::color_picker::color_edit_button_srgba(ui, &mut col, egui::color_picker::Alpha::Opaque)
                    .changed()
                {
                    let mut f = fx.clone();
                    let kk = f.effects.get_or_insert_with(Default::default).key.get_or_insert_with(Default::default);
                    kk.color = Some(hex([col.r(), col.g(), col.b()]));
                    self.fx_change(&clip.id, f, true);
                }
                let label = if self.effects.picking { "Click the monitor…" } else { "Eyedropper" };
                if ui
                    .selectable_label(self.effects.picking, label)
                    .on_hover_text("Sample the key colour from the clip's own picture on the program monitor")
                    .clicked()
                {
                    self.effects.picking = !self.effects.picking;
                }
            });
            if key.is_some() {
                let sliders: [(&str, f64, KeyField); 5] = [
                    ("Similarity", 20.0, |k| &mut k.similarity),
                    ("Smoothness", 10.0, |k| &mut k.smoothness),
                    ("Spill suppression", 50.0, |k| &mut k.spill),
                    ("Choke", 0.0, |k| &mut k.choke),
                    ("Matte feather", 0.0, |k| &mut k.feather),
                ];
                for (label, default, field) in sliders {
                    let mut kk = k.clone();
                    let mut v = field(&mut kk).unwrap_or(default);
                    ui.horizontal(|ui| {
                        ui.add_sized([LABEL_W, 18.0], egui::Label::new(label).truncate());
                        ui.spacing_mut().slider_width = (ui.available_width() - 70.0).clamp(40.0, 260.0);
                        let r = ui
                            .add(egui::Slider::new(&mut v, 0.0..=100.0).trailing_fill(true).step_by(1.0).suffix(" %"));
                        if r.changed() || r.drag_stopped() {
                            *field(&mut kk) = ((v - default).abs() > 1e-9).then_some(v);
                            let mut f = fx.clone();
                            f.effects.get_or_insert_with(Default::default).key = Some(kk);
                            let done = r.drag_stopped() || (r.changed() && !r.dragged());
                            self.fx_change(&clip.id, f, done);
                        }
                    });
                }
                let mut invert = k.invert == Some(true);
                if ui.checkbox(&mut invert, "Invert matte").changed() {
                    let mut f = fx.clone();
                    if let Some(kk) = f.effects.as_mut().and_then(|e| e.key.as_mut()) {
                        kk.invert = invert.then_some(true);
                    }
                    self.fx_change(&clip.id, f, true);
                }
            }
            ui.checkbox(&mut self.effects.matte, "View alpha matte (monitor only)").on_hover_text(
                "The clip's alpha (crop, masks, key and opacity) as grey on the program monitor; never exported",
            );
        });
    }

    fn blend_ui(&mut self, ui: &mut Ui, clip: &Clip, fx: &ClipFx) {
        let mode = clip.effects.as_ref().and_then(|e| e.blend.clone()).unwrap_or_else(|| "normal".into());
        let label = BLEND_MODES.iter().find(|m| m.0 == mode).map_or("Normal", |m| m.1);
        let badge = (mode != "normal").then(|| label.to_string());
        Self::group(ui, "Blend mode", badge, false, |ui| {
            ui.horizontal(|ui| {
                egui::ComboBox::from_label("Mode").selected_text(label).show_ui(ui, |ui| {
                    for (name, l) in BLEND_MODES {
                        if ui.selectable_label(mode == name, l).clicked() && mode != name {
                            let mut f = fx.clone();
                            f.effects.get_or_insert_with(Default::default).blend =
                                (name != "normal").then(|| name.to_string());
                            self.fx_change(&clip.id, f, true);
                        }
                    }
                });
            });
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "Blends with the layers beneath, after this clip's grade, opacity, masks and key.",
                    )
                    .color(theme::MUTED),
                )
                .wrap(),
            );
        });
    }

    /// The stabilisation's state for clip `c`.
    pub fn stabilise_state(&mut self, c: &Clip) -> StabiliseState {
        let Some(s) = c.effects.as_ref().and_then(|e| e.stabilize.as_ref()) else { return StabiliseState::None };
        let Some(id) = s.analysis.clone() else { return StabiliseState::None };
        if self.effects.cancelling.lock().is_ok_and(|c| c.contains(&id)) {
            return StabiliseState::Failed("Cancelling…".into());
        }
        let st = self.stabilizer().status(&id);
        match st {
            Status::Running { progress } => StabiliseState::Running(progress),
            Status::Done { frames, shake, .. } => {
                // Done, but for this clip's range and file now?
                let (a, b) = clip_source_range(c);
                let current = self
                    .clip_path(c)
                    .and_then(|p| stabilize::FileIdentity::of(&p).ok())
                    .map(|f| stabilize::analysis_id(&f, a, b));
                if current.is_some_and(|cur| cur != id) {
                    return StabiliseState::Stale;
                }
                let mut t = format!("Analysed {frames} frames");
                if shake.is_finite() {
                    t.push_str(&format!(" · measured shake {shake:.1} px/frame"));
                }
                t.push('.');
                StabiliseState::Done(t)
            }
            Status::Failed(e) => StabiliseState::Failed(e),
            Status::Cancelled => StabiliseState::Failed("Analysis cancelled: analyse the clip again.".into()),
            Status::Unknown => {
                StabiliseState::Failed("This clip has not been analysed on this computer: analyse it again.".into())
            }
        }
    }

    /// Starts analysing clip `id`'s motion (one edit: the analysis it uses).
    pub fn analyse(&mut self, id: &ClipId) -> Result<(), String> {
        let c = self.doc.project().clip(id).cloned().ok_or("That clip is gone.")?;
        if c.kind != ClipKind::Video || self.is_adjustment(&c) {
            return Err("Stabilize a video clip.".into());
        }
        let path = self.clip_path(&c).ok_or("This clip's media is offline.")?;
        let (a, b) = clip_source_range(&c);
        let analysis = self.stabilizer().start(&path, a, b)?;
        let mut fx = ClipFx::of(&c);
        let ef = fx.effects.get_or_insert_with(Default::default);
        let s = ef.stabilize.get_or_insert_with(Stabilize::default);
        s.analysis = Some(analysis);
        s.source = Some([a, b]);
        self.edit(|p, ctx, _| grade::edit_clip(p, id, ctx, |clip| fx.apply(clip)))?;
        Ok(())
    }

    /// Stops clip `id`'s analysis (waits for it off the interface).
    pub fn cancel_analysis(&mut self, id: &ClipId) -> Result<(), String> {
        let c = self.doc.project().clip(id).cloned().ok_or("That clip is gone.")?;
        let analysis = c
            .effects
            .as_ref()
            .and_then(|e| e.stabilize.as_ref())
            .and_then(|s| s.analysis.clone())
            .ok_or("Nothing is being analysed.")?;
        let st = self.stabilizer();
        let cancelling = self.effects.cancelling.clone();
        if let Ok(mut set) = cancelling.lock() {
            set.insert(analysis.clone());
        }
        let ctx = self.effects.repaint.clone();
        std::thread::Builder::new()
            .name("splice-stabilize-cancel".into())
            .spawn(move || {
                st.cancel(&analysis);
                if let Ok(mut set) = cancelling.lock() {
                    set.remove(&analysis);
                }
                if let Some(ctx) = ctx {
                    ctx.request_repaint();
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn stabilise_ui(&mut self, ui: &mut Ui, clip: &Clip, fx: &ClipFx) {
        let s = clip.effects.as_ref().and_then(|e| e.stabilize.clone());
        let state = self.stabilise_state(clip);
        let badge = s.as_ref().and_then(|s| s.analysis.as_ref()).map(|_| "on".to_string());
        let running = matches!(state, StabiliseState::Running(_));
        if running {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        }
        Self::group(ui, "Stabilization", badge, running, |ui| {
            ui.horizontal(|ui| {
                let again = s.as_ref().and_then(|s| s.analysis.as_ref()).is_some();
                if ui
                    .add_enabled(!running, egui::Button::new(if again { "Analyze again" } else { "Analyze" }))
                    .clicked()
                {
                    self.pending.push(Command::Analyse(clip.id.clone()));
                }
                if running && ui.button("Cancel").clicked() {
                    self.pending.push(Command::CancelAnalysis(clip.id.clone()));
                }
                if let Some(st) = &s {
                    let mut on = st.enabled != Some(false);
                    if ui.checkbox(&mut on, "On").changed() {
                        let mut f = fx.clone();
                        if let Some(ss) = f.effects.as_mut().and_then(|e| e.stabilize.as_mut()) {
                            ss.enabled = (!on).then_some(false);
                        }
                        self.fx_change(&clip.id, f, true);
                    }
                    if ui.button("Reset").on_hover_text("Remove the stabilization").clicked() {
                        if running {
                            self.pending.push(Command::CancelAnalysis(clip.id.clone()));
                        }
                        let mut f = fx.clone();
                        if let Some(e) = f.effects.as_mut() {
                            e.stabilize = None;
                        }
                        self.fx_change(&clip.id, f, true);
                    }
                }
            });
            match &state {
                StabiliseState::None => {
                    ui.label(egui::RichText::new("Not analyzed.").color(theme::MUTED));
                }
                StabiliseState::Running(p) => {
                    ui.add(egui::ProgressBar::new(*p as f32).text(format!("Analyzing motion… {:.0} %", p * 100.0)));
                }
                StabiliseState::Done(t) => {
                    ui.label(t.as_str());
                }
                StabiliseState::Stale => {
                    ui.colored_label(
                        theme::WARN,
                        "The clip was trimmed or its file changed since it was analyzed: analyze it again.",
                    );
                }
                StabiliseState::Failed(e) => {
                    ui.colored_label(theme::WARN, e.as_str());
                }
            }
            if let Some(st) = &s {
                let settings = stabilize::Settings::of(st);
                ui.horizontal(|ui| {
                    ui.label("Mode");
                    for (tripod, label) in [(false, "Smoothed"), (true, "Tripod")] {
                        if ui
                            .selectable_label(settings.tripod == tripod, label)
                            .on_hover_text(if tripod { "Lock to the first frame" } else { "Smooth the camera's path" })
                            .clicked()
                            && settings.tripod != tripod
                        {
                            let mut f = fx.clone();
                            if let Some(ss) = f.effects.as_mut().and_then(|e| e.stabilize.as_mut()) {
                                ss.tripod = tripod.then_some(true);
                            }
                            self.fx_change(&clip.id, f, true);
                        }
                    }
                });
                let rows: [(&str, f64, f64, f64, &str, StabiliseField); 3] = [
                    ("Smoothing", 1.0, 120.0, 15.0, " frames", |s| &mut s.smoothing),
                    ("Max shift", -1.0, 500.0, -1.0, " px", |s| &mut s.max_shift),
                    ("Zoom", -50.0, 100.0, 0.0, " %", |s| &mut s.zoom),
                ];
                for (label, lo, hi, default, suffix, field) in rows {
                    let mut ss = st.clone();
                    let mut v = field(&mut ss).unwrap_or(default);
                    ui.horizontal(|ui| {
                        ui.add_sized([LABEL_W, 18.0], egui::Label::new(label).truncate());
                        ui.spacing_mut().slider_width = (ui.available_width() - 80.0).clamp(40.0, 260.0);
                        let r =
                            ui.add(egui::Slider::new(&mut v, lo..=hi).trailing_fill(true).step_by(1.0).suffix(suffix));
                        if label == "Max shift" {
                            r.clone().on_hover_text("-1: any");
                        }
                        if r.changed() || r.drag_stopped() {
                            *field(&mut ss) = ((v - default).abs() > 1e-9).then_some(v);
                            let mut f = fx.clone();
                            f.effects.get_or_insert_with(Default::default).stabilize = Some(ss);
                            let done = r.drag_stopped() || (r.changed() && !r.dragged());
                            self.fx_change(&clip.id, f, done);
                        }
                    });
                }
                ui.horizontal(|ui| {
                    let names = ["Off", "Fill (static)", "Adaptive"];
                    let cur = st.auto_zoom.unwrap_or(1).clamp(0, 2) as usize;
                    egui::ComboBox::from_label("Auto zoom").selected_text(names[cur]).show_ui(ui, |ui| {
                        for (i, n) in names.iter().enumerate() {
                            if ui.selectable_label(cur == i, *n).clicked() && cur != i {
                                let mut f = fx.clone();
                                if let Some(ss) = f.effects.as_mut().and_then(|e| e.stabilize.as_mut()) {
                                    ss.auto_zoom = (i != 1).then_some(i as i64);
                                }
                                self.fx_change(&clip.id, f, true);
                            }
                        }
                    });
                });
            }
        });
    }

    /// The monitor overlay: the edited mask's outline and handles, the eyedropper's click.
    /// `rect` is where the program picture is.
    pub fn effects_overlay(&mut self, ui: &mut Ui, rect: Rect) {
        let tab = crate::app::Tab::Effects;
        if !self.visible.contains(&tab) && !self.visible_before.contains(&tab) {
            self.effects.drag = None;
            return;
        }
        let Some(clip0) = self.effects_clip() else { return };
        let inside = self.doc.editor.time >= clip0.start && self.doc.editor.time < clip0.start + clip0.duration;
        // Only while picking or editing a mask over the clip: the monitor's own clicks otherwise.
        if !self.effects.picking && (self.effects.mask.is_none() || !inside) {
            self.effects.drag = None;
            return;
        }
        let resp = ui.interact(rect, egui::Id::unique("fx-overlay"), Sense::click_and_drag());
        if self.effects.picking {
            // Escape puts the eyedropper away.
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.effects.picking = false;
                return;
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
            if resp.clicked()
                && let Some(p) = resp.interact_pointer_pos()
            {
                let at = [(p.x - rect.min.x) / rect.width(), (p.y - rect.min.y) / rect.height()];
                self.pending.push(Command::PickKey { clip: clip0.id.clone(), at });
            }
            return;
        }
        let Some(n) = self.effects.mask else { return };
        if !inside {
            return;
        }
        let clip = self.fx_clip(&clip0);
        let shown = self.shown_project();
        let Some(map) = self.picture_map(&shown, &clip.id, rect) else { return };
        let local = self.clip_local(&clip);
        let Some(m) = MaskAt::of(&clip, n, local) else {
            self.effects.mask = None;
            return;
        };
        let aspect = map.aspect;
        let to_screen = |q: (f64, f64)| {
            let (u, v) = m.to_uv(aspect, q.0, q.1);
            map.screen(u, v)
        };
        // Outline and handles.
        let painter = ui.painter_at(rect);
        let mut outline: Vec<Pos2> = m.outline(aspect).into_iter().map(to_screen).collect();
        if let Some(f) = outline.first().copied() {
            outline.push(f);
        }
        painter.extend(Shape::dashed_line(&outline, Stroke::new(1.5, OVERLAY), 5.0, 3.0));
        let (_, hy) = m.half(aspect);
        painter.line_segment([to_screen((0.0, -hy)), to_screen((0.0, -hy - STEM))], Stroke::new(1.2, OVERLAY));
        let handles = m.handles(aspect);
        for (h, q) in &handles {
            let at = to_screen(*q);
            let fill = Color32::from_rgb(0x11, 0x16, 0x0f);
            match h {
                Handle::Move => {
                    painter.circle_filled(at, 7.0, OVERLAY);
                }
                Handle::Size(..) => {
                    let r = Rect::from_center_size(at, vec2(10.0, 10.0));
                    painter.rect_filled(r, 0.0, fill);
                    painter.rect_stroke(r, 0.0, Stroke::new(1.6, OVERLAY), egui::StrokeKind::Inside);
                }
                Handle::Feather | Handle::Expansion => {
                    let d = 6.0;
                    let pts = vec![at + vec2(0.0, -d), at + vec2(d, 0.0), at + vec2(0.0, d), at + vec2(-d, 0.0)];
                    painter.add(Shape::convex_polygon(pts, fill, Stroke::new(1.6, OVERLAY)));
                }
                _ => {
                    painter.circle(at, 6.0, fill, Stroke::new(1.6, OVERLAY));
                }
            }
        }
        // Dragging.
        // Where the press began (a drag starts only once the pointer has moved a little).
        if resp.drag_started()
            && let Some(p) = ui.input(|i| i.pointer.press_origin()).or_else(|| resp.interact_pointer_pos())
        {
            let best = handles
                .iter()
                .map(|(h, q)| (*h, to_screen(*q).distance(p)))
                .filter(|(_, d)| *d <= GRAB)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((h, _)) = best {
                self.effects.drag =
                    Some(Drag { clip: clip0.id.clone(), mask: n, handle: h, start: ClipFx::of(&clip0) });
            }
        }
        let hover = resp
            .hover_pos()
            .and_then(|p| handles.iter().find(|(_, q)| to_screen(*q).distance(p) <= GRAB).map(|(h, _)| *h));
        if hover.is_some() || self.effects.drag.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        if let Some(d) = &self.effects.drag
            && d.clip == clip0.id
            && d.mask == n
            && let Some(p) = resp.interact_pointer_pos().or_else(|| ui.ctx().pointer_latest_pos())
        {
            let (u, v) = map.picture(p);
            let fx = drag_mask(
                &d.start.on(&clip0),
                n,
                d.handle,
                &m,
                aspect,
                (u, v),
                local,
                self.doc.project().frame_rate.frame(),
            );
            let done = resp.drag_stopped();
            if done {
                self.effects.drag = None;
            }
            self.fx_change(&clip0.id, fx, done);
        } else if resp.drag_stopped() {
            self.effects.drag = None;
        }
    }

    /// Where the edited mask's handles are on the program monitor (`None`: no mask is edited, or
    /// the clip is not under the playhead).
    pub fn mask_handles(&mut self) -> Option<Vec<(Handle, Pos2)>> {
        let rect = self.program_rect?;
        let n = self.effects.mask?;
        let clip0 = self.effects_clip()?;
        let clip = self.fx_clip(&clip0);
        let shown = self.shown_project();
        let map = self.picture_map(&shown, &clip.id, rect)?;
        let m = MaskAt::of(&clip, n, self.clip_local(&clip))?;
        Some(
            m.handles(map.aspect)
                .into_iter()
                .map(|(h, q)| {
                    let (u, v) = m.to_uv(map.aspect, q.0, q.1);
                    (h, map.screen(u, v))
                })
                .collect(),
        )
    }

    /// Where picture UV `(u, v)` of the selected clip is on the program monitor.
    pub fn picture_point(&mut self, u: f64, v: f64) -> Option<Pos2> {
        let rect = self.program_rect?;
        let clip = self.effects_clip()?;
        let shown = self.shown_project();
        Some(self.picture_map(&shown, &clip.id, rect)?.screen(u, v))
    }

    /// Samples the clip's own picture (no grade, no effects) at `at` (fractions of the frame) for
    /// its key colour: a 3 × 3 average, one edit.
    pub fn pick_key(&mut self, id: &ClipId, at: [f32; 2]) -> Result<(), String> {
        let c = self.doc.project().clip(id).cloned().ok_or("That clip is gone.")?;
        if self.doc.editor.time < c.start || self.doc.editor.time >= c.start + c.duration {
            return Err("Move the playhead over the selected clip to sample its colour.".into());
        }
        let ready = self.program.aux.as_ref().is_some_and(|a| a.sample.as_ref().is_some_and(|(cid, _)| cid == id))
            && self.program.rendered.as_ref().is_some_and(|(t, ..)| *t == self.doc.editor.time);
        if !ready {
            return Err("The clip's picture is still being drawn: click again in a moment.".into());
        }
        // Inside the clip's picture?
        let shown = self.shown_project();
        let unit = Rect::from_min_size(Pos2::ZERO, vec2(1.0, 1.0));
        let map = self.picture_map(&shown, id, unit).ok_or("The clip is not on the monitor.")?;
        let (u, v) = map.picture(Pos2::new(at[0], at[1]));
        if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
            return Err("Click inside the selected clip to sample its colour.".into());
        }
        let gpu = self.gpu.clone().ok_or("No GPU.")?;
        let (w, h, px) = self.program.extra_view.read_display(&gpu).ok_or("The clip's picture is not drawn yet.")?;
        let cx = ((at[0] * w as f32) as i64).clamp(1, i64::from(w) - 2);
        let cy = ((at[1] * h as f32) as i64).clamp(1, i64::from(h) - 2);
        let mut sum = [0.0f64; 3];
        for dy in -1..=1 {
            for dx in -1..=1 {
                let i = (((cy + dy) * i64::from(w) + cx + dx) * 4) as usize;
                for (k, s) in sum.iter_mut().enumerate() {
                    *s += signal_code(f64::from(px[i + k]));
                }
            }
        }
        let rgb = sum.map(|s| (s / 9.0).round().clamp(0.0, 255.0) as u8);
        let colour = hex(rgb);
        let mut fx = ClipFx::of(&c);
        let k = fx.effects.get_or_insert_with(Default::default).key.get_or_insert_with(Default::default);
        k.color = Some(colour.clone());
        k.enabled = None;
        self.edit(|p, ctx, _| grade::edit_clip(p, id, ctx, |clip| fx.apply(clip)))?;
        self.effects.picking = false;
        self.effects.picked = Some(colour);
        Ok(())
    }

    /// The project the eyedropper samples: only clip `id` drawn, without its grade, opacity and
    /// effects (as the reference re-renders it), in its place on the frame.
    pub fn sample_project(&mut self, shown: &ValidProject, id: &ClipId) -> Option<ValidProject> {
        if let Some((base, cid, made)) = &self.effects.sample_cache
            && ValidProject::ptr_eq(base, shown)
            && cid == id
        {
            return Some(made.clone());
        }
        let made = self.make_sample(shown, id)?;
        self.effects.sample_cache = Some((shown.clone(), id.clone(), made.clone()));
        Some(made)
    }

    fn make_sample(&self, shown: &ValidProject, id: &ClipId) -> Option<ValidProject> {
        let mut next = shown.to_project();
        for i in 0..next.clips.len() {
            let mut c = next.clips.make_mut(i);
            if c.kind == ClipKind::Audio {
                continue;
            }
            if c.id != *id {
                c.enabled = Some(false);
                continue;
            }
            c.color = None;
            c.effects = None;
            c.opacity = None;
            if let Some(k) = c.keyframes.as_mut() {
                k.retain(|name, _| matches!(name.as_str(), "scale" | "x" | "y" | "rotation" | "speed"));
                if k.is_empty() {
                    c.keyframes = None;
                }
            }
        }
        let ctx =
            splice_model::edit::ops::Ctx { time: self.doc.editor.time, selected: None, linking: false, block: None };
        splice_model::edit::commit(shown, next, ctx).ok().flatten()
    }
}

/// A corner halfway along the polygon's longest side.
fn add_corner(pts: &mut Vec<[f64; 2]>) {
    if pts.len() < 2 || pts.len() >= MAX_POLYGON_POINTS {
        return;
    }
    let n = pts.len();
    let (i, _) = (0..n)
        .map(|i| {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            (i, (a[0] - b[0]).hypot(a[1] - b[1]))
        })
        .fold((0, -1.0), |best, x| if x.1 > best.1 { x } else { best });
    let (a, b) = (pts[i], pts[(i + 1) % n]);
    let r = |v: f64| (v * 10.0).round() / 10.0;
    pts.insert(i + 1, [r((a[0] + b[0]) / 2.0), r((a[1] + b[1]) / 2.0)]);
}

/// The clip's effects with handle `h` of mask `n` dragged to picture UV `(u, v)` (values at the
/// drag's start in `m`); animated values move the key at the playhead.
#[allow(clippy::too_many_arguments)]
pub fn drag_mask(
    c: &Clip,
    n: usize,
    h: Handle,
    m: &MaskAt,
    aspect: f64,
    (u, v): (f64, f64),
    local: Time,
    frame: Time,
) -> ClipFx {
    let mut c = c.clone();
    let tenth = |x: f64| (x * 10.0).round() / 10.0;
    let set = |c: &mut Clip, field: &str, value: f64| {
        if let Some(p) = grade::mask_prop(n, field) {
            grade::set_value(c, p, local, value, frame);
        }
    };
    let (qx, qy) = m.local(aspect, u, v);
    match h {
        Handle::Move => {
            set(&mut c, "x", tenth(u * 100.0).clamp(-100.0, 200.0));
            set(&mut c, "y", tenth(v * 100.0).clamp(-100.0, 200.0));
        }
        Handle::Rotate => {
            let (dx, dy) = ((u - m.x / 100.0) * aspect, v - m.y / 100.0);
            let deg = dy.atan2(dx).to_degrees() + 90.0;
            let deg = if deg > 180.0 { deg - 360.0 } else { deg };
            set(&mut c, "rotation", tenth(deg).clamp(-360.0, 360.0));
        }
        Handle::Size(..) => {
            set(&mut c, "width", tenth(qx.abs() * 2.0 / aspect * 100.0).clamp(0.0, 400.0));
            set(&mut c, "height", tenth(qy.abs() * 2.0 * 100.0).clamp(0.0, 400.0));
        }
        Handle::Point(i) => {
            let (sx, sy) = (m.width / 100.0 * aspect, m.height / 100.0);
            if sx > 1e-9
                && sy > 1e-9
                && let Some(pt) = c
                    .effects
                    .as_mut()
                    .and_then(|e| e.masks.as_mut())
                    .and_then(|v| v.get_mut(n))
                    .and_then(|mm| mm.points.as_mut())
                    .and_then(|p| p.get_mut(i))
            {
                *pt = [tenth(qx / sx * 100.0).clamp(-200.0, 200.0), tenth(qy / sy * 100.0).clamp(-200.0, 200.0)];
            }
        }
        Handle::Feather => {
            let (rx, _) = m.reach(aspect);
            let f = (qx - rx - m.expansion / 100.0 - 0.02) * 100.0;
            set(&mut c, "feather", tenth(f).clamp(0.0, 100.0));
        }
        Handle::Expansion => {
            let (_, ry) = m.reach(aspect);
            set(&mut c, "expansion", tenth((qy - ry) * 100.0).clamp(-100.0, 100.0));
        }
    }
    ClipFx::of(&c)
}
