//! Keyframe curves and speed ramps (`effects.js`): segment easing, the window of keys a cut or
//! trim keeps (`windowPoints`), and the source time a ramp plays (`sourceDelta`).
//!
//! Curve maths is float maths by nature (bezier solves, ramp integrals); it runs in `f64` seconds
//! in the reference's order of operations, and the times it produces round to the nearest tick
//! (or to the frame grid when within float noise of it).

use crate::schema::{Clip, Keyframe, Keyframes};
use crate::time::{FrameRate, Time};

const SOLVE_STEPS: usize = 40;
const HANDLE_Y: (f64, f64) = (-2.0, 3.0);

/// A keyframe in float seconds, for curve maths.
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    /// Clip-local seconds.
    pub time: f64,
    /// Value.
    pub value: f64,
    /// Interpolation to the next point.
    pub interp: Option<String>,
    /// Bezier handle in.
    pub in_handle: Option<[f64; 2]>,
    /// Bezier handle out.
    pub out_handle: Option<[f64; 2]>,
    /// Older smoothstep easing.
    pub ease: Option<bool>,
    /// The original key's unknown fields.
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Point {
    fn bare(time: f64, value: f64) -> Point {
        Point { time, value, interp: None, in_handle: None, out_handle: None, ease: None, extra: Default::default() }
    }
    /// From a typed key.
    pub fn of(k: &Keyframe) -> Point {
        Point {
            time: k.time.as_secs_f64(),
            value: k.value,
            interp: k.interp.clone(),
            in_handle: k.in_handle,
            out_handle: k.out_handle,
            ease: k.ease,
            extra: k.extra.clone(),
        }
    }
    /// To a typed key (times on the frame grid when within float noise of it, else ticks).
    pub fn to_key(&self, rate: FrameRate) -> Keyframe {
        Keyframe {
            time: float_time(self.time, rate),
            value: self.value,
            interp: self.interp.clone(),
            in_handle: self.in_handle,
            out_handle: self.out_handle,
            ease: self.ease,
            extra: self.extra.clone(),
        }
    }
}

/// Typed keys for `points` that keep each existing key's exact time: a point at a time one of
/// `old` has (the same float) takes that key's time, so an edit of easing, handles or values never
/// moves a key (a key a tick off the frame grid stays there); a new time is made as
/// [`Point::to_key`] makes it.
pub fn keys_keeping_times(points: &[Point], old: &[Keyframe], rate: FrameRate) -> Vec<Keyframe> {
    points
        .iter()
        .map(|p| {
            let mut k = p.to_key(rate);
            if let Some(o) = old.iter().find(|o| o.time.as_secs_f64() == p.time) {
                k.time = o.time;
            }
            k
        })
        .collect()
}

/// A float time as an exact time: the frame grid when within
/// [`crate::migrate::TOLERANCE_FRAMES`] of it (absolutely, at any length), else ticks.
pub fn float_time(seconds: f64, rate: FrameRate) -> Time {
    let frames = seconds * rate.as_f64();
    let k = crate::time::round_half_up(frames);
    if (frames - k).abs() <= crate::migrate::TOLERANCE_FRAMES {
        rate.frames(k as i64)
    } else {
        Time::from_secs_f64(seconds).unwrap_or(Time::ZERO)
    }
}

