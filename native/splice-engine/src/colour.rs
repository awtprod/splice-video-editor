//! A clip's colour, evaluated: the reference's grade (`color_grade.py`, `color-grade.js`) as
//! tables, its keyframes, input and look LUTs, the HDR source rules of `render_movie.py`
//! (`_hdr_grade`, `_picture_grade`) and blend modes.
//!
//! [`plan`] (pure, per frame) says which control values a layer is graded with: the clip's
//! colour at the grade keyframe before and after the frame (each evaluated as the reference does
//! at the keyframe's own time) and the eased weight between them. [`build_chain`] turns that
//! into [`splice_render::ColourChain`] tables, which the engine caches ([`ChainCache`]) because
//! they only change when the controls do.

use std::collections::HashMap;
use std::sync::Arc;

use splice_model::edit::curves::{self, Point};
use splice_model::grade::{TONE_MAX, TONE_MIN};
use splice_model::schema::{Clip, ClipColor, ClipKind, Grade, Lut as ModelLut, Media};
use splice_render::colour::{self as rc, GradeTables, HUE_SAT_SIZE, TABLE};
use splice_render::tone::{MOST_BLACKS, MOST_HIGHLIGHTS, MOST_SHADOWS, MOST_WHITES};
use splice_render::{BlendMode, ColourChain, HdrPrimaries, HdrWheels, HueCurves, SignalCurve, Tone};

/// An HDR program: what an HDR master is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Program {
    /// PQ or HLG (BT.2020 primaries and matrix).
    pub signal: SignalCurve,
}

/// How a source's picture reaches the grade.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceLight {
    /// The signal itself.
    Sdr,
    /// PQ or HLG: static primaries in light, tone mapped, the rest on the signal (the
    /// reference's order).
    Hdr,
    /// A camera's log: every primary in light, rolled off, the rest on the signal.
    Camera,
}

impl SourceLight {
    pub fn of(t: splice_media::Transfer) -> SourceLight {
        match t {
            t if t.is_hdr() => SourceLight::Hdr,
            t if t.is_camera() => SourceLight::Camera,
            _ => SourceLight::Sdr,
        }
    }
}

/// The refusals of an HDR master: curves, hue vs saturation and input LUTs of HDR and log
/// sources, any grade of an SDR clip (and its `colorMatrix` on a tagged source), adjustment
/// clips. The reference (`render_movie._picture_grade`, `_adjustment_layer`) also refuses the
/// wheels and grade keyframes of HDR sources, which Splice grades in light.
pub fn hdr_master_check(
    seq: &splice_model::Project,
    l: &crate::plan::LayerPlan,
    source: SourceLight,
    matrix_tagged: bool,
) -> Result<(), String> {
    const SDR: &str = "Export this timeline as Rec. 709.";
    if l.content == crate::plan::Content::Adjustment {
        // A bypassed adjustment without an input LUT draws nothing: the reference exports the
        // picture below it (`_adjustment_layer` returns before its HDR refusal).
        let active = l.colour.as_ref().is_some_and(|c| !(c.bypassed() && c.input.is_none()))
            || seq.clip(&l.clip).is_some_and(|c| crate::secondary::works(c));
        if active {
            return Err(format!("Adjustment clips are graded in Rec. 709 SDR. {SDR}"));
        }
        if seq.clip(&l.clip).is_some_and(|c| crate::secondary::hides(c)) {
            return Err(format!(
                "An adjustment clip hides a part of the picture in Rec. 709 SDR only. Hide it on the clips themselves. {SDR}"
            ));
        }
        return Ok(());
    }
    let found = l.colour.as_ref().map(|c| c.clip.clone()).or_else(|| seq.clip(&l.clip).cloned());
    let Some(clip) = found.as_deref() else { return Ok(()) };
    let media = clip.media_id.as_deref().and_then(|id| seq.media_by_id(id));
    let bypass = clip.color.as_ref().is_some_and(bypassed);
    let input = l.colour.as_ref().is_some_and(|c| c.input.is_some());
    if source != SourceLight::Sdr {
        let grade = clip.color.as_ref().and_then(|c| c.grade.as_ref());
        if input || (!bypass && (shaped(grade) || grade.is_some_and(Grade::has_curves))) {
            return Err(format!("Curves, hue vs saturation and input LUTs are graded in Rec. 709 SDR. {SDR}"));
        }
        return Ok(());
    }
    let matrix = matrix_tagged && media.is_some_and(|m| m.color_matrix.is_some());
    if (l.colour.is_some() && !(bypass && !input)) || crate::secondary::works(clip) || matrix {
        // (The reference does not get here with a title.)
        let what = if clip.kind == ClipKind::Title { "titles" } else { "SDR clips" };
        return Err(format!("Color grading of {what} in an HDR master is not supported. {SDR}"));
    }
    Ok(())
}

/// The legacy saturation matrix's luma weights (`color_grade.LUMA`).
pub(crate) const LUMA: [f64; 3] = [0.213, 0.715, 0.072];
/// Grade keyframe properties with their limits and defaults (`color_grade.ANIMATED`), in the
/// order the reference looks for a segment's easing (`effects_engine.GRADE_KEYS`), then Splice's own
/// ([`splice_model::grade::TONE`]).
pub const ANIMATED: [(&str, f64, f64, f64); 11] = [
    ("exposure", -4.0, 4.0, 0.0),
    ("temperature", -100.0, 100.0, 0.0),
    ("tint", -100.0, 100.0, 0.0),
    ("brightness", 0.0, 200.0, 100.0),
    ("contrast", 0.0, 200.0, 100.0),
    ("saturation", 0.0, 200.0, 100.0),
    ("highlights", TONE_MIN, TONE_MAX, 0.0),
    ("shadows", TONE_MIN, TONE_MAX, 0.0),
    ("whites", TONE_MIN, TONE_MAX, 0.0),
    ("blacks", TONE_MIN, TONE_MAX, 0.0),
    ("vibrance", TONE_MIN, TONE_MAX, 0.0),
];
/// Distinct grade keyframe times a clip may have (`color_grade.MAX_KEY_TIMES`).
pub const MAX_KEY_TIMES: usize = 16;

