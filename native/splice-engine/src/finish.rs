//! A clip's blur, sharpening, grain and the other effects of its finish at one frame, and what its grade hides when it is bypassed,
//! in `splice-render`'s terms ([`splice_render::finish`]: the order they are done in, and in which
//! light).

use std::sync::Arc;

use splice_model::edit::curves::{self, Point};
use splice_model::finish::{self as model, PREFIX};
use splice_model::schema::{Clip, Media};
use splice_render::looks::{Glow, Lens, LumaKey, Vignette};
use splice_render::{Blur, Finish, Grain, Sharpen};

use crate::colour::ColourPlan;
use crate::plan::{Content, LayerPlan};
use crate::secondary::SecondaryPlan;

/// The strongest grain's spread, of the signal's 0..1.
const GRAIN: f64 = 0.12;

/// One layer's finishing at one frame. (Its `Debug` form is part of a nested sequence's cache key,
/// through the frame plan.)
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FinishPlan {
    pub sharpen: Option<Sharpen>,
    pub blur: Option<Blur>,
    pub grain: Option<Grain>,
    /// Left and right, and top and bottom, change places.
    pub flip: [bool; 2],
    pub lens: Option<Lens>,
    pub luma: Option<LumaKey>,
    /// The whole clip as squares this high.
    pub mosaic: f64,
    pub glow: Option<Glow>,
    pub vignette: Option<Vignette>,
    pub shadow: Option<ShadowPlan>,
    /// The colour of a bypassed grade that hides something, as it is with the grade on: a colour
    /// range selects in it. (The corrections are the layer's own: [`crate::secondary::at`].)
    pub graded: Option<Box<ColourPlan>>,
}

/// A drop shadow, in fractions of the frame's height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowPlan {
    /// To the right and down.
    pub offset: [f64; 2],
    pub blur: f64,
    pub opacity: f64,
    pub colour: [f32; 3],
}

/// A clip's finishing at clip-local `local` seconds, which is its frame `frame` (`None`: none).
/// `media`: as [`crate::colour::plan`].
pub fn at(clip: &Arc<Clip>, media: &[&Media], local: f64, frame: i64) -> Option<Box<FinishPlan>> {
    let mut plan = FinishPlan { graded: graded(clip, media, local), ..Default::default() };
    let bypass = clip.effects.as_ref().is_some_and(|e| e.bypass == Some(true));
    let keyed = || clip.keyframes.iter().flatten().any(|(n, _)| n.starts_with(PREFIX));
    if !bypass && (clip.finish.is_some() || keyed()) {
        let none = model::Finish::default();
        let f = clip.finish.as_ref().unwrap_or(&none);
        let value = |field: &str| {
            let (low, high, default) = model::field(field).expect("a field");
            let base = f.value(field).unwrap_or(default);
            let keys = clip.keyframes.as_ref().and_then(|k| k.get(&format!("{PREFIX}{field}")));
            let v = keys.filter(|k| !k.is_empty()).map_or(base, |k| {
                let points: Vec<Point> = k.iter().map(Point::of).collect();
                curves::curve_value(&points, local, base)
            });
            v.clamp(low, high) / 100.0
        };
        others(&mut plan, f, &value);
        let blur = value("blur.amount");
        if blur > 0.0 {
            let way = f.blur.as_ref().and_then(|b| b.direction.as_deref()).unwrap_or("both");
            let on = |not: &str| if way == not { 0.0 } else { blur };
            plan.blur = Some(Blur { across: on("up"), up: on("across") });
        }
        let amount = value("sharpen.amount");
        if amount > 0.0 {
            let (radius, threshold) = (value("sharpen.radius"), value("sharpen.threshold"));
            plan.sharpen = Some(Sharpen { amount, radius, threshold });
        }
        let amount = value("grain.amount");
        if amount > 0.0 {
            let own = f.grain.clone().unwrap_or_default();
            plan.grain = Some(Grain {
                amount: amount * GRAIN,
                size: value("grain.size"),
                colour: own.color == Some(true),
                seed: Grain::seed(own.seed.unwrap_or(0.0) as u32, &clip.id, frame),
            });
        }
    }
    // (A flip is where the clip is put, as its position and scale are: no effect to bypass.)
    plan.flip = clip.finish.as_ref().map_or([false; 2], |f| f.flips());
    (plan != FinishPlan::default()).then(|| Box::new(plan))
}