/// Segment shape: `(name, x1, y1, x2, y2)`.
type Kind = (&'static str, f64, f64, f64, f64);

fn segment_kind(a: &Point, b: &Point) -> Kind {
    match a.interp.as_deref() {
        Some("hold") => ("hold", 0.0, 0.0, 1.0, 1.0),
        Some("easeIn") => ("bezier", 0.42, 0.0, 1.0, 1.0),
        Some("easeOut") => ("bezier", 0.0, 0.0, 0.58, 1.0),
        Some("easeInOut") => ("bezier", 0.42, 0.0, 0.58, 1.0),
        Some("bezier") => {
            let [x1, y1] = a.out_handle.unwrap_or([1.0 / 3.0, 1.0 / 3.0]);
            let [x2, y2] = b.in_handle.unwrap_or([2.0 / 3.0, 2.0 / 3.0]);
            ("bezier", x1, y1, x2, y2)
        }
        None if a.ease == Some(true) => ("smooth", 0.0, 0.0, 1.0, 1.0),
        _ => ("linear", 0.0, 0.0, 1.0, 1.0),
    }
}

/// The shape of the segment from `a` to `b`, as the engine evaluates it: its name (`linear`,
/// `hold`, `smooth`, `bezier`) and its bezier handles `[x1, y1, x2, y2]` (an easing preset's own,
/// or a custom bezier's `outHandle` on `a` and `inHandle` on `b`).
pub fn segment_shape(a: &Point, b: &Point) -> (&'static str, [f64; 4]) {
    let k = segment_kind(a, b);
    (k.0, [k.1, k.2, k.3, k.4])
}

/// How far (0..1 of the value change) the segment from `a` to `b` has gone at `u` (0..1 of its
/// time): the engine's easing (`segmentFraction`).
pub fn segment_progress(a: &Point, b: &Point, u: f64) -> f64 {
    segment_fraction(segment_kind(a, b), u)
}

fn coefficients(p1: f64, p2: f64) -> (f64, f64, f64) {
    let c = 3.0 * p1;
    let b = 3.0 * (p2 - p1) - c;
    (1.0 - c - b, b, c)
}
fn bezier_component(p1: f64, p2: f64, s: f64) -> f64 {
    let (a, b, c) = coefficients(p1, p2);
    ((a * s + b) * s + c) * s
}
fn bezier_solve(x1: f64, x2: f64, u: f64) -> f64 {
    if u <= 0.0 {
        return 0.0;
    }
    if u >= 1.0 {
        return 1.0;
    }
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..SOLVE_STEPS {
        let middle = (low + high) / 2.0;
        if bezier_component(x1, x2, middle) < u {
            low = middle;
        } else {
            high = middle;
        }
    }
    (low + high) / 2.0
}
fn segment_fraction(kind: Kind, u: f64) -> f64 {
    match kind.0 {
        "hold" => {
            if u >= 1.0 {
                1.0
            } else {
                0.0
            }
        }
        "smooth" => u * u * (3.0 - 2.0 * u),
        "bezier" => bezier_component(kind.2, kind.4, bezier_solve(kind.1, kind.3, u)),
        _ => u,
    }
}

/// A curve as the reference export draws it (`effects_engine.linear_knots`): straight lines
/// through knots, eased segments sampled every `step` seconds from each segment's start (so
/// off-grid keys keep their own grid), held segments jumping just before their end, every knot
/// clamped to `[low, high]`. An eased segment whose handles overshoot the bounds stays inside
/// them, as in the export.
pub fn export_knots(points: &[Point], step: f64, low: f64, high: f64) -> Vec<(f64, f64)> {
    let o = ordered(points);
    let clamp = |v: f64| v.max(low).min(high);
    let mut knots = Vec::new();
    for w in o.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        let kind = segment_kind(a, b);
        let span = b.time - a.time;
        match kind.0 {
            "linear" => knots.push((a.time, clamp(a.value))),
            "hold" => {
                knots.push((a.time, clamp(a.value)));
                knots.push((b.time - (span / 4.0).min(1e-6), clamp(a.value)));
            }
            _ => {
                let count = ((span / step).ceil() as i64).clamp(2, 4000);
                for index in 0..count {
                    let u = index as f64 / count as f64;
                    knots.push((a.time + span * u, clamp(a.value + (b.value - a.value) * segment_fraction(kind, u))));
                }
            }
        }
    }
    if let Some(last) = o.last() {
        knots.push((last.time, clamp(last.value)));
    }
    knots
}

/// The value of [`export_knots`] at `t`: held before the first and after the last knot,
/// straight between them (`effects_engine._tree`).
pub fn knots_value(knots: &[(f64, f64)], t: f64) -> Option<f64> {
    let (first, last) = (knots.first()?, knots.last()?);
    if t <= first.0 {
        return Some(first.1);
    }
    if t >= last.0 {
        return Some(last.1);
    }
    // The segment [k, k + 1] with knots[k].0 <= t < knots[k + 1].0.
    let k = knots.partition_point(|p| p.0 <= t).saturating_sub(1);
    let ((x0, y0), (x1, y1)) = (knots[k], knots[(k + 1).min(knots.len() - 1)]);
    if (y1 - y0).abs() < 1e-12 || x1 <= x0 {
        return Some(y0);
    }
    Some(y0 + (y1 - y0) * (t - x0) / (x1 - x0))
}

