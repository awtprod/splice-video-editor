//! Corner pin ([`Pin`]): the four corners of a clip's picture, each moved on its own, so that the
//! picture lies on a screen or a sign that is seen at an angle.
//!
//! A corner is said as how far it is from where it would be, percent of the picture's width and
//! height, so 0 is no change and the clip's position, size and rotation go on moving all of it. The
//! corners are numbered as they are seen, clockwise from the upper left. Each number can have
//! keyframes, named `pin.x1` to `pin.y4` ([`FIELDS`]).
//!
//! The reference application does not know it and leaves it alone.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::js::{self, array, finite, get, has, plain_object};
use crate::schema::Extra;
use crate::space::{M3, inverse, product};

/// What its keyframes' names begin with.
pub const PREFIX: &str = "pin.";
/// Its numbers: across and down for each corner.
pub const FIELDS: [&str; 8] = ["x1", "y1", "x2", "y2", "x3", "y3", "x4", "y4"];
/// How far a corner may be moved, percent.
pub const MOST: f64 = 1000.0;
/// Keyframes of one of its numbers, at most: a tracked surface has one for each frame.
pub const MAX_KEYS: usize = 20_000;

/// The corners of a clip's picture.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Pin {
    /// The upper left corner, moved right and down.
    pub x1: Option<f64>,
    /// Down.
    pub y1: Option<f64>,
    /// The upper right one.
    pub x2: Option<f64>,
    /// Down.
    pub y2: Option<f64>,
    /// The lower right one.
    pub x3: Option<f64>,
    /// Down.
    pub y3: Option<f64>,
    /// The lower left one.
    pub x4: Option<f64>,
    /// Down.
    pub y4: Option<f64>,
    /// Switched on (absent: on).
    pub enabled: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

impl Pin {
    /// One of [`FIELDS`].
    pub fn field(&mut self, name: &str) -> Option<&mut Option<f64>> {
        Some(match name {
            "x1" => &mut self.x1,
            "y1" => &mut self.y1,
            "x2" => &mut self.x2,
            "y2" => &mut self.y2,
            "x3" => &mut self.x3,
            "y3" => &mut self.y3,
            "x4" => &mut self.x4,
            "y4" => &mut self.y4,
            _ => return None,
        })
    }

    /// All of [`FIELDS`], percent.
    pub fn values(&self) -> [f64; 8] {
        let c = self;
        [c.x1, c.y1, c.x2, c.y2, c.x3, c.y3, c.x4, c.y4].map(|v| v.unwrap_or(0.0))
    }
}

/// The keyframes' name of a field.
pub fn key(field: &str) -> String {
    format!("{PREFIX}{field}")
}

/// The field a keyframes' name is of.
pub fn parse_key(name: &str) -> Option<&'static str> {
    let field = name.strip_prefix(PREFIX)?;
    FIELDS.into_iter().find(|f| *f == field)
}

