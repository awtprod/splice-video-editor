//! Pictures of a thing that moves by a known path, for tests of tracking: a disc with a pattern of
//! its own before a background that may move too, with what a camera adds (blur, noise, a change of
//! light, fields) and something that goes over it.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::{Rng, ffmpeg_program};

/// Where the thing is at a time, in frames: its middle in pixels (0 is the middle of the first
/// pixel), its size (1: its own) and how far it has turned (radians, clockwise).
pub type At = [f64; 4];

pub struct Moving<'a> {
    pub width: usize,
    pub height: usize,
    /// Pixels, at size 1.
    pub radius: f64,
    pub rate: &'a str,
    pub frames: usize,
    pub thing: &'a (dyn Fn(f64) -> At + Sync),
    /// How far the background has moved, pixels.
    pub world: &'a (dyn Fn(f64) -> [f64; 2] + Sync),
    /// The light: a factor and something added (1 is white).
    pub light: &'a (dyn Fn(f64) -> [f64; 2] + Sync),
    /// Something else covers the picture from its left edge to here, pixels.
    pub cover: &'a (dyn Fn(f64) -> f64 + Sync),
    /// The part of a frame's time the shutter is open.
    pub shutter: f64,
    /// How strong the noise is (1 is white), new in every frame.
    pub noise: f64,
    /// Two fields half a frame apart, the upper one first.
    pub fields: bool,
    /// The patterns' contrast: 1, or 0 for a flat thing on a flat background.
    pub contrast: f64,
    /// Frames' times in frames, for a variable rate.
    pub times: Option<&'a (dyn Fn(usize) -> f64 + Sync)>,
}

impl Default for Moving<'_> {
    fn default() -> Self {
        Moving {
            width: 640,
            height: 360,
            radius: 50.0,
            rate: "24",
            frames: 48,
            thing: &|_| [320.0, 180.0, 1.0, 0.0],
            world: &|_| [0.0; 2],
            light: &|_| [1.0, 0.0],
            cover: &|_| 0.0,
            shutter: 0.0,
            noise: 0.0,
            fields: false,
            contrast: 1.0,
            times: None,
        }
    }
}

/// A square of a pattern without repeats, 0 to 1, that goes on beyond its edges mirrored.
struct Pattern(Vec<f32>);

const SIDE: usize = 1024;

impl Pattern {
    /// Blots of every size from `large` pixels down to 4.
    fn new(seed: u64, large: f64) -> Pattern {
        let mut rng = Rng::new(seed);
        let mut v = vec![0f32; SIDE * SIDE];
        let (mut cell, mut weight, mut sum) = (large, 1.0f64, 0.0);
        while cell >= 4.0 {
            let n = (SIDE as f64 / cell) as usize + 2;
            let grid: Vec<f64> = (0..n * n).map(|_| rng.below(10_001) as f64 / 1e4).collect();
            let along: Vec<(usize, f64)> = (0..SIDE)
                .map(|i| {
                    let at = i as f64 / cell;
                    let part = at.fract();
                    (at as usize, part * part * (3.0 - 2.0 * part))
                })
                .collect();
            for (y, &(gy, fy)) in along.iter().enumerate() {
                let (a, b) = (&grid[gy * n..], &grid[(gy + 1) * n..]);
                for (x, &(gx, fx)) in along.iter().enumerate() {
                    let top = a[gx] + (a[gx + 1] - a[gx]) * fx;
                    let low = b[gx] + (b[gx + 1] - b[gx]) * fx;
                    v[y * SIDE + x] += (weight * (top + (low - top) * fy)) as f32;
                }
            }
            sum += weight;
            weight *= 0.7;
            cell /= 2.0;
        }
        // (Its middle values pulled apart: blots with edges.)
        let of = |v: f32| (0.5 + 3.0 * (f64::from(v) / sum - 0.5)).clamp(0.05, 0.95) as f32;
        v.iter_mut().for_each(|v| *v = of(*v));
        Pattern(v)
    }

    fn at(&self, x: f64, y: f64) -> f64 {
        let fold = |v: f64| {
            let v = v.rem_euclid(2.0 * (SIDE - 1) as f64);
            if v > (SIDE - 1) as f64 { 2.0 * (SIDE - 1) as f64 - v } else { v }
        };
        let (x, y) = (fold(x), fold(y));
        let (i, j) = ((x as usize).min(SIDE - 2), (y as usize).min(SIDE - 2));
        let (fx, fy) = ((x - i as f64) as f32, (y - j as f64) as f32);
        let (a, b) = (&self.0[j * SIDE + i..], &self.0[(j + 1) * SIDE + i..]);
        let (top, low) = (a[0] + (a[1] - a[0]) * fx, b[0] + (b[1] - b[0]) * fx);
        f64::from(top + (low - top) * fy)
    }
}

