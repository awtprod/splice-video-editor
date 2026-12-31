//! What a clip's grade has beyond the reference application's: tone (highlights, shadows, whites,
//! blacks), vibrance, and the curves beside hue against saturation.
//!
//! They are kept where the reference keeps its own grade (`color`, `color.grade`), which it leaves
//! as it finds it. Keyframes of tone and vibrance are the clip's, beside those of the exposure and
//! under the names below. The reference's export refuses names it does not know, so a project in its
//! form has them in `color.toneKeyframes` ([`crate::migrate`]), as the secondary corrections'.

use serde_json::Value;

use crate::js::{array, finite, get, nullish, plain_object};
use crate::schema::{ClipColor, Grade};
use crate::validate::features;

/// Tone and vibrance: (field and keyframe name, label). Each is [`TONE_MIN`] to [`TONE_MAX`], and
/// changes nothing at 0.
pub const TONE: [(&str, &str); 5] = [
    ("highlights", "Highlights"),
    ("shadows", "Shadows"),
    ("whites", "Whites"),
    ("blacks", "Blacks"),
    ("vibrance", "Vibrance"),
];
/// The least a tone or vibrance is.
pub const TONE_MIN: f64 = -100.0;
/// The most.
pub const TONE_MAX: f64 = 100.0;
/// Where a project in the reference's form keeps their keyframes.
pub const REFERENCE_KEYS: &str = "toneKeyframes";
/// Points of a curve, and distinct times of a clip's grade keyframes, at most (the reference's).
pub const MAX_POINTS: usize = 16;

/// A curve of the grade that reads a hue, brightness or saturation.
#[derive(Debug, PartialEq)]
pub struct Curve {
    /// Its field in [`Grade`].
    pub field: &'static str,
    /// What it is called.
    pub name: &'static str,
    /// What its x is; a hue goes once round (0 red, 1/3 green, 2/3 blue), the others are 0 to 1.
    pub reads: &'static str,
    /// It reads a hue, and goes round.
    pub is_hue: bool,
    /// What its y is.
    pub changes: &'static str,
    /// The least y.
    pub low: f64,
    /// The greatest y.
    pub high: f64,
    /// The y that changes nothing.
    pub neutral: f64,
}

/// The curves Splice has beside hue against saturation.
pub const CURVES: [Curve; 4] = [
    Curve {
        field: "hueHue",
        name: "Hue vs hue",
        reads: "hue",
        is_hue: true,
        changes: "degrees",
        low: -180.0,
        high: 180.0,
        neutral: 0.0,
    },
    Curve {
        field: "hueBrightness",
        name: "Hue vs brightness",
        reads: "hue",
        is_hue: true,
        changes: "brightness factor",
        low: 0.0,
        high: 2.0,
        neutral: 1.0,
    },
    Curve {
        field: "brightnessSat",
        name: "Brightness vs saturation",
        reads: "brightness",
        is_hue: false,
        changes: "saturation factor",
        low: 0.0,
        high: 2.0,
        neutral: 1.0,
    },
    Curve {
        field: "satSat",
        name: "Saturation vs saturation",
        reads: "saturation",
        is_hue: false,
        changes: "saturation factor",
        low: 0.0,
        high: 2.0,
        neutral: 1.0,
    },
];

impl Curve {
    /// The curve of a field of [`Grade`].
    pub fn of(field: &str) -> Option<&'static Curve> {
        CURVES.iter().find(|c| c.field == field)
    }

    /// Whether these points change anything.
    pub fn works(&self, points: &[[f64; 2]]) -> bool {
        points.iter().any(|p| p[1] != self.neutral)
    }
}

impl Grade {
    /// The points of one of [`CURVES`].
    pub fn curve(&self, field: &str) -> Option<&Vec<[f64; 2]>> {
        match field {
            "hueHue" => self.hue_hue.as_ref(),
            "hueBrightness" => self.hue_brightness.as_ref(),
            "brightnessSat" => self.brightness_sat.as_ref(),
            "satSat" => self.sat_sat.as_ref(),
            _ => None,
        }
    }

    /// As [`Grade::curve`], to change (`None`: no such curve).
    pub fn curve_mut(&mut self, field: &str) -> Option<&mut Option<Vec<[f64; 2]>>> {
        Some(match field {
            "hueHue" => &mut self.hue_hue,
            "hueBrightness" => &mut self.hue_brightness,
            "brightnessSat" => &mut self.brightness_sat,
            "satSat" => &mut self.sat_sat,
            _ => return None,
        })
    }

    /// Whether one of [`CURVES`] changes anything.
    pub fn has_curves(&self) -> bool {
        CURVES.iter().any(|c| self.curve(c.field).is_some_and(|p| c.works(p)))
    }
}

impl ClipColor {
    /// One of [`TONE`].
    pub fn tone(&self, field: &str) -> Option<f64> {
        *self.clone().tone_mut(field)?
    }

    /// As [`ClipColor::tone`], to change (`None`: no such control).
    pub fn tone_mut(&mut self, field: &str) -> Option<&mut Option<f64>> {
        Some(match field {
            "highlights" => &mut self.highlights,
            "shadows" => &mut self.shadows,
            "whites" => &mut self.whites,
            "blacks" => &mut self.blacks,
            "vibrance" => &mut self.vibrance,
            _ => return None,
        })
    }

    /// Whether a tone or vibrance is set to something.
    pub fn has_tone(&self) -> bool {
        [self.highlights, self.shadows, self.whites, self.blacks, self.vibrance]
            .iter()
            .any(|v| v.is_some_and(|v| v != 0.0))
    }
}