/// The corners of a picture that nothing moves, fractions of it.
pub const CORNERS: [[f64; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];

/// Where values (percent) put the corners, fractions of the picture.
pub fn corners(values: &[f64; 8]) -> [[f64; 2]; 4] {
    std::array::from_fn(|i| [0, 1].map(|a| CORNERS[i][a] + values[2 * i + a] / 100.0))
}

/// The map (in three rows, the third over 0 where there is a picture) of a picture's fractions that
/// takes its corners to these. `None`: they are nearly in a line, or cross each other.
pub fn onto(q: &[[f64; 2]; 4]) -> Option<M3> {
    // Every three of them turn the same way round.
    let turn = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
    let turns: [f64; 4] = std::array::from_fn(|i| turn(q[i], q[(i + 1) % 4], q[(i + 2) % 4]));
    let least = 1e-7;
    if !(turns.iter().all(|t| *t > least) || turns.iter().all(|t| *t < -least)) {
        return None;
    }
    let [a, b, c, d] = q;
    let s = [a[0] - b[0] + c[0] - d[0], a[1] - b[1] + c[1] - d[1]];
    let (p, r) = ([b[0] - c[0], b[1] - c[1]], [d[0] - c[0], d[1] - c[1]]);
    let by = p[0] * r[1] - r[0] * p[1];
    let g = (s[0] * r[1] - r[0] * s[1]) / by;
    let h = (p[0] * s[1] - s[0] * p[1]) / by;
    let row = |i: usize| [b[i] - a[i] + g * b[i], d[i] - a[i] + h * d[i], a[i]];
    let m = [row(0), row(1), [g, h, 1.0]];
    m.iter().flatten().all(|v| v.is_finite()).then_some(m)
}

/// The map between four places and four others.
pub fn between(from: &[[f64; 2]; 4], to: &[[f64; 2]; 4]) -> Option<M3> {
    Some(product(&onto(to)?, &inverse(&onto(from)?)?))
}

/// Checks a `cornerPin` in a project file, and its keyframes.
pub(crate) fn validate(pin: Option<&Value>, keyframes: Option<&Value>) -> Result<(), String> {
    let bad = |m: &str| Err(format!("Invalid corner pin: {m}"));
    if let Some(pin) = pin.filter(|p| !p.is_null()) {
        if plain_object(Some(pin)).is_none() {
            return bad("not an object");
        }
        for f in FIELDS {
            if has(pin, f) && !finite(get(pin, f)).is_some_and(|v| v.abs() <= MOST) {
                return bad(&format!("{f} is -{MOST} to {MOST} percent"));
            }
        }
        if has(pin, "enabled") && js::boolean(get(pin, "enabled")).is_none() {
            return bad("enabled must be true or false");
        }
    }
    let Some(object) = plain_object(keyframes) else { return Ok(()) };
    for (name, points) in object.iter().filter(|(n, _)| n.starts_with(PREFIX)) {
        if parse_key(name).is_none() {
            return bad(&format!("keyframes of {}", name.chars().take(40).collect::<String>()));
        }
        let list = array(Some(points)).map(Vec::as_slice).unwrap_or(&[]);
        if list.len() > MAX_KEYS {
            return bad(&format!("{name} has at most {MAX_KEYS} keyframes"));
        }
        if !list.iter().all(|p| finite(get(p, "value")).is_some_and(|v| v.abs() <= MOST)) {
            return bad(&format!("keyframes of {name} are -{MOST} to {MOST} percent"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::space::apply;

    #[test]
    fn corners_go_where_they_are_put() {
        let q = [[0.1, -0.2], [0.9, 0.1], [1.2, 0.8], [-0.1, 1.1]];
        let m = onto(&q).unwrap();
        for (from, to) in CORNERS.iter().zip(q) {
            let [x, y, w] = apply(&m, [from[0], from[1], 1.0]);
            assert!(w > 0.0 && (x / w - to[0]).abs() < 1e-12 && (y / w - to[1]).abs() < 1e-12, "{from:?}");
        }
        let r = [[0.0, 0.0], [2.0, 0.1], [1.9, 1.5], [0.3, 1.0]];
        let m = between(&q, &r).unwrap();
        for (from, to) in q.iter().zip(r) {
            let [x, y, w] = apply(&m, [from[0], from[1], 1.0]);
            assert!((x / w - to[0]).abs() < 1e-9 && (y / w - to[1]).abs() < 1e-9, "{from:?}");
        }
        // Mirrored is one, crossed and in a line are none.
        assert!(onto(&[[1.0, 0.0], [0.0, 0.0], [0.0, 1.0], [1.0, 1.0]]).is_some());
        assert!(onto(&[[0.0, 0.0], [1.0, 1.0], [1.0, 0.0], [0.0, 1.0]]).is_none());
        assert!(onto(&[[0.0, 0.0], [1.0, 0.0], [2.0, 0.0], [0.0, 1.0]]).is_none());
        assert_eq!(corners(&[0.0; 8]), CORNERS);
    }
}
