//! A clip's secondary corrections at one frame: their keyframes applied, in `splice-render`'s
//! terms, by the primary grade's own arithmetic ([`crate::colour`]) and the masks'
//! ([`crate::effects`]).

use std::sync::{Arc, LazyLock};

use splice_model::Time;
use splice_model::edit::curves::{self, Point};
use splice_model::schema::{Clip, ClipColor, Grade, Project};
use splice_model::secondary::{self as model, PREFIX};
use splice_model::track::Target;
use splice_render::ColourChain;
use splice_render::secondary::{Correction, Qualifier, Range, Secondaries, Secondary};

use crate::plan::{Content, FramePlan, LayerPlan, Strictness, plan_frame};

/// One secondary correction of a layer at one frame. (Its `Debug` form is part of a nested
/// sequence's cache key, through the frame plan.)
#[derive(Clone, Debug, PartialEq)]
pub struct SecondaryPlan {
    /// Its id in the clip.
    pub id: u8,
    /// Switched on.
    pub on: bool,
    /// The grade is bypassed: of it only what it hides is drawn ([`LayerPlan::selecting`]).
    ///
    /// [`LayerPlan::selecting`]: crate::plan::LayerPlan
    pub bypassed: bool,
    pub drawn: Secondary,
}

fn bypassed(clip: &Clip) -> bool {
    clip.color.as_ref().is_none_or(|c| c.grade.as_ref().is_some_and(|g| g.bypass == Some(true)))
}

/// Whether one of a clip's secondaries corrects the colour, at some time. (Not whether it hides
/// something: [`hides`].)
pub fn works(clip: &Clip) -> bool {
    let keyed = |id: u8| {
        clip.keyframes.iter().flatten().any(|(name, keys)| {
            let corrects = |f: &str| !f.starts_with("window.") && f != "mosaic" && f != "blur";
            !keys.is_empty() && model::parse_key(name).is_some_and(|(i, f)| i == id && corrects(f))
        })
    };
    !bypassed(clip)
        && model::list(clip).iter().any(|s| {
            let own = s.correction.as_ref().map(correction);
            s.is_on() && (own.is_some_and(|c| c != Correction::NEUTRAL) || keyed(s.id))
        })
}

/// Whether one of a clip's secondaries hides a part of the picture, at some time (a bypassed
/// grade's too), or a mosaic all of it.
pub fn hides(clip: &Clip) -> bool {
    let keyed = |id: u8, field: &str| {
        let keys = clip.keyframes.as_ref().and_then(|k| k.get(&model::key(id, field)));
        keys.filter(|k| !k.is_empty()).map(|k| k.iter().any(|k| k.value > 0.0))
    };
    model::list(clip).iter().any(|s| {
        let hides = |f: &str| keyed(s.id, f).unwrap_or_else(|| s.value(f).is_some_and(|v| v > 0.0));
        s.is_on() && (hides("mosaic") || hides("blur"))
    }) || crate::finish::hides(clip)
}

/// Whether the blur of a clip's correction `id` is, at some time, made for its look and not to hide what it
/// selects: of a background worked out of the picture. By the renderer's own rule ([`Secondary::is_ground`]), so
/// that what is said of it is what is drawn.
pub fn blurs_a_ground(clip: &Clip, id: u8) -> bool {
    let Some(s) = model::list(clip).iter().find(|s| s.id == id && s.is_on()) else { return false };
    if crate::maps::of_window(clip, s, 0.0).is_none() {
        return false;
    }
    // (At every key of what it depends on, and between them: a key may hold until the next.)
    let end = clip.duration.as_secs_f64();
    let mut times = vec![0.0, end];
    for f in ["blur", "window.near", "window.far"] {
        let keys = clip.keyframes.as_ref().and_then(|k| k.get(&model::key(id, f)));
        times.extend(keys.into_iter().flatten().map(|k| Point::of(k).time.clamp(0.0, end)));
    }
    times.sort_unstable_by(f64::total_cmp);
    times.dedup();
    let between: Vec<f64> = times.windows(2).map(|w| (w[0] + w[1]) / 2.0).collect();
    times.into_iter().chain(between).any(|t| {
        let drawn = evaluate(clip, s, t).drawn;
        drawn.blur > 0.0 && crate::maps::of_window(clip, s, t).is_some_and(|m| drawn.is_ground(m.take.taken()))
    })
}

/// Whether the picture of `before` at `time` shows a part that `now` hides in it: one that was not
/// hidden, or not as much, or elsewhere. By what is drawn there, in nested sequences too.
pub fn hides_more(before: &Project, now: &Project, time: Time) -> bool {
    let plan = |p: &Project| plan_frame(p, p.frame_rate.frame_floor(time), Strictness::Monitor).ok();
    matches!((plan(before), plan(now)), (Some(was), Some(is)) if more(&was, &is))
}