/// Points with finite times and values, in time order (a stable sort, as `Array.sort`).
pub fn ordered(points: &[Point]) -> Vec<Point> {
    let mut out: Vec<Point> = points.iter().filter(|p| p.time.is_finite() && p.value.is_finite()).cloned().collect();
    out.sort_by(|a, b| a.time.partial_cmp(&b.time).expect("finite"));
    out
}

/// The curve's value at a clip-local time (`curveValue`); `base` when there are no points.
pub fn curve_value(points: &[Point], local: f64, base: f64) -> f64 {
    curve_value_ordered(&ordered(points), local, base)
}

/// [`curve_value`] over points already [`ordered`], without allocating: for evaluating a curve
/// once per audio sample. Same value as `curve_value(points, local, base)`.
pub fn curve_value_ordered(o: &[Point], local: f64, base: f64) -> f64 {
    let Some(first) = o.first() else { return base };
    if local <= first.time {
        return first.value;
    }
    if local.is_nan() {
        // No key is at or after a NaN time: the last value, as the reference's scan gives.
        return o[o.len() - 1].value;
    }
    // The first key at or after `local` (`curve_value` scans for it in order).
    let i = o.partition_point(|p| p.time < local);
    if i >= o.len() {
        return o[o.len() - 1].value;
    }
    let (a, b) = (&o[i - 1], &o[i]);
    if local >= b.time && a.interp.as_deref() == Some("hold") {
        return b.value;
    }
    let u = (local - a.time) / (b.time - a.time);
    a.value + (b.value - a.value) * segment_fraction(segment_kind(a, b), u)
}

type P2 = [f64; 2];

fn control_points(a: &Point, b: &Point, kind: Kind) -> [P2; 4] {
    let (x1, y1, x2, y2) =
        if kind.0 == "smooth" { (1.0 / 3.0, 0.0, 2.0 / 3.0, 1.0) } else { (kind.1, kind.2, kind.3, kind.4) };
    let dt = b.time - a.time;
    let dv = b.value - a.value;
    [[a.time, a.value], [a.time + x1 * dt, a.value + y1 * dv], [a.time + x2 * dt, a.value + y2 * dv], [b.time, b.value]]
}
fn casteljau(p: &[P2; 4], s: f64) -> ([P2; 4], [P2; 4]) {
    let lerp = |p: P2, q: P2| [p[0] + (q[0] - p[0]) * s, p[1] + (q[1] - p[1]) * s];
    let a = lerp(p[0], p[1]);
    let b = lerp(p[1], p[2]);
    let c = lerp(p[2], p[3]);
    let d = lerp(a, b);
    let e = lerp(b, c);
    let m = lerp(d, e);
    ([p[0], a, d, m], [m, e, c, p[3]])
}
fn curve_param(p: &[P2; 4], time: f64) -> f64 {
    let dt = p[3][0] - p[0][0];
    if dt <= 0.0 {
        return 0.0;
    }
    bezier_solve((p[1][0] - p[0][0]) / dt, (p[2][0] - p[0][0]) / dt, (time - p[0][0]) / dt)
}
fn clampf(v: f64, lo: f64, hi: f64) -> f64 {
    hi.min(v.max(lo))
}
fn handles_of(p: &[P2; 4]) -> Option<[f64; 4]> {
    let dt = p[3][0] - p[0][0];
    let dv = p[3][1] - p[0][1];
    let spread = p.iter().map(|q| (q[1] - p[0][1]).abs()).fold(f64::NEG_INFINITY, f64::max);
    let x1 = clampf((p[1][0] - p[0][0]) / dt, 0.0, 1.0);
    let x2 = clampf((p[2][0] - p[0][0]) / dt, 0.0, 1.0);
    if dv.abs() <= 1e-12 {
        return (spread <= 1e-9).then_some([x1, 1.0 / 3.0, x2, 2.0 / 3.0]);
    }
    let y1 = (p[1][1] - p[0][1]) / dv;
    let y2 = (p[2][1] - p[0][1]) / dv;
    let ok = |y: f64| y >= HANDLE_Y.0 && y <= HANDLE_Y.1;
    (ok(y1) && ok(y2)).then_some([x1, y1, x2, y2])
}
fn value_extremum(p: &[P2; 4]) -> f64 {
    let p1 = p[1][1] - p[0][1];
    let p2 = p[2][1] - p[0][1];
    let p3 = p[3][1] - p[0][1];
    let a = p3 - 3.0 * p2 + 3.0 * p1;
    let b = 3.0 * p2 - 6.0 * p1;
    let c = 3.0 * p1;
    let mut roots = Vec::new();
    if a.abs() < 1e-12 {
        if b.abs() > 1e-12 {
            roots.push(-c / (2.0 * b));
        }
    } else {
        let disc = 4.0 * b * b - 12.0 * a * c;
        if disc >= 0.0 {
            roots.push((-2.0 * b - disc.sqrt()) / (6.0 * a));
            roots.push((-2.0 * b + disc.sqrt()) / (6.0 * a));
        }
    }
    let mut inside: Vec<f64> = roots.into_iter().filter(|r| *r > 1e-6 && *r < 1.0 - 1e-6).collect();
    inside.sort_by(|x, y| x.partial_cmp(y).expect("finite"));
    inside.first().copied().unwrap_or(0.5)
}
fn pieces(p: [P2; 4], depth: usize, out: &mut Vec<([P2; 4], [f64; 4])>) {
    let handles = handles_of(&p);
    if handles.is_some() || depth >= 4 {
        out.push((p, handles.unwrap_or([1.0 / 3.0, 1.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0])));
        return;
    }
    let (l, r) = casteljau(&p, value_extremum(&p));
    pieces(l, depth + 1, out);
    pieces(r, depth + 1, out);
}

