//! Films of layers that move by known paths, one over the other: pictures with the statistics of
//! real ones (shapes of every size that cover one another), a head that turns, things that repeat,
//! at any width. For tests of what tracking does where it is hard.
//!
//! Every place is in pixels of a picture 1280 wide, whatever the film's own width is; every time
//! in seconds.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use crate::{Rng, ffmpeg_program};

/// Where a layer is: its middle, its size (1: its own) and how far it has turned (radians).
pub type Pose = [f64; 4];
type Path4 = Arc<dyn Fn(f64) -> Pose + Send + Sync>;

/// A surface: values 0 to 1 by place, finely enough for the film's width.
#[derive(Clone)]
pub struct Surface {
    side: usize,
    fine: f64,
    v: Arc<Vec<f32>>,
}

impl Surface {
    fn made(half: f64, fine: f64, f: impl Fn(f64, f64) -> f64) -> Surface {
        let side = (2.0 * half * fine) as usize + 2;
        let at = |i: usize| i as f64 / fine - half;
        Surface { side, fine, v: Arc::new((0..side * side).map(|i| f(at(i % side), at(i / side)) as f32).collect()) }
    }

    /// Discs and boards of every size from `sizes.0` to `sizes.1`, lying over one another, light
    /// and dark by `contrast`; `half` pixels each way (mirrored beyond).
    pub fn leaves(seed: u64, half: f64, fine: f64, sizes: (f64, f64), contrast: f64) -> Surface {
        let mut rng = Rng::new(seed);
        let mut any = || rng.below(1 << 20) as f64 / f64::from(1 << 20);
        let side = (2.0 * half * fine) as usize + 2;
        let mut v = vec![0.5f32; side * side];
        // (Areas by the inverse cube of the size: as many of each scale as in a photograph.)
        let count = (3.0 * (2.0 * half).powi(2) / (sizes.0 * sizes.0 * 6.0)) as usize;
        for _ in 0..count.min(60_000) {
            let u = any();
            let r = 1.0 / ((1.0 - u) / sizes.0.powi(2) + u / sizes.1.powi(2)).sqrt();
            let (x, y, long, turn) = (any() * side as f64, any() * side as f64, 0.35 + any() * 0.65, any() * 6.3);
            let (value, slope, round) = (0.5 + (any() - 0.5) * contrast, (any() - 0.5) * 0.25 * contrast, any() < 0.5);
            let (sin, cos) = turn.sin_cos();
            let far = r * fine * 1.5;
            let range = |c: f64| (c - far).max(0.0) as usize..((c + far) as usize + 1).min(side);
            for j in range(y) {
                for i in range(x) {
                    let (dx, dy) = ((i as f64 - x) / (r * fine), (j as f64 - y) / (r * fine));
                    let (p, q) = (cos * dx + sin * dy, (cos * dy - sin * dx) / long);
                    let d = if round { p.hypot(q) } else { p.abs().max(q.abs()) };
                    let edge = ((1.0 - d) * r * fine * long + 0.5).clamp(0.0, 1.0) as f32;
                    let o = &mut v[j * side + i];
                    *o += ((value + slope * p) as f32 - *o) * edge;
                }
            }
        }
        Surface { side, fine, v: Arc::new(v) }
    }

    /// A front of windows, every `wide` by `high` pixels the same.
    pub fn front(half: f64, fine: f64, wide: f64, high: f64) -> Surface {
        Surface::made(half, fine, |x, y| {
            let (u, v) = ((x / wide).rem_euclid(1.0), (y / high).rem_euclid(1.0));
            let pane = (0.2..0.8).contains(&u) && (0.25..0.8).contains(&v);
            if pane && !(0.47..0.53).contains(&u) { 0.2 + 0.15 * v } else { 0.65 }
        })
    }