/// What a layer is graded with at one frame.
///
/// Its `Debug` form (which a nested sequence's cache key hashes, through the plan) holds every
/// control value at this frame, the keyframe mix, which controls are keyframed (that decides
/// what an HDR source grades before its tone map) and each LUT as a digest of its content, not
/// its samples.
#[derive(Clone, PartialEq)]
pub struct ColourPlan {
    /// The clip graded (a multicam angle's clip is made by the planner, not found in the project).
    pub clip: Arc<Clip>,
    /// The controls at the grade keyframe at or before the frame (or the clip's own).
    pub a: ClipColor,
    /// The controls at the next keyframe and the eased weight of that side (grade keyframes).
    pub b: Option<(ClipColor, f64)>,
    /// The media item's technical input LUT.
    pub input: Option<Arc<ModelLut>>,
}

impl ColourPlan {
    pub fn bypassed(&self) -> bool {
        bypassed(&self.a)
    }
}

impl std::fmt::Debug for ColourPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let side = |c: &ClipColor| {
            let lut = c.lut.as_ref().map(lut_digest);
            format!("{:?} lut {lut:?}", ClipColor { lut: None, ..c.clone() })
        };
        let keyed: Vec<&str> = ANIMATED
            .iter()
            .map(|a| a.0)
            .filter(|k| self.clip.keyframes.as_ref().is_some_and(|m| m.get(*k).is_some_and(|v| !v.is_empty())))
            .collect();
        f.debug_struct("ColourPlan")
            .field("clip", &self.clip.id)
            .field("keyed", &keyed)
            .field("a", &side(&self.a))
            .field("b", &self.b.as_ref().map(|(c, w)| (side(c), w)))
            .field("input", &self.input.as_ref().map(lut_digest))
            .finish()
    }
}