/// Makes the file, encoded as `codec` says (output options of ffmpeg). The thing is orange, the
/// background a dull blue.
pub fn moving(path: &Path, m: &Moving, codec: &[&str]) {
    let large = m.width as f64 / 20.0;
    let patterns = [Pattern::new(3, large), Pattern::new(1, (m.radius / 2.0).max(8.0)), Pattern::new(7, large)];
    let size = format!("{}x{}", m.width, m.height);
    let mut args: Vec<String> =
        ["-nostdin", "-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "yuv444p16le", "-s"].map(String::from).to_vec();
    args.extend([&size, "-color_range", "tv", "-r", m.rate, "-i", "-"].map(String::from));
    let mut filters = vec!["setparams=range=tv:colorspace=bt709".to_string()];
    if m.fields {
        filters.push("setfield=tff".into());
    }
    if let Some(times) = m.times {
        // (A sum with one term for each frame.)
        let each: Vec<String> = (0..m.frames).map(|i| format!("eq(N,{i})*{:.6}", times(i))).collect();
        filters.push(format!("setpts='({})/FRAME_RATE/TB'", each.join("+")));
        args.extend(["-fps_mode", "passthrough", "-enc_time_base", "1:90000"].map(String::from));
    }
    args.extend(["-vf".into(), filters.join(",")]);
    args.extend(codec.iter().map(|a| a.to_string()));
    args.push(path.to_string_lossy().into_owned());
    let mut child = Command::new(ffmpeg_program()).args(&args).stdin(Stdio::piped()).spawn().expect("run ffmpeg");
    let mut pipe = child.stdin.take().expect("its input");
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(12);
    for group in (0..m.frames).collect::<Vec<_>>().chunks(threads) {
        let made: Vec<Vec<u8>> = std::thread::scope(|s| {
            let work: Vec<_> = group
                .iter()
                .map(|&i| {
                    s.spawn({
                        let patterns = &patterns;
                        move || picture(m, patterns, i)
                    })
                })
                .collect();
            work.into_iter().map(|w| w.join().expect("a picture")).collect()
        });
        made.iter().for_each(|p| pipe.write_all(p).expect("ffmpeg reads the pictures"));
    }
    drop(pipe);
    assert!(child.wait().expect("ffmpeg ends").success(), "ffmpeg {args:?} failed");
}

fn picture(m: &Moving, [behind, own, over]: &[Pattern; 3], number: usize) -> Vec<u8> {
    let (w, h) = (m.width, m.height);
    let shots = if m.shutter > 0.0 { 9 } else { 1 };
    let time = m.times.map_or(number as f64, |t| t(number));
    let flat = |v: f64| 0.5 + (v - 0.5) * m.contrast;
    let mut luma = vec![0f64; w * h];
    let mut part = vec![0f64; w * h];
    let fields: &[(usize, f64)] = if m.fields { &[(0, 0.0), (1, 0.5)] } else { &[(0, 0.0)] };
    for &(field, later) in fields {
        for shot in 0..shots {
            let t = time
                + later
                + m.shutter * (f64::from(shot) / f64::from(shots) - 0.5 * f64::from(shots - 1) / f64::from(shots));
            let ([cx, cy, size, turn], [wx, wy], edge) = ((m.thing)(t), (m.world)(t), (m.cover)(t));
            let (sin, cos) = turn.sin_cos();
            let far = m.radius * size + 1.0;
            for y in (field..h).step_by(fields.len()) {
                for x in 0..w {
                    let (fx, fy) = (x as f64, y as f64);
                    let (mut v, mut inside) = (0.0, 0.0);
                    if fx < edge {
                        v = over.at(fx - edge, fy);
                    } else {
                        let (dx, dy) = (fx - cx, fy - cy);
                        if dx.abs() <= far && dy.abs() <= far {
                            inside = (far - 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
                            if inside > 0.0 {
                                let (u, w) = ((cos * dx + sin * dy) / size, (cos * dy - sin * dx) / size);
                                v = inside * own.at(u + 500.0, w + 500.0);
                            }
                        }
                        if inside < 1.0 {
                            v += (1.0 - inside) * behind.at(fx - wx + 40.0, fy - wy + 40.0);
                        }
                    }
                    luma[y * w + x] += flat(v) / f64::from(shots);
                    part[y * w + x] += inside / f64::from(shots);
                }
            }
        }
    }
    let [gain, lift] = (m.light)(time);
    let mut rng = Rng::new(number as u64 + 11);
    let mut out = Vec::with_capacity(w * h * 6);
    let mut put = |v: f64| out.extend(((v * 256.0).round() as u16).to_le_bytes());
    for v in &luma {
        let noise = (rng.below(20_001) as f64 + rng.below(20_001) as f64) / 2e4 - 1.0;
        put(16.0 + 219.0 * (v * gain + lift + noise * m.noise).clamp(0.0, 1.0));
    }
    for (blue, orange) in [(135.0, 92.0), (123.0, 172.0)] {
        part.iter().for_each(|p| put(blue + (orange - blue) * p));
    }
    out
}