    pub fn squares(half: f64, fine: f64, size: f64) -> Surface {
        Surface::made(half, fine, |x, y| {
            let odd = ((x / size).floor() + (y / size).floor()).rem_euclid(2.0) > 0.5;
            if odd { 0.8 } else { 0.25 }
        })
    }

    /// One value, a little lighter to the right.
    pub fn plain(half: f64, fine: f64, value: f64) -> Surface {
        Surface::made(half, fine, |x, _| value + x * 0.0002)
    }

    fn at(&self, x: f64, y: f64) -> f64 {
        let last = (self.side - 1) as f64;
        let fold = |v: f64| {
            let v = (v * self.fine + last / 2.0).rem_euclid(2.0 * last);
            if v > last { 2.0 * last - v } else { v }
        };
        let (x, y) = (fold(x), fold(y));
        let (i, j) = ((x as usize).min(self.side - 2), (y as usize).min(self.side - 2));
        let (fx, fy) = ((x - i as f64) as f32, (y - j as f64) as f32);
        let (a, b) = (&self.v[j * self.side + i..], &self.v[(j + 1) * self.side + i..]);
        let (top, low) = (a[0] + (a[1] - a[0]) * fx, b[0] + (b[1] - b[0]) * fx);
        f64::from(top + (low - top) * fy)
    }
}

/// What of a surface is seen.
#[derive(Clone, Copy)]
pub enum Shape {
    /// All of it.
    Everywhere,
    /// Half its width and height.
    Board(f64, f64),
    Ellipse(f64, f64),
    /// A head this wide and high (half): the surface lies round it, and it turns by the angle.
    Head(f64, f64, fn(f64) -> f64),
}

#[derive(Clone)]
pub struct Layer {
    pub surface: Surface,
    pub shape: Shape,
    pub path: Path4,
}

impl Layer {
    pub fn new(surface: &Surface, shape: Shape, path: impl Fn(f64) -> Pose + Send + Sync + 'static) -> Layer {
        Layer { surface: surface.clone(), shape, path: Arc::new(path) }
    }
}

pub struct Film {
    /// Pixels; 16 : 9.
    pub width: usize,
    pub rate: u32,
    pub seconds: f64,
    /// From the farthest to the nearest.
    pub layers: Vec<Layer>,
    /// Where the camera looks: this is added to every place.
    pub camera: fn(f64) -> [f64; 2],
    /// The light: a factor and something added.
    pub light: fn(f64) -> [f64; 2],
    /// How strong the grain is, and the part of a frame's time the shutter is open.
    pub grain: f64,
    pub shutter: f64,
}

/// Someone holds the camera: up to about 1.7 times `px` off, a second's movements and a tremble.
pub fn held(t: f64, px: f64) -> [f64; 2] {
    let of = |a: f64, b: f64, c: f64| (t * a + c).sin() + 0.5 * (t * b + 2.0 * c).sin() + 0.12 * (t * 19.0 + c).sin();
    [px * of(1.9, 4.7, 0.3), px * of(1.5, 5.9, 1.7)]
}

impl Film {
    pub fn frames(&self) -> usize {
        (self.seconds * f64::from(self.rate)).round() as usize
    }

