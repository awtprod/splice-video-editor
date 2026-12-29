//! The arithmetic of [`crate::camera_solve`]: a dense system solved,
//! and the camera between two pictures from five of their points.

pub(crate) use splice_model::space::*;

/// Solves `a · x = b` for a positive definite `a` of `b.len()` rows, whose elements farther than
/// `band` from the diagonal are zero; `a` (its lower half is read) and `b` are used up. `false`: `a`
/// is not positive definite. (Nothing is done with the zeros a row begins with: a long way of cameras,
/// each of which has to do with its neighbours only, costs what its length says and no more.)
pub(crate) fn solve(a: &mut [f64], b: &mut [f64], band: usize) -> bool {
    let n = b.len();
    let begins = |i: usize| {
        let from = i.saturating_sub(band);
        from + a[i * n + from..i * n + i].iter().take_while(|v| **v == 0.0).count()
    };
    let begins: Vec<usize> = (0..n).map(begins).collect();
    for i in 0..n {
        let from = begins[i];
        let (above, row) = a.split_at_mut(i * n);
        for j in from..=i {
            let low = begins[j].max(from);
            let own = &row[low..j];
            if j < i {
                let other = &above[j * n + low..j * n + j];
                let sum: f64 = own.iter().zip(other).map(|(x, y)| x * y).sum();
                row[j] = (row[j] - sum) / above[j * n + j];
            } else {
                let left = row[i] - own.iter().map(|x| x * x).sum::<f64>();
                if left.is_nan() || left <= 0.0 {
                    return false;
                }
                row[i] = left.sqrt();
            }
        }
        let sum: f64 = row[from..i].iter().zip(&b[from..i]).map(|(x, y)| x * y).sum();
        b[i] = (b[i] - sum) / row[i];
    }
    for i in (0..n).rev() {
        b[i] /= a[i * n + i];
        let x = b[i];
        for j in begins[i]..i {
            b[j] -= a[i * n + j] * x;
        }
    }
    true
}

/// A number from 0 to `n`, always the same ones in the same order.
pub(crate) struct Chance(pub u64);

