//! The effect controls panel: a clip's crop, masks, chroma key, blend mode and stabilisation, as
//! the reference lays them out (`effects-ui.js`), and their handles on the program monitor.
//!
//! - **Panel** (top to bottom, the reference's order): bypass and reset; crop; masks; chroma key and
//!   luma key; blend mode; blur, sharpening and grain; stabilisation; flip, lens correction, mosaic,
//!   glow, vignette and drop shadow (those the reference has not: [`crate::finish_ui`]). Adjustment
//!   clips have crop and masks (in frame coordinates: a window on what they do), blur, sharpening,
//!   grain, mosaic, glow and vignette only. Every change is one edit (undo, save); a slider or a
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

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{Color32, Pos2, Rect, Sense, Shape, Stroke, Ui, vec2};
use splice_engine::stabilize::{self, Stabilizer};
use splice_model::ValidProject;
use splice_model::schema::{ChromaKey, Clip, ClipKind, Crop, Effects, Keyframes, Mask, Stabilize};
use splice_model::track::Target;
use splice_model::{ClipId, Time};
use splice_render::looks::Lens;
use splice_render::{Affine, Through};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::finish_ui;
use crate::grade::{self, Prop};
use crate::number::ByHand as _;
pub use crate::stabilise::StabiliseState;
use crate::stabilise::{Analyses, Ask};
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
pub(crate) const KEYS_W: f32 = 34.0;
/// The engine's notice for a clip whose stabilisation is still being analysed.
const BEING_ANALYSED: &str = "stabilization is being analyzed";
/// A slider's value beside it.
const VALUE_W: f32 = 60.0;
/// A narrow panel's rows: indented under their label.
const INDENT: f32 = 8.0;
/// The narrowest slider in a one-line row (narrower: the label goes above it).
const SLIDER_MIN: f32 = 56.0;

/// A label `width` points wide, left-aligned, cut short with an ellipsis if it is longer.
fn fixed_label(ui: &mut Ui, width: f32, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 18.0), Sense::hover());
    // (A child of its own: a scope would move the row's next place back to the text's end.)
    let layout = egui::Layout::left_to_right(egui::Align::Center);
    ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout)).add(egui::Label::new(text).truncate());
}

/// What [`labelled`] asks its row to add.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Part {
    /// The slider (its width set) and its value.
    Slider,
    /// What goes beside it (`keys` points wide: the keyframe buttons).
    Keys,
}

/// A labelled row laid out from the panel's usable width (`right`: its right edge), no wider
/// than the panel: label, slider and its `keys` on one line, or (narrow) the label and the keys
/// on one line and the slider, indented, under them. `add` adds each part.
pub(crate) fn labelled(ui: &mut Ui, right: f32, label: &str, keys: f32, add: impl FnMut(&mut Ui, Part)) {
    labelled_from(ui, right, label, keys, SLIDER_MIN, add);
}

/// [`labelled`], on one line only where the slider is then `shortest` points long.
pub(crate) fn labelled_from(
    ui: &mut Ui,
    right: f32,
    label: &str,
    keys: f32,
    shortest: f32,
    mut add: impl FnMut(&mut Ui, Part),
) {
    let avail = (right - ui.cursor().min.x - 4.0).max(0.0);
    let gaps = 3.0 * ui.spacing().item_spacing.x;
    if avail >= LABEL_W + shortest + VALUE_W + keys + gaps {
        ui.horizontal(|ui| {
            fixed_label(ui, LABEL_W, label);
            ui.spacing_mut().slider_width = (avail - LABEL_W - VALUE_W - keys - gaps).min(260.0);
            add(ui, Part::Slider);
            add(ui, Part::Keys);
        });
    } else {
        ui.horizontal(|ui| {
            fixed_label(ui, (avail - keys - gaps).max(1.0), label);
            add(ui, Part::Keys);
        });
        ui.horizontal(|ui| {
            ui.add_space(INDENT);
            ui.spacing_mut().slider_width = (avail - INDENT - VALUE_W - gaps).max(24.0);
            add(ui, Part::Slider);
        });
    }
}

/// The sliders' ranges for [`grade::MASK_FIELDS`], in its order.
const MASK_SLIDERS: [(f64, f64); 11] = [
    (-20.0, 120.0),
    (-20.0, 120.0),
    (0.0, 200.0),
    (0.0, 200.0),
    (-360.0, 360.0),
    (0.0, 50.0),
    (-50.0, 50.0),
    (0.0, 100.0),
    (0.0, 100.0),
    (0.0, 100.0),
    (0.0, 100.0),
];

/// The fields a mask of `shape` has, each with its slider's range.
pub(crate) fn mask_sliders(shape: &str) -> impl Iterator<Item = (&'static str, (f64, f64))> {
    let range = |f: &str| grade::MASK_FIELDS.iter().position(|m| m.0 == f).map_or((0.0, 100.0), |i| MASK_SLIDERS[i]);
    grade::mask_fields(shape).iter().map(move |f| (*f, range(f)))
}

/// The most corners a polygon mask has (`effects.js` `MAX_POLYGON_POINTS`).
pub const MAX_POLYGON_POINTS: usize = 16;

/// The monitor overlay's colour (`effects.css`).
const OVERLAY: Color32 = Color32::from_rgb(0xf5, 0xd7, 0x6e);
/// How near (points) the pointer must be to take a handle.
const GRAB: f32 = 9.0;
/// The rotate stem's length, picture heights (`effects-ui.js`).
const STEM: f64 = 0.08;
/// The feather handle's distance beyond the feather's outer edge, picture heights.
const FEATHER_GAP: f64 = 0.02;

/// What an effect edit replaces on a clip: its effects and its keyframes (removing a mask
/// renumbers the later masks' keyframes, so both change together).
#[derive(Clone, Debug, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct ClipFx {
    pub effects: Option<Effects>,
    /// Blur, sharpening and grain ([`crate::finish_ui`]).
    pub finish: Option<splice_model::finish::Finish>,
    /// Noise reduction ([`crate::denoise_ui`]).
    pub denoise: Option<splice_model::denoise::Denoise>,
    /// The corners of the picture ([`crate::pin_ui`]).
    pub pin: Option<splice_model::pin::Pin>,
    pub keyframes: Option<Keyframes>,
}

impl ClipFx {
    pub fn of(c: &Clip) -> ClipFx {
        ClipFx {
            effects: c.effects.clone(),
            finish: c.finish.clone(),
            denoise: c.denoise.clone(),
            pin: c.corner_pin.clone(),
            keyframes: c.keyframes.clone(),
        }
    }

    /// Puts these effects and keyframes on `c` (empty effects are no effects).
    pub fn apply(&self, c: &mut Clip) {
        c.effects = self.effects.clone().filter(|e| *e != Effects::default());
        c.finish = self.finish.clone().filter(|f| *f != Default::default());
        c.denoise = self.denoise.clone();
        c.corner_pin = self.pin.clone().filter(|p| *p != Default::default());
        c.keyframes = self.keyframes.clone().filter(|k| !k.is_empty());
    }