/// Whether a keyframe list is a tone's or vibrance's.
pub fn is_key(name: &str) -> bool {
    TONE.iter().any(|t| t.0 == name)
}

fn listed(names: &[&str]) -> String {
    match names.split_last() {
        Some((last, first)) if !first.is_empty() => format!("{} and {last}", first.join(", ")),
        _ => names.concat(),
    }
}

/// What an exchange report says of these parts of a clip's colour (in the reference's form), after
/// the clip's name. `None`: it has none.
pub fn not_carried(color: &Value) -> Option<String> {
    let keys = get(color, REFERENCE_KEYS).and_then(|k| plain_object(Some(k)));
    let keyed = |f: &str| keys.and_then(|k| array(k.get(f))).is_some_and(|l| !l.is_empty());
    let set = |f: &str| finite(get(color, f)).is_some_and(|v| v != 0.0);
    let mut names: Vec<String> = TONE.iter().filter(|t| set(t.0) || keyed(t.0)).map(|t| t.1.to_lowercase()).collect();
    let grade = get(color, "grade");
    let works = |c: &Curve| {
        let points = grade.and_then(|g| array(get(g, c.field)));
        points.is_some_and(|l| l.iter().any(|p| finite(p.get(1)) != Some(c.neutral)))
    };
    names.extend(CURVES.iter().filter(|c| works(c)).map(|c| format!("{} curve", c.name.to_lowercase())));
    let words = listed(&names.iter().map(String::as_str).collect::<Vec<_>>());
    let are = if names.len() == 1 { "is" } else { "are" };
    let keyed = TONE.iter().any(|t| keyed(t.0));
    (!names.is_empty()).then(|| {
        format!(
            "its {words}{} {are} not carried.",
            if keyed { " (with keyframes; a .cube holds them at one moment)" } else { "" }
        )
    })
}

/// Checks a clip's `color` in the reference's form: tone and vibrance, their keyframes together with
/// the grade's others (`keyframes`), and the curves.
pub fn validate(color: &Value, keyframes: Option<&Value>) -> Result<(), String> {
    let range = |label: &str| format!("{label} is {TONE_MIN} to {TONE_MAX}.");
    let within = |v: Option<&Value>| finite(v).is_some_and(|n| (TONE_MIN..=TONE_MAX).contains(&n));
    for (field, label) in TONE {
        if !nullish(get(color, field)) && !within(get(color, field)) {
            return Err(range(label));
        }
    }
    if let Some(grade) = get(color, "grade") {
        for c in &CURVES {
            check_curve(c, get(grade, c.field))?;
        }
    }
    let keys = get(color, REFERENCE_KEYS);
    if nullish(keys) {
        return Ok(());
    }
    let Some(object) = plain_object(keys) else { return Err("The keyframes of a clip's tone are not a list.".into()) };
    let mut times = features::grade_key_times(keyframes);
    for (name, points) in object {
        let Some((_, label)) = TONE.iter().find(|t| t.0 == name) else {
            let name: String = name.chars().take(40).collect();
            return Err(format!("A clip's tone has no keyframes of {name}."));
        };
        let points = array(Some(points)).filter(|p| p.len() <= MAX_POINTS);
        let Some(points) = points else { return Err(format!("{label} has at most {MAX_POINTS} keyframes.")) };
        for p in points {
            if !within(get(p, "value")) {
                return Err(range(label));
            }
            let time = finite(get(p, "time")).filter(|t| t.abs() <= 1e9);
            let Some(time) = time else { return Err(format!("A keyframe of {label} has no time.")) };
            features::validate_point_shape(p, name)?;
            if !times.contains(&time) {
                times.push(time);
            }
        }
    }
    if times.len() > MAX_POINTS {
        return Err(format!("A clip's grade has keyframes at {MAX_POINTS} times at most. Remove some first."));
    }
    Ok(())
}

/// A curve as it is drawn, but for hue against saturation: a monotone cubic (Fritsch–Carlson)
/// through the points, flat beyond the ends (`None`: fewer than two points).
pub fn smooth(p: &[[f64; 2]]) -> Option<impl Fn(f64) -> f64 + use<>> {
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

fn check_curve(c: &Curve, points: Option<&Value>) -> Result<(), String> {
    if nullish(points) {
        return Ok(());
    }
    let name = c.name;
    let Some(list) = array(points) else {
        return Err(format!("{name} is a list of points [{}, {}].", c.reads, c.changes));
    };
    if list.len() > MAX_POINTS {
        return Err(format!("{name} has at most {MAX_POINTS} points."));
    }
    let mut last = -1.0;
    for p in list {
        let pair = p.as_array().filter(|p| p.len() == 2).and_then(|p| Some((p[0].as_f64()?, p[1].as_f64()?)));
        // (A hue of 1 is the hue 0 again.)
        let on = |x: f64| (0.0..=1.0).contains(&x) && !(c.is_hue && x >= 1.0);
        let Some((x, _)) = pair.filter(|(x, y)| on(*x) && (c.low..=c.high).contains(y)) else {
            return Err(format!(
                "A point of {name} is [{} from 0 to {}, {} from {} to {}].",
                c.reads,
                if c.is_hue { "under 1" } else { "1" },
                c.changes,
                c.low,
                c.high
            ));
        };
        if x <= last {
            return Err(format!("The points of {name} go from left to right, each further than the one before it."));
        }
        last = x;
    }
    Ok(())
}
