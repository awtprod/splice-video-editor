//! Films whose clean picture is known, with a camera's noise and a camera's codec: what the noise
//! reduction is measured on. Everything here is drawn; nothing is a photograph.
//!
//! The noise is a sensor's (its variance grows with the light, and red and blue are coarser than
//! green), is added to the light, goes through the camera's curve, is halved in colour, and through
//! H.264 at the bits a camera spends.

#![allow(dead_code)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use splice_media::color::RawColor;
use splice_media::{ColorInfo, Pixel, Plane as Bytes, VideoFrame, frame::layout_of};
use splice_testmedia as tm;

/// One plane of numbers: brightness 0 (black) to 1 (white), colours -0.5 to 0.5.
#[derive(Clone)]
pub struct Plane {
    pub w: usize,
    pub h: usize,
    pub d: Vec<f32>,
}

/// Y', Cb, Cr at 4:2:0.
pub type Frame = [Plane; 3];

impl Plane {
    pub fn new(w: usize, h: usize, f: impl Fn(usize, usize) -> f32) -> Plane {
        Plane { w, h, d: (0..w * h).map(|i| f(i % w, i / w)).collect() }
    }

    pub fn at(&self, x: isize, y: isize) -> f32 {
        let (x, y) = (x.clamp(0, self.w as isize - 1), y.clamp(0, self.h as isize - 1));
        self.d[y as usize * self.w + x as usize]
    }

    pub fn map(&self, f: impl Fn(f32) -> f32) -> Plane {
        Plane { d: self.d.iter().map(|v| f(*v)).collect(), ..*self }
    }

    pub fn with(&self, o: &Plane, f: impl Fn(f32, f32) -> f32) -> Plane {
        Plane { d: self.d.iter().zip(&o.d).map(|(a, b)| f(*a, *b)).collect(), ..*self }
    }

    pub fn blurred(&self, k: [f32; 3]) -> Plane {
        let sum = |i: usize, at: &dyn Fn(isize) -> f32| (0..3).map(|j| k[j] * at(i as isize + j as isize - 1)).sum();
        let a = Plane::new(self.w, self.h, |x, y| sum(x, &|x| self.at(x, y as isize)));
        Plane::new(self.w, self.h, |x, y| sum(y, &|y| a.at(x as isize, y)))
    }
}

/// Numbers that look random and are the same on every machine.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Normally distributed (the sum of twelve even ones: no function a platform rounds its own way).
    pub fn gauss(&mut self) -> f32 {
        let (a, b, c) = (self.next(), self.next(), self.next());
        let mut sum = 0u64;
        for v in [a, b, c] {
            sum += (v & 0xffff) + (v >> 16 & 0xffff) + (v >> 32 & 0xffff) + (v >> 48);
        }
        (sum as f64 / 65535.0 - 6.0) as f32
    }
}

fn lattice(x: i64, y: i64, seed: u64) -> f32 {
    let mut r = Rng((x as u64).wrapping_mul(0x1656_67b1_9e37_79f9) ^ (y as u64).rotate_left(32) ^ seed << 17);
    r.next();
    (r.next() >> 40) as f32 / (1u64 << 24) as f32
}

/// Smooth noise, one bump to a unit.
fn bumps(x: f32, y: f32, seed: u64) -> f32 {
    let (ix, iy) = (x.floor(), y.floor());
    let s = |t: f32| t * t * (3.0 - 2.0 * t);
    let (fx, fy) = (s(x - ix), s(y - iy));
    let (ix, iy) = (ix as i64, iy as i64);
    let row = |j| lattice(ix, iy + j, seed) * (1.0 - fx) + lattice(ix + 1, iy + j, seed) * fx;
    row(0) * (1.0 - fy) + row(1) * fy
}

fn cloudy(x: f32, y: f32, seed: u64) -> f32 {
    let octave = |k: f32| bumps(x * k, y * k, seed + k as u64) / k;
    (octave(1.0) + octave(2.0) + octave(4.0) + octave(8.0)) / 1.875
}