/// A content digest of a project LUT (shape, domain, samples), computed once per shared LUT.
pub fn lut_digest(l: &Arc<ModelLut>) -> u64 {
    use std::hash::{Hash, Hasher};
    type Seen = HashMap<usize, (Arc<ModelLut>, u64)>;
    static DIGESTS: std::sync::Mutex<Option<Seen>> = std::sync::Mutex::new(None);
    let key = Arc::as_ptr(l) as usize;
    let mut guard = DIGESTS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some((_, d)) = map.get(&key) {
        return *d;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (l.size, l.domain_min.map(|v| v.map(f64::to_bits)), l.domain_max.map(|v| v.map(f64::to_bits))).hash(&mut h);
    for v in &l.data {
        v.to_bits().hash(&mut h);
    }
    if let Some(c) = &l.curve {
        c.size.hash(&mut h);
        for v in &c.data {
            v.to_bits().hash(&mut h);
        }
    }
    let d = h.finish();
    if map.len() >= 64 {
        map.clear();
    }
    map.insert(key, (l.clone(), d));
    d
}

fn bypassed(c: &ClipColor) -> bool {
    c.grade.as_ref().is_some_and(|g| g.bypass == Some(true))
}

const WHEELS: [(&str, f64); 4] = [("lift", 0.0), ("gamma", 0.0), ("gain", 1.0), ("offset", 0.0)];

fn wheel(g: Option<&Grade>, name: &str) -> [f64; 4] {
    let d = WHEELS.iter().find(|w| w.0 == name).map_or(0.0, |w| w.1);
    let v = g.and_then(|g| match name {
        "lift" => g.lift,
        "gamma" => g.gamma,
        "gain" => g.gain,
        _ => g.offset,
    });
    v.unwrap_or([d; 4])
}

fn identity_curve(points: Option<&Vec<[f64; 2]>>) -> bool {
    match points {
        None => true,
        Some(p) => p.is_empty() || (p.len() == 2 && p[0] == [0.0, 0.0] && p[1] == [1.0, 1.0]),
    }
}

/// `color_grade.grade_active`: whether the wheels, pivot, curves or hue/saturation do anything.
pub fn grade_active(g: Option<&Grade>) -> bool {
    let Some(g) = g else { return false };
    if WHEELS.iter().any(|(name, d)| wheel(Some(g), name).iter().any(|v| v != d)) {
        return true;
    }
    g.pivot.unwrap_or(0.5) != 0.5 || shaped(Some(g))
}

/// Whether curves or hue vs saturation do anything (they are drawn from 0 to 1 only).
fn shaped(g: Option<&Grade>) -> bool {
    let Some(g) = g else { return false };
    let curves = g.curves.as_ref();
    if ["master", "red", "green", "blue"].iter().any(|k| !identity_curve(curves.and_then(|c| c.get(*k)))) {
        return true;
    }
    g.hue_sat.as_ref().is_some_and(|h| h.iter().any(|p| p[1] != 1.0))
}

/// `color_grade.curve_function`: a monotone cubic (Fritsch–Carlson) through the points, flat
/// beyond the ends. `None` for the identity.
pub fn curve_function(points: Option<&Vec<[f64; 2]>>) -> Option<impl Fn(f64) -> f64> {
    if identity_curve(points) {
        return None;
    }
    smooth(points?)
}

/// The curve itself, whatever it does (`None`: fewer than two points).
fn smooth(p: &[[f64; 2]]) -> Option<impl Fn(f64) -> f64 + use<>> {
    if p.len() < 2 {
        return None;
    }
    // (Points that all but lie over each other are one: a slope between them has no end.)
    let mut points: Vec<[f64; 2]> = Vec::with_capacity(p.len());
    for q in p {
        if points.last().is_none_or(|l| q[0] - l[0] > 1e-9) {
            points.push(*q);
        }
    }
    let (x, y): (Vec<f64>, Vec<f64>) = points.iter().map(|q| (q[0], q[1])).unzip();
    let n = x.len();
    let delta: Vec<f64> = (0..n - 1).map(|i| (y[i + 1] - y[i]) / (x[i + 1] - x[i])).collect();
    let mut slope = vec![0.0; n];
    if let (Some(first), Some(last)) = (delta.first(), delta.last()) {
        slope[0] = *first;
        slope[n - 1] = *last;
    }
    for i in 1..n.saturating_sub(1) {
        slope[i] = if delta[i - 1] * delta[i] <= 0.0 { 0.0 } else { (delta[i - 1] + delta[i]) / 2.0 };
    }
    for i in 0..n - 1 {
        let a = slope[i] / delta[i];
        let b = slope[i + 1] / delta[i];
        let h = a * a + b * b;
        // (Level, or as good as: the slopes over it are more than a number holds.)
        if !h.is_finite() {
            slope[i] = 0.0;
            slope[i + 1] = 0.0;
            continue;
        }
        if h > 9.0 {
            let t = 3.0 / h.sqrt();
            slope[i] = t * a * delta[i];
            slope[i + 1] = t * b * delta[i];
        }
    }
    Some(move |value: f64| {
        if value <= x[0] {
            return y[0];
        }
        if value >= x[n - 1] {
            return y[n - 1];
        }
        let mut i = 0;
        while value > x[i + 1] {
            i += 1;
        }
        let h = x[i + 1] - x[i];
        let t = (value - x[i]) / h;
        let t2 = t * t;
        let t3 = t2 * t;
        (2.0 * t3 - 3.0 * t2 + 1.0) * y[i]
            + (t3 - 2.0 * t2 + t) * h * slope[i]
            + (-2.0 * t3 + 3.0 * t2) * y[i + 1]
            + (t3 - t2) * h * slope[i + 1]
    })
}

/// Exposure and white balance gains (`color_grade.gains`).
pub fn gains(c: &ClipColor) -> [f64; 3] {
    let v = |x: Option<f64>| x.filter(|v| v.is_finite()).unwrap_or(0.0);
    let exposure = v(c.exposure).clamp(-4.0, 4.0);
    let temperature = v(c.temperature).clamp(-100.0, 100.0) / 100.0;
    let tint = v(c.tint).clamp(-100.0, 100.0) / 100.0;
    let gain = 2f64.powf(exposure);
    [
        gain * (1.0 + 0.35 * temperature - 0.1 * tint),
        gain * (1.0 + 0.2 * tint),
        gain * (1.0 - 0.35 * temperature - 0.1 * tint),
    ]
}

/// Brightness, contrast and saturation as factors, clamped to 0..3 (`color_grade._legacy`).
pub fn legacy(c: &ClipColor) -> (f64, f64, f64) {
    let v = |x: Option<f64>| (x.filter(|v| v.is_finite()).unwrap_or(100.0) / 100.0).clamp(0.0, 3.0);
    (v(c.brightness), v(c.contrast), v(c.saturation))
}

/// `color_grade.hue_of`.
pub fn hue_of(r: f64, g: f64, b: f64) -> f64 {
    let high = r.max(g).max(b);
    let low = r.min(g).min(b);
    let d = high - low;
    if d <= 0.0 {
        return 0.0;
    }
    let h = if high == r {
        (g - b) / d
    } else if high == g {
        2.0 + (b - r) / d
    } else {
        4.0 + (r - g) / d
    } / 6.0;
    if h < 0.0 { h + 1.0 } else { h }
}

fn hue_sat_function(points: Option<&Vec<[f64; 2]>>) -> Option<Box<dyn Fn(f64) -> f64>> {
    round(points.filter(|p| p.iter().any(|q| q[1] != 1.0))?)
}

/// A curve over the hues: straight from point to point, and from the last round to the first
/// (`None`: no points).
fn round(points: &[[f64; 2]]) -> Option<Box<dyn Fn(f64) -> f64>> {
    let p = points.to_vec();
    if p.is_empty() {
        return None;
    }
    if p.len() == 1 {
        let v = p[0][1];
        return Some(Box::new(move |_| v));
    }
    Some(Box::new(move |hue: f64| {
        let n = p.len();
        for i in 0..n {
            let a = p[i];
            let b = p[(i + 1) % n];
            let span = if i == n - 1 { b[0] + 1.0 - a[0] } else { b[0] - a[0] };
            let mut offset = hue - a[0];
            if offset < 0.0 {
                offset += 1.0;
            }
            if offset <= span {
                return a[1] + (b[1] - a[1]) * offset / span;
            }
        }
        p[0][1]
    }))
}

/// One of [`splice_model::grade::CURVES`] as it is drawn and shown (`None`: it changes nothing).
pub fn grade_curve(c: &splice_model::grade::Curve, points: &[[f64; 2]]) -> Option<Box<dyn Fn(f64) -> f64>> {
    match points {
        _ if !c.works(points) => None,
        _ if c.is_hue => round(points),
        [one] => {
            let v = one[1];
            Some(Box::new(move |_| v))
        }
        _ => smooth(points).map(|f| Box::new(f) as Box<dyn Fn(f64) -> f64>),
    }
}

/// The curves beside hue against saturation (`None`: they change nothing).
fn hue_curves(g: Option<&Grade>) -> Option<HueCurves> {
    let g = g.filter(|g| g.has_curves())?;
    let made = |c: &splice_model::grade::Curve| {
        let f = g.curve(c.field).and_then(|p| grade_curve(c, p));
        table(|v| f.as_ref().map_or(c.neutral, |f| f(v)))
    };
    let [turn, brightness, by_brightness, by_saturation] = splice_model::grade::CURVES.each_ref().map(made);
    Some(HueCurves { turn, brightness, by_brightness, by_saturation })
}

/// Tone and vibrance (`None`: neutral). `gains`: the exposure and white balance the signal still
/// gets ([`Tone::gains`]).
fn tone(c: &ClipColor, gains: [f64; 3]) -> Option<Tone> {
    let v = |x: Option<f64>| x.filter(|v| v.is_finite()).unwrap_or(0.0).clamp(TONE_MIN, TONE_MAX) as f32 / 100.0;
    let (highlights, vibrance) = (v(c.highlights), v(c.vibrance));
    let (down, up) = MOST_HIGHLIGHTS;
    let t = Tone {
        gains: gains.map(|g| g as f32),
        fit: 1.0,
        most: splice_render::tone::NO_END,
        blacks: v(c.blacks) * MOST_BLACKS,
        shadows: v(c.shadows) * MOST_SHADOWS,
        highlights: highlights * if highlights < 0.0 { down } else { up },
        whites: v(c.whites) * MOST_WHITES,
        // (Down it stops short: the last tenth is the saturation's.)
        vibrance: vibrance * if vibrance < 0.0 { 0.9 } else { 1.0 },
    };
    (!t.is_neutral()).then_some(t)
}

/// Whether a clip has any of that at some time ([`ColourChain::more`]).
fn has_more(clip: &Clip) -> bool {
    let colour = clip.color.as_ref();
    let keyed = |(name, _): (&str, _)| counted(clip, name).is_some_and(|l| !l.is_empty());
    colour.is_some_and(|c| c.has_tone() || c.grade.as_ref().is_some_and(Grade::has_curves))
        || splice_model::grade::TONE.into_iter().any(keyed)
}

fn clamp01(v: f64) -> f64 {
    v.clamp(0.0, 1.0)
}

fn table(f: impl Fn(f64) -> f64) -> Vec<f32> {
    (0..TABLE).map(|i| f(i as f64 / (TABLE - 1) as f64) as f32).collect()
}

/// The reference's tables for one set of control values (`color_grade.tables`).
pub fn grade_tables(c: &ClipColor) -> GradeTables {
    // A bypassed grade's wheels and curves are off (the caller skips a bypassed clip's grade).
    let grade = c.grade.as_ref().filter(|g| g.bypass != Some(true));
    let (brightness, contrast, saturation) = legacy(c);
    let pivot = grade.and_then(|g| g.pivot).unwrap_or(0.5);
    let gain = gains(c);
    let lift = wheel(grade, "lift");
    let gamma = wheel(grade, "gamma");
    let gain_wheel = wheel(grade, "gain");
    let offset = wheel(grade, "offset");
    let curves = grade.and_then(|g| g.curves.as_ref());
    let curve = |k: &str| curve_function(curves.and_then(|c| c.get(k)));
    let master = curve("master");
    let channels = [curve("red"), curve("green"), curve("blue")];
    let active = grade_active(grade);
    // The tables end at 1. A picture made darker and then lifted by its tone is over that before
    // the gains here, and is not to be cut for it: the tables then end at `reach`. That is where the
    // tone and vibrance put what these tables cut without them (`cut_at`), and no further: a tone
    // brings back nothing that brightness, contrast or the file's end cut off.
    let mut tone = tone(c, gain);
    let pre_at = |v: f64| f64::max(v * brightness, (v * brightness - pivot) * contrast + pivot);
    // The way back through `pre`: before its contrast, and before its brightness. `cut_at`: the
    // largest value that is under `end` all the way through it.
    let soft = |end: f64| if contrast > 0.0 { (end - pivot) / contrast + pivot } else { f64::INFINITY };
    let dark = |v: f64| if brightness > 0.0 { v / brightness } else { f64::INFINITY };
    let cut_at = |end: f64| end.min(dark(end)).min(dark(soft(end))).max(0.0);
    let reach = tone.as_mut().map_or(1.0, |t| {
        let white = cut_at(1.0);
        let lifted = gain.iter().map(|g| f64::from(t.curve((white * g) as f32)) / g).fold(0.0, f64::max);
        let reach = lifted.max(pre_at(lifted)).max(1.0);
        let most = cut_at(reach);
        // Vibrance up strengthens the brightest channel; down it draws a channel to the luma, and
        // one that white balance made weak is under it: by its small gain that is a lot here.
        let vibrance = f64::from(t.vibrance);
        let luma: f64 = LUMA.iter().zip(gain).map(|(l, g)| l * g).sum();
        let drawn = |g: &f64| 1.0 - vibrance.min(0.0) * (luma / g - 1.0);
        let vivid = 1.0 + splice_render::tone::MOST_VIBRANT * vibrance.max(0.0);
        let vivid = most * gain.iter().map(drawn).fold(vivid, f64::max);
        // (Over the last of these every channel is white, also where `pre` darkens it.)
        let white = gain.iter().fold(1.0, |r, g| f64::max(r, 1.0 / g));
        let whole = white.max(soft(white)).max(dark(soft(white)));
        let reach = reach.max(vivid).max(pre_at(vivid)).min(whole);
        (t.most, t.fit) = (most as f32, (1.0 / reach) as f32);
        reach
    });
    let cut = |v: f64| v.clamp(0.0, reach);
    let pre = ((brightness, contrast) != (1.0, 1.0))
        .then(|| table(|v| cut((cut(v * reach * brightness) - pivot) * contrast + pivot) / reach));
    let post_for = |ch: usize| -> Option<Vec<f32>> {
        let g = gain[ch];
        if !active && g == 1.0 && reach == 1.0 {
            return None;
        }
        let l = lift[ch] + lift[3];
        let gm = 2f64.powf(-(gamma[ch] + gamma[3]));
        let k = gain_wheel[ch] * gain_wheel[3];
        let o = offset[ch] + offset[3];
        let curve = channels[ch].as_ref();
        let master = master.as_ref();
        Some(table(|value| {
            let mut v = clamp01(value * reach * g);
            if !active {
                return v;
            }
            v = k * ((v + o) + l * (1.0 - (v + o)));
            v = if v > 0.0 { v.powf(gm) } else { v };
            v = clamp01(v);
            if let Some(m) = master {
                v = m(v);
            }
            if let Some(c) = curve {
                v = c(v);
            }
            clamp01(v)
        }))
    };
    let posts = [post_for(0), post_for(1), post_for(2)];
    let post = if posts.iter().all(Option::is_none) {
        None
    } else {
        let [r, g, b] = posts;
        let ident = || table(clamp01);
        Some([r.unwrap_or_else(ident), g.unwrap_or_else(ident), b.unwrap_or_else(ident)])
    };
    let matrix = (saturation != 1.0).then(|| saturation_matrix(saturation));
    let hue_sat = hue_sat_function(grade.and_then(|g| g.hue_sat.as_ref())).map(|f| {
        let n = HUE_SAT_SIZE as usize;
        let mut out = Vec::with_capacity(n * n * n * 3);
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    let (rr, gg, bb) =
                        (r as f64 / (n - 1) as f64, g as f64 / (n - 1) as f64, b as f64 / (n - 1) as f64);
                    let y = 0.2126 * rr + 0.7152 * gg + 0.0722 * bb;
                    let s = f(hue_of(rr, gg, bb));
                    out.extend([rr, gg, bb].map(|v| clamp01(y + (v - y) * s) as f32));
                }
            }
        }
        out
    });
    GradeTables { tone, pre, matrix, post, hue_sat, hue_curves: hue_curves(grade) }
}