struct WPoint {
    p: Point,
    end: bool,
}

/// The keys that shape `from..to`, re-based to start at 0 (`windowPoints`). A segment cut by
/// the window keeps its exact shape: eased segments become bezier segments.
pub fn window_points(points: &[Point], from: f64, to: f64) -> Vec<Point> {
    let o = ordered(points);
    if o.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<WPoint> = Vec::new();
    fn push(out: &mut Vec<WPoint>, point: Point) {
        if let Some(last) = out.last_mut()
            && (last.p.time - point.time).abs() < 1e-9
        {
            let keep_in = last.p.in_handle.or(point.in_handle);
            // Object.assign(last, {...point, inHandle}): fields present on `point` overwrite.
            last.p.time = point.time;
            last.p.value = point.value;
            if point.interp.is_some() {
                last.p.interp = point.interp;
            }
            if point.out_handle.is_some() {
                last.p.out_handle = point.out_handle;
            }
            if point.ease.is_some() {
                last.p.ease = point.ease;
            }
            for (k, v) in point.extra {
                last.p.extra.insert(k, v);
            }
            last.p.in_handle = keep_in;
            return;
        }
        out.push(WPoint { p: point, end: false });
    }
    let rebased = |a: &Point| Point { time: a.time - from, ..a.clone() };
    let curved = |k: Kind| k.0 == "bezier" || k.0 == "smooth";
    if from < o[0].time {
        push(&mut out, Point::bare(0.0, o[0].value));
    }
    for i in 0..o.len() {
        let a = &o[i];
        let Some(b) = o.get(i + 1) else {
            if a.time >= from - 1e-9 && a.time <= to + 1e-9 {
                push(&mut out, rebased(a));
            }
            break;
        };
        if b.time <= from || a.time >= to {
            continue;
        }
        let kind = segment_kind(a, b);
        let lo = from.max(a.time);
        let hi = to.min(b.time);
        if !curved(kind) {
            let mut start = Point::bare(lo - from, curve_value(&o, lo, 0.0));
            if lo == a.time {
                start = rebased(a);
            } else if kind.0 == "hold" {
                start.interp = Some("hold".into());
            }
            push(&mut out, start);
            continue;
        }
        let mut p = control_points(a, b, kind);
        if hi < b.time {
            p = casteljau(&p, curve_param(&p, hi)).0;
        }
        if lo > a.time {
            p = casteljau(&p, curve_param(&p, lo)).1;
        }
        let mut list = Vec::new();
        pieces(p, 0, &mut list);
        for (q, [x1, y1, x2, y2]) in list {
            let mut head = Point::bare(q[0][0] - from, q[0][1]);
            head.interp = Some("bezier".into());
            head.out_handle = Some([x1, y1]);
            if q[0][0] == a.time && a.in_handle.is_some() {
                head.in_handle = a.in_handle;
            }
            push(&mut out, head);
            let mut tail = Point::bare(q[3][0] - from, q[3][1]);
            tail.in_handle = Some([x2, y2]);
            out.push(WPoint { p: tail, end: true });
        }
        if out.last().is_some_and(|w| w.end) && hi < to {
            let mut end = out.pop().expect("last");
            end.end = false;
            out.push(end);
        }
    }
    let span = to - from;
    if out.last().is_none_or(|l| l.p.time < span - 1e-9) {
        push(&mut out, Point::bare(span, curve_value(&o, to, 0.0)));
    }
    let mut result: Vec<Point> = out.into_iter().map(|w| w.p).collect();
    if result[0].time > 1e-9 {
        result.insert(0, Point::bare(0.0, curve_value(&o, from, 0.0)));
    }
    for point in &mut result {
        if point.time.abs() < 1e-9 {
            point.time = 0.0;
        }
        if (point.time - span).abs() < 1e-9 {
            point.time = span;
        }
    }
    result
}