/// The light a painted wall with things on it sends back, at a place in pixels of a 640 x 360 view.
fn wall(x: f32, y: f32) -> [f32; 3] {
    // Darker to the left and below, as a room at night.
    let lamp = 0.06 + 0.5 * (1.0 - ((x - 420.0).powi(2) + (y - 60.0).powi(2)).sqrt() / 640.0).clamp(0.0, 1.0).powi(2);
    let scaled = |c: [f32; 3], k: f32| c.map(|v| v * k * lamp);
    let (px, py) = (x.rem_euclid(213.0), y.rem_euclid(180.0));
    let tile = ((x / 213.0).floor() as i64 + (y / 180.0).floor() as i64 * 3).rem_euclid(6);
    let inner = px > 12.0 && px < 201.0 && py > 14.0 && py < 166.0;
    if !inner {
        return scaled([0.8, 0.72, 0.6], 0.8 + 0.2 * cloudy(x / 40.0, y / 40.0, 3));
    }
    match tile {
        // Grass: blades that lean this way and that.
        0 => {
            let lean = bumps(x / 60.0, y / 60.0, 11) - 0.5;
            let blade =
                0.6 * bumps((x + lean * y) / 1.9, y / 14.0, 12) + 0.4 * bumps((x - 0.4 * y) / 2.6, y / 18.0, 13);
            scaled([0.22, 0.5, 0.12], 0.3 + 1.4 * blade)
        }
        // Cloth, woven.
        1 => {
            let fold = 0.75 + 0.25 * (x / 31.0 + 0.8 * (y / 47.0).sin()).sin();
            let weave = (x * std::f32::consts::TAU / 3.7).sin() * (y * std::f32::consts::TAU / 4.3).sin();
            scaled([0.45, 0.2, 0.25], fold * (1.0 + 0.3 * weave))
        }
        // Hair.
        2 => {
            let bend = 14.0 * (y / 55.0).sin() + 4.0 * bumps(x / 30.0, y / 50.0, 21);
            let strand = bumps((x + bend) / 1.6, y / 90.0, 22) * bumps((x + bend) / 9.0, y / 120.0, 23);
            scaled([0.5, 0.33, 0.2], 0.1 + 2.0 * strand)
        }
        // Something smooth and round, as skin.
        3 => {
            let r = (((px - 106.0) / 85.0).powi(2) + ((py - 90.0) / 70.0).powi(2)).min(1.0);
            let pores = 0.03 * (bumps(x / 2.2, y / 2.2, 31) - 0.5);
            scaled([0.85, 0.58, 0.45], 0.35 + 0.65 * (1.0 - r).sqrt() + pores)
        }
        // Print: small hard edges.
        4 => {
            let (cx, cy) = ((px / 7.0).floor() as i64, (py / 11.0).floor() as i64);
            let ink = cy % 2 == 0 && lattice(cx, cy, 41) > 0.35 && px.rem_euclid(7.0) > 1.6;
            if ink { scaled([0.07, 0.07, 0.09], 1.0) } else { scaled([0.9, 0.88, 0.82], 1.0) }
        }
        // Stone.
        _ => scaled([0.55, 0.55, 0.6], 0.3 + 1.0 * cloudy(x / 9.0, y / 9.0, 51).powi(2) * 1.6),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scene {
    Still,
    /// The camera moves by this a frame.
    Pan(f32, f32),
    /// A ball crosses a wall that stands still.
    Ball,
    /// Everything sways and turns, and the light flickers.
    Sway,
}

/// The ball's middle in frame `i`, and its radius.
pub fn ball(i: usize) -> (f32, f32, f32) {
    (150.0 + 9.3 * i as f32, 150.0 + 2.1 * i as f32, 62.0)
}

/// The light at a pixel of frame `i` (`k`: how many of the 640 x 360 view's pixels one is).
fn light(scene: Scene, i: usize, x: f32, y: f32) -> [f32; 3] {
    let t = i as f32;
    match scene {
        Scene::Still => wall(x, y),
        Scene::Pan(dx, dy) => wall(x + dx * t, y + dy * t),
        Scene::Ball => {
            let (cx, cy, r) = ball(i);
            let (u, v) = (x - cx, y - cy);
            if u * u + v * v < r * r {
                let round = (1.0 - (u * u + v * v) / (r * r)).sqrt();
                let stripes = 0.6 + 0.4 * bumps(u / 5.0, v / 5.0, 61);
                [0.55, 0.12, 0.08].map(|c| c * (0.15 + 0.4 * round) * stripes)
            } else {
                wall(x, y)
            }
        }
        Scene::Sway => {
            let (a, s) = (0.012 * (t * 0.9).sin(), 1.0 + 0.004 * t);
            let (u, v) = ((x - 320.0) * s, (y - 180.0) * s);
            let wave = 3.0 * (y / 40.0 + t * 0.6).sin();
            let flicker = 1.0 + 0.04 * (t * 2.3).sin();
            wall(320.0 + u - a * v + wave, 180.0 + a * u + v).map(|c| c * flicker)
        }
    }
}

/// A frame's light, 2 x 2 places to a pixel.
pub fn draw(scene: Scene, i: usize, w: usize, h: usize) -> [Plane; 3] {
    let mut out = [(); 3].map(|()| Plane::new(w, h, |_, _| 0.0));
    for y in 0..h {
        for x in 0..w {
            for (a, b) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                let c = light(scene, i, x as f32 + a, y as f32 + b);
                (0..3).for_each(|k| out[k].d[y * w + x] += 0.25 * c[k]);
            }
        }
    }
    out
}

/// A camera's curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Curve {
    Rec709,
    /// A log curve of the usual kind: grey at 0.41, white far below 1.
    Log,
}