pub(crate) fn saturation_matrix(s: f64) -> [[f32; 3]; 3] {
    let mut m = [[0f32; 3]; 3];
    for (r, row) in m.iter_mut().enumerate() {
        for (c, v) in row.iter_mut().enumerate() {
            *v = (s * f64::from(u8::from(r == c)) + (1.0 - s) * LUMA[c]) as f32;
        }
    }
    m
}

/// A model LUT as the compositor reads it: a 1D file's full curve when it has one (the export
/// applies the curve with `lut1d`, `color_grade.look_filter`), else its lattice.
pub fn render_lut(l: &ModelLut) -> rc::Lut {
    let dmin = l.domain_min.unwrap_or([0.0; 3]).map(|v| v as f32);
    let dmax = l.domain_max.unwrap_or([1.0; 3]).map(|v| v as f32);
    match &l.curve {
        Some(c) => rc::Lut {
            kind: rc::LutKind::Curve,
            size: c.size,
            data: c.data.iter().map(|&v| v as f32).collect(),
            domain_min: dmin,
            domain_max: dmax,
        },
        None => rc::Lut {
            kind: rc::LutKind::Lattice,
            size: l.size,
            data: l.data.iter().map(|&v| v as f32).collect(),
            domain_min: dmin,
            domain_max: dmax,
        },
    }
}

