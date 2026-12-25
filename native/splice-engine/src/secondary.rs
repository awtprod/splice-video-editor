//! A clip's secondary corrections at one frame: their keyframes applied, in `splice-render`'s
//! terms, by the primary grade's own arithmetic ([`crate::colour`]) and the masks'
//! ([`crate::effects`]).

use std::sync::{Arc, LazyLock};

use splice_model::edit::curves::{self, Point};
use splice_model::schema::{Clip, ClipColor, Grade};
use splice_model::secondary::{self as model, PREFIX};
use splice_render::ColourChain;
use splice_render::secondary::{Correction, Qualifier, Range, Secondaries, Secondary};

/// One secondary correction of a layer at one frame. (Its `Debug` form is part of a nested
/// sequence's cache key, through the frame plan.)
#[derive(Clone, Debug, PartialEq)]
pub struct SecondaryPlan {
    /// Its id in the clip.
    pub id: u8,
    /// Switched on.
    pub on: bool,
    pub drawn: Secondary,
}

fn bypassed(clip: &Clip) -> bool {
    clip.color.as_ref().is_none_or(|c| c.grade.as_ref().is_some_and(|g| g.bypass == Some(true)))
}

/// Whether one of a clip's secondaries corrects anything, at some time.
pub fn works(clip: &Clip) -> bool {
    let keyed = |id: u8| {
        clip.keyframes.iter().flatten().any(|(name, keys)| {
            !keys.is_empty() && model::parse_key(name).is_some_and(|(i, f)| i == id && !f.starts_with("window."))
        })
    };
    !bypassed(clip)
        && model::list(clip).iter().any(|s| {
            let own = s.correction.as_ref().map(correction);
            s.is_on() && (own.is_some_and(|c| c != Correction::NEUTRAL) || keyed(s.id))
        })
}

/// A clip's secondaries at clip-local `local` seconds, the switched-off and the neutral too (the
/// monitor may show what they select). A bypassed grade has none.
pub fn at(clip: &Clip, local: f64) -> Vec<SecondaryPlan> {
    if bypassed(clip) {
        return Vec::new();
    }
    model::list(clip).iter().map(|s| evaluate(clip, s, local)).collect()
}

/// A value of a clip's correction `id` with its keyframes.
fn animated(clip: &Clip, id: u8, field: &str, local: f64, base: f64, (low, high): (f64, f64)) -> f64 {
    let keys = clip.keyframes.as_ref().and_then(|k| k.get(&model::key(id, field))).filter(|k| !k.is_empty());
    keys.map_or(base, |k| {
        let points: Vec<Point> = k.iter().map(Point::of).collect();
        curves::curve_value(&points, local, base).clamp(low, high)
    })
}

/// The window `w` of a clip's correction `id` at one frame.
pub(crate) fn window_at(clip: &Clip, id: u8, w: &splice_model::schema::Mask, local: f64) -> splice_render::Mask {
    let animate = |name: &str, base, bounds| animated(clip, id, &format!("window.{name}"), local, base, bounds);
    crate::effects::render_mask(&crate::effects::mask_plan(w, animate))
}

fn evaluate(clip: &Clip, s: &model::Secondary, local: f64) -> SecondaryPlan {
    let animate = |field: &str, base: f64, bounds| animated(clip, s.id, field, local, base, bounds);
    let mut c = s.correction.clone().unwrap_or_default();
    for (name, slot) in [
        ("exposure", &mut c.exposure),
        ("temperature", &mut c.temperature),
        ("tint", &mut c.tint),
        ("contrast", &mut c.contrast),
        ("pivot", &mut c.pivot),
        ("saturation", &mut c.saturation),
        ("hue", &mut c.hue),
    ] {
        let (low, high, default) = model::field(name).expect("a field");
        *slot = Some(animate(name, slot.unwrap_or(default), (low, high)));
    }
    let window = s.window.as_ref().filter(|w| w.enabled != Some(false)).map(|w| window_at(clip, s.id, w, local));
    let drawn = Secondary {
        qualifier: s.qualifier.as_ref().and_then(qualifier),
        window,
        invert: s.invert == Some(true),
        correction: correction(&c),
    };
    SecondaryPlan { id: s.id, on: s.is_on(), drawn }
}

/// A colour range as it is drawn (`None`: it selects everything).
pub fn qualifier(q: &model::Qualifier) -> Option<Qualifier> {
    let range = |r: &Option<model::Range>, full: f64| {
        let part = |v: f64| (v / full) as f32;
        r.as_ref().map(|r| Range { low: part(r.low), high: part(r.high), soft: part(r.soft.unwrap_or(0.0)) })
    };
    let q = Qualifier {
        hue: range(&q.hue, 360.0),
        saturation: range(&q.saturation, 100.0),
        luma: range(&q.luma, 100.0),
        black: (q.black.unwrap_or(0.0) / 100.0) as f32,
        white: (q.white.unwrap_or(100.0) / 100.0) as f32,
    };
    (q.hue.is_some() || q.saturation.is_some() || q.luma.is_some()).then_some(q)
}