    /// A copy of `c` with these effects and keyframes.
    pub(crate) fn on(&self, c: &Clip) -> Clip {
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

/// A clip's mask on the program monitor: its picture's place there, the clip as the project has
/// it and as it is shown (a drag applied), which mask, and the playhead in the clip.
pub(crate) struct MaskView<'a> {
    pub(crate) rect: Rect,
    pub(crate) map: PictureMap,
    pub(crate) clip0: &'a Clip,
    pub(crate) clip: &'a Clip,
    pub(crate) mask: usize,
    pub(crate) local: Time,
}

/// A handle being dragged: the clip as it was when the drag started.
pub(crate) struct Drag {
    clip: ClipId,
    mask: usize,
    handle: Handle,
    start: ClipFx,
    /// The project's effects of the clip that `start` was last brought up to.
    now: ClipFx,
    /// Where it was taken, from the mask's centre (it is moved by any part of it).
    from: (f64, f64),
}

/// The effect controls panel's state.
#[derive(Default)]
pub struct EffectsPanel {
    /// The mask whose handles show on the monitor.
    pub mask: Option<usize>,
    /// The eyedropper is waiting for a click on the monitor.
    pub picking: bool,
    /// The selected clip's alpha matte on the monitor.
    pub matte: bool,
    /// The noise reduction's group.
    pub denoise: crate::denoise_ui::DenoisePanel,
    /// A control or handle being dragged: the clip's effects as they are so far (on the monitor,
    /// not an edit yet).
    pub preview: Option<(ClipId, ClipFx)>,
    /// The clip's own effects that `preview` was made from.
    preview_from: ClipFx,
    /// What the hand held was taken away: it lets go.
    taken: bool,
    cache: Option<(ValidProject, ClipId, ClipFx, ValidProject)>,
    pub(crate) drag: Option<Drag>,
    /// The stabilisation analyses and their worker (made on first use).
    analyses: Option<Analyses>,
    /// The Masks group is open (the handles show only then, as the reference's).
    masks_open: bool,
    /// Open it when it is drawn next.
    pub(crate) open_masks: bool,
    /// The colour the eyedropper took last (`#rrggbb`).
    pub picked: Option<String>,
    /// The panel's right edge (rows are laid out to it).
    pub(crate) panel_right: f32,
    /// The interface (to watch running analyses).
    pub(crate) repaint_ctx: Option<egui::Context>,
    /// The keyframe easing group's property and segment (key i to key i + 1).
    pub easing_key: Option<String>,
    pub easing_index: usize,
    /// Where the easing curve's square (its inner frame: 0–1 across and up) and its handles
    /// (outgoing first) were last drawn.
    pub easing_square: Option<egui::Rect>,
    pub easing_handles: Vec<(bool, egui::Pos2)>,
    /// A curve handle being dragged or typed.
    pub handle_edit: Option<crate::easing_ui::HandleEdit>,
    /// A speed key's value being dragged or typed.
    pub knot_edit: Option<crate::ramp_ui::KnotEdit>,
    /// The Stabilization group was open last frame.
    stabilise_open: bool,
    /// The analyses the clips of every sequence use, and the sequences they were found in.
    used: Option<AnalysesUsed>,
    /// The eyedropper's picture project, and what it was made from.
    sample_cache: Option<(ValidProject, ClipId, ValidProject)>,
}

/// The stabilization analyses the clips use, in the open sequence, those around it and every nest
/// in them (a clip that is not in the open sequence still wants its analysis).
struct AnalysesUsed {
    /// The sequences it was worked out from ([`crate::document::Document::levels`]).
    levels: Vec<ValidProject>,
    ids: std::collections::HashSet<String>,
    /// Each clip's analysis.
    of_clip: std::collections::HashMap<ClipId, String>,
}

impl AnalysesUsed {
    fn of(levels: Vec<ValidProject>) -> AnalysesUsed {
        fn add(p: &splice_model::Project, out: &mut AnalysesUsed) {
            for c in &p.clips {
                if let Some(a) = c.effects.as_ref().and_then(|e| e.stabilize.as_ref()).and_then(|s| s.analysis.clone())
                {
                    out.ids.insert(a.clone());
                    out.of_clip.insert(c.id.clone(), a);
                }
            }
            for n in p.media.iter().filter_map(|m| m.nested_project.as_deref()) {
                add(n, out);
            }
        }
        let mut out = AnalysesUsed { levels: Vec::new(), ids: Default::default(), of_clip: Default::default() };
        levels.iter().for_each(|p| add(p, &mut out));
        out.levels = levels;
        out
    }

    fn is_of(&self, levels: &[ValidProject]) -> bool {
        self.levels.len() == levels.len() && self.levels.iter().zip(levels).all(|(a, b)| ValidProject::ptr_eq(a, b))
    }
}

/// Where a clip's picture lands on the program monitor at the playhead: picture UV (0..1 across
/// its own width and height) to screen points, and back. Adjustment clips use the frame.
#[derive(Clone, Copy, Debug)]
pub struct PictureMap {
    to_screen: Affine,
    to_picture: Affine,
    /// It is seen in perspective, between the two: `to_screen` goes to where it would lie flat on the
    /// output, and these take that where it is seen, and the output to the screen (and back).
    through: Option<(Through, Affine, Affine)>,
    /// The lens correction between the two, and what moves the picture before it (and back).
    lens: Option<Lens>,
    first: Option<(Affine, Affine)>,
    /// Picture width over height (the mask's own space is in picture heights).
    pub aspect: f64,
}

fn apply(a: &Affine, x: f64, y: f64) -> (f64, f64) {
    (a.a * x + a.b * y + a.c, a.d * x + a.e * y + a.f)
}

/// Where a line goes to a place that is behind the camera: far off, the way it lies.
fn ahead(t: &Through, x: f64, y: f64) -> (f64, f64) {
    let of = |r: usize| t.rows[r][0] * x + t.rows[r][1] * y + t.rows[r][2];
    let k = 1e5 / of(0).hypot(of(1)).max(1e-9);
    (of(0) * k, of(1) * k)
}

/// The place of the flat layer that is seen at an output pixel; where its plane is not there, the
/// last place that is on the way from its middle.
fn flat(t: &Through, x: f64, y: f64) -> (f64, f64) {
    if let Some(p) = t.undone(x, y) {
        return p;
    }
    let middle = ((t.part.x0 + t.part.x1) / 2.0, (t.part.y0 + t.part.y1) / 2.0);
    let Some((mx, my)) = t.apply(middle.0, middle.1) else { return middle };
    let on = |k: f64| t.undone(mx + k * (x - mx), my + k * (y - my));
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..24 {
        let k = (low + high) / 2.0;
        if on(k).is_some() { low = k } else { high = k }
    }
    on(low * 0.99).unwrap_or(middle)
}

impl PictureMap {
    /// Fractions of a picture as it is seen, before its corners are pinned.
    pub(crate) fn before_pin(pl: &splice_engine::Placement, rect: Rect) -> Option<PictureMap> {
        let (ow, oh) = (f64::from(pl.output.0.max(1)), f64::from(pl.output.1.max(1)));
        let on = Affine::scale(f64::from(rect.width()) / ow, f64::from(rect.height()) / oh)
            .then(Affine::translate(f64::from(rect.min.x), f64::from(rect.min.y)));
        let through = pl.scene.and_then(|t| Some((t, on, on.inverse()?)));
        let to_screen = if through.is_some() { pl.lies } else { pl.lies.then(on) };
        let to_picture = to_screen.inverse()?;
        Some(PictureMap { to_screen, to_picture, through, lens: None, first: None, aspect: pl.aspect })
    }

    /// Of the picture as it is after the stabilisation: there masks, windows and handles are.
    pub fn of(pl: &splice_engine::Placement, rect: Rect) -> Option<PictureMap> {
        let (pw, ph) = (f64::from(pl.picture.0.max(1)), f64::from(pl.picture.1.max(1)));
        let (ow, oh) = (f64::from(pl.output.0.max(1)), f64::from(pl.output.1.max(1)));
        let on = Affine::scale(f64::from(rect.width()) / ow, f64::from(rect.height()) / oh)
            .then(Affine::translate(f64::from(rect.min.x), f64::from(rect.min.y)));
        let to_output = Affine::scale(pw, ph).then(pl.to_output);
        let through = pl.through.and_then(|t| Some((t, on, on.inverse()?)));
        let to_screen = if through.is_some() { to_output } else { to_output.then(on) };
        let to_picture = to_screen.inverse()?;
        Some(PictureMap { to_screen, to_picture, through, lens: pl.lens, first: None, aspect: pl.aspect })
    }