/// Whether a clip's picture is graded at all (`render_movie._has_color_work`, with the input
/// LUT of the media it reads through); its secondary corrections are not the grade's.
pub fn has_colour_work(clip: &Clip, input: bool) -> bool {
    let Some(c) = &clip.color else { return input || !key_times(clip).is_empty() };
    let legacy = [c.brightness, c.contrast, c.saturation].iter().any(|v| v.is_some_and(|v| v != 100.0))
        || [c.exposure, c.temperature, c.tint].iter().any(|v| v.is_some_and(|v| v != 0.0))
        || c.has_tone();
    let look = c.lut.is_some() && c.lut_intensity.is_none_or(|i| i != 0.0);
    let curves = c.grade.as_ref().is_some_and(Grade::has_curves);
    legacy || look || curves || grade_active(c.grade.as_ref()) || !key_times(clip).is_empty() || bypassed(c) || input
}

/// The keyframes of a grade property that count. Splice's own controls with none but neutral ones
/// change nothing, and so not when the other controls' keyframes are mixed either.
fn counted<'a>(clip: &'a Clip, name: &str) -> Option<&'a Vec<splice_model::schema::Keyframe>> {
    let list = clip.keyframes.as_ref()?.get(name)?;
    let own = splice_model::grade::TONE.iter().any(|t| t.0 == name);
    (!own || list.iter().any(|k| k.value != 0.0)).then_some(list)
}

/// Clip-local times of the clip's grade keyframes (`color_grade.key_times`), sorted, distinct.
pub fn key_times(clip: &Clip) -> Vec<f64> {
    let mut times: Vec<f64> = ANIMATED
        .iter()
        .filter_map(|(name, ..)| counted(clip, name))
        .flatten()
        .map(|p| p.time.as_secs_f64())
        .filter(|t| t.is_finite())
        .collect();
    times.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    times.dedup();
    times
}

fn ordered(clip: &Clip, name: &str) -> Vec<Point> {
    clip.keyframes
        .as_ref()
        .and_then(|k| k.get(name))
        .map(|v| curves::ordered(&v.iter().map(Point::of).collect::<Vec<_>>()))
        .unwrap_or_default()
}

