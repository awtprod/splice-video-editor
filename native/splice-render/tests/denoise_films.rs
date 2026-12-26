//! What the noise reduction is worth, in numbers, next to `ffmpeg`'s hqdn3d and nlmeans at the
//! strength that is best for each film. Not run by default (`-- --ignored --nocapture`).
//!
//! `SPLICE_FILMS`: a folder of more films, `name.clean.mkv` with `name.low.mkv`, `name.mid.mkv` and
//! `name.high.mkv`, 640 x 360 (public test sequences, say; none are in this repository).
//! `SPLICE_FILMS_OUT`: where pictures to look at go.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use splice_render::denoise::measure::{Measure, usual_levels};
use splice_render::denoise::{Show, read_planes};
use splice_render::{Denoise, Denoiser, Gpu, GpuFrame, Noise, Uploader};
use splice_testmedia as tm;

mod common;
mod films;

use films::*;

const W: usize = 640;
const H: usize = 360;
/// The frames that are judged.
const SEEN: [usize; 3] = [5, 6, 8];

/// The noise as it is (the clean picture is known here).
pub fn truth(clean: &Frame, noisy: &Frame) -> Denoise {
    let bands = |i: usize| {
        let e = noisy[i].with(&clean[i], |a, b| a - b);
        let blur = |p: &Plane, s: isize| {
            let k = [0.0625, 0.25, 0.375, 0.25, 0.0625];
            let a = Plane::new(p.w, p.h, |x, y| {
                (0..5).map(|j| k[j] * p.at(x as isize + (j as isize - 2) * s, y as isize)).sum()
            });
            Plane::new(p.w, p.h, |x, y| {
                (0..5).map(|j| k[j] * a.at(x as isize, y as isize + (j as isize - 2) * s)).sum()
            })
        };
        let strength = blur(&clean[0], 2).map(|y| 0.78 + 0.6 * (-y.max(0.0) / 0.3).exp());
        let k = clean[0].w / clean[i].w;
        let one = blur(&e, 1);
        let two = blur(&one, 2);
        let sd = |a: &Plane, b: &Plane| {
            let d = a.with(b, |a, b| a - b);
            let s: f64 =
                (0..d.d.len()).map(|j| f64::from(d.d[j] / strength.d[(j / d.w * k) * W + j % d.w * k]).powi(2)).sum();
            (s / d.d.len() as f64).sqrt()
        };
        let (a, b) = (sd(&e, &one), sd(&one, &two));
        Noise { level: a, grain: b / a }
    };
    Denoise { luma: bands(0), colour: bands(1), levels: usual_levels(), amounts: [1.0; 2] }
}

/// What the clip itself says (as a user has it).
fn measured(noisy: &[Frame], depth: u32) -> Denoise {
    let mut m = Measure::default();
    for i in [1, 5, 9] {
        m.add(&decoded(&noisy[i], depth), Some(&decoded(&noisy[i + 1], depth)));
    }
    m.done().expect("there is noise").noise
}

pub fn run(gpu: &Gpu, d: &mut Denoiser, frames: &[GpuFrame], k: usize, near: usize, with: &Denoise) -> Frame {
    let others: Vec<&GpuFrame> =
        (0..frames.len()).filter(|i| *i != k && i.abs_diff(k) <= near).map(|i| &frames[i]).collect();
    let made = d.run(gpu, &frames[k], &others, with, Show::Picture).unwrap().unwrap();
    let p = read_planes(gpu, &made).unwrap();
    let (cw, ch) = (W / 2, H / 2);
    [
        Plane::new(W, H, |x, y| (f32::from(p[0][y * W + x]) / 256.0 - 16.0) / 219.0),
        Plane::new(cw, ch, |x, y| (f32::from(p[1][(y * cw + x) * 2]) / 256.0 - 128.0) / 224.0),
        Plane::new(cw, ch, |x, y| (f32::from(p[1][(y * cw + x) * 2 + 1]) / 256.0 - 128.0) / 224.0),
    ]
}

/// dB of brightness and of colour, over the frames judged.
fn score(clean: &[Frame], seen: &[Frame]) -> (f64, f64) {
    let all = |_: usize, _: usize| true;
    let n = seen.len() as f64;
    let of =
        |i: usize, m: usize| SEEN.iter().zip(seen).map(|(k, f)| error(&clean[*k][i], &f[i], m, all)).sum::<f64>() / n;
    (db(of(0, 8)), db((of(1, 4) + of(2, 4)) / 2.0))
}