/// The effects of [`splice_render::looks`], and the mosaic of the whole clip.
fn others(plan: &mut FinishPlan, f: &model::Finish, value: &dyn Fn(&str) -> f64) {
    let some = |v: f64| Some(v).filter(|v| *v != 0.0);
    plan.lens = some(value("lens.amount")).map(|amount| Lens { amount });
    let (low, high) = (value("lumaKey.low"), value("lumaKey.high"));
    if low > 0.0 || high < 1.0 {
        let invert = f.luma_key.as_ref().is_some_and(|k| k.invert == Some(true));
        plan.luma = Some(LumaKey { low, high, softness: value("lumaKey.softness"), invert });
    }
    plan.mosaic = value("mosaic.amount");
    plan.glow = some(value("glow.amount")).map(|amount| Glow {
        amount,
        size: value("glow.size"),
        threshold: value("glow.threshold"),
    });
    plan.vignette = some(value("vignette.amount")).map(|amount| Vignette {
        amount,
        size: value("vignette.size"),
        softness: value("vignette.softness"),
        roundness: value("vignette.roundness"),
    });
    plan.shadow = some(value("shadow.opacity")).map(|opacity| {
        // Clockwise from straight up.
        let (s, c) = (value("shadow.angle") * 100.0).to_radians().sin_cos();
        let far = value("shadow.distance");
        let colour = f.shadow.as_ref().and_then(|s| s.color.as_deref()).and_then(splice_model::transition::hex);
        let colour = colour.unwrap_or_default().map(|c| f32::from(c) / 255.0);
        ShadowPlan { offset: [far * s, -far * c], blur: value("shadow.blur"), opacity, colour }
    });
}

/// Whether a mosaic covers all of a clip, at some time.
pub(crate) fn hides(clip: &Clip) -> bool {
    if clip.effects.as_ref().is_some_and(|e| e.bypass == Some(true)) {
        return false;
    }
    let keys = clip.keyframes.as_ref().and_then(|k| k.get(&format!("{PREFIX}mosaic.amount")));
    match keys.filter(|k| !k.is_empty()) {
        Some(k) => k.iter().any(|k| k.value > 0.0),
        None => clip.finish.as_ref().and_then(|f| f.value("mosaic.amount")).is_some_and(|v| v > 0.0),
    }
}

/// What an adjustment clip has of it: it has no picture of its own that could be placed, keyed or
/// have a shadow.
pub(crate) fn of_adjustment(plan: Box<FinishPlan>) -> Option<Box<FinishPlan>> {
    let plan = FinishPlan { flip: [false; 2], lens: None, luma: None, shadow: None, ..*plan };
    (plan != FinishPlan::default()).then(|| Box::new(plan))
}

/// What a title has of it: its picture is its text, with no lens before it and no edges to shade.
pub(crate) fn of_text(plan: Box<FinishPlan>) -> Option<Box<FinishPlan>> {
    let plan = FinishPlan { flip: [false; 2], lens: None, luma: None, vignette: None, ..*plan };
    (plan != FinishPlan::default()).then(|| Box::new(plan))
}

fn graded(clip: &Arc<Clip>, media: &[&Media], local: f64) -> Option<Box<ColourPlan>> {
    clip.color.as_ref()?.grade.as_ref().filter(|g| g.bypass == Some(true))?;
    if crate::secondary::at(clip, local).is_empty() {
        return None;
    }
    let mut graded = Clip::clone(clip);
    if let Some(g) = graded.color.as_mut().and_then(|c| c.grade.as_mut()) {
        g.bypass = None;
    }
    crate::colour::plan(&Arc::new(graded), media, local).map(Box::new)
}