/// `color_grade._value_at`: linear between keys (the easing is in the mix, not here).
fn value_at(points: &[Point], local: f64, base: f64) -> f64 {
    let Some(first) = points.first() else { return base };
    if local <= first.time {
        return first.value;
    }
    for w in points.windows(2) {
        if local <= w[1].time {
            return w[0].value + (w[1].value - w[0].value) * (local - w[0].time) / (w[1].time - w[0].time);
        }
    }
    points[points.len() - 1].value
}

/// (They are planned by themselves, [`crate::secondary`]: the tables do not depend on them.)
fn without_secondaries(c: ClipColor) -> ClipColor {
    ClipColor { secondaries: None, ..c }
}

/// The clip's controls at a keyframe time (`color_grade.color_at`).
pub fn colour_at(clip: &Clip, local: f64) -> ClipColor {
    let mut c = without_secondaries(clip.color.clone().unwrap_or_default());
    for (name, low, high, base) in ANIMATED {
        let p = ordered(clip, name);
        if p.is_empty() {
            continue;
        }
        let field = match name {
            "exposure" => &mut c.exposure,
            "temperature" => &mut c.temperature,
            "tint" => &mut c.tint,
            "brightness" => &mut c.brightness,
            "contrast" => &mut c.contrast,
            "saturation" => &mut c.saturation,
            tone => c.tone_mut(tone).expect("one of the tone's"),
        };
        let own = field.filter(|v| v.is_finite()).unwrap_or(base);
        *field = Some(value_at(&p, local, own).clamp(low, high));
    }
    c
}

/// The eased weight of a grade segment starting at key time `start` at fraction `u`: the easing
/// of the first grade property with a key at `start` and one after it
/// (`effects_engine.grade_segment_kind`), as the model's keyframe curves evaluate it.
fn segment_weight(clip: &Clip, start: f64, u: f64) -> f64 {
    for (name, ..) in ANIMATED {
        let p = if counted(clip, name).is_some() { ordered(clip, name) } else { Vec::new() };
        if let Some(i) = p.iter().position(|q| q.time == start)
            && i + 1 < p.len()
        {
            let a = Point { time: 0.0, value: 0.0, ..p[i].clone() };
            let b = Point { time: 1.0, value: 1.0, ..p[i + 1].clone() };
            return curves::curve_value_ordered(&[a, b], u, 0.0);
        }
    }
    u
}

/// What a clip is graded with at clip-local time `local` (`None`: no colour work). `media` is
/// every item the clip reads through (the first input LUT found, from the item it names up to
/// its root, is used).
pub fn plan(clip: &Arc<Clip>, media: &[&Media], local: f64) -> Option<ColourPlan> {
    let input = match splice_model::input_color::input_of(media.iter().copied()) {
        Some(splice_model::input_color::Input::Lut(l)) => Some(l.clone()),
        _ => None,
    };
    if !has_colour_work(clip, input.is_some()) {
        return None;
    }
    let own = without_secondaries(clip.color.clone().unwrap_or_default());
    if bypassed(&own) {
        return Some(ColourPlan { clip: clip.clone(), a: own, b: None, input });
    }
    let times = key_times(clip);
    let (a, b) = match times.as_slice() {
        // (With the neutral keyframes that are not counted.)
        [] => (colour_at(clip, local), None),
        [t] => (colour_at(clip, *t), None),
        _ => {
            if local <= times[0] {
                (colour_at(clip, times[0]), None)
            } else if let Some(i) = times.iter().position(|&t| local < t) {
                let (ta, tb) = (times[i - 1], times[i]);
                let u = (local - ta) / (tb - ta);
                let w = segment_weight(clip, ta, u);
                (colour_at(clip, ta), (w > 0.0).then(|| (colour_at(clip, tb), w)))
            } else {
                (colour_at(clip, times[times.len() - 1]), None)
            }
        }
    };
    Some(ColourPlan { clip: clip.clone(), a, b, input })
}

/// The input LUT alone of what a clip plays (`None`: it has none): a source shown ungraded.
pub fn plan_input(clip: &Clip, media: &[&Media]) -> Option<ColourPlan> {
    plan(&Arc::new(Clip { color: None, keyframes: None, ..clip.clone() }), media, 0.0)
}

/// A clip's blend mode (`effects.blend`; effects bypassed: normal).
pub fn blend_mode(clip: &Clip) -> BlendMode {
    clip.effects
        .as_ref()
        .filter(|e| e.bypass != Some(true))
        .and_then(|e| e.blend.as_deref())
        .and_then(BlendMode::parse)
        .unwrap_or_default()
}

/// The reference's primary grade of an HDR source before its tone map: its static (not
/// keyframed) brightness, contrast, saturation, exposure and white balance
/// (`render_movie._hdr_static_color`, `_hdr_grade` with an SDR delivery). With Splice's tone and
/// vibrance, keyframed or not: they are to have what the tone map takes away.
pub fn hdr_primaries(clip: &Clip, c: &ClipColor) -> Option<HdrPrimaries> {
    if bypassed(c) {
        return None;
    }
    let keyed = |k: &str| clip.keyframes.as_ref().is_some_and(|m| m.get(k).is_some_and(|v| !v.is_empty()));
    let pick = |k: &str, v: Option<f64>| if keyed(k) { None } else { v };
    let s = ClipColor {
        brightness: pick("brightness", c.brightness),
        contrast: pick("contrast", c.contrast),
        saturation: pick("saturation", c.saturation),
        exposure: pick("exposure", c.exposure),
        temperature: pick("temperature", c.temperature),
        tint: pick("tint", c.tint),
        ..Default::default()
    };
    let (b, k, sat) = legacy(&s);
    let g = gains(&s);
    // (An exposure with keyframes comes after the tone map.)
    let tone = tone(c, gains(&without_static_primaries(clip, c)));
    if (b, k, sat) == (1.0, 1.0, 1.0) && g == [1.0; 3] && tone.is_none() {
        return None;
    }
    let slope_offset = ((b, k) != (1.0, 1.0)).then_some([(b * k) as f32, ((1.0 - k) * 0.5) as f32]);
    Some(HdrPrimaries {
        slope_offset,
        saturation: (sat != 1.0).then(|| saturation_matrix(sat)),
        gains: g.map(|v| v as f32),
        tone,
    })
}