/// `jobs` side by side, their results in order.
fn side_by_side<T: Send>(n: usize, threads: usize, job: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let (next, out) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    let r = job(i);
                    out.lock().unwrap().push((i, r));
                }
            });
        }
    });
    let mut out = out.into_inner().unwrap();
    out.sort_by_key(|r| r.0);
    out.into_iter().map(|r| r.1).collect()
}

struct Film {
    name: String,
    level: &'static str,
    path: PathBuf,
    depth: u32,
    clean: Vec<Frame>,
}

fn drawn(dir: &Path) -> Vec<Film> {
    let coarse = |c: Camera| Camera { coarse: true, ..c };
    let log = |c: Camera| Camera { curve: Curve::Log, ..c };
    let scenes = [
        ("still", Scene::Still, false),
        ("pan", Scene::Pan(3.4, 0.6), false),
        ("fast pan", Scene::Pan(11.3, -2.2), false),
        ("ball", Scene::Ball, false),
        ("sway", Scene::Sway, false),
        ("log, ball", Scene::Ball, true),
    ];
    let mut jobs = Vec::new();
    for (name, scene, is_log) in scenes {
        jobs.extend([LOW, MID, HIGH].map(|c| (name, scene, if is_log { log(c) } else { c })));
    }
    jobs.push(("coarse, pan", Scene::Pan(3.4, 0.6), coarse(HIGH)));
    let one = |i: usize| {
        let (name, scene, camera) = jobs[i];
        let (clean, noisy) = film(scene, &camera, W, H, 11, i as u64 + 1);
        let depth = if camera.curve == Curve::Log { 10 } else { 8 };
        let path = dir.join(format!("{i}.mkv"));
        let codec = h264(W, H);
        record(&path, &noisy, depth, &codec.iter().map(String::as_str).collect::<Vec<_>>());
        Film { name: name.into(), level: camera.name, path, depth, clean }
    };
    side_by_side(jobs.len(), 4, one)
}

fn found(dir: &Path) -> Vec<Film> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("SPLICE_FILMS is a folder")
        .filter_map(|e| Some(e.ok()?.file_name().to_str()?.strip_suffix(".clean.mkv")?.to_string()))
        .collect();
    names.sort();
    let mut all = Vec::new();
    for name in names {
        let clean = read(&dir.join(format!("{name}.clean.mkv")), W, H, 11, 16, "");
        for level in ["low", "mid", "high"] {
            let path = dir.join(format!("{name}.{level}.mkv"));
            all.push(Film { name: name.clone(), level, path, depth: 8, clean: clean.clone() });
        }
    }
    all
}

/// The best of `filter` at these strengths: (dB of brightness, strength), (dB of colour, strength).
fn best(f: &Film, filter: &str, strengths: &[f64]) -> [(f64, f64); 2] {
    let mut top = [(f64::MIN, 0.0); 2];
    for s in strengths {
        let all = read(&f.path, W, H, 9, 16, &format!("{filter}={s}"));
        let seen: Vec<Frame> = SEEN.iter().map(|k| all[*k].clone()).collect();
        let (y, c) = score(&f.clean, &seen);
        for (top, v) in top.iter_mut().zip([y, c]) {
            if v > top.0 {
                *top = (v, *s);
            }
        }
    }
    top
}

