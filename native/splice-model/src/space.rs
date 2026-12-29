//! Places, directions and turns in space, for the camera of a clip ([`crate::camera`]): x to the right,
//! y down, z away. A turn is a matrix, by its rows.

/// A place or a direction.
pub type V3 = [f64; 3];
/// A matrix, by its rows.
pub type M3 = [[f64; 3]; 3];

/// The turn that is none.
pub const ONE: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// The product of two vectors.
pub fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// What is at right angles to both.
pub fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// Their sum.
pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

/// `a` without `b`.
pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// `a`, `k` times as long.
pub fn times(a: V3, k: f64) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}

/// How long `a` is.
pub fn length(a: V3) -> f64 {
    dot(a, a).sqrt()
}

/// `a` at length 1 (as it is, when it has none).
pub fn unit(a: V3) -> V3 {
    let l = length(a);
    if l > 1e-300 { times(a, 1.0 / l) } else { a }
}

/// `m` · `v`.
pub fn apply(m: &M3, v: V3) -> V3 {
    [dot(m[0], v), dot(m[1], v), dot(m[2], v)]
}

/// `m`'s transpose times `v`: a rotation undone.
pub fn back(m: &M3, v: V3) -> V3 {
    let mut out = [0.0; 3];
    for (row, x) in m.iter().zip(v) {
        out = add(out, times(*row, x));
    }
    out
}

/// `m` with rows for columns.
pub fn transposed(m: &M3) -> M3 {
    let mut out = [[0.0; 3]; 3];
    for (r, row) in m.iter().enumerate() {
        for (c, v) in row.iter().enumerate() {
            out[c][r] = *v;
        }
    }
    out
}

/// `a` after `b`.
pub fn product(a: &M3, b: &M3) -> M3 {
    let b = transposed(b);
    a.map(|row| [dot(row, b[0]), dot(row, b[1]), dot(row, b[2])])
}

/// The rotation about `w`, by its length in radians.
pub fn turn(w: V3) -> M3 {
    let angle = length(w);
    let (a, b) = if angle < 1e-6 { (1.0, 0.5) } else { (angle.sin() / angle, (1.0 - angle.cos()) / (angle * angle)) };
    let [x, y, z] = w;
    let c = 1.0 - b * angle * angle;
    [
        [c + b * x * x, b * x * y - a * z, b * x * z + a * y],
        [b * x * y + a * z, c + b * y * y, b * y * z - a * x],
        [b * x * z - a * y, b * y * z + a * x, c + b * z * z],
    ]
}

/// The turn that `r` is: [`turn`]'s inverse.
pub fn turn_of(r: &M3) -> V3 {
    let v = [r[2][1] - r[1][2], r[0][2] - r[2][0], r[1][0] - r[0][1]];
    let (sin, cos) = (length(v) / 2.0, (r[0][0] + r[1][1] + r[2][2] - 1.0) / 2.0);
    let angle = sin.atan2(cos);
    if sin > 1e-6 {
        return times(v, angle / (2.0 * sin));
    }
    if cos > 0.0 {
        return times(v, 0.5);
    }
    // Half a turn: the axis is what stays.
    let i = (0..3).max_by(|a, b| r[*a][*a].total_cmp(&r[*b][*b])).unwrap_or(0);
    let mut axis = [r[0][i], r[1][i], r[2][i]];
    axis[i] += 1.0;
    times(unit(axis), angle)
}

/// The rotation nearest to `r`, which is almost one.
pub fn straightened(r: &M3) -> M3 {
    let x = unit(r[0]);
    let y = unit(sub(r[1], times(x, dot(x, r[1]))));
    [x, y, cross(x, y)]
}

/// The inverse of a symmetric matrix (`None`: it has none).
pub fn inverse(m: &M3) -> Option<M3> {
    let rows = [cross(m[1], m[2]), cross(m[2], m[0]), cross(m[0], m[1])];
    let d = dot(m[0], rows[0]);
    let size = (m[0][0].abs() + m[1][1].abs() + m[2][2].abs()) / 3.0;
    if !d.is_finite() || d.abs() <= 1e-14 * size.powi(3) {
        return None;
    }
    let mut out = [[0.0; 3]; 3];
    for (r, row) in rows.iter().enumerate() {
        for (c, v) in row.iter().enumerate() {
            out[c][r] = v / d;
        }
    }
    Some(out)
}

/// The turn made of one about z, then one about x, then one about y, degrees: what a thing's
/// `rotation` in a scene is.
pub fn turned(rotation: V3) -> M3 {
    let [x, y, z] = rotation.map(f64::to_radians);
    product(&turn([0.0, y, 0.0]), &product(&turn([x, 0.0, 0.0]), &turn([0.0, 0.0, z])))
}

/// The degrees that [`turned`] makes `m` of.
pub fn rotation_of(m: &M3) -> V3 {
    let x = (-m[1][2]).clamp(-1.0, 1.0).asin();
    let (y, z) = if x.cos() > 1e-6 {
        (m[0][2].atan2(m[2][2]), m[1][0].atan2(m[1][1]))
    } else {
        // (Straight up or down, a turn about y is one about z.)
        ((-m[2][0]).atan2(m[0][0]), 0.0)
    };
    [x, y, z].map(f64::to_degrees)
}