/// The grade controls, whose keys keep their endpoints when a clip is cut (the monitor blends
/// graded pictures).
pub const PRIMARY_COLOR_KEYS: [&str; 11] = [
    "brightness",
    "contrast",
    "saturation",
    "exposure",
    "temperature",
    "tint",
    "highlights",
    "shadows",
    "whites",
    "blacks",
    "vibrance",
];

/// `clipKeyframeWindow(keys, from, to)`: every property's keys for the window, re-based.
pub fn clip_keyframe_window(keys: &Keyframes, from: Time, to: Time, rate: FrameRate) -> Keyframes {
    let mut out = Keyframes::new();
    for (key, points) in keys {
        if points.is_empty() {
            continue;
        }
        if key == crate::pin::FOUND {
            out.insert(key.clone(), crate::pin::found_window(points, from, to));
            continue;
        }
        let mut list: Vec<Point> = points.iter().map(Point::of).collect();
        list.sort_by(|a, b| a.time.partial_cmp(&b.time).expect("finite"));
        if PRIMARY_COLOR_KEYS.contains(&key.as_str()) {
            out.insert(
                key.clone(),
                points
                    .iter()
                    .map(|k| Keyframe { time: k.time - from, ..k.clone() })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .collect(),
            );
            let entry = out.get_mut(key).expect("inserted");
            entry.sort_by_key(|k| k.time);
            continue;
        }
        let window = window_points(&list, from.as_secs_f64(), to.as_secs_f64());
        out.insert(key.clone(), window.iter().map(|p| p.to_key(rate)).collect());
    }
    out
}

// ------------------------------------------------------------------ speed ramps

fn segment_integral(kind: Kind, v0: f64, dv: f64, u: f64) -> f64 {
    let (name, x1, y1, x2, y2) = kind;
    match name {
        "hold" => v0 * u,
        "linear" => v0 * u + dv * u * u / 2.0,
        "smooth" => v0 * u + dv * (u.powi(3) - u.powi(4) / 2.0),
        _ => {
            let s = bezier_solve(x1, x2, u);
            let (ax, bx, cx) = coefficients(x1, x2);
            let (ay, by, cy) = coefficients(y1, y2);
            let p5 = 3.0 * ax * ay;
            let p4 = 3.0 * ax * by + 2.0 * bx * ay;
            let p3 = 3.0 * ax * cy + 2.0 * bx * by + cx * ay;
            let p2 = 2.0 * bx * cy + cx * by;
            let p1 = cx * cy;
            let j = ((((p5 / 6.0 * s + p4 / 5.0) * s + p3 / 4.0) * s + p2 / 3.0) * s + p1 / 2.0) * s * s;
            v0 * u + dv * j
        }
    }
}