impl Curve {
    pub fn code(self, l: f32) -> f32 {
        match self {
            Curve::Rec709 if l < 0.018 => l * 4.5,
            Curve::Rec709 => 1.099 * l.powf(0.45) - 0.099,
            Curve::Log if l < 0.0112 => 0.0929 + 6.6 * l,
            Curve::Log => 0.4105 + 0.2557 * ((l + 0.01) / 0.19).log10(),
        }
    }
}

/// How noisy a camera is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub name: &'static str,
    /// Variance of a unit of light, and the deviation in the dark.
    pub shot: f32,
    pub read: f32,
    pub curve: Curve,
    /// Its picture is blown up by a half (as a phone's zoom does): coarser noise.
    pub coarse: bool,
}

pub const LOW: Camera = Camera { name: "low", shot: 4e-4, read: 0.003, curve: Curve::Rec709, coarse: false };
pub const MID: Camera = Camera { name: "mid", shot: 1.8e-3, read: 0.006, ..LOW };
pub const HIGH: Camera = Camera { name: "high", shot: 7e-3, read: 0.012, ..LOW };

fn halved(p: &Plane) -> Plane {
    Plane::new(p.w / 2, p.h / 2, |x, y| {
        let (x, y) = (2 * x as isize, 2 * y as isize);
        let row = |y| 0.125 * p.at(x - 1, y) + 0.25 * p.at(x, y) + 0.125 * p.at(x + 1, y);
        row(y) + row(y + 1)
    })
}

/// What a camera without noise records.
pub fn developed(light: &[Plane; 3], curve: Curve) -> Frame {
    let [r, g, b] = [0, 1, 2].map(|k| light[k].map(|l| curve.code(l)));
    let y = Plane::new(r.w, r.h, |x, y| {
        let i = y * r.w + x;
        0.2126 * r.d[i] + 0.7152 * g.d[i] + 0.0722 * b.d[i]
    });
    let cb = halved(&b.with(&y, |c, y| (c - y) / 1.8556));
    let cr = halved(&r.with(&y, |c, y| (c - y) / 1.5748));
    [y, cb, cr]
}