/// Whether a keyframe list is one of these.
pub(crate) fn is_key(name: &str) -> bool {
    model::parse_key(name).is_some()
}

impl LayerPlan {
    /// Whether anything of it is blurred, sharpened, grained or hidden at this frame.
    pub fn is_finished(&self) -> bool {
        self.finish.is_some() || self.secondaries.iter().any(|s| s.on && s.drawn.hides())
    }

    /// Whether this adjustment is drawn in a window in frame coordinates (its corrections' windows
    /// are in them too).
    pub(crate) fn adjusts_in_a_window(&self, colour: Option<&splice_render::LayerColour>) -> bool {
        self.crop.is_some()
            || self.fx.as_ref().is_some_and(|f| !f.masks.is_empty())
            || self.is_finished()
            || colour.is_some_and(|c| c.secondaries.is_some())
    }

    /// The layer a bypassed grade's hidden parts are selected on.
    pub(crate) fn selecting(&self) -> Option<LayerPlan> {
        if !self.secondaries.iter().any(|s| s.bypassed) {
            return None;
        }
        let on = |s: &SecondaryPlan| SecondaryPlan { bypassed: false, ..s.clone() };
        Some(LayerPlan {
            colour: self.finish.as_ref().and_then(|f| f.graded.clone()),
            secondaries: self.secondaries.iter().map(on).collect(),
            finish: None,
            ..self.clone()
        })
    }

    /// Its finishing as it is drawn. `selections`: the colour of [`LayerPlan::selecting`]. `text`:
    /// a title's picture is so many pixels to one of its frame of this height.
    pub(crate) fn finishing(
        &self,
        selections: Option<splice_render::LayerColour>,
        text: Option<(f64, u32)>,
    ) -> Option<Finish> {
        let plan = self.finish.as_deref();
        if (plan.is_none() && selections.is_none() && text.is_none()) || self.content == Content::Black {
            return None;
        }
        let none = FinishPlan::default();
        let f = plan.unwrap_or(&none);
        Some(Finish {
            sharpen: f.sharpen,
            blur: f.blur,
            grain: f.grain,
            mosaic: f.mosaic,
            glow: f.glow,
            vignette: f.vignette,
            selections,
            height: text.map_or(0.0, |(scale, height)| scale * f64::from(height)),
            alone: text.is_some(),
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::plan::{Op, Strictness, plan_frame};
    use serde_json::json;

    /// There is one list of a layer's windows. What moves a window in it (a tracker) moves what is
    /// hidden with the grade on, and with it bypassed: no second copy stays behind.
    #[test]
    fn a_window_that_is_moved_takes_what_it_hides_with_it() {
        for bypass in [false, true] {
            let window = json!({"shape": "rectangle", "x": 20, "y": 50, "width": 20, "height": 20});
            let color = json!({"exposure": 1, "grade": {"bypass": bypass},
                               "secondaries": [{"id": 3, "window": window, "correction": {"mosaic": 12}}]});
            let p = json!({"name": "s", "width": 320, "height": 180, "fps": 24,
                "media": [{"id": "m", "name": "m", "src": "m.mov", "type": "video", "duration": 2}],
                "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0,
                           "color": color}]});
            let p = splice_model::migrate::open_any(&p.to_string()).unwrap().project;
            let plan = plan_frame(&p, 0, Strictness::Monitor).unwrap();
            let Some(Op::Layer(l)) = plan.ops.first() else { panic!("no layer") };
            let mut l = l.clone();
            assert!(l.is_finished());
            let one = l.secondaries.iter_mut().find(|s| s.id == 3).expect("in the layer's list");
            one.drawn.window.as_mut().unwrap().x = 0.7;
            let from = l.selecting();
            assert_eq!(from.is_some(), bypass);
            let from = from.unwrap_or(l);
            assert!(from.colour.is_some(), "selected on the graded picture");
            let drawn = crate::secondary::drawn(&from.secondaries, None, false).expect("something is hidden");
            assert_eq!(drawn.list.len(), 1);
            assert_eq!(drawn.list[0].window.as_ref().unwrap().x, 0.7);
        }
    }
}