fn offset_at(points: &[Point], local: f64) -> f64 {
    let Some(first) = points.first() else { return 0.0 };
    if local <= first.time {
        return first.value / 100.0 * (local - first.time);
    }
    let mut total = 0.0;
    for i in 1..points.len() {
        let (a, b) = (&points[i - 1], &points[i]);
        let span = b.time - a.time;
        let kind = segment_kind(a, b);
        if local <= b.time {
            return total
                + span * segment_integral(kind, a.value / 100.0, (b.value - a.value) / 100.0, (local - a.time) / span);
        }
        total += span * segment_integral(kind, a.value / 100.0, (b.value - a.value) / 100.0, 1.0);
    }
    let last = &points[points.len() - 1];
    total + last.value / 100.0 * (local - last.time)
}

/// Source seconds a ramp plays from clip-local 0 to `local`.
pub fn ramp_source(points: &[Point], local: f64) -> f64 {
    offset_at(points, local) - offset_at(points, 0.0)
}

/// A clip's ramp keys, ordered, when it has a ramp.
pub fn ramp_points(clip: &Clip) -> Option<Vec<Point>> {
    let keys = clip.ramp()?;
    let points = ordered(&keys.iter().map(Point::of).collect::<Vec<_>>());
    // A typed edit can reach normalization before validation. Leave invalid keys intact for
    // the validator instead of integrating an empty or partial curve.
    (points.len() == keys.len()).then_some(points)
}

/// Whether the clip is a freeze frame: a ramp that never plays.
pub fn is_frozen(clip: &Clip) -> bool {
    ramp_points(clip).is_some_and(|k| k.iter().all(|k| k.value == 0.0))
}

/// Source time between clip-local times `a` and `b` (`sourceDelta`): the ramp's integral, or
/// `(b - a) × speed`.
pub fn source_delta(clip: &Clip, a: Time, b: Time) -> Time {
    match ramp_points(clip) {
        Some(points) => {
            let seconds = ramp_source(&points, b.as_secs_f64()) - ramp_source(&points, a.as_secs_f64());
            // A ramp's integral is finite for finite keys (validated); out of range saturates.
            Time::from_secs_f64(seconds).unwrap_or(if seconds < 0.0 { Time::MIN } else { Time::MAX })
        }
        None => super::scale(b - a, clip.speed()),
    }
}

/// `normalizeRamps` for one clip: a ramped clip's nominal speed is its average, to six decimals,
/// 0.1-16. `Some(speed)` when the clip's stored speed is not that.
pub fn normalized_ramp_speed(clip: &Clip) -> Option<f64> {
    let points = ramp_points(clip)?;
    if clip.duration <= Time::ZERO {
        return None;
    }
    let d = clip.duration.as_secs_f64();
    let average = ((ramp_source(&points, d) / d * 1e6).round() / 1e6).clamp(0.1, 16.0);
    (clip.speed != Some(average)).then_some(average)
}

/// `normalizeRamps` over a whole project.
pub fn normalize_ramps(project: &mut crate::schema::Project) {
    project.clips.for_each_mut(|c| {
        if let Some(speed) = normalized_ramp_speed(c) {
            c.to_mut().speed = Some(speed);
        }
    });
}

#[cfg(test)]
mod ordered_tests {
    use super::*;

    #[test]
    fn a_nan_time_reads_the_last_value_without_panicking() {
        let p = |t: f64, v: f64| Point {
            time: t,
            value: v,
            interp: None,
            in_handle: None,
            out_handle: None,
            ease: None,
            extra: Default::default(),
        };
        let keys = vec![p(0.0, 10.0), p(1.0, 20.0), p(2.0, 5.0)];
        assert_eq!(curve_value_ordered(&keys, f64::NAN, 100.0), 5.0);
        assert_eq!(curve_value(&keys, f64::NAN, 100.0), 5.0);
        assert_eq!(curve_value(&keys, f64::INFINITY, 100.0), 5.0);
        assert_eq!(curve_value(&keys, f64::NEG_INFINITY, 100.0), 10.0);
        assert_eq!(curve_value(&[], 1.0, 100.0), 100.0);
        assert_eq!(curve_value(&keys, 1.5, 100.0), 12.5);
    }
}

#[cfg(test)]
mod tests {