/// The light with one photograph's noise.
pub fn shot(light: &[Plane; 3], camera: &Camera, seed: u64) -> [Plane; 3] {
    let mut r = Rng(seed);
    [2.0f32, 1.0, 1.7]
        .iter()
        .enumerate()
        .map(|(c, gain)| {
            let p = &light[c];
            let mut n = Plane { d: (0..p.d.len()).map(|_| r.gauss()).collect(), ..*p };
            // Each colour is measured at its own sites and mixed from them between.
            n = if c == 1 {
                n.blurred([0.15, 0.7, 0.15]).map(|v| v / 0.535)
            } else {
                n.blurred([0.25, 0.5, 0.25]).map(|v| v / 0.375 * 0.8)
            };
            if camera.coarse {
                let small = n;
                n = Plane::new(p.w, p.h, |x, y| {
                    let (u, v) = (x as f32 / 1.5, y as f32 / 1.5);
                    let (i, j) = (u as isize, v as isize);
                    let (f, g) = (u - i as f32, v - j as f32);
                    (small.at(i, j) * (1.0 - f) + small.at(i + 1, j) * f) * (1.0 - g)
                        + (small.at(i, j + 1) * (1.0 - f) + small.at(i + 1, j + 1) * f) * g
                });
            }
            let sd = |l: f32| (camera.shot * gain * l.max(0.0) + (camera.read * gain).powi(2)).sqrt();
            p.with(&n, |l, n| (l + n * sd(l)).clamp(-0.01, 1.2))
        })
        .collect::<Vec<_>>()
        .try_into()
        .ok()
        .expect("three colours")
}

/// A film: its clean frames, and the noisy ones (not coded yet).
pub fn film(scene: Scene, camera: &Camera, w: usize, h: usize, n: usize, seed: u64) -> (Vec<Frame>, Vec<Frame>) {
    let mut made: Vec<Option<(Frame, Frame)>> = (0..n).map(|_| None).collect();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(6));
    std::thread::scope(|s| {
        for (t, part) in made.chunks_mut(n.div_ceil(threads)).enumerate() {
            s.spawn(move || {
                for (k, out) in part.iter_mut().enumerate() {
                    let i = t * n.div_ceil(threads) + k;
                    let light = draw(scene, i, w, h);
                    let noisy = shot(&light, camera, seed * 1000 + i as u64);
                    *out = Some((developed(&light, camera.curve), developed(&noisy, camera.curve)));
                }
            });
        }
    });
    made.into_iter().map(|f| f.expect("drawn")).unzip()
}

/// The samples as codes of limited range, `depth` bits in two bytes (one for eight).
fn bytes(f: &Frame, depth: u32) -> Vec<Vec<u8>> {
    let k = f32::from(1u16 << (depth - 8));
    let code = |v: f32, colour: bool| if colour { (v * 224.0 + 128.0) * k } else { (v * 219.0 + 16.0) * k };
    let max = (1u32 << depth) as f32 - 1.0;
    f.iter()
        .enumerate()
        .map(|(i, p)| {
            let codes = p.d.iter().map(|v| code(*v, i > 0).round().clamp(0.0, max) as u16);
            if depth == 8 { codes.map(|c| c as u8).collect() } else { codes.flat_map(u16::to_le_bytes).collect() }
        })
        .collect()
}

fn values(b: &[u8], w: usize, h: usize, depth: u32) -> Frame {
    let k = f32::from(1u16 << (depth - 8));
    let wide = if depth == 8 { 1 } else { 2 };
    let plane = |at: usize, w: usize, h: usize, colour: bool| {
        Plane::new(w, h, |x, y| {
            let i = (at + y * w + x) * wide;
            let c = if wide == 1 { f32::from(b[i]) } else { f32::from(u16::from_le_bytes([b[i], b[i + 1]])) } / k;
            if colour { (c - 128.0) / 224.0 } else { (c - 16.0) / 219.0 }
        })
    };
    let (cw, ch) = (w / 2, h / 2);
    [plane(0, w, h, false), plane(w * h, cw, ch, true), plane(w * h + cw * ch, cw, ch, true)]
}