/// Every primary at one set of control values, in light: a source whose light the engine holds
/// (a camera's log, or any HDR source in an HDR program).
fn light_primaries(c: &ClipColor) -> HdrPrimaries {
    if bypassed(c) {
        return HdrPrimaries::NEUTRAL;
    }
    let (b, k, sat) = legacy(c);
    let pivot = c.grade.as_ref().and_then(|g| g.pivot).unwrap_or(0.5);
    HdrPrimaries {
        slope_offset: ((b, k) != (1.0, 1.0)).then_some([(b * k) as f32, ((1.0 - k) * pivot) as f32]),
        saturation: (sat != 1.0).then(|| saturation_matrix(sat)),
        gains: gains(c).map(|v| v as f32),
        tone: tone(c, [1.0; 3]),
    }
}

/// The primaries of both keyframes for [`ColourChain::hdr`] and [`ColourChain::hdr_next`].
fn light_pair(p: &ColourPlan) -> (Option<HdrPrimaries>, Option<HdrPrimaries>) {
    pair(p, light_primaries)
}

fn pair(p: &ColourPlan, of: impl Fn(&ClipColor) -> HdrPrimaries) -> (Option<HdrPrimaries>, Option<HdrPrimaries>) {
    let a = of(&p.a);
    match p.b.as_ref().map(|(b, _)| of(b)) {
        Some(b) if b != a => (Some(a), Some(b)),
        _ => ((a != HdrPrimaries::NEUTRAL).then_some(a), None),
    }
}

/// The wheels for an HDR program (`None`: neutral).
pub(crate) fn hdr_wheels(g: Option<&Grade>) -> Option<HdrWheels> {
    if WHEELS.iter().all(|(name, d)| wheel(g, name).iter().all(|v| v == d)) {
        return None;
    }
    let (lift, gamma, gain, offset) = (wheel(g, "lift"), wheel(g, "gamma"), wheel(g, "gain"), wheel(g, "offset"));
    let rgb = |f: &dyn Fn(usize) -> f64| [0, 1, 2].map(|c| f(c) as f32);
    Some(HdrWheels {
        lift: rgb(&|c| lift[c] + lift[3]),
        power: rgb(&|c| 2f64.powf(-(gamma[c] + gamma[3]))),
        gain: rgb(&|c| gain[c] * gain[3]),
        offset: rgb(&|c| offset[c] + offset[3]),
    })
}

/// Removes the static primaries and the tone from an HDR source's grade (they run before the tone
/// map; the keyframed primaries run after it, with the rest of the grade).
fn without_static_primaries(clip: &Clip, c: &ClipColor) -> ClipColor {
    let keyed = |k: &str| clip.keyframes.as_ref().is_some_and(|m| m.get(k).is_some_and(|v| !v.is_empty()));
    let keep = |k: &str, v: Option<f64>| if keyed(k) { v } else { None };
    ClipColor {
        brightness: keep("brightness", c.brightness),
        contrast: keep("contrast", c.contrast),
        saturation: keep("saturation", c.saturation),
        exposure: keep("exposure", c.exposure),
        temperature: keep("temperature", c.temperature),
        tint: keep("tint", c.tint),
        highlights: None,
        shadows: None,
        whites: None,
        blacks: None,
        vibrance: None,
        ..c.clone()
    }
}

/// The compositor's chain for a plan on an SDR timeline: an HDR source's static primaries run
/// before its tone map, all of a log source's before its roll-off. LUTs are converted once per
/// model LUT by `luts`.
pub fn build_chain(
    clip: &Clip,
    p: &ColourPlan,
    source: SourceLight,
    luts: &mut LutCache,
) -> Result<ColourChain, String> {
    let input = p.input.as_ref().map(|l| luts.get(l)).transpose()?;
    if p.bypassed() {
        // The grade and the look are off; the input LUT still applies, then the clamp.
        return Ok(ColourChain { clamp: input.is_some(), input, ..Default::default() });
    }
    let side = |c: &ClipColor| match source {
        SourceLight::Sdr => c.clone(),
        SourceLight::Hdr => without_static_primaries(clip, c),
        SourceLight::Camera => ClipColor {
            grade: c.grade.clone(),
            lut: c.lut.clone(),
            lut_intensity: c.lut_intensity,
            ..Default::default()
        },
    };
    let a = side(&p.a);
    let look = match (&a.lut, a.lut_intensity) {
        (Some(l), i) => {
            let i = i.unwrap_or(100.0);
            if !(0.0..=100.0).contains(&i) {
                return Err("Invalid LUT intensity".into());
            }
            (i > 0.0).then(|| luts.get(l).map(|l| (l, (i / 100.0) as f32))).transpose()?
        }
        _ => None,
    };
    let (hdr, hdr_next) = match source {
        SourceLight::Sdr => (None, None),
        SourceLight::Hdr => pair(p, |c| hdr_primaries(clip, c).unwrap_or(HdrPrimaries::NEUTRAL)),
        SourceLight::Camera => light_pair(p),
    };
    let chain = ColourChain {
        hdr,
        hdr_next,
        wheels: None,
        input,
        grade: grade_tables(&a),
        // A log source's keyframes are all in its primaries.
        next: p.b.as_ref().filter(|_| source != SourceLight::Camera).map(|(b, _)| grade_tables(&side(b))),
        moves: moves(clip, source),
        more: has_more(clip),
        look,
        clamp: true,
    };
    Ok(chain)
}

