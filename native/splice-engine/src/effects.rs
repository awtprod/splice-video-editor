//! A clip's effects at one frame: masks (with their keyframes), the chroma key and stabilisation,
//! as the reference evaluates them (`effects_engine.effects_for`, `picture_alpha`, `fit_effects`,
//! `adjustment_alpha`). The crop is planned beside them (`plan::crop_at`); blend modes are part
//! of the colour plan.
//!
//! What renders: nothing when the clip's effects are bypassed; a mask, the key or stabilisation
//! only when switched on; a stabilisation only with an analysis. Masks keep their place in the
//! clip's list for their keyframes (`mask.N.*` names the N-th mask, counting switched-off ones,
//! as the reference's `_maskIndex`).

use splice_model::edit::curves::{self, Point};
use splice_model::schema::{Clip, Mask as ModelMask};

/// A mask at one frame, in the project's units (percent, degrees), keyframes applied.
#[derive(Clone, Debug, PartialEq)]
pub struct MaskPlan {
    /// `rectangle`, `ellipse`, `polygon`, or one made from the picture ([`crate::maps`]).
    pub shape: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub rotation: f64,
    pub feather: f64,
    pub expansion: f64,
    pub opacity: f64,
    pub invert: bool,
    /// Polygon corners in percent of the mask's box.
    pub points: Vec<[f64; 2]>,
}

/// The chroma key's settings (not keyframable in the reference).
#[derive(Clone, Debug, PartialEq)]
pub struct KeyPlan {
    pub color: [u8; 3],
    pub similarity: f64,
    pub smoothness: f64,
    pub spill: f64,
    pub choke: f64,
    pub feather: f64,
    pub invert: bool,
}

/// A clip's stabilisation: the analysis it reads and the transform settings.
#[derive(Clone, Debug, PartialEq)]
pub struct StabilizePlan {
    pub analysis: String,
    pub settings: crate::stabilize::Settings,
}

/// What a layer's effects draw at one frame. Its `Debug` form is part of a nested sequence's
/// cache key (through the frame plan): every mask value at this frame, the key's settings and the
/// stabilisation's analysis and settings.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct EffectsPlan {
    pub masks: Vec<MaskPlan>,
    pub key: Option<KeyPlan>,
    pub stabilize: Option<StabilizePlan>,
}

impl EffectsPlan {
    pub fn is_empty(&self) -> bool {
        self.masks.is_empty() && self.key.is_none() && self.stabilize.is_none()
    }
}

/// Mask properties: (name, low, high, default) (`effects_engine.MASK_PROPS`).
const MASK_PROPS: [(&str, f64, f64, f64); 8] = [
    ("x", -100.0, 200.0, 50.0),
    ("y", -100.0, 200.0, 50.0),
    ("width", 0.0, 400.0, 50.0),
    ("height", 0.0, 400.0, 50.0),
    ("rotation", -360.0, 360.0, 0.0),
    ("feather", 0.0, 100.0, 0.0),
    ("expansion", -100.0, 100.0, 0.0),
    ("opacity", 0.0, 100.0, 100.0),
];

fn points(clip: &Clip, key: &str) -> Option<Vec<Point>> {
    let keys = clip.keyframes.as_ref()?.get(key)?;
    (!keys.is_empty()).then(|| curves::ordered(&keys.iter().map(Point::of).collect::<Vec<_>>()))
}

/// An effect property's value at `local`, as the reference export animates it
/// (`effects_engine._animated`, `keyframe_expr`): straight lines through knots that sample eased
/// segments every `step` seconds, every knot clamped to the property's bounds. (A bezier handle
/// may overshoot: a 0°→360° rotation with steep handles passes 855° in the model's exact curve;
/// the export holds it at 360°.)
pub(crate) fn animated(clip: &Clip, key: &str, local: f64, base: f64, step: f64, (low, high): (f64, f64)) -> f64 {
    match points(clip, key) {
        Some(p) => curves::knots_value(&curves::export_knots(&p, step, low, high), local).unwrap_or(base),
        None => base,
    }
}

fn mask_value(m: &ModelMask, name: &str) -> Option<f64> {
    match name {
        "x" => m.x,
        "y" => m.y,
        "width" => m.width,
        "height" => m.height,
        "rotation" => m.rotation,
        "feather" => m.feather,
        "expansion" => m.expansion,
        "opacity" => m.opacity,
        _ => None,
    }
}