pub fn pixel_name(depth: u32) -> &'static str {
    match depth {
        8 => "yuv420p",
        10 => "yuv420p10le",
        _ => "yuv420p16le",
    }
}

/// A frame as a decoder hands it out.
pub fn decoded(f: &Frame, depth: u32) -> VideoFrame {
    let format = match depth {
        8 => Pixel::YUV420P,
        10 => Pixel::YUV420P10LE,
        _ => Pixel::YUV420P16LE,
    };
    let wide = if depth == 8 { 1 } else { 2 };
    let planes = bytes(f, depth).into_iter().zip(f).map(|(data, p)| Bytes {
        data,
        width: p.w as u32,
        height: p.h as u32,
        row_bytes: p.w * wide,
    });
    let raw = RawColor { space: 1, range: 1, primaries: 1, trc: 1, chroma_location: 1 };
    let colour = ColorInfo::from_raw(raw, false, false, 1080);
    VideoFrame::from_planes(f[0].w as u32, f[0].h as u32, layout_of(format).unwrap(), planes.collect(), colour)
}

/// The film through a camera's codec, into a file.
pub fn record(path: &Path, frames: &[Frame], depth: u32, codec: &[&str]) {
    let size = format!("{}x{}", frames[0][0].w, frames[0][0].h);
    let mut c = Command::new(tm::ffmpeg_program())
        .args(["-nostdin", "-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", pixel_name(depth), "-s", &size])
        .args(["-r", "25", "-i", "-"])
        .args(codec)
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("run ffmpeg");
    let mut to = c.stdin.take().expect("piped");
    for f in frames {
        bytes(f, depth).iter().for_each(|p| to.write_all(p).expect("ffmpeg reads"));
    }
    drop(to);
    assert!(c.wait().expect("ffmpeg ends").success());
}

/// H.264 at the bits per pixel of a camera's 50 Mb/s in HD. (The same number of threads
/// everywhere: x264's result depends on it.)
pub fn h264(w: usize, h: usize) -> Vec<String> {
    let rate = format!("{}k", 50_000 * w * h / (1920 * 1080));
    let args = ["-c:v", "libx264", "-preset", "medium", "-threads", "4", "-b:v", &rate, "-maxrate", &rate];
    args.iter().chain(&["-bufsize", &rate, "-g", "12", "-bf", "2"]).map(|s| s.to_string()).collect()
}

pub fn read(path: &Path, w: usize, h: usize, n: usize, depth: u32, filter: &str) -> Vec<Frame> {
    let n = n.to_string();
    let mut args = vec!["-i", path.to_str().expect("a UTF-8 path")];
    if !filter.is_empty() {
        args.extend(["-vf", filter]);
    }
    args.extend(["-frames:v", &n, "-pix_fmt", pixel_name(depth), "-f", "rawvideo", "-"]);
    let raw = tm::ffmpeg_output(&args);
    let size = w * h * 3 / 2 * if depth == 8 { 1 } else { 2 };
    raw.chunks_exact(size).map(|b| values(b, w, h, depth)).collect()
}

/// The mean square of what differs (in a part of the picture, `m` from its edges).
pub fn error(a: &Plane, b: &Plane, m: usize, part: impl Fn(usize, usize) -> bool) -> f64 {
    let (mut sum, mut n) = (0.0, 0.0);
    for y in m..a.h - m {
        for x in (m..a.w - m).filter(|x| part(*x, y)) {
            sum += f64::from(a.d[y * a.w + x] - b.d[y * a.w + x]).powi(2);
            n += 1.0;
        }
    }
    sum / f64::max(n, 1.0)
}

pub fn db(error: f64) -> f64 {
    -10.0 * error.max(1e-12).log10()
}