    /// Of the file's own picture: there the magic mask's clicks and what was worked out of the picture are,
    /// and nothing else.
    pub fn of_file(pl: &splice_engine::Placement, rect: Rect) -> Option<PictureMap> {
        let map = PictureMap::of(pl, rect)?;
        pl.steadied.map_or(Some(map), |s| map.moved(&s.inverse()?))
    }

    pub fn screen(&self, u: f64, v: f64) -> Pos2 {
        let (u, v) = self.first.map_or((u, v), |(on, _)| apply(&on, u, v));
        let (u, v) = self.lens.map_or((u, v), |l| l.result(u, v, self.aspect));
        let (x, y) = apply(&self.to_screen, u, v);
        let (x, y) = self.through.map_or((x, y), |(t, on, _)| {
            let (x, y) = t.apply(x, y).unwrap_or_else(|| ahead(&t, x, y));
            apply(&on, x, y)
        });
        Pos2::new(x as f32, y as f32)
    }

    pub fn picture(&self, p: Pos2) -> (f64, f64) {
        let (x, y) = (f64::from(p.x), f64::from(p.y));
        let (x, y) = self.through.map_or((x, y), |(t, _, back)| {
            let (x, y) = apply(&back, x, y);
            flat(&t, x, y)
        });
        let (u, v) = apply(&self.to_picture, x, y);
        let (u, v) = self.lens.map_or((u, v), |l| l.source(u, v, self.aspect));
        self.first.map_or((u, v), |(_, back)| apply(&back, u, v))
    }

    /// The same where the picture shows something at `p`: within its edges, and of what the file has.
    pub fn seen(&self, p: Pos2) -> Option<(f64, f64)> {
        let on = |(u, v): (f64, f64)| (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v);
        let at = self.picture(p);
        (on(apply(&self.to_picture, f64::from(p.x), f64::from(p.y))) && on(at)).then_some(at)
    }

    /// The same for what `first` has moved on the picture.
    pub(crate) fn moved(&self, first: &Affine) -> Option<PictureMap> {
        Some(PictureMap { first: Some((*first, first.inverse()?)), ..*self })
    }
}

/// A mask's values at one time (keyframes applied), in the project's units. (One made from the picture
/// has no place and no handles: `None`.)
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
        let m = c.effects.as_ref()?.masks.as_ref()?.get(n).filter(|m| !m.is_map())?;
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

    /// The mask as the renderer draws it (`splice_engine::effects::render_mask`), its edge
    /// wherever coverage is one half, whatever its feather (the overlay's outline and handles
    /// follow it: expansion included).
    fn rendered(&self) -> splice_render::Mask {
        splice_engine::effects::render_mask(&splice_engine::effects::MaskPlan {
            shape: self.shape.clone(),
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
            rotation: self.rotation,
            feather: self.feather,
            expansion: self.expansion,
            opacity: 100.0,
            invert: false,
            points: self.points.clone(),
        })
    }

    /// Coverage at a point of the mask's own space.
    fn coverage(&self, r: &splice_render::Mask, aspect: f64, q: (f64, f64)) -> f64 {
        let (u, v) = self.to_uv(aspect, q.0, q.1);
        r.coverage(u, v, aspect)
    }