/// A correction by the primary grade's formulas. (`Correction::NEUTRAL`: it changes nothing.)
fn correction(c: &model::Correction) -> Correction {
    use crate::colour;
    let primaries = ClipColor {
        exposure: c.exposure,
        temperature: c.temperature,
        tint: c.tint,
        contrast: c.contrast,
        saturation: c.saturation,
        ..Default::default()
    };
    let wheels = Grade { lift: c.lift, gamma: c.gamma, gain: c.gain, offset: c.offset, ..Default::default() };
    let (_, contrast, saturation) = colour::legacy(&primaries);
    let pivot = c.pivot.unwrap_or(0.5);
    let turn = c.hue.unwrap_or(0.0);
    Correction {
        contrast: (contrast != 1.0).then_some([contrast as f32, ((1.0 - contrast) * pivot) as f32]),
        matrix: if turn != 0.0 {
            Some(hue_matrix(turn, saturation))
        } else {
            (saturation != 1.0).then(|| colour::saturation_matrix(saturation))
        },
        gains: colour::gains(&primaries).map(|v| v as f32),
        wheels: colour::hdr_wheels(Some(&wheels)),
    }
}

/// Turns the hue by `degrees` (positive: red towards yellow) at the same luma, as a turn of the
/// Cb/Cr plane (what a vectorscope shows), and scales the saturation by `s`. The weights are the
/// primary's saturation's.
fn hue_matrix(degrees: f64, s: f64) -> [[f32; 3]; 3] {
    let [kr, kg, kb] = crate::colour::LUMA;
    let (sin, cos) = degrees.to_radians().sin_cos();
    let mut m = [[0f32; 3]; 3];
    for from in 0..3 {
        let rgb = [0, 1, 2].map(|c| f64::from(u8::from(c == from)));
        let y = kr * rgb[0] + kg * rgb[1] + kb * rgb[2];
        let (cb, cr) = (s * (rgb[2] - y) / (1.0 - kb), s * (rgb[0] - y) / (1.0 - kr));
        let (cb, cr) = (cb * cos - cr * sin, cb * sin + cr * cos);
        let (r, b) = (y + cr * (1.0 - kr), y + cb * (1.0 - kb));
        let out = [r, (y - kr * r - kb * b) / kg, b];
        for (row, v) in m.iter_mut().zip(out) {
            row[from] = v as f32;
        }
    }
    m
}

/// What a layer draws of its secondaries: those that correct something at this frame, and the one
/// the monitor shows the selection of (`shown`, an id). `None`: nothing.
pub(crate) fn drawn(list: &[SecondaryPlan], shown: Option<u8>, open: bool) -> Option<Arc<Secondaries>> {
    let mut out = Secondaries { open, ..Default::default() };
    for s in list {
        let show = shown == Some(s.id);
        if !(show || s.on && s.drawn.correction != Correction::NEUTRAL) {
            continue;
        }
        let mut one = s.drawn.clone();
        if !s.on {
            one.correction = Correction::NEUTRAL;
        }
        if show {
            out.view = Some(out.list.len());
        }
        out.list.push(one);
    }
    (!out.list.is_empty()).then(|| Arc::new(out))
}

/// The chain of a layer with secondaries and no other colour work: nothing, cut to 0..1 as every
/// graded picture is but in an HDR program (`open`).
pub(crate) fn no_chain(open: bool) -> Arc<ColourChain> {
    static CHAINS: LazyLock<[Arc<ColourChain>; 2]> =
        LazyLock::new(|| [true, false].map(|clamp| Arc::new(ColourChain { clamp, ..Default::default() })));
    CHAINS[usize::from(open)].clone()
}

/// Whether a keyframe list is a secondary's.
pub(crate) fn is_key(name: &str) -> bool {
    name.starts_with(PREFIX) && model::parse_key(name).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turned(rgb: [f64; 3], degrees: f64, s: f64) -> [f64; 3] {
        let m = hue_matrix(degrees, s);
        m.map(|r| (0..3).map(|c| f64::from(r[c]) * rgb[c]).sum())
    }

    #[test]
    fn a_hue_turn_keeps_grey_and_luma_and_goes_the_way_hues_are_counted() {
        assert_eq!(hue_matrix(0.0, 0.6), crate::colour::saturation_matrix(0.6));
        for degrees in [-180.0, -30.0, 10.0, 90.0] {
            for v in turned([0.5; 3], degrees, 1.0) {
                assert!((v - 0.5).abs() < 1e-6);
            }
            let y = |v: [f64; 3]| crate::colour::LUMA.iter().zip(v).map(|(k, v)| k * v).sum::<f64>();
            let red = [0.6, 0.3, 0.3];
            assert!((y(turned(red, degrees, 1.4)) - y(red)).abs() < 1e-6);
        }
        // Red a little towards yellow, and back.
        let hue = |v: [f64; 3]| 360.0 * crate::colour::hue_of(v[0], v[1], v[2]);
        let on = hue(turned([0.6, 0.3, 0.3], 20.0, 1.0));
        assert!((8.0..40.0).contains(&on), "{on}");
        let back = hue(turned([0.6, 0.3, 0.3], -20.0, 1.0));
        assert!((320.0..352.0).contains(&back), "{back}");
    }
}