/// Whether the clip's grade goes from keyframe to keyframe ([`ColourChain::moves`]).
fn moves(clip: &Clip, source: SourceLight) -> bool {
    source != SourceLight::Camera && key_times(clip).len() > 1
}

/// Model LUTs converted for the compositor, by identity of the model's shared LUT (the `Arc` is
/// kept so its address is not reused while cached).
#[derive(Default)]
pub struct LutCache {
    entries: HashMap<usize, (Arc<ModelLut>, Arc<rc::Lut>)>,
}

impl LutCache {
    pub fn get(&mut self, l: &Arc<ModelLut>) -> Result<Arc<rc::Lut>, String> {
        let key = Arc::as_ptr(l) as usize;
        if let Some((_, r)) = self.entries.get(&key) {
            return Ok(r.clone());
        }
        let r = render_lut(l);
        if !r.valid() {
            return Err("Invalid LUT".into());
        }
        if r.data.iter().any(|v| !(-4.0..=4.0).contains(v)) {
            return Err("Invalid 3D LUT sample".into());
        }
        let r = Arc::new(r);
        if self.entries.len() >= 32 {
            self.entries.clear();
        }
        self.entries.insert(key, (l.clone(), r.clone()));
        Ok(r)
    }
}

/// Chains by what shapes them, so a grade's tables are built once.
#[derive(Default)]
pub struct ChainCache {
    /// (With the LUTs their keys name by address, so none is reused while they are kept.)
    chains: HashMap<String, (Arc<ColourChain>, Vec<Arc<ModelLut>>)>,
    pub luts: LutCache,
}

impl ChainCache {
    /// The chain of a layer (built on first use).
    pub fn chain(&mut self, clip: &Clip, p: &ColourPlan, source: SourceLight) -> Result<Arc<ColourChain>, String> {
        let key = signature(clip, p, source);
        if let Some((c, _)) = self.chains.get(&key) {
            return Ok(c.clone());
        }
        let c = Arc::new(build_chain(clip, p, source, &mut self.luts)?);
        if self.chains.len() >= 256 {
            self.chains.clear();
        }
        self.chains.insert(key, (c.clone(), named_luts(p)));
        Ok(c)
    }

    pub fn clear(&mut self) {
        self.chains.clear();
        self.luts = LutCache::default();
    }

    /// An HDR or log source's chain in an HDR master (`render_movie._hdr_grade` keeping HDR):
    /// its primaries (keyframed or not) and wheels on light and its LUT with the headroom kept;
    /// the rest is refused by [`hdr_master_check`].
    pub fn hdr_master_chain(&mut self, clip: &Clip, p: &ColourPlan) -> Result<Option<Arc<ColourChain>>, String> {
        if p.bypassed() {
            return Ok(None);
        }
        let key = format!("hdr-master#{}", signature(clip, p, SourceLight::Hdr));
        if let Some((c, _)) = self.chains.get(&key) {
            return Ok(Some(c.clone()));
        }
        let look = match (&p.a.lut, p.a.lut_intensity) {
            (Some(l), i) => {
                let i = i.unwrap_or(100.0);
                (i > 0.0).then(|| self.luts.get(l).map(|l| (l, (i / 100.0) as f32))).transpose()?
            }
            _ => None,
        };
        let (hdr, hdr_next) = light_pair(p);
        let wheels = hdr_wheels(p.a.grade.as_ref());
        let chain =
            ColourChain { hdr, hdr_next, wheels, look, clamp: false, more: has_more(clip), ..Default::default() };
        if chain.is_identity() {
            return Ok(None);
        }
        let c = Arc::new(chain);
        if self.chains.len() >= 256 {
            self.chains.clear();
        }
        self.chains.insert(key, (c.clone(), named_luts(p)));
        Ok(Some(c))
    }
}

/// The LUTs a signature names.
fn named_luts(p: &ColourPlan) -> Vec<Arc<ModelLut>> {
    let next = p.b.as_ref().and_then(|(b, _)| b.lut.as_ref());
    [p.a.lut.as_ref(), next, p.input.as_ref()].into_iter().flatten().cloned().collect()
}

/// What shapes a chain: the control values (LUTs by identity, not content) and the HDR rule.
fn signature(clip: &Clip, p: &ColourPlan, source: SourceLight) -> String {
    let strip = |c: &ClipColor| {
        let lut = c.lut.as_ref().map_or(0, |l| Arc::as_ptr(l) as usize);
        let c = ClipColor { lut: None, extra: Default::default(), ..c.clone() };
        format!("{}|{lut}", serde_json::to_string(&c).unwrap_or_default())
    };
    let keyed: Vec<&str> = if source == SourceLight::Hdr {
        ANIMATED
            .iter()
            .map(|a| a.0)
            .filter(|k| clip.keyframes.as_ref().is_some_and(|m| m.get(*k).is_some_and(|v| !v.is_empty())))
            .collect()
    } else {
        Vec::new()
    };
    format!(
        "{}#{}#{}#{source:?}#{keyed:?}#{}",
        strip(&p.a),
        p.b.as_ref().map(|(b, _)| strip(b)).unwrap_or_default(),
        p.input.as_ref().map_or(0, |l| Arc::as_ptr(l) as usize),
        moves(clip, source)
    )
}