    /// Where the coverage falls to `level` going from the centre along `dir` (the mask's own
    /// space): the distance, if the centre is inside.
    fn edge_along(&self, r: &splice_render::Mask, aspect: f64, dir: (f64, f64), level: f64) -> Option<f64> {
        if self.coverage(r, aspect, (0.0, 0.0)) <= level {
            return None;
        }
        let far = 4.0;
        let steps = 400;
        let mut prev = 0.0;
        for i in 1..=steps {
            let t = far * f64::from(i) / f64::from(steps);
            if self.coverage(r, aspect, (dir.0 * t, dir.1 * t)) <= level {
                let (mut lo, mut hi) = (prev, t);
                for _ in 0..30 {
                    let mid = 0.5 * (lo + hi);
                    if self.coverage(r, aspect, (dir.0 * mid, dir.1 * mid)) > level {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                return Some(0.5 * (lo + hi));
            }
            prev = t;
        }
        None
    }

    /// The mask's edge as the renderer draws it (coverage one half: expansion included), traced
    /// on the renderer's own coverage: closed lines in the mask's own space.
    fn outline(&self, aspect: f64) -> Vec<Vec<(f64, f64)>> {
        let r = self.rendered();
        let (rx, ry) = self.reach(aspect);
        let margin = self.expansion.abs() / 100.0 + 0.05;
        let (ex, ey) = (rx + margin, ry + margin);
        let n = 96usize;
        let at = |i: usize, j: usize| -> (f64, f64) {
            (-ex + 2.0 * ex * i as f64 / n as f64, -ey + 2.0 * ey * j as f64 / n as f64)
        };
        let mut v = vec![0.0f64; (n + 1) * (n + 1)];
        for j in 0..=n {
            for i in 0..=n {
                v[j * (n + 1) + i] = self.coverage(&r, aspect, at(i, j)) - 0.5;
            }
        }
        let val = |i: usize, j: usize| v[j * (n + 1) + i];
        // A crossing is named by its grid edge (horizontal 0 / vertical 1, i, j): each is
        // computed once, so neighbouring cells join exactly.
        type Edge = (u8, usize, usize);
        let point = |e: Edge| -> (f64, f64) {
            let (a, b) = if e.0 == 0 { ((e.1, e.2), (e.1 + 1, e.2)) } else { ((e.1, e.2), (e.1, e.2 + 1)) };
            let (va, vb) = (val(a.0, a.1), val(b.0, b.1));
            let t = if (va - vb).abs() < 1e-12 { 0.5 } else { va / (va - vb) };
            let (pa, pb) = (at(a.0, a.1), at(b.0, b.1));
            (pa.0 + (pb.0 - pa.0) * t, pa.1 + (pb.1 - pa.1) * t)
        };
        let mut next: std::collections::HashMap<Edge, Vec<Edge>> = std::collections::HashMap::new();
        for j in 0..n {
            for i in 0..n {
                let corners = [(i, j), (i + 1, j), (i + 1, j + 1), (i, j + 1)];
                let edges: [Edge; 4] = [(0, i, j), (1, i + 1, j), (0, i, j + 1), (1, i, j)];
                let mut hit = Vec::with_capacity(4);
                for k in 0..4 {
                    let (a, b) = (corners[k], corners[(k + 1) % 4]);
                    if (val(a.0, a.1) > 0.0) != (val(b.0, b.1) > 0.0) {
                        hit.push(edges[k]);
                    }
                }
                for pair in hit.as_chunks::<2>().0 {
                    next.entry(pair[0]).or_default().push(pair[1]);
                    next.entry(pair[1]).or_default().push(pair[0]);
                }
            }
        }
        let mut lines = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut starts: Vec<Edge> = next.keys().copied().collect();
        starts.sort_unstable();
        for start in starts {
            if !seen.insert(start) {
                continue;
            }
            let mut line = vec![point(start)];
            let mut here = start;
            while let Some(&to) = next.get(&here).and_then(|v| v.iter().find(|e| !seen.contains(*e))) {
                seen.insert(to);
                line.push(point(to));
                here = to;
            }
            if next.get(&here).is_some_and(|v| v.contains(&start)) {
                line.push(line[0]);
            }
            if line.len() > 2 {
                lines.push(line);
            }
        }
        lines
    }

    /// The outline of the mask's box or corners (no expansion), in the mask's own space.
    fn shape_points(&self, aspect: f64) -> Vec<(f64, f64)> {
        let (hx, hy) = self.half(aspect);
        match self.shape.as_str() {
            "polygon" => self.points.iter().map(|p| self.corner(aspect, *p)).collect(),
            _ => vec![(-hx, -hy), (hx, -hy), (hx, hy), (-hx, hy)],
        }
    }

    /// Where an expansion moves polygon corner `i` (the mask's own space): out along the corner's
    /// bisector by the expansion where the expanded edge rounds the corner (an outward corner
    /// grown, an inward one shrunk), to the two offset edges' meeting point otherwise.
    fn corner_shift(&self, aspect: f64, i: usize) -> (f64, f64) {
        let e = self.expansion / 100.0;
        let p = self.shape_points(aspect);
        let n = p.len();
        if n < 3 || e == 0.0 {
            return (0.0, 0.0);
        }
        // Orientation: outward normals point away from the inside.
        let area: f64 = (0..n).map(|k| p[k].0 * p[(k + 1) % n].1 - p[(k + 1) % n].0 * p[k].1).sum();
        let sign = if area >= 0.0 { 1.0 } else { -1.0 };
        let normal = |a: (f64, f64), b: (f64, f64)| {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let l = dx.hypot(dy).max(1e-12);
            (sign * dy / l, -sign * dx / l)
        };
        let (a, c, b) = (p[(i + n - 1) % n], p[i], p[(i + 1) % n]);
        let (n1, n2) = (normal(a, c), normal(c, b));
        let (mx, my) = (n1.0 + n2.0, n1.1 + n2.1);
        let len = mx.hypot(my);
        if len < 1e-9 {
            return (e * n1.0, e * n1.1);
        }
        // An outward (convex) corner turns the same way as the outline.
        let turn = (c.0 - a.0) * (b.1 - c.1) - (c.1 - a.1) * (b.0 - c.0);
        let convex = turn * area >= 0.0;
        if convex == (e > 0.0) {
            (e * mx / len, e * my / len)
        } else {
            let d = 1.0 + n1.0 * n2.0 + n1.1 * n2.1;
            (e * mx / d.max(1e-3), e * my / d.max(1e-3))
        }
    }

    /// How far a rectangle's size handles sit out from the box's corners along each axis: on
    /// the rounded corner a grown rectangle has, at the shrunk one's sharp corner.
    fn box_shift(&self) -> f64 {
        let e = self.expansion / 100.0;
        if e > 0.0 { e * std::f64::consts::FRAC_1_SQRT_2 } else { e }
    }

    /// Where the rendered edge is from the centre along `dir` (the mask's own space).
    fn edge(&self, aspect: f64, dir: (f64, f64)) -> f64 {
        let (rx, ry) = self.reach(aspect);
        let e = self.expansion / 100.0;
        self.edge_along(&self.rendered(), aspect, dir, 0.5).unwrap_or(if dir.0 != 0.0 { rx + e } else { ry + e })
    }

    /// The ellipse's scale for its expansion (the renderer's distance: `(|q/h| − 1)·min(h)`).
    fn ellipse_scale(&self, aspect: f64) -> f64 {
        let (hx, hy) = self.half(aspect);
        1.0 + self.expansion / 100.0 / hx.min(hy).max(1e-6)
    }

    /// How far the shape (no expansion) reaches right and down.
    fn reach(&self, aspect: f64) -> (f64, f64) {
        if self.shape == "polygon" {
            let o = self.shape_points(aspect);
            (o.iter().map(|p| p.0.abs()).fold(0.0, f64::max), o.iter().map(|p| p.1.abs()).fold(0.0, f64::max))
        } else {
            self.half(aspect)
        }
    }

    /// Every handle and where it is, in the mask's own space: on the edge the renderer draws
    /// (expanded), the feather handle at the feather's outer edge.
    fn handles(&self, aspect: f64) -> Vec<(Handle, (f64, f64))> {
        let r = self.rendered();
        let (hx, hy) = self.half(aspect);
        let e = self.expansion / 100.0;
        let (rx, ry) = self.reach(aspect);
        let up = self.edge_along(&r, aspect, (0.0, -1.0), 0.5).unwrap_or(ry + e);
        let down = self.edge_along(&r, aspect, (0.0, 1.0), 0.5).unwrap_or(ry + e);
        let right = self.edge_along(&r, aspect, (1.0, 0.0), 0.5).unwrap_or(rx + e);
        let mut v = vec![(Handle::Move, (0.0, 0.0)), (Handle::Rotate, (0.0, -up - STEM))];
        match self.shape.as_str() {
            "polygon" => {
                for (i, p) in self.points.iter().enumerate() {
                    let c = self.corner(aspect, *p);
                    let m = self.corner_shift(aspect, i);
                    v.push((Handle::Point(i), (c.0 + m.0, c.1 + m.1)));
                }
            }
            "ellipse" => {
                let k = self.ellipse_scale(aspect);
                for (sx, sy) in [(1.0, 1.0), (-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0)] {
                    v.push((Handle::Size(sx, sy), (sx * hx * k, sy * hy * k)));
                }
            }
            _ => {
                let d = self.box_shift();
                let (ax, ay) = ((hx + d).max(0.0), (hy + d).max(0.0));
                for (sx, sy) in [(1.0, 1.0), (-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0)] {
                    v.push((Handle::Size(sx, sy), (sx * ax, sy * ay)));
                }
            }
        }
        v.push((Handle::Feather, (right + self.feather / 200.0 + FEATHER_GAP, 0.0)));
        v.push((Handle::Expansion, (0.0, down)));
        v
    }
}

/// What a mask's shape is called in the panels.
fn shape_name(shape: &str) -> &str {
    if shape == splice_model::maps::SUBJECT { "magic mask" } else { shape }
}

/// The new masks' values (`effects-ui.js` `addMask`): a box half the picture, feather 2.
pub fn new_mask(shape: &str) -> Mask {
    if splice_model::maps::is_shape(shape) {
        // (A depth: the nearer half, and a floor that goes away fades out.)
        let depth = shape == splice_model::maps::DEPTH;
        let (far, softness) = (depth.then_some(50.0), depth.then_some(5.0));
        return Mask { shape: shape.into(), far, softness, ..Default::default() };
    }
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
        ..Default::default()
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
    splice_model::maps::drop_keys(&mut fx.keyframes, n);
}

/// Every effect gone (the whole effects object, `speedAudio` too) with the effects' keyframes;
/// the ramp's `speed` keys and the other properties' stay (`effects-ui.js` "Reset effects").
pub fn reset_effects(fx: &mut ClipFx) {
    fx.effects = None;
    fx.finish = None;
    fx.denoise = None;
    crate::pin_ui::clear(fx);
    if let Some(k) = fx.keyframes.as_mut() {
        let own = ["crop.", "mask.", splice_model::finish::PREFIX];
        k.retain(|name, _| !own.iter().any(|p| name.starts_with(p)));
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

impl SpliceApp {
    /// Where stabilisation analyses are kept (the engine's store, by file identity and range).
    pub fn stabilize_store(&self) -> PathBuf {
        self.config_dir.join("stabilize")
    }

    /// The analyses and their worker.
    pub fn analyses(&mut self) -> &mut Analyses {
        let root = self.stabilize_store();
        self.effects.analyses.get_or_insert_with(|| Analyses::new(root))
    }

    /// The stabiliser the program monitor, the export and the panel share.
    pub fn shared_stabilizer(&mut self) -> Arc<Stabilizer> {
        self.analyses().stabilizer()
    }

    /// Each frame: a finished, failed or cancelled analysis has the monitor draw its frame again
    /// (it was drawn without it); one no clip uses any more is stopped (`effects-ui.js`
    /// `release`).
    pub fn effects_housekeeping(&mut self) {
        if self.effects.analyses.is_none() {
            return;
        }
        // The analyses the clips use, worked out again only when a sequence changed.
        let levels = self.doc.levels();
        if !self.effects.used.as_ref().is_some_and(|u| u.is_of(&levels)) {
            self.effects.used = Some(AnalysesUsed::of(levels));
        }
        let Some(used) = &self.effects.used else { return };
        let used_ids = used.ids.clone();
        // The analyses the monitor shows being analysed (the engine may start one itself).
        let showing: std::collections::HashSet<String> = self
            .program
            .renderer
            .notices()
            .iter()
            .filter(|n| n.to_string().contains(BEING_ANALYSED))
            .filter_map(|n| n.clip.as_ref())
            .filter_map(|c| used.of_clip.get(c).cloned())
            .collect();
        let Some(a) = self.effects.analyses.as_mut() else { return };
        a.await_ends(showing);
        if !a.take_ended().is_empty() {
            // The paused monitor's frame was drawn without the analysis (or with one now gone).
            self.program.renderer.redraw();
            self.program_force = true;
        }
        let running = a.running();
        if running.is_empty() {
            return;
        }
        for id in running.into_iter().filter(|id| !used_ids.contains(id)) {
            self.analyses().cancel(&id);
        }
        if let Some(ctx) = self.effects.repaint_ctx.clone() {
            // Watch the running ones even with the panel folded.
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    /// The selected clip's media file (the original's path).
    pub(crate) fn clip_path(&self, c: &Clip) -> Option<PathBuf> {
        let m = self.doc.project().media_of(c)?;
        self.resolve_media(m)?.original().map(std::path::Path::to_path_buf)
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

    /// The clip's picture on the monitor's `rect`, where the compositor last placed it (its own
    /// fit, pixel aspect and transform; an adjustment's window is the frame): one mapping for the
    /// overlay, the handles and the eyedropper.
    pub fn picture_map(&self, id: &ClipId, rect: Rect) -> Option<PictureMap> {
        PictureMap::of(&self.program.renderer.placement(id)?, rect)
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

    /// Brings the drag in progress up to the clip as it is now, when something came in from
    /// elsewhere (once: it may be long). A drag of what was taken away is over.
    pub(crate) fn hold_effects(&mut self) {
        let Some((id, fx)) = &self.effects.preview else { return };
        let Some(now) = self.doc.project().clip(id).map(|c| ClipFx::of(c)) else {
            self.effects.taken = true;
            self.effects.preview = None;
            return;
        };
        if now == self.effects.preview_from {
            return;
        }
        let both = crate::held::changed_on(&self.effects.preview_from, fx, &now);
        self.effects.taken = both == now;
        self.effects.preview = (both != now).then(|| (id.clone(), both));
        self.effects.preview_from = now;
    }

    /// After the panels: ends a drag of what is no more, and one whose control went away under it.
    pub(crate) fn release_effects(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.effects.taken) {
            ctx.stop_dragging();
            (self.effects.preview, self.effects.drag) = (None, None);
        } else if self.effects.preview.is_some() && !ctx.input(|i| i.pointer.any_down()) {
            (self.effects.preview, self.effects.drag) = (None, None);
        }
    }

    /// Shows `fx` on the monitor while a control is dragged, or makes it one edit when `done`.
    pub(crate) fn fx_change(&mut self, id: &ClipId, fx: ClipFx, done: bool) {
        if self.effects.taken {
            return;
        }
        if done {
            self.effects.preview = None;
            self.pending.push(Command::SetFx(id.clone(), Box::new(fx)));
        } else {
            self.effects.preview_from = self.doc.project().clip(id).map(|c| ClipFx::of(c)).unwrap_or_default();
            self.effects.preview = Some((id.clone(), fx));
        }
    }

    /// The effect controls panel.
    pub fn effects_ui(&mut self, ui: &mut Ui) {
        self.effects.repaint_ctx = Some(ui.ctx().clone());
        self.analyses().set_repaint(ui.ctx());
        let Some(clip0) = self.effects_clip() else {
            self.effects.picking = false;
            // A sound clip: its speed ramp only (as the reference's panel).
            let sound = self.primary_clip().and_then(|id| self.doc.project().clip(&id).cloned());
            if let Some(c) = sound.filter(|c| c.kind == ClipKind::Audio) {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    self.effects.panel_right = ui.max_rect().right();
                    self.speed_ramp_ui(ui, &c);
                    let shown = self.fx_clip(&c);
                    self.easing_ui(ui, &shown);
                });
                return;
            }
            ui.label(egui::RichText::new("Select a picture clip to see its effects.").color(theme::MUTED));
            return;
        };
        // (A title has no source to change the speed of, key or steady.)
        let title = clip0.kind == ClipKind::Title;
        let clip = self.fx_clip(&clip0);
        let adjustment = self.is_adjustment(&clip);
        let id = clip.id.clone();
        let fx = ClipFx::of(&clip);
        let e = clip.effects.clone().unwrap_or_default();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            self.effects.panel_right = ui.max_rect().right();
            // Slider rails (and check boxes) that show at any value.
            ui.visuals_mut().widgets.inactive.bg_fill = theme::LINE;
            ui.horizontal_wrapped(|ui| {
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
            if !adjustment && !title {
                self.speed_ramp_ui(ui, &clip0);
            }
            self.easing_ui(ui, &clip);
            self.crop_ui(ui, &clip, &fx);
            if !adjustment {
                self.pin_ui(ui, &clip, &fx);
            }
            self.masks_ui(ui, &clip, &fx, adjustment);
            if !adjustment {
                if !title {
                    self.key_ui(ui, &clip, &fx);
                    self.finish_ui(ui, &clip, &fx, finish_ui::KEY);
                }
                self.blend_ui(ui, &clip, &fx);
            }
            if !adjustment && !title {
                self.denoise_ui(ui, &clip, &fx);
            }
            self.finish_ui(ui, &clip, &fx, finish_ui::MIDDLE);
            if !adjustment && !title {
                self.stabilise_ui(ui, &clip, &fx);
                self.camera_ui(ui, &clip0);
            }
            self.finish_ui(ui, &clip, &fx, finish_ui::LAST);
        });
    }

    /// A keyframeable value's row: slider (dragging previews), keyframe buttons.
    pub(crate) fn fx_value_row(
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
        let animated = grade::animated(clip, prop);
        let mut keys = false;
        // Beside the slider: its value, and the stopwatch unless animated (the keyframe buttons
        // then go below).
        let after = if animated { 0.0 } else { KEYS_W };
        labelled(ui, self.effects.panel_right, prop.label, after, |ui, part| {
            if part == Part::Keys {
                keys = true;
                if !animated && let Some(base) = self.doc.project().clip(&clip.id).cloned() {
                    self.key_buttons(ui, &clip.id, &base, prop, local);
                }
                return;
            }
            // An animated value is set by a keyframe at the playhead: off the clip there is none.
            let off = animated && !self.playhead_over(clip);
            let slider = egui::Slider::new(&mut v, range.0..=range.1)
                .trailing_fill(true)
                .step_by(step)
                .by_hand(ui, prop.suffix)
                .clamping(egui::SliderClamping::Never);
            let r = ui.add_enabled(!off, slider).on_disabled_hover_text(grade::KEY_OFF_CLIP);
            if r.changed() || r.drag_stopped() {
                let mut c = shown.clone();
                grade::set_value(&mut c, prop, local, v, frame);
                let done = r.drag_stopped() || (r.changed() && !r.dragged());
                self.fx_change(&clip.id, ClipFx::of(&c), done);
            }
        });
        if keys && animated {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(INDENT);
                if let Some(base) = self.doc.project().clip(&clip.id).cloned() {
                    self.key_buttons(ui, &clip.id, &base, prop, local);
                }
            });
        }
    }

    /// [`SpliceApp::group`] for the other effect-control groups (the speed ramp's).
    pub(crate) fn fx_group(
        ui: &mut Ui,
        title: &str,
        badge: Option<String>,
        open: bool,
        body: impl FnOnce(&mut Ui),
    ) -> bool {
        Self::group(ui, title, badge, open, body)
    }

    /// Whether the group's body showed.
    pub(crate) fn group(
        ui: &mut Ui,
        title: &str,
        badge: Option<String>,
        open: bool,
        body: impl FnOnce(&mut Ui),
    ) -> bool {
        Self::group_now(ui, title, badge, (open, false), body)
    }

    /// The same; `now`: it opens if it is closed.
    fn group_now(
        ui: &mut Ui,
        title: &str,
        badge: Option<String>,
        (open, now): (bool, bool),
        body: impl FnOnce(&mut Ui),
    ) -> bool {
        let head = match badge {
            Some(b) => format!("{title}  ·  {b}"),
            None => title.to_string(),
        };
        egui::CollapsingHeader::new(head)
            .id_salt(("fx", title))
            .default_open(open)
            .open(now.then_some(true))
            .show(ui, body)
            .body_returned
            .is_some()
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
        let open = (self.effects.mask.is_some(), std::mem::take(&mut self.effects.open_masks));
        let of_picture = splice_model::maps::has_picture(self.doc.project(), clip);
        let shown = Self::group_now(ui, "Masks", badge, open, |ui| {
            if masks.len() < grade::MAX_MASKS {
                ui.horizontal_wrapped(|ui| {
                    for (shape, label) in [
                        ("rectangle", "+ Rectangle"),
                        ("ellipse", "+ Ellipse"),
                        ("polygon", "+ Polygon"),
                        ("depth", "+ Depth"),
                    ] {
                        if !of_picture && splice_model::maps::is_shape(shape) {
                            continue;
                        }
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
                    let tip = "Click a person or a thing in the monitor: it is outlined and followed through the clip";
                    if of_picture && ui.button("+ Magic mask").on_hover_text(tip).clicked() {
                        let mask = crate::subject::SubjectEdit::Mask(clip.id.clone());
                        self.pending.push(Command::Subject(mask));
                    }
                });
            } else {
                ui.label(egui::RichText::new("A clip has at most 8 masks.").color(theme::MUTED));
            }
            for (n, m) in masks.iter().enumerate() {
                ui.horizontal_wrapped(|ui| {
                    let editing = self.effects.mask == Some(n);
                    let label = format!("Mask {} · {}", n + 1, shape_name(&m.shape));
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
                    match m.is_map() {
                        true => self.map_ui(ui, &clip.id, Target::Mask(n)),
                        false => self.track_ui(ui, &clip.id, Target::Mask(n)),
                    }
                    for (field, range) in mask_sliders(&m.shape) {
                        if let Some(p) = grade::mask_prop(n, field) {
                            let step = if field == "rotation" { 1.0 } else { 0.5 };
                            self.fx_value_row(ui, clip, fx, p, range, step);
                        }
                    }
                    if m.shape == "polygon" {
                        let count = m.points.as_ref().map_or(0, Vec::len);
                        ui.horizontal_wrapped(|ui| {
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
            let of_picture = self.effects.mask.and_then(|n| masks.get(n)).is_some_and(|m| m.is_map());
            let help = if of_picture {
                "It lies on the clip's picture and goes where that goes: nothing to drag."
            } else if adjustment {
                "Drag on the monitor: inside the mask moves it, corners size, the stem rotates, polygon corners move, the right handle feathers, the lower one expands. On an adjustment clip the masks limit its grade (a power window)."
            } else {
                "Drag on the monitor: inside the mask moves it, corners size, the stem rotates, polygon corners move, the right handle feathers, the lower one expands."
            };
            ui.add(egui::Label::new(egui::RichText::new(help).color(theme::MUTED)).wrap());
        });
        self.effects.masks_open = shown;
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
            ui.horizontal_wrapped(|ui| {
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
                    labelled(ui, self.effects.panel_right, label, 0.0, |ui, part| {
                        if part == Part::Keys {
                            return;
                        }
                        let r = ui.add(
                            egui::Slider::new(&mut v, 0.0..=100.0).trailing_fill(true).step_by(1.0).by_hand(ui, " %"),
                        );
                        if r.changed() || r.drag_stopped() {
                            *field(&mut kk) = ((v - default).abs() > 1e-9).then_some(v);
                            let mut f = fx.clone();
                            f.effects.get_or_insert_with(Default::default).key = Some(kk.clone());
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

    /// Why clip `c` cannot be stabilised, if it cannot (the validator's own words: stills,
    /// generators, nested and multicam clips, camera RAW).
    pub fn stabilise_refusal(&self, c: &Clip) -> Option<&'static str> {
        use splice_model::validate::features::{STABILIZE_RAW, STABILIZE_SOURCE};
        if c.kind != ClipKind::Video || self.is_adjustment(c) {
            return Some(STABILIZE_SOURCE);
        }
        let Some(m) = self.doc.project().media_of(c) else { return Some(STABILIZE_SOURCE) };
        let generator = m.extra.get("nativeGenerator").is_some_and(|v| !v.is_null());
        if m.still == Some(true) || m.nested_project.is_some() || m.multicam.is_some() || generator {
            return Some(STABILIZE_SOURCE);
        }
        if m.raw == Some(true) {
            return Some(STABILIZE_RAW);
        }
        None
    }

    /// The stabilisation's state for clip `c`, as the worker last found it (asked again now and
    /// then; nothing is read from disk here).
    pub fn stabilise_state(&mut self, c: &Clip) -> StabiliseState {
        if let Some(why) = self.stabilise_refusal(c) {
            return StabiliseState::Ineligible(why.to_string());
        }
        let Some(id) = c.effects.as_ref().and_then(|e| e.stabilize.as_ref()).and_then(|s| s.analysis.clone()) else {
            return StabiliseState::None;
        };
        // The worker finds the file (no disk on this thread: this runs on every redraw).
        let Some(m) = self.doc.project().media_of(c).cloned() else {
            return StabiliseState::Failed("This clip's media is offline.".into());
        };
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let ask = Ask::new(&id, &m, base.as_deref(), clip_source_range(c));
        self.analyses().state(&ask)
    }

    /// Starts analysing clip `id`'s motion: the edit (the analysis it uses) first, so a refused
    /// edit (a locked track) starts nothing; the worker then runs it.
    pub fn analyse(&mut self, id: &ClipId) -> Result<(), String> {
        let c = self.doc.project().clip(id).cloned().ok_or("That clip is gone.")?;
        if let Some(why) = self.stabilise_refusal(&c) {
            return Err(format!("{why}."));
        }
        let path = self.clip_path(&c).ok_or("This clip's media is offline.")?;
        let (a, b) = clip_source_range(&c);
        if !(a.is_finite() && b.is_finite()) || b <= a || a < 0.0 {
            return Err("The clip's source range cannot be analyzed.".into());
        }
        if b - a > stabilize::MAX_RANGE_SECONDS {
            return Err(format!("{}.", stabilize::TOO_LONG));
        }
        // The analysis's id names the file (its identity) and the range.
        let file = stabilize::FileIdentity::of(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let analysis = stabilize::analysis_id(&file, a, b);
        let mut fx = ClipFx::of(&c);
        let ef = fx.effects.get_or_insert_with(Default::default);
        let s = ef.stabilize.get_or_insert_with(Stabilize::default);
        s.analysis = Some(analysis.clone());
        s.source = Some([a, b]);
        self.edit(|p, ctx, _| grade::edit_clip(p, id, ctx, |clip| fx.apply(clip)))?;
        self.analyses().start(&path, (a, b), &analysis);
        Ok(())
    }

    /// Stops clip `id`'s analysis (the worker waits for it).
    pub fn cancel_analysis(&mut self, id: &ClipId) -> Result<(), String> {
        let c = self.doc.project().clip(id).cloned().ok_or("That clip is gone.")?;
        let analysis = c
            .effects
            .as_ref()
            .and_then(|e| e.stabilize.as_ref())
            .and_then(|s| s.analysis.clone())
            .ok_or("Nothing is being analyzed.")?;
        self.analyses().cancel(&analysis);
        Ok(())
    }

    fn stabilise_ui(&mut self, ui: &mut Ui, clip: &Clip, fx: &ClipFx) {
        let s = clip.effects.as_ref().and_then(|e| e.stabilize.clone());
        let badge = s.as_ref().and_then(|s| s.analysis.as_ref()).map(|_| "on".to_string());
        // The state is asked for only while the group is open.
        let shown = Self::group(ui, "Stabilization", badge, false, |ui| {
            // Opening the group asks every settled answer once more (the user looks again: a
            // file replaced in place is seen then).
            if !self.effects.stabilise_open {
                self.effects.stabilise_open = true;
                self.analyses().refresh();
            }
            let state = self.stabilise_state(clip);
            if let StabiliseState::Ineligible(why) = &state {
                ui.add(egui::Label::new(egui::RichText::new(format!("{why}.")).color(theme::MUTED)).wrap());
                return;
            }
            let running = matches!(state, StabiliseState::Running(_));
            ui.horizontal_wrapped(|ui| {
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
                        // Its analysis stops once no clip uses it (`effects_housekeeping`).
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
                StabiliseState::Checking | StabiliseState::Ineligible(_) => {
                    ui.label(egui::RichText::new("Checking the analysis…").color(theme::MUTED));
                }
                StabiliseState::Running(p) => {
                    ui.add(egui::ProgressBar::new(*p as f32).text(format!("Analyzing motion… {:.0} %", p * 100.0)));
                }
                StabiliseState::Done(t) => {
                    ui.label(t.as_str());
                }
                StabiliseState::Stale(why) => {
                    ui.colored_label(theme::WARN, why.as_str());
                }
                StabiliseState::Failed(e) => {
                    ui.colored_label(theme::WARN, e.as_str());
                }
            }
            if let Some(st) = &s {
                let settings = stabilize::Settings::of(st);
                ui.horizontal_wrapped(|ui| {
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
                    labelled(ui, self.effects.panel_right, label, 10.0, |ui, part| {
                        if part == Part::Keys {
                            return;
                        }
                        let r = ui.add(
                            egui::Slider::new(&mut v, lo..=hi).trailing_fill(true).step_by(1.0).by_hand(ui, suffix),
                        );
                        if label == "Max shift" {
                            r.clone().on_hover_text("-1: any");
                        }
                        if r.changed() || r.drag_stopped() {
                            *field(&mut ss) = ((v - default).abs() > 1e-9).then_some(v);
                            let mut f = fx.clone();
                            f.effects.get_or_insert_with(Default::default).stabilize = Some(ss.clone());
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
        self.effects.stabilise_open = shown;
    }

    /// The clip and the mask of it that is open in the effect controls.
    pub(crate) fn mask_in_hand(&self) -> Option<(Arc<Clip>, usize)> {
        let tab = crate::app::Tab::Effects;
        let seen = self.visible.contains(&tab) || self.visible_before.contains(&tab);
        let n = self.effects.mask.filter(|_| seen && self.effects.masks_open)?;
        Some((self.effects_clip()?, n))
    }

    /// A clip as the panel of its mask or window shows it: with a drag in progress applied.
    pub(crate) fn masked_clip(&self, c: &Clip, target: Target) -> Clip {
        match target {
            Target::Mask(_) => self.fx_clip(c),
            Target::Window(_) => self.secondaries_clip(c),
        }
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
        if !self.effects.picking && (self.effects.mask.is_none() || !inside || !self.effects.masks_open) {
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
        let Some(map) = self.mask_map(&clip.id, Target::Mask(n), rect) else { return };
        let local = self.clip_local(&clip);
        if Target::Mask(n).of(&clip).is_some_and(splice_model::schema::Mask::is_map) {
            return;
        }
        if MaskAt::of(&clip, n, local).is_none() {
            // (One that was added in this frame, by a panel that is drawn before the monitor, comes at its end.)
            if self.pending.is_empty() {
                self.effects.mask = None;
            }
            return;
        }
        let view = MaskView { rect, map, clip0: &clip0, clip: &clip, mask: n, local };
        let mut drag = self.effects.drag.take();
        let change = self.mask_on_monitor(ui, &resp, &view, &mut drag);
        self.effects.drag = drag;
        if let Some((fx, done)) = change {
            self.fx_change(&clip0.id, fx, done);
        }
    }

    /// Draws a mask's outline and handles over the picture and lets `resp` (the picture's
    /// interaction) drag them: the clip's effects with the drag so far, and whether it is over.
    pub(crate) fn mask_on_monitor(
        &self,
        ui: &mut Ui,
        resp: &egui::Response,
        view: &MaskView,
        drag: &mut Option<Drag>,
    ) -> Option<(ClipFx, bool)> {
        let MaskView { rect, map, clip0, clip, mask: n, local } = *view;
        let m = MaskAt::of(clip, n, local)?;
        let aspect = map.aspect;
        let to_screen = |q: (f64, f64)| {
            let (u, v) = m.to_uv(aspect, q.0, q.1);
            map.screen(u, v)
        };
        // Outline and handles.
        let painter = ui.painter_at(rect);
        for line in m.outline(aspect) {
            let pts: Vec<Pos2> = line.into_iter().map(to_screen).collect();
            painter.extend(Shape::dashed_line(&pts, Stroke::new(1.5, OVERLAY), 5.0, 3.0));
        }
        let handles = m.handles(aspect);
        if let Some((_, top)) = handles.iter().find(|(h, _)| *h == Handle::Rotate) {
            let edge = (top.0, top.1 + STEM);
            painter.line_segment([to_screen(edge), to_screen(*top)], Stroke::new(1.2, OVERLAY));
        }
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
        // Dragging: a handle, or the mask by any place inside it.
        let drawn = m.rendered();
        let within = |p: Pos2| {
            let (u, v) = map.picture(p);
            drawn.coverage(u, v, aspect) > 0.5
        };
        // Where the press began (a drag starts only once the pointer has moved a little).
        if resp.drag_started()
            && let Some(p) = ui.input(|i| i.pointer.press_origin()).or_else(|| resp.interact_pointer_pos())
        {
            let best = handles
                .iter()
                .map(|(h, q)| (*h, to_screen(*q).distance(p)))
                .filter(|(_, d)| *d <= GRAB)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let (u, v) = map.picture(p);
            let handle = best.map(|(h, _)| h).or_else(|| within(p).then_some(Handle::Move));
            if let Some(handle) = handle {
                let from = (u - m.x / 100.0, v - m.y / 100.0);
                let start = ClipFx::of(clip0);
                *drag = Some(Drag { clip: clip0.id.clone(), mask: n, handle, now: start.clone(), start, from });
            }
        }
        let hover = resp
            .hover_pos()
            .is_some_and(|p| handles.iter().any(|(_, q)| to_screen(*q).distance(p) <= GRAB) || within(p));
        if hover || drag.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        if let Some(d) = &mut *drag
            && d.clip == clip0.id
            && d.mask == n
            && let Some(p) = resp.interact_pointer_pos().or_else(|| ui.ctx().pointer_latest_pos())
        {
            let (mut u, mut v) = map.picture(p);
            if d.handle == Handle::Move {
                (u, v) = (u - d.from.0, v - d.from.1);
            }
            let mut fx = drag_mask(
                &d.start.on(clip0),
                n,
                d.handle,
                &m,
                aspect,
                (u, v),
                local,
                self.doc.project().frame_rate.frame(),
            );
            // (Something came in: what it was dragged from gets it too, so it is looked at once.)
            let now = ClipFx::of(clip0);
            if now != d.now {
                let both = crate::held::changed_on(&d.now, &fx, &now);
                d.start = crate::held::changed_on(&fx, &d.start, &both);
                (d.now, fx) = (now, both);
            }
            let done = resp.drag_stopped();
            if done {
                *drag = None;
            }
            return Some((fx, done));
        } else if resp.drag_stopped() {
            *drag = None;
        }
        None
    }

    /// Where the edited mask's handles are on the program monitor (`None`: no mask is edited, or
    /// the clip is not under the playhead).
    pub fn mask_handles(&mut self) -> Option<Vec<(Handle, Pos2)>> {
        let n = self.effects.mask?;
        // Only while the Masks group is open (the overlay draws them only then).
        if !self.effects.masks_open {
            return None;
        }
        let clip0 = self.effects_clip()?;
        self.handles_of(&self.fx_clip(&clip0), n, Target::Mask(n))
    }

    /// Where mask `n` of `clip` (the project's `target`) has its handles on the program monitor.
    pub(crate) fn handles_of(&self, clip: &Clip, n: usize, target: Target) -> Option<Vec<(Handle, Pos2)>> {
        let map = self.mask_map(&clip.id, target, self.program_rect?)?;
        let m = MaskAt::of(clip, n, self.clip_local(clip))?;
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

    /// The edited mask's outline on the program monitor, as the overlay draws it (closed lines).
    pub fn mask_outline(&mut self) -> Option<Vec<Vec<Pos2>>> {
        let rect = self.program_rect?;
        let n = self.effects.mask?;
        let clip0 = self.effects_clip()?;
        let clip = self.fx_clip(&clip0);
        let map = self.mask_map(&clip.id, Target::Mask(n), rect)?;
        let m = MaskAt::of(&clip, n, self.clip_local(&clip))?;
        let screen = |q: (f64, f64)| {
            let (u, v) = m.to_uv(map.aspect, q.0, q.1);
            map.screen(u, v)
        };
        Some(m.outline(map.aspect).into_iter().map(|l| l.into_iter().map(screen).collect()).collect())
    }

    /// How many calls that may touch the disk the analysis worker has made (none while idle).
    pub fn stabilise_disk_calls(&self) -> u64 {
        self.effects.analyses.as_ref().map_or(0, Analyses::disk_calls)
    }

    /// How many analysis status questions the worker has answered (none while the group is
    /// folded).
    pub fn stabilise_answers(&self) -> u64 {
        self.effects.analyses.as_ref().map_or(0, Analyses::answered)
    }

    /// The analyses running now.
    pub fn analyses_running(&self) -> Vec<String> {
        self.effects.analyses.as_ref().map(Analyses::running).unwrap_or_default()
    }

    /// Every settled stabilisation answer is asked again once (a file relinked).
    pub fn refresh_analyses(&mut self) {
        if let Some(a) = self.effects.analyses.as_mut() {
            a.refresh();
        }
    }

    /// Tests: hold the worker's status questions until `false` (to queue a start behind one).
    #[doc(hidden)]
    pub fn hold_stabilise_status(&mut self, on: bool) {
        self.analyses().hold_status(on);
    }

    /// Where picture UV `(u, v)` of the selected clip is on the program monitor.
    pub fn picture_point(&mut self, u: f64, v: f64) -> Option<Pos2> {
        let rect = self.program_rect?;
        let clip = self.effects_clip()?;
        Some(self.picture_map(&clip.id, rect)?.screen(u, v))
    }

    /// Samples the clip's own picture (no grade, no effects) at `at` (fractions of the frame) for
    /// its key colour: a 3 × 3 average, one edit.
    pub fn pick_key(&mut self, id: &ClipId, at: [f32; 2]) -> Result<(), String> {
        let c = self.doc.project().clip(id).cloned().ok_or("That clip is gone.")?;
        let rgb = self.read_sample(&c, at)?.map(|s| s.round().clamp(0.0, 255.0) as u8);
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

    /// What an eyedropper's picture of clip `c` (the second picture) has at `at` (fractions of the
    /// frame): the signal's R'G'B' codes, a 3 × 3 average.
    pub(crate) fn read_sample(&mut self, c: &Clip, at: [f32; 2]) -> Result<[f64; 3], String> {
        let id = &c.id;
        if self.doc.editor.time < c.start || self.doc.editor.time >= c.start + c.duration {
            return Err("Move the playhead over the selected clip to sample its colour.".into());
        }
        let ready = self.program.aux.as_ref().is_some_and(|a| a.sample.as_ref().is_some_and(|(cid, _)| cid == id))
            && self.program.rendered.as_ref().is_some_and(|(t, ..)| *t == self.doc.editor.time);
        if !ready {
            return Err("The clip's picture is still being drawn: click again in a moment.".into());
        }
        // Inside the clip's picture?
        let unit = Rect::from_min_size(Pos2::ZERO, vec2(1.0, 1.0));
        let map = self.picture_map(id, unit).ok_or("The clip is not on the monitor.")?;
        let (u, v) = map.picture(Pos2::new(at[0], at[1]));
        if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
            return Err("Click inside the selected clip to sample its colour.".into());
        }
        let gpu = self.gpu.clone().ok_or("No GPU.")?;
        let (w, h, px) = self.program.extra_view.read_display(&gpu).ok_or("The clip's picture is not drawn yet.")?;
        let cx = ((at[0] * w as f32) as i64).clamp(1, i64::from(w) - 2);
        let cy = ((at[1] * h as f32) as i64).clamp(1, i64::from(h) - 2);
        // A mostly transparent block is no colour (`effects-ui.js`: alpha summed under 9 × 128).
        let (mut sum, mut alpha) = ([0.0f64; 3], 0.0f64);
        for dy in -1..=1 {
            for dx in -1..=1 {
                let i = (((cy + dy) * i64::from(w) + cx + dx) * 4) as usize;
                let a = f64::from(px[i + 3]);
                alpha += a;
                for (k, s) in sum.iter_mut().enumerate() {
                    *s += signal_code(f64::from(px[i + k]));
                }
            }
        }
        if alpha < 9.0 * 128.0 {
            return Err("Click inside the selected clip to sample its colour.".into());
        }
        Ok(sum.map(|s| s / 9.0))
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
            crate::finish_ui::unfinished(&mut c);
            c.effects = None;
            c.opacity = None;
            if let Some(k) = c.keyframes.as_mut() {
                k.retain(|name, _| {
                    matches!(name.as_str(), "scale" | "x" | "y" | "rotation" | "speed" | "finish.lens.amount")
                });
                if k.is_empty() {
                    c.keyframes = None;
                }
            }
        }
        // Not an edit: a no-op change or a locked track must not stop the sample.
        ValidProject::try_from(next).ok()
    }
}

/// A corner halfway along the polygon's longest side.
pub(crate) fn add_corner(pts: &mut Vec<[f64; 2]>) {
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
            // The handle sits on the expanded edge: take the expansion back off.
            let (hx, hy) = match m.shape.as_str() {
                "ellipse" => {
                    let k = m.ellipse_scale(aspect).max(1e-6);
                    (qx.abs() / k, qy.abs() / k)
                }
                _ => {
                    let d = m.box_shift();
                    ((qx.abs() - d).max(0.0), (qy.abs() - d).max(0.0))
                }
            };
            set(&mut c, "width", tenth(hx * 2.0 / aspect * 100.0).clamp(0.0, 400.0));
            set(&mut c, "height", tenth(hy * 2.0 * 100.0).clamp(0.0, 400.0));
        }
        Handle::Point(i) => {
            let (sx, sy) = (m.width / 100.0 * aspect, m.height / 100.0);
            let (mx, my) = m.corner_shift(aspect, i);
            let (qx, qy) = (qx - mx, qy - my);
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
            // The handle is at the feather's outer edge: half the feather beyond the edge.
            let right = m.edge(aspect, (1.0, 0.0));
            let f = (qx - right - FEATHER_GAP) * 200.0;
            set(&mut c, "feather", tenth(f).clamp(0.0, 100.0));
        }
        Handle::Expansion => {
            // The edge below the centre moves with the expansion at the shape's own rate there
            // (one for a box side, more where an ellipse or a slanted side is crossed).
            let e = m.expansion / 100.0;
            let down = m.edge(aspect, (0.0, 1.0));
            let step = 0.01;
            let mut more = m.clone();
            more.expansion += step * 100.0;
            let rate = ((more.edge(aspect, (0.0, 1.0)) - down) / step).max(1e-3);
            set(&mut c, "expansion", tenth((e + (qy - down) / rate) * 100.0).clamp(-100.0, 100.0));
        }
    }
    ClipFx::of(&c)
}