    fn picture(&self, number: usize) -> Vec<u8> {
        let (w, h) = (self.width, self.width * 9 / 16);
        let k = w as f64 / 1280.0;
        let shots = if self.shutter > 0.0 { 7 } else { 1 };
        let mut sum = vec![0f32; w * h];
        for shot in 0..shots {
            let open = self.shutter * ((f64::from(shot) + 0.5) / f64::from(shots) - 0.5);
            let t = (number as f64 + open) / f64::from(self.rate);
            let camera = (self.camera)(t);
            let mut now = vec![0f32; w * h];
            for l in &self.layers {
                let [x, y, size, turn] = (l.path)(t);
                let c = [x + camera[0], y + camera[1]];
                let (hw, hh) = match l.shape {
                    Shape::Everywhere => (1e6, 1e6),
                    Shape::Board(a, b) | Shape::Ellipse(a, b) | Shape::Head(a, b, _) => (a, b),
                };
                let yaw = if let Shape::Head(.., yaw) = l.shape { yaw(t) } else { 0.0 };
                let (sin, cos) = turn.sin_cos();
                let far =
                    [(hw * cos.abs() + hh * sin.abs()) * size + 1.0, (hw * sin.abs() + hh * cos.abs()) * size + 1.0];
                let range = |c: f64, far: f64, most: usize| {
                    let to = |v: f64| ((v + 0.5) * k - 0.5).clamp(0.0, most as f64) as usize;
                    to(c - far)..(to(c + far) + 1).min(most)
                };
                for j in range(c[1], far[1], h) {
                    for i in range(c[0], far[0], w) {
                        let at = |v: usize| (v as f64 + 0.5) / k - 0.5;
                        let (dx, dy) = ((at(i) - c[0]) / size, (at(j) - c[1]) / size);
                        let (u, v) = (cos * dx + sin * dy, cos * dy - sin * dx);
                        let within = |d: f64| (d * size * k + 0.5).clamp(0.0, 1.0);
                        let round = (u / hw).hypot(v / hh);
                        let (inside, value) = match l.shape {
                            Shape::Everywhere => (1.0, l.surface.at(u, v)),
                            Shape::Board(..) => (within((hw - u.abs()).min(hh - v.abs())), l.surface.at(u, v)),
                            Shape::Ellipse(..) => (within((1.0 - round) * hw.min(hh)), l.surface.at(u, v)),
                            Shape::Head(..) => {
                                let half = (1.0 - (v / hh).powi(2)).max(1e-4).sqrt() * hw;
                                let across = (u / half).clamp(-1.0, 1.0);
                                let shade = 0.65 + 0.35 * (1.0 - across * across).sqrt();
                                let value = l.surface.at((across.asin() - yaw) * hw, v) * shade;
                                (within((1.0 - round) * hw.min(hh)), value)
                            }
                        };
                        let o = &mut now[j * w + i];
                        *o += (value as f32 - *o) * inside as f32;
                    }
                }
            }
            sum.iter_mut().zip(&now).for_each(|(s, n)| *s += n / shots as f32);
        }
        let [gain, lift] = (self.light)(number as f64 / f64::from(self.rate));
        let mut seed = 0x9e37_79b9u32.wrapping_mul(number as u32 + 1) | 1;
        let mut any = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            f64::from(seed >> 8) / f64::from(1 << 24)
        };
        let of = |v: f32| f64::from(v) * gain + lift;
        sum.iter()
            .map(|v| ((of(*v) + (any() + any() - 1.0) * self.grain).clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect()
    }

    /// Makes the file, encoded as `codec` says (output options of ffmpeg).
    pub fn write(&self, path: &Path, codec: &[&str]) {
        let size = format!("{}x{}", self.width, self.width * 9 / 16);
        let rate = self.rate.to_string();
        let mut child = Command::new(ffmpeg_program())
            .args(["-nostdin", "-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "gray", "-s", &size, "-r", &rate])
            .args(["-i", "-"])
            .args(codec)
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .expect("run ffmpeg");
        let mut pipe = child.stdin.take().expect("its input");
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(6);
        for group in (0..self.frames()).collect::<Vec<_>>().chunks(threads) {
            let made: Vec<Vec<u8>> = std::thread::scope(|s| {
                let work: Vec<_> = group.iter().map(|&i| s.spawn(move || self.picture(i))).collect();
                work.into_iter().map(|w| w.join().expect("a picture")).collect()
            });
            made.iter().for_each(|p| pipe.write_all(p).expect("ffmpeg reads the pictures"));
        }
        drop(pipe);
        assert!(child.wait().expect("ffmpeg ends").success(), "ffmpeg failed");
    }
}