impl Chance {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

// ------------------------------------------------------------------- five points in two pictures

/// A polynomial of x, y and z of the third degree: the coefficients of [`MONOMIALS`].
type Cubic = [f64; 20];

/// The powers of x, y and z, in the order that leaves, once the first ten are taken out, what can be
/// written as x·p(z) + y·q(z) + r(z).
const MONOMIALS: [[u8; 3]; 20] = [
    [3, 0, 0],
    [0, 3, 0],
    [2, 1, 0],
    [1, 2, 0],
    [2, 0, 1],
    [2, 0, 0],
    [0, 2, 1],
    [0, 2, 0],
    [1, 1, 1],
    [1, 1, 0],
    [1, 0, 2],
    [1, 0, 1],
    [1, 0, 0],
    [0, 1, 2],
    [0, 1, 1],
    [0, 1, 0],
    [0, 0, 3],
    [0, 0, 2],
    [0, 0, 1],
    [0, 0, 0],
];

/// Where each monomial is: x + 4y + 16z.
const PLACE: [usize; 64] = {
    let (mut out, mut i) = ([usize::MAX; 64], 0);
    while i < 20 {
        let [x, y, z] = MONOMIALS[i];
        out[x as usize + 4 * y as usize + 16 * z as usize] = i;
        i += 1;
    }
    out
};

/// `out` += `k` · `a` · `b`, whose degrees make no more than three together.
fn add_product(out: &mut Cubic, a: &Cubic, b: &Cubic, k: f64) {
    for (x, p) in a.iter().zip(MONOMIALS).filter(|(x, _)| **x != 0.0) {
        for (y, q) in b.iter().zip(MONOMIALS).filter(|(y, _)| **y != 0.0) {
            let at = (p[0] + q[0]) as usize + 4 * (p[1] + q[1]) as usize + 16 * (p[2] + q[2]) as usize;
            out[PLACE[at]] += k * x * y;
        }
    }
}

/// The essential matrices that fit five pairs of rays: `b · E · a = 0` (at most ten). The constraints
/// are those Nistér names ("An efficient solution to the five-point relative pose problem", 2004).
pub(crate) fn five_points(pairs: &[(V3, V3); 5]) -> Vec<M3> {
    // What is left of E's nine numbers by five equations: X, Y, Z and W.
    let mut rows: [[f64; 9]; 5] = pairs.map(|(a, b)| std::array::from_fn(|i| b[i / 3] * a[i % 3]));
    let mut order: [usize; 9] = std::array::from_fn(|i| i);
    for i in 0..5 {
        let mut best = (0.0, i, i);
        for (r, row) in rows.iter().enumerate().skip(i) {
            for c in i..9 {
                if row[order[c]].abs() > best.0 {
                    best = (row[order[c]].abs(), r, c);
                }
            }
        }
        if best.0 < 1e-12 {
            return Vec::new();
        }
        rows.swap(i, best.1);
        order.swap(i, best.2);
        let lead = rows[i][order[i]];
        rows[i].iter_mut().for_each(|v| *v /= lead);
        let own = rows[i];
        for (r, row) in rows.iter_mut().enumerate() {
            if r != i {
                let k = row[order[i]];
                row.iter_mut().zip(own).for_each(|(v, o)| *v -= k * o);
            }
        }
    }
    let mut base: [[f64; 9]; 4] = [[0.0; 9]; 4];
    for (n, v) in base.iter_mut().enumerate() {
        v[order[5 + n]] = 1.0;
        for (i, row) in rows.iter().enumerate() {
            v[order[i]] = -row[order[5 + n]];
        }
    }
    // (At right angles to one another: what follows is then better behaved.)
    for n in 0..4 {
        for m in 0..n {
            let d: f64 = (0..9).map(|i| base[n][i] * base[m][i]).sum();
            let other = base[m];
            base[n].iter_mut().zip(other).for_each(|(v, o)| *v -= d * o);
        }
        let l = base[n].iter().map(|v| v * v).sum::<f64>().sqrt();
        base[n].iter_mut().for_each(|v| *v /= l);
    }
    // E = xX + yY + zZ + W, each of its numbers a polynomial.
    let e: [[Cubic; 3]; 3] = std::array::from_fn(|r| {
        std::array::from_fn(|c| {
            let mut p = [0.0; 20];
            for (v, at) in base.iter().zip([12, 15, 18, 19]) {
                p[at] = v[3 * r + c];
            }
            p
        })
    });
    let mut eq = [[0.0; 20]; 10];
    // det E = 0.
    for c in 0..3 {
        let (d, g) = ((c + 1) % 3, (c + 2) % 3);
        let mut minor = [0.0; 20];
        add_product(&mut minor, &e[1][d], &e[2][g], 1.0);
        add_product(&mut minor, &e[1][g], &e[2][d], -1.0);
        add_product(&mut eq[0], &e[0][c], &minor, 1.0);
    }
    // 2·E·Eᵀ·E − trace(E·Eᵀ)·E = 0.
    let mut squares = [[[0.0; 20]; 3]; 3];
    for (r, row) in squares.iter_mut().enumerate() {
        for (c, p) in row.iter_mut().enumerate() {
            for (x, y) in e[r].iter().zip(&e[c]) {
                add_product(p, x, y, 1.0);
            }
        }
    }
    let trace: Cubic = std::array::from_fn(|i| squares[0][0][i] + squares[1][1][i] + squares[2][2][i]);
    for r in 0..3 {
        for c in 0..3 {
            let out = &mut eq[1 + 3 * r + c];
            for k in 0..3 {
                add_product(out, &squares[r][k], &e[k][c], 2.0);
            }
            add_product(out, &trace, &e[r][c], -1.0);
        }
    }
    for i in 0..10 {
        let best = (i..10).max_by(|a, b| eq[*a][i].abs().total_cmp(&eq[*b][i].abs())).unwrap_or(i);
        eq.swap(i, best);
        let lead = eq[i][i];
        if lead.abs() < 1e-14 {
            return Vec::new();
        }
        eq[i].iter_mut().for_each(|v| *v /= lead);
        let own = eq[i];
        for (r, row) in eq.iter_mut().enumerate() {
            if r != i {
                let k = row[i];
                row.iter_mut().zip(own).for_each(|(v, o)| *v -= k * o);
            }
        }
    }
    // (x²z) − z·(x²) and its likes: three lines of x·p(z) + y·q(z) + r(z) = 0, lowest power first.
    let line = |a: usize| -> [[f64; 5]; 3] {
        let (a, b) = (&eq[a], &eq[a + 1]);
        let of = |at: usize, n: usize| -> [f64; 5] {
            let mut p = [0.0; 5];
            for k in 0..n {
                p[k] += a[at + n - 1 - k];
                p[k + 1] -= b[at + n - 1 - k];
            }
            p
        };
        [of(10, 3), of(13, 3), of(16, 4)]
    };
    let b = [line(4), line(6), line(8)];
    let mut det = [0.0; 11];
    for c in 0..3 {
        let (d, g) = ((c + 1) % 3, (c + 2) % 3);
        for i in 0..5 {
            for j in 0..5 {
                let minor = b[1][d][i] * b[2][g][j] - b[1][g][i] * b[2][d][j];
                for k in 0..5 {
                    if i + j + k < 11 {
                        det[i + j + k] += b[0][c][k] * minor;
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    for z in real_roots(&det) {
        let at = b.map(|row| row.map(|p| p.iter().rev().fold(0.0, |s, c| s * z + c)));
        // The direction all three lines are at right angles to.
        let lines = [cross(at[0], at[1]), cross(at[1], at[2]), cross(at[2], at[0])];
        let v = lines.into_iter().max_by(|a, b| dot(*a, *a).total_cmp(&dot(*b, *b))).unwrap_or([0.0; 3]);
        if v[2].abs() <= 1e-12 * length(v) {
            continue;
        }
        let of = [v[0] / v[2], v[1] / v[2], z, 1.0];
        let m: M3 =
            std::array::from_fn(|r| std::array::from_fn(|c| base.iter().zip(of).map(|(v, k)| v[3 * r + c] * k).sum()));
        if m.iter().flatten().all(|v| v.is_finite()) {
            out.push(m);
        }
    }
    out
}

/// The real roots of a polynomial, lowest power first: between those of its slope there is one, or
/// none.
fn real_roots(p: &[f64]) -> Vec<f64> {
    let size = p.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    let mut n = p.len();
    while n > 1 && p[n - 1].abs() <= 1e-14 * size {
        n -= 1;
    }
    let p = &p[..n];
    if n < 2 || size.is_nan() || size == 0.0 {
        return Vec::new();
    }
    if n == 2 {
        return vec![-p[0] / p[1]];
    }
    let slope: Vec<f64> = p.iter().enumerate().skip(1).map(|(i, c)| c * i as f64).collect();
    let far = 1.0 + p[..n - 1].iter().fold(0.0f64, |m, v| m.max((v / p[n - 1]).abs()));
    let mut ends = vec![-far];
    ends.extend(real_roots(&slope).into_iter().filter(|v| v.abs() < far));
    ends.push(far);
    let at = |x: f64| p.iter().rev().fold(0.0, |s, c| s * x + c);
    let mut out = Vec::new();
    for w in ends.windows(2) {
        let (mut a, mut b) = (w[0], w[1]);
        let low = at(a);
        if (low > 0.0) == (at(b) > 0.0) {
            continue;
        }
        for _ in 0..70 {
            let m = (a + b) / 2.0;
            if (at(m) > 0.0) == (low > 0.0) { a = m } else { b = m }
        }
        out.push((a + b) / 2.0);
    }
    out
}

/// The four cameras (rotation, and the direction the scene is moved in: `y = R·x + t`) an essential
/// matrix can stand for.
pub(crate) fn cameras_of(e: &M3) -> Vec<(M3, V3)> {
    // E·Eᵀ = |t|²·1 − t·tᵀ (Horn, "Recovering baseline and orientation from essential matrix", 1990).
    let size = (e.iter().flatten().map(|v| v * v).sum::<f64>() / 2.0).sqrt();
    if size.is_nan() || size <= 1e-300 {
        return Vec::new();
    }
    let e = e.map(|r| times(r, 1.0 / size));
    let i = (0..3).max_by(|a, b| (-dot(e[*a], e[*a])).total_cmp(&-dot(e[*b], e[*b]))).unwrap_or(0);
    let mut t: V3 = std::array::from_fn(|c| f64::from(c == i) - dot(e[i], e[c]));
    t = unit(t);
    let cofactors = [cross(e[1], e[2]), cross(e[2], e[0]), cross(e[0], e[1])];
    let mut out = Vec::new();
    for t in [t, times(t, -1.0)] {
        // (Each column of [t]×·E is t × that column.)
        let columns = transposed(&e).map(|c| cross(t, c));
        let te = transposed(&columns);
        let r: M3 = std::array::from_fn(|r| sub(cofactors[r], te[r]));
        out.push((straightened(&r), t));
        out.push((straightened(&r), times(t, -1.0)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_points_give_the_camera_they_were_seen_by() {
        let mut chance = Chance(7);
        let mut any = |a: f64, b: f64| a + (b - a) * chance.below(1_000_000) as f64 / 1e6;
        for flat in [false, true] {
            for _ in 0..30 {
                let r = turn([any(-0.3, 0.3), any(-0.3, 0.3), any(-0.3, 0.3)]);
                let t = unit([any(-1.0, 1.0), any(-1.0, 1.0), any(-1.0, 1.0)]);
                let pairs = std::array::from_fn(|_| {
                    let (x, y) = (any(-2.0, 2.0), any(-1.0, 1.0));
                    let p = [x, y, if flat { 6.0 + 0.5 * y + 0.2 * x } else { any(4.0, 9.0) }];
                    (times(p, 1.0 / p[2]), add(apply(&r, p), t))
                });
                let best = five_points(&pairs)
                    .iter()
                    .flat_map(cameras_of)
                    .map(|(q, u)| {
                        let off = length(turn_of(&product(&q, &transposed(&r))));
                        off + length(sub(u, t))
                    })
                    .fold(f64::MAX, f64::min);
                assert!(best < 1e-5, "{best}, flat {flat}");
            }
        }
    }

    #[test]
    fn a_banded_system_is_solved_as_a_whole_one() {
        let n = 12;
        let mut a = vec![0.0; n * n];
        for i in 0..n {
            for j in i.saturating_sub(3)..=i {
                a[i * n + j] = if i == j { 9.0 } else { 1.0 / (1.0 + (i * j) as f64) };
            }
        }
        let x: Vec<f64> = (0..n).map(|i| i as f64 - 4.0).collect();
        let of = |i: usize, j: usize| if i >= j { a[i * n + j] } else { a[j * n + i] };
        let b: Vec<f64> = (0..n).map(|i| (0..n).map(|j| of(i, j) * x[j]).sum()).collect();
        for band in [3, n] {
            let (mut a, mut b) = (a.clone(), b.clone());
            assert!(solve(&mut a, &mut b, band));
            assert!(b.iter().zip(&x).all(|(a, b)| (a - b).abs() < 1e-9));
        }
        assert!(!solve(&mut [-1.0], &mut [1.0], 1));
    }
}