fn hidden(l: &LayerPlan) -> impl Iterator<Item = &SecondaryPlan> {
    l.secondaries.iter().filter(|s| s.on && s.drawn.hides())
}

fn more(was: &FramePlan, is: &FramePlan) -> bool {
    let seen = |p: &FramePlan| p.layers().filter(|l| l.opacity > 0.0).cloned().collect::<Vec<_>>();
    let (was, is) = (seen(was), seen(is));
    let before = |l: &LayerPlan| was.iter().position(|o| o.clip == l.clip);
    is.iter().enumerate().any(|(i, l)| {
        let adjusts = l.content == Content::Adjustment;
        // An adjustment hides what is below it.
        let below: Vec<usize> = is[..i].iter().filter_map(before).collect();
        if was.is_empty() || (adjusts && below.is_empty()) {
            return false;
        }
        let old = before(l).filter(|&j| {
            let o = &was[j];
            let same = o.opacity >= l.opacity && (&o.crop, &o.fx) == (&l.crop, &l.fx);
            !adjusts || (same && below.iter().all(|&b| b < j))
        });
        let old = old.map(|j| &was[j]);
        let squares = |l: &LayerPlan| l.finish.as_ref().map_or(0.0, |f| f.mosaic);
        squares(l) > old.map_or(0.0, squares)
            || hidden(l).any(|s| !old.is_some_and(|o| hidden(o).any(|w| covers((o, w), (l, s)))))
            || match (&l.content, old.map(|o| &o.content)) {
                (Content::Nested { plan, .. }, Some(Content::Nested { plan: o, .. })) => more(o, plan),
                (Content::Nested { plan, .. }, _) => hides_any(plan),
                _ => false,
            }
    })
}

fn hides_any(p: &FramePlan) -> bool {
    p.layers().any(|l| {
        let inside = matches!(&l.content, Content::Nested { plan, .. } if hides_any(plan));
        l.opacity > 0.0 && (inside || hidden(l).next().is_some() || l.finish.as_ref().is_some_and(|f| f.mosaic > 0.0))
    })
}

/// Whether all that `s` hides was hidden as much by `w`.
fn covers((o, w): (&LayerPlan, &SecondaryPlan), (l, s): (&LayerPlan, &SecondaryPlan)) -> bool {
    let follows = |l: &LayerPlan, id: u8| {
        let t = l.tracks.iter().find(|t| t.target == Target::Window(id));
        let map = l.maps.iter().find(|m| m.target == Target::Window(id));
        let along = l.follows.iter().find(|f| f.what.is_some_and(|w| w.0 == Target::Window(id))).cloned();
        (t.map(|t| (t.file.clone(), t.place, t.scale, t.rotation)), map.cloned().map(|m| (m.id, m.take)), along)
    };
    let (a, b) = (&w.drawn, &s.drawn);
    let all = a.qualifier.is_none() && a.window.is_none() && !a.invert;
    let place = (&a.qualifier, &a.window, a.invert) == (&b.qualifier, &b.window, b.invert);
    a.mosaic >= b.mosaic && a.blur >= b.blur && (all || (place && follows(o, w.id) == follows(l, s.id)))
}

/// A clip's secondaries at clip-local `local` seconds, the switched-off and the neutral too (the
/// monitor may show what they select). A bypassed grade has them while it hides something: a face
/// is not hidden by the grade for its look.
///
/// **This is the one list of a layer's windows**, of what is corrected and of what is hidden, with
/// the grade on or bypassed: what moves a window (a tracker) moves it here, once.
pub fn at(clip: &Clip, local: f64) -> Vec<SecondaryPlan> {
    let list: Vec<_> = model::list(clip).iter().map(|s| evaluate(clip, s, local)).collect();
    if bypassed(clip) && !list.iter().any(|s| s.on && s.drawn.hides()) {
        return Vec::new();
    }
    list
}