/// A mask with its keyframes applied: `animate(property, own value, (low, high))` gives a value.
pub(crate) fn mask_plan(m: &ModelMask, animate: impl Fn(&str, f64, (f64, f64)) -> f64) -> MaskPlan {
    let v = |name: &str| {
        let (_, low, high, default) =
            MASK_PROPS.iter().copied().find(|d| d.0 == name).unwrap_or((name, f64::MIN, f64::MAX, 0.0));
        animate(name, mask_value(m, name).filter(|v| v.is_finite()).unwrap_or(default), (low, high))
    };
    MaskPlan {
        shape: m.shape.clone(),
        x: v("x"),
        y: v("y"),
        width: v("width"),
        height: v("height"),
        rotation: v("rotation"),
        feather: v("feather"),
        expansion: v("expansion"),
        opacity: v("opacity"),
        invert: m.invert == Some(true),
        points: m.points.clone().unwrap_or_default(),
    }
}

/// A clip's switched-on masks at clip-local `local` seconds, with their keyframes; `step` is the
/// sequence's frame duration (the export's sampling grid for eased keys).
pub fn masks_at(clip: &Clip, local: f64, step: f64) -> Vec<MaskPlan> {
    let Some(effects) = clip.effects.as_ref().filter(|e| e.bypass != Some(true)) else { return Vec::new() };
    let Some(masks) = &effects.masks else { return Vec::new() };
    masks
        .iter()
        .enumerate()
        .filter(|(_, m)| m.enabled != Some(false))
        .map(|(index, m)| mask_at(clip, index, m, local, step))
        .collect()
}

/// `m`, the clip's mask at place `index` of its list, at one frame ([`masks_at`]).
pub(crate) fn mask_at(clip: &Clip, index: usize, m: &ModelMask, local: f64, step: f64) -> MaskPlan {
    mask_plan(m, |name, base, bounds| animated(clip, &format!("mask.{index}.{name}"), local, base, step, bounds))
}

fn hex(text: Option<&str>) -> [u8; 3] {
    let t = text.and_then(|t| t.strip_prefix('#')).filter(|t| t.len() == 6);
    let byte = |i: usize| t.and_then(|t| u8::from_str_radix(t.get(i..i + 2)?, 16).ok());
    match (byte(0), byte(2), byte(4)) {
        (Some(r), Some(g), Some(b)) => [r, g, b],
        _ => [0, 255, 0],
    }
}

/// A clip's effects at clip-local `local` seconds (`None` when none draws).
pub fn effects_at(clip: &Clip, local: f64, step: f64) -> Option<EffectsPlan> {
    let effects = clip.effects.as_ref().filter(|e| e.bypass != Some(true))?;
    let key = effects.key.as_ref().filter(|k| k.enabled != Some(false)).map(|k| {
        let v = |x: Option<f64>, d: f64| x.filter(|v| v.is_finite()).unwrap_or(d);
        KeyPlan {
            color: hex(k.color.as_deref()),
            similarity: v(k.similarity, 20.0),
            smoothness: v(k.smoothness, 10.0),
            spill: v(k.spill, 50.0),
            choke: v(k.choke, 0.0),
            feather: v(k.feather, 0.0),
            invert: k.invert == Some(true),
        }
    });
    let stabilize = effects.stabilize.as_ref().filter(|s| s.enabled != Some(false)).and_then(|s| {
        Some(StabilizePlan { analysis: s.analysis.clone()?, settings: crate::stabilize::Settings::of(s) })
    });
    let plan = EffectsPlan { masks: masks_at(clip, local, step), key, stabilize };
    (!plan.is_empty()).then_some(plan)
}

/// A mask in `splice-render`'s units.
pub fn render_mask(m: &MaskPlan) -> splice_render::Mask {
    use splice_render::MaskShape;
    splice_render::Mask {
        shape: match m.shape.as_str() {
            "rectangle" => MaskShape::Rectangle,
            "ellipse" => MaskShape::Ellipse,
            // (What it takes is put there when the frame is known: `crate::maps`.)
            shape if splice_model::maps::is_shape(shape) => MaskShape::Map(None),
            _ => MaskShape::Polygon(m.points.iter().map(|p| [p[0] / 100.0, p[1] / 100.0]).collect()),
        },
        x: m.x / 100.0,
        y: m.y / 100.0,
        w: m.width.max(0.0) / 100.0,
        h: m.height.max(0.0) / 100.0,
        angle: m.rotation.to_radians(),
        feather: m.feather / 100.0,
        expansion: m.expansion / 100.0,
        opacity: m.opacity / 100.0,
        invert: m.invert,
    }
}