    /// `export_knots` against the reference's `effects_engine.linear_knots` (values printed by the
    /// reference for this curve: off-grid keys, ease, hold, overshooting bezier handles, clamp to
    /// ±60, a 25 fps grid).
    #[test]
    fn export_knots_follow_the_reference() {
        let key = |time: f64, value: f64, interp: Option<&str>, i: Option<[f64; 2]>, o: Option<[f64; 2]>| Point {
            interp: interp.map(str::to_owned),
            in_handle: i,
            out_handle: o,
            ..Point::bare(time, value)
        };
        let p = [
            key(0.013, 10.0, Some("easeInOut"), None, None),
            key(0.41, -80.0, Some("hold"), None, None),
            key(0.7, 50.0, Some("bezier"), None, Some([0.2, 2.5])),
            key(1.05, 90.0, None, Some([0.7, -1.5]), None),
            key(1.3, 20.0, None, None, None),
        ];
        let k = export_knots(&p, 1.0 / 25.0, -60.0, 60.0);
        assert_eq!(k.len(), 23);
        let want = [
            (0.0, 10.0),
            (0.2, -30.617123565),
            (0.4099, -60.0),
            (0.41, -60.0),
            (0.55, -60.0),
            (0.69, -60.0),
            (0.8, 60.0),
            (0.93, 57.112993656),
            (1.1, 52.0),
            (1.2, 36.0),
            (2.0, 20.0),
        ];
        for (t, v) in want {
            let got = knots_value(&k, t).unwrap();
            assert!((got - v).abs() < 1e-6, "t {t}: {got} vs {v}");
        }
    }

    use super::*;

    fn linear(points: &[(f64, f64)]) -> Vec<Point> {
        points.iter().map(|&(t, v)| Point::bare(t, v)).collect()
    }

    #[test]
    fn linear_window_rebases_and_interpolates() {
        let keys = linear(&[(0.0, 0.0), (2.0, 100.0)]);
        let w = window_points(&keys, 0.5, 1.5);
        assert_eq!(w.iter().map(|p| (p.time, p.value)).collect::<Vec<_>>(), vec![(0.0, 25.0), (1.0, 75.0)]);
    }

    #[test]
    fn ramp_integral_constant_speed() {
        let keys = linear(&[(0.0, 200.0), (1.0, 200.0)]);
        assert!((ramp_source(&keys, 1.0) - 2.0).abs() < 1e-12);
        assert!((ramp_source(&keys, 3.0) - 6.0).abs() < 1e-12);
    }
}

#[cfg(test)]
mod reference_easing_tests {
    use super::*;

    fn key(time: f64, value: f64, interp: Option<&str>, out: Option<[f64; 2]>, inn: Option<[f64; 2]>) -> Point {
        let mut p = Point::bare(time, value);
        p.interp = interp.map(str::to_string);
        p.out_handle = out;
        p.in_handle = inn;
        p
    }

    #[test]
    fn eased_values_match_the_reference_curve_value() {
        // `effects.js` `curveValue` at 10, 25, 50, 75 and 90 % of each segment (Node, the
        // reference's own file), for handles inside and beyond the unit square.
        let cases: [(Vec<Point>, [f64; 5]); 3] = [
            (
                vec![
                    key(0.0, 100.0, Some("bezier"), Some([0.2, 0.9]), None),
                    key(1.0, 0.0, None, None, Some([0.58, 1.0])),
                ],
                [65.117322245168, 34.78335687297, 10.613035447706, 1.827723059891, 0.228036956666],
            ),
            (
                vec![
                    key(0.0, 0.0, Some("bezier"), Some([0.9, -1.5]), None),
                    key(2.0, 50.0, None, None, Some([0.1, 2.5])),
                ],
                [-7.711166294626, -15.861289842628, 24.999999999915, 65.861289842628, 57.711166294626],
            ),
            (
                vec![key(0.0, 10.0, Some("easeOut"), None, None), key(1.0, 30.0, None, None, None)],
                [13.211443084753, 17.562762616494, 23.69286374854, 28.130706985631, 29.659467806968],
            ),
        ];
        for (points, want) in cases {
            for (u, w) in [0.1, 0.25, 0.5, 0.75, 0.9].into_iter().zip(want) {
                let t = u * points[1].time;
                let got = curve_value(&points, t, 0.0);
                assert!((got - w).abs() < 1e-9, "at {u}: {got} against the reference's {w}");
                let drawn =
                    points[0].value + (points[1].value - points[0].value) * segment_progress(&points[0], &points[1], u);
                assert!((drawn - w).abs() < 1e-9, "the editor's curve at {u}: {drawn} against {w}");
            }
        }
    }
}