/// The quaternion (w, x, y, z) of a turn.
pub fn quaternion(r: &M3) -> [f64; 4] {
    let w = turn_of(r);
    let half = length(w) / 2.0;
    let k = if half < 1e-9 { 0.5 } else { half.sin() / (2.0 * half) };
    [half.cos(), w[0] * k, w[1] * k, w[2] * k]
}

/// The turn of a quaternion, whatever its length (`None`: it has none).
pub fn of_quaternion(q: [f64; 4]) -> Option<M3> {
    let l = q.iter().map(|v| v * v).sum::<f64>().sqrt();
    if l.is_nan() || l < 1e-6 {
        return None;
    }
    let [w, x, y, z] = q.map(|v| v / l);
    Some([
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - w * z), 2.0 * (x * z + w * y)],
        [2.0 * (x * y + w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - w * x)],
        [2.0 * (x * z - w * y), 2.0 * (y * z + w * x), 1.0 - 2.0 * (x * x + y * y)],
    ])
}

/// The plane nearest to `points`: its middle, and what is at right angles to it (`None`: they lie on
/// a line, or are fewer than three).
pub fn plane(points: &[V3]) -> Option<(V3, V3)> {
    let (middle, spread) = spread(points)?;
    Some((middle, least(&spread)?))
}

/// The middle of points, and how they spread around it. `None`: fewer than three.
pub fn spread(points: &[V3]) -> Option<(V3, M3)> {
    if points.len() < 3 {
        return None;
    }
    let middle = times(points.iter().copied().fold([0.0; 3], add), 1.0 / points.len() as f64);
    let mut spread = [[0.0; 3]; 3];
    for p in points {
        let d = sub(*p, middle);
        for r in 0..3 {
            spread[r] = add(spread[r], times(d, d[r]));
        }
    }
    Some((middle, spread))
}

/// The way they spread least. `None`: they are in a line.
pub fn least(spread: &M3) -> Option<V3> {
    // Where they spread most, twice: what is left over is the plane's own.
    let along = |without: Option<V3>| -> V3 {
        let start = (0..3).max_by(|a, b| spread[*a][*a].total_cmp(&spread[*b][*b])).unwrap_or(0);
        let mut v = match without {
            None => spread[start],
            Some(n) => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
                .map(|e| sub(apply(spread, e), times(n, dot(n, apply(spread, e)))))
                .into_iter()
                .max_by(|a, b| length(*a).total_cmp(&length(*b)))
                .unwrap_or_default(),
        };
        for _ in 0..200 {
            v = apply(spread, unit(v));
            if let Some(n) = without {
                v = sub(v, times(n, dot(n, v)));
            }
        }
        v
    };
    let first = along(None);
    let second = along(Some(unit(first)));
    if length(second).is_nan() || length(second) <= 1e-6 * length(first) {
        return None;
    }
    Some(unit(cross(unit(first), unit(second))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_comes_back() {
        for w in [[0.0; 3], [1e-9, 0.0, 0.0], [0.3, -0.2, 1.1], [0.0, std::f64::consts::PI, 0.0]] {
            let back = turn_of(&turn(w));
            assert!(length(sub(back, w)) < 1e-9, "{w:?} {back:?}");
        }
    }

    #[test]
    fn a_rotation_is_said_in_degrees_and_as_a_quaternion() {
        for w in [[0.0; 3], [20.0, -130.0, 75.0], [-90.0, 40.0, 0.0], [89.0, 179.0, -179.0]] {
            let m = turned(w);
            let near = |n: &M3| length(turn_of(&product(n, &transposed(&m)))) < 1e-9;
            assert!(near(&turned(rotation_of(&m))), "{w:?}");
            assert!(near(&of_quaternion(quaternion(&m)).unwrap()), "{w:?}");
        }
        assert_eq!(of_quaternion([0.0; 4]), None);
    }

    #[test]
    fn a_plane_is_found_through_points() {
        let n = unit([0.2, -1.0, 0.1]);
        let (a, b) = (unit(cross(n, [1.0, 0.0, 0.0])), cross(n, unit(cross(n, [1.0, 0.0, 0.0]))));
        let on = |u: f64, v: f64| add([1.0, 2.0, 5.0], add(times(a, u), times(b, v)));
        let (_, found) = plane(&[on(0.0, 0.0), on(3.0, 0.1), on(1.0, 2.0), on(-1.0, 1.0)]).unwrap();
        assert!(dot(found, n).abs() > 1.0 - 1e-9, "{found:?}");
        assert_eq!(plane(&[on(0.0, 0.0), on(1.0, 1.0), on(2.0, 2.0)]), None);
        assert_eq!(plane(&[on(0.0, 0.0), on(1.0, 1.0)]), None);
    }
}