#[test]
#[ignore = "a measurement: run with --ignored"]
fn table() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-films");
    let films = match std::env::var_os("SPLICE_FILMS") {
        Some(d) => found(Path::new(&d)),
        None => drawn(&dir),
    };
    let others = std::env::var_os("SPLICE_FILMS_ALONE").is_none().then(|| {
        side_by_side(films.len(), 6, |i| {
            let (nl, hq): (&[f64], &[f64]) = match films[i].level {
                "low" => (&[1.5, 2.5, 3.5], &[1.5, 2.5, 4.0, 6.0]),
                "mid" => (&[2.5, 3.5, 5.0], &[4.0, 6.0, 9.0, 13.0]),
                _ => (&[5.0, 7.0, 10.0], &[6.0, 9.0, 13.0, 20.0]),
            };
            (best(&films[i], "hqdn3d", hq), best(&films[i], "nlmeans", nl))
        })
    });
    println!("brightness and colour in dB; hqdn3d and nlmeans at their best of several strengths");
    println!(
        "film             | as it is    | hqdn3d      | nlmeans     | in the frame | one each side | two each side | measured to true level (grain) Y | C | levels"
    );
    let mut d = Denoiser::new(&gpu);
    for (i, f) in films.iter().enumerate() {
        let noisy = read(&f.path, W, H, 11, f.depth, "");
        let mut up = Uploader::new();
        let frames: Vec<GpuFrame> = noisy.iter().map(|n| up.upload(&gpu, &decoded(n, f.depth)).unwrap()).collect();
        let known = truth(&f.clean[6], &noisy[6]);
        let with = if std::env::var_os("SPLICE_FILMS_KNOWN").is_some() { known } else { measured(&noisy, f.depth) };
        let told = |a: Noise, b: Noise| format!("{:.2} ({:.2} {:.2})", a.level / b.level, a.grain, b.grain);
        let was: Vec<Frame> = SEEN.iter().map(|k| noisy[*k].clone()).collect();
        let mut row = format!("{:12} {:4}", f.name, f.level);
        let mut put = |(y, c): (f64, f64)| row.push_str(&format!(" | {y:5.2} {c:5.2}"));
        put(score(&f.clean, &was));
        if let Some(o) = &others {
            put((o[i].0[0].0, o[i].0[1].0));
            put((o[i].1[0].0, o[i].1[1].0));
        }
        for near in 0..=2 {
            let seen: Vec<Frame> = SEEN.iter().map(|k| run(&gpu, &mut d, &frames, *k, near, &with)).collect();
            put(score(&f.clean, &seen));
            if let (Some(out), true) = (std::env::var_os("SPLICE_FILMS_OUT"), near != 1) {
                let name = format!("{}.{}.{near}.mkv", f.name.replace([',', ' '], "-"), f.level);
                record(&Path::new(&out).join(name), &seen[1..2], 16, &["-c:v", "ffv1"]);
            }
        }
        let (y, c) = (told(with.luma, known.luma), told(with.colour, known.colour));
        println!("{row} | {y} | {c} | {:.2?}", with.levels);
        if let Some(out) = std::env::var_os("SPLICE_FILMS_OUT") {
            for (what, frame) in [("clean", &f.clean[6]), ("noisy", &noisy[6])] {
                let name = format!("{}.{}.{what}.mkv", f.name.replace([',', ' '], "-"), f.level);
                record(&Path::new(&out).join(name), std::slice::from_ref(frame), 16, &["-c:v", "ffv1"]);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The tile of the wall a pixel shows (see `films::wall`), its frame left out.
fn tile(x: usize, y: usize) -> Option<usize> {
    let (px, py) = (x % 213, y % 180);
    (px > 20 && px < 193 && py > 22 && py < 158).then(|| (x / 213 + y / 180 * 3) % 6)
}

/// How much of `clean`'s fine detail `seen` still has (1: all), and the noise beside it.
fn kept(clean: &Plane, seen: &Plane, part: impl Fn(usize, usize) -> bool) -> f64 {
    let fine = |p: &Plane| p.with(&p.blurred([0.25, 0.5, 0.25]).blurred([0.25, 0.5, 0.25]), |a, b| a - b);
    let (a, b) = (fine(clean), fine(seen));
    let (mut ab, mut aa) = (0.0, 0.0);
    for i in (0..a.d.len()).filter(|i| part(i % a.w, i / a.w)) {
        ab += f64::from(a.d[i]) * f64::from(b.d[i]);
        aa += f64::from(a.d[i]).powi(2);
    }
    ab / aa
}

/// Ghosts at a moving edge, fine detail at the same quiet of what is flat, and flicker.
#[test]
#[ignore = "a measurement: run with --ignored"]
fn ghosts_detail_and_flicker() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-rules");
    let mut jobs = Vec::new();
    for c in [LOW, MID, HIGH] {
        jobs.extend([("still", Scene::Still, c), ("ball", Scene::Ball, c)]);
    }
    let films = side_by_side(jobs.len(), 3, |i| {
        let (name, scene, c) = jobs[i];
        let (clean, noisy) = film(scene, &c, W, H, 11, 77 + i as u64);
        let path = dir.join(format!("{i}.mkv"));
        let codec = h264(W, H);
        record(&path, &noisy, 8, &codec.iter().map(String::as_str).collect::<Vec<_>>());
        Film { name: name.into(), level: c.name, path, depth: 8, clean }
    });
    let mut d = Denoiser::new(&gpu);
    for f in &films {
        let noisy = read(&f.path, W, H, 11, 8, "");
        let mut up = Uploader::new();
        let frames: Vec<GpuFrame> = noisy.iter().map(|n| up.upload(&gpu, &decoded(n, 8)).unwrap()).collect();
        let with = measured(&noisy, 8);
        let ours: Vec<[Frame; 2]> =
            (0..3).map(|near| [5, 6].map(|k| run(&gpu, &mut d, &frames, k, near, &with))).collect();
        if f.name == "ball" {
            // Within twelve pixels of the ball's edge, and by its colour, which only it has.
            let edge = |x: usize, y: usize| {
                let (cx, cy, r) = ball(6);
                (((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt() - r).abs() < 12.0
            };
            let at = |i: usize, p: &Frame| {
                let part = |x: usize, y: usize| edge(x * W / p[i].w, y * W / p[i].w);
                db(error(&f.clean[6][i], &p[i], 4, part))
            };
            let row =
                |i| [&noisy[6], &ours[0][1], &ours[1][1], &ours[2][1]].map(|p| format!("{:.2}", at(i, p))).join(" ");
            println!("edge {:4}: as it is, in the frame, one, two each side: Y {} | Cr {}", f.level, row(0), row(2));
            continue;
        }
        let sd = |p: &[Frame; 2]| error(&p[0][0], &p[1][0], 4, |_, _| true).sqrt() * 219.0;
        let was = [noisy[5].clone(), noisy[6].clone()];
        println!(
            "flicker {:4} (codes of 8 bits from one frame to the next): as it is {:.2}, in the frame {:.2}, one {:.2}, two each side {:.2}",
            f.level,
            sd(&was),
            sd(&ours[0]),
            sd(&ours[1]),
            sd(&ours[2])
        );
        let flat = |p: &Frame| error(&f.clean[6][0], &p[0], 0, |x, y| tile(x, y) == Some(3));
        let strengths = [1.0, 1.5, 2.0, 2.5, 3.0, 3.5, 4.5, 5.5, 7.0, 9.0, 12.0, 16.0];
        let theirs = side_by_side(strengths.len(), 6, |i| {
            read(&f.path, W, H, 7, 16, &format!("nlmeans={}", strengths[i])).swap_remove(6)
        });
        for near in [0, 2] {
            let mine = &ours[near][1];
            // nlmeans at the strength that leaves what is flat as quiet (or its quietest).
            let same = theirs.iter().find(|p| flat(p) <= flat(mine));
            let same = same.unwrap_or_else(|| theirs.iter().min_by(|a, b| flat(a).total_cmp(&flat(b))).unwrap());
            print!(
                "detail {:4} {near} each side: flat {:.2} (nlmeans {:.2}) |",
                f.level,
                db(flat(mine)),
                db(flat(same))
            );
            for (name, t) in [("grass", 0), ("cloth", 1), ("hair", 2), ("print", 4), ("stone", 5)] {
                let part = |x: usize, y: usize| tile(x, y) == Some(t);
                let e = |p: &Frame| db(error(&f.clean[6][0], &p[0], 0, part));
                let k = |p: &Frame| kept(&f.clean[6][0], &p[0], part) * 100.0;
                print!(" {name} {:.0} % {:.1} dB (nlmeans {:.0} % {:.1} dB)", k(mine), e(mine), k(same), e(same));
            }
            println!();
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a frame costs: how long this GPU takes (`SPLICE_TEST_GPU=hardware` for a real one).
#[test]
#[ignore = "a measurement: run with --ignored"]
fn cost() {
    let Some(gpu) = common::gpu() else { return };
    let with = Denoise {
        luma: Noise { level: 0.015, grain: 0.45 },
        colour: Noise { level: 0.011, grain: 0.4 },
        levels: usual_levels(),
        amounts: [1.0; 2],
    };
    for (w, h) in [(1920, 1080), (3840, 2160)] {
        let grey = |k: usize| Plane::new(w >> k, h >> k, |x, y| ((x * 7 + y * 13) % 17) as f32 / 200.0);
        let f = [grey(0).map(|v| v + 0.3), grey(1), grey(1)];
        let mut up = Uploader::new();
        let frames: Vec<GpuFrame> = (0..5).map(|_| up.upload(&gpu, &decoded(&f, 10)).unwrap()).collect();
        for near in [0, 2, 4] {
            let mut d = Denoiser::new(&gpu);
            let others: Vec<&GpuFrame> = frames[1..=near].iter().collect();
            let mut took = Vec::new();
            for _ in 0..3 {
                let t = std::time::Instant::now();
                let _made = d.run(&gpu, &frames[0], &others, &with, Show::Picture).unwrap().unwrap();
                gpu.wait();
                took.push(t.elapsed().as_secs_f64() * 1e3);
            }
            took.sort_by(f64::total_cmp);
            println!(
                "{w} x {h}, {near} neighbours: {:.0} ms, {} working textures, {:.0} MB",
                took[0],
                d.held(),
                d.bytes() as f64 / 1e6
            );
        }
    }
}