/// The matrix the key colour is converted with (`color_grade.source_matrix`): the source's
/// Y'CbCr matrix; for an R'G'B' source, the media's `colorMatrix` when it says BT.709, else BT.601
/// (the reference converts R'G'B' pictures to Y'CbCr with FFmpeg's default, BT.601, before it
/// keys them).
pub fn key_matrix(matrix: splice_media::Matrix, media_matrix: Option<&str>) -> &'static str {
    use splice_media::Matrix;
    match matrix {
        Matrix::Bt709 => "bt709",
        Matrix::Bt2020Ncl | Matrix::Bt2020Cl => "bt2020",
        Matrix::Rgb if media_matrix.is_some_and(|m| m.eq_ignore_ascii_case("bt709")) => "bt709",
        _ => "bt601",
    }
}

/// The key in `splice-render`'s units for a source read with `matrix`.
pub fn render_key(k: &KeyPlan, matrix: &str) -> splice_render::Key {
    splice_render::Key::new(
        k.color,
        splice_render::fx::key_matrix(matrix),
        k.similarity,
        k.smoothness,
        k.spill,
        k.choke,
        k.feather,
        k.invert,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(json: serde_json::Value) -> Clip {
        let p = serde_json::json!({"name": "t", "width": 64, "height": 64, "fps": 25,
            "media": [{"id": "m", "name": "m", "src": "/m.mov", "type": "video", "duration": 4}], "clips": [json]});
        let project = splice_model::migrate::open_any(&p.to_string()).expect("opens").project;
        (*project.clips[0]).clone()
    }

    #[test]
    fn masks_keep_their_index_for_keyframes_and_skip_switched_off_ones() {
        let c = clip(serde_json::json!({
            "id": "c", "type": "video", "mediaId": "m", "track": 1, "start": 0, "duration": 2, "in": 0,
            "effects": {"masks": [
                {"shape": "ellipse", "enabled": false},
                {"shape": "rectangle", "x": 20}
            ]},
            "keyframes": {"mask.1.x": [{"time": 0, "value": 10}, {"time": 1, "value": 30}],
                          "mask.0.y": [{"time": 0, "value": 90}]}
        }));
        // At 0.25 s the second mask's x is a quarter of the way (its base, 20, is not used).
        let m = masks_at(&c, 0.25, 1.0 / 24.0);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].shape, "rectangle");
        assert!((m[0].x - 15.0).abs() < 1e-9, "{}", m[0].x);
        assert_eq!((m[0].y, m[0].width, m[0].opacity), (50.0, 50.0, 100.0));
        let bypassed = clip(serde_json::json!({
            "id": "c", "type": "video", "mediaId": "m", "track": 1, "start": 0, "duration": 2, "in": 0,
            "effects": {"bypass": true, "masks": [{"shape": "ellipse"}], "key": {"color": "#00ff00"}}
        }));
        assert!(effects_at(&bypassed, 0.0, 1.0 / 24.0).is_none());
    }

    /// The review's case: a 0°→360° rotation over a second with steep bezier handles
    /// (out [1/3, 3], in [2/3, 3]). The model's exact curve passes 855° at 0.5 s; the reference
    /// export's knot there is clamped to 360° (`effects_engine.linear_knots`), and so is this.
    #[test]
    fn overshooting_mask_keys_are_clamped_as_the_export_clamps_them() {
        let c = clip(serde_json::json!({
            "id": "c", "type": "video", "mediaId": "m", "track": 1, "start": 0, "duration": 2, "in": 0,
            "effects": {"masks": [{"shape": "rectangle", "width": 80, "height": 10}]},
            "keyframes": {"mask.0.rotation": [
                {"time": 0, "value": 0, "interp": "bezier", "outHandle": [0.3333333333333333, 3]},
                {"time": 1, "value": 360, "inHandle": [0.6666666666666666, 3]}]}
        }));
        let exact = {
            let p = points(&c, "mask.0.rotation").unwrap();
            curves::curve_value(&p, 0.5, 0.0)
        };
        assert!(exact > 800.0, "the exact curve overshoots: {exact}");
        let m = masks_at(&c, 0.5, 1.0 / 24.0);
        assert_eq!(m[0].rotation, 360.0);
        // Between two knots of an eased segment: a straight line, inside the bounds.
        let between = masks_at(&c, 0.5 + 0.5 / 24.0, 1.0 / 24.0)[0].rotation;
        assert!((-360.0..=360.0).contains(&between), "{between}");
    }

    #[test]
    fn a_colour_with_wide_letters_falls_back_instead_of_panicking() {
        assert_eq!(hex(Some("#€abc")), [0, 255, 0]);
        assert_eq!(hex(Some("#12é456")), [0, 255, 0]);
        assert_eq!(hex(Some("#ff8000")), [255, 128, 0]);
    }
}