/// A value of a clip's correction `id` with its keyframes.
pub(crate) fn animated(clip: &Clip, id: u8, field: &str, local: f64, base: f64, (low, high): (f64, f64)) -> f64 {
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
        ("mosaic", &mut c.mosaic),
        ("blur", &mut c.blur),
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
        mosaic: c.mosaic.unwrap_or(0.0) / 100.0,
        blur: c.blur.unwrap_or(0.0) / 100.0,
    };
    SecondaryPlan { id: s.id, on: s.is_on(), bypassed: bypassed(clip), drawn }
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
pub(crate) fn correction(c: &model::Correction) -> Correction {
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

/// Whether a secondary draws anything at this frame: it does something, or the monitor shows its
/// selection (`shown`, an id).
pub(crate) fn is_drawn(s: &SecondaryPlan, shown: Option<u8>) -> bool {
    let does = s.on && (s.drawn.correction != Correction::NEUTRAL || s.drawn.hides());
    !s.bypassed && (shown == Some(s.id) || does)
}

/// What a layer draws of its secondaries: those that do something at this frame, and the one
/// the monitor shows the selection of (`shown`, an id). `None`: nothing. (A bypassed grade's
/// change no colour.)
pub(crate) fn drawn(list: &[SecondaryPlan], shown: Option<u8>, open: bool) -> Option<Arc<Secondaries>> {
    let mut out = Secondaries { open, ..Default::default() };
    for s in list.iter().filter(|s| is_drawn(s, shown)) {
        let show = shown == Some(s.id);
        let mut one = s.drawn.clone();
        if !s.on {
            one.correction = Correction::NEUTRAL;
            (one.mosaic, one.blur) = (0.0, 0.0);
        }
        if show {
            out.view = Some(out.list.len());
        }
        out.list.push(one);
    }
    (!out.list.is_empty()).then(|| Arc::new(out))
}

/// The chain of a layer with secondaries and no other colour work: nothing, not even the cut to
/// 0..1 of a graded picture (what they do not select stays as it was).
pub(crate) fn no_chain() -> Arc<ColourChain> {
    static CHAIN: LazyLock<Arc<ColourChain>> = LazyLock::new(Default::default);
    CHAIN.clone()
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

    /// What is said of a blur is what the renderer makes of it, at any time of the clip.
    #[test]
    fn a_blur_is_a_backgrounds_by_the_renderers_rule() {
        use serde_json::{Value, json};
        let at = |t: f64| Time::from_secs_f64(t).unwrap();
        let is = |shape: &str, w: Value, own: Value, keys: Value| {
            let mut window = json!({ "id": "w", "shape": shape });
            window.as_object_mut().unwrap().extend(w.as_object().unwrap().clone());
            let mut one = json!({ "id": 1, "window": window, "correction": { "blur": 5 } });
            one.as_object_mut().unwrap().extend(own.as_object().unwrap().clone());
            let clip: Clip = serde_json::from_value(json!({
                "id": "c", "type": "video", "track": 1, "start": Time::ZERO, "duration": at(10.0), "in": Time::ZERO,
                "color": { "secondaries": [one] }, "keyframes": keys,
            }))
            .unwrap();
            blurs_a_ground(&clip, 1)
        };
        let none = || json!({});
        let key = |f: &str, k: &[(f64, f64)]| {
            let k: Vec<Value> =
                k.iter().map(|(t, v)| json!({ "time": at(*t), "value": v, "interp": "hold" })).collect();
            json!({ model::key(1, f): k })
        };
        let far = || json!({ "near": 40 });
        // At no key: at the first there is no blur yet, at the next the far end has come nearer.
        let rising = json!([{ "time": at(0.0), "value": 0 }, { "time": at(10.0), "value": 8 }]);
        let mut between = key("window.far", &[(0.0, 100.0), (5.0, 80.0), (10.0, 80.0)]);
        between[model::key(1, "blur")] = rising;
        for (what, got, want) in [
            ("a subject", is("subject", none(), none(), none()), false),
            ("all but it", is("subject", json!({ "invert": true }), none(), none()), true),
            ("the same by the correction", is("subject", none(), json!({ "invert": true }), none()), true),
            ("behind something", is("depth", far(), none(), none()), true),
            ("between two", is("depth", json!({ "near": 40, "far": 99 }), none(), none()), false),
            ("outside two", is("depth", json!({ "near": 65, "far": 98, "invert": true }), none(), none()), false),
            ("all but what is near", is("depth", json!({ "far": 30, "invert": true }), none(), none()), true),
            ("everything", is("depth", none(), none(), none()), false),
            ("a drawn one", is("ellipse", json!({ "invert": true }), none(), none()), false),
            ("its window is off", is("depth", json!({ "near": 40, "enabled": false }), none(), none()), false),
            ("it is off", is("depth", far(), json!({ "enabled": false }), none()), false),
            (
                "some colours",
                is("depth", far(), json!({ "qualifier": { "hue": { "low": 80, "high": 100 } } }), none()),
                false,
            ),
            ("no blur", is("depth", far(), json!({ "correction": { "mosaic": 5 } }), none()), false),
            ("later", is("depth", far(), json!({ "correction": {} }), key("blur", &[(0.0, 0.0), (6.0, 4.0)])), true),
            ("never", is("depth", far(), none(), key("blur", &[(0.0, 0.0), (6.0, 0.0)])), false),
            ("between keys", is("depth", far(), none(), between), true),
            (
                "for a time",
                is("depth", far(), none(), key("window.far", &[(0.0, 90.0), (3.0, 100.0), (4.0, 90.0)])),
                true,
            ),
        ] {
            assert_eq!(got, want, "{what}");
        }
    }
}
