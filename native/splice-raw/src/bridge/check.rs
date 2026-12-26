//! `splice raw check FILE`: one clip and the installed library, tried in one go. It answers what the
//! tests' stand-in cannot: whether the real library does what its documentation says. The report
//! has no paths, file names, reel names, timecodes or serial numbers in it, so it can be passed on.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use super::wire::Look;
use super::{Clip, Picture, Shot, pool};
use crate::settings::{RawFormat, RawSettings};
use crate::{Error, vendor};

/// Where the report goes, and whether everything was right.
struct Report<'a> {
    say: &'a mut dyn FnMut(&str),
    /// Words that must not be in it: the clip's path and the parts of it.
    hide: Vec<String>,
    problems: u32,
}

impl Report<'_> {
    fn line(&mut self, text: &str) {
        let mut text = text.to_owned();
        for h in &self.hide {
            text = text.replace(h, "…");
        }
        (self.say)(&text);
    }
    fn problem(&mut self, text: &str) {
        self.problems += 1;
        self.line(&format!("PROBLEM  {text}"));
    }
    fn judge(&mut self, good: bool, text: &str) {
        if good { self.line(&format!("ok       {text}")) } else { self.problem(text) }
    }
}

/// The parts of a path that say whose it is.
fn private(p: &Path) -> Vec<String> {
    let mut out: Vec<String> = p.ancestors().map(|a| a.display().to_string()).filter(|s| s.len() > 3).collect();
    out.extend(p.file_stem().map(|s| s.to_string_lossy().into_owned()).filter(|s| s.len() > 1));
    out.extend(std::env::var("USERNAME").or_else(|_| std::env::var("USER")).ok().filter(|s| s.len() > 2));
    out
}

/// A picture in small: the mean of 16 × 9 areas, each channel, 0 to 1.
fn small(p: &Picture) -> Vec<f64> {
    let (w, h) = (p.width as usize, p.height as usize);
    let mut out = Vec::with_capacity(16 * 9 * 3);
    for (gy, gx) in (0..9).flat_map(|y| (0..16).map(move |x| (y, x))) {
        let (x0, x1) = (gx * w / 16, ((gx + 1) * w / 16).max(gx * w / 16 + 1));
        let (y0, y1) = (gy * h / 9, ((gy + 1) * h / 9).max(gy * h / 9 + 1));
        let (mut sum, mut n) = ([0f64; 3], 0f64);
        for y in (y0..y1.min(h)).step_by((y1 - y0).div_ceil(24)) {
            for x in (x0..x1.min(w)).step_by((x1 - x0).div_ceil(24)) {
                let at = (y * w + x) * 8;
                for (c, s) in sum.iter_mut().enumerate() {
                    *s += f64::from(u16::from_le_bytes([p.rgba[at + 2 * c], p.rgba[at + 2 * c + 1]])) / 65535.0;
                }
                n += 1.0;
            }
        }
        out.extend(sum.map(|s| s / n.max(1.0)));
    }
    out
}

fn mean(a: &[f64]) -> f64 {
    a.iter().sum::<f64>() / a.len().max(1) as f64
}

fn apart(a: &[f64], b: &[f64]) -> f64 {
    mean(&a.iter().zip(b).map(|(x, y)| (x - y).abs()).collect::<Vec<_>>())
}

/// Checks a clip and says each result as a line; true when nothing was wrong.
pub fn run(path: &Path, say: &mut dyn FnMut(&str)) -> bool {
    let mut hide = private(path);
    hide.extend(std::fs::canonicalize(path).iter().flat_map(|p| private(p)));
    hide.sort_by_key(|h| std::cmp::Reverse(h.len()));
    let mut r = Report { say, hide, problems: 0 };
    let cores = std::thread::available_parallelism().map_or(0, usize::from);
    r.line(&format!(
        "Splice {} on {} ({}), {cores} threads",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    if vendor::detect(path) != Some(RawFormat::Braw) {
        r.problem("this is not a .braw file");
        return false;
    }
    let found = vendor::resolve("braw");
    let Some(bridge) = found.bridge() else {
        r.problem(&match &found.path {
            Some(_) => "a decoder program of your own is set for Blackmagic RAW, so the library is not used".into(),
            None => format!("no library to use. {}", found.guidance.unwrap_or_default()),
        });
        return false;
    };
    r.hide.extend(private(&bridge.library));
    let how = if found.configured_path.is_some() || vendor::env_decoders().contains_key("braw") {
        "the one chosen"
    } else {
        "found by itself"
    };
    let version = found.version.as_deref().filter(|v| !v.is_empty()).unwrap_or("of an unknown version");
    r.line(&format!("ok       Blackmagic RAW library {version} ({how})"));

    let never = AtomicBool::new(false);
    let clip = Clip::of(bridge, path);
    let t = Instant::now();
    let info = match pool().info(&clip, &never) {
        Ok((i, l)) => {
            r.line(&format!("ok       opened in {} ms; interface {}", t.elapsed().as_millis(), l.interface));
            i
        }
        Err(e) => {
            r.problem(&format!("the clip does not open: {e}"));
            return false;
        }
    };
    r.line(&format!(
        "         {}×{}, {} frames a second, {} frames, camera: {}, timecode: {}, settings file beside it: {}",
        info.width,
        info.height,
        info.rate,
        info.frames,
        info.camera.as_deref().unwrap_or("not said"),
        if info.timecode.is_some() { "yes" } else { "no" },
        if info.sidecar { "yes" } else { "no" },
    ));
    let or = |v: Option<String>| v.unwrap_or_else(|| "?".into());
    r.line(&format!(
        "         as filmed: ISO {}, {} K, tint {}, exposure {}",
        or(info.iso.map(|v| v.to_string())),
        or(info.kelvin.map(|v| v.to_string())),
        or(info.tint.map(|v| v.to_string())),
        or(info.exposure.map(|v| v.to_string())),
    ));
    let settings = |change: &dyn Fn(&mut RawSettings)| {
        let mut s =
            RawSettings::normalize(None, RawFormat::Braw, None).unwrap_or_else(|_| unreachable!("the defaults"));
        change(&mut s);
        Look::from(&s)
    };
    let usual = settings(&|_| {});
    let take = |index: u64, scale: u32, look: &Look, ahead: &[u64]| {
        pool().frame(&clip, &Shot { index, scale, look: look.clone() }, ahead, true, &never)
    };

    // The first, middle and last frame at every size: the same picture each time.
    let mut places = vec![0, info.frames / 2, info.frames - 1];
    places.dedup();
    for index in places {
        let mut full = None;
        for scale in [1, 2, 4, 8] {
            let t = Instant::now();
            match take(index, scale, &usual, &[]) {
                Ok(p) => {
                    let s = small(&p);
                    let what = format!(
                        "frame {index} at 1/{scale}: {}×{} in {} ms",
                        p.width,
                        p.height,
                        t.elapsed().as_millis()
                    );
                    let full = full.get_or_insert_with(|| s.clone());
                    let off = apart(full, &s);
                    r.judge(off < 0.03, &format!("{what}, {off:.4} from the full size"));
                    if !p.unapplied.is_empty() {
                        r.problem(&format!("the usual look was not taken: {}", p.unapplied.join(", ")));
                    }
                }
                // (Nothing is wrong with the library: the recording has no such frame.)
                Err(Error::Dropped(_)) => {
                    r.line(&format!("note     frame {index} was dropped by the camera"));
                    break;
                }
                Err(e) => r.problem(&format!("frame {index} at 1/{scale}: {e}")),
            }
        }
        if let (Some(full), Ok(p)) = (full, take(index, 1, &usual, &[])) {
            let off = apart(&full, &small(&p));
            r.judge(off < 1e-9, &format!("frame {index} a second time: {off:.6} apart, mean {:.3}", mean(&full)));
        }
    }

    // As it is played: frames in a row, the next ones asked for ahead.
    for (scale, most) in [(2, 72), (1, 24)] {
        let count = info.frames.min(most);
        let (t, mut worst, mut failed, mut dropped) = (Instant::now(), Duration::ZERO, 0, 0);
        for n in 0..count {
            let one = Instant::now();
            let ahead: Vec<u64> = (n + 1..=n + 6).filter(|k| *k < count).collect();
            match take(n, scale, &usual, &ahead) {
                Ok(p) => Picture::done(p.rgba),
                Err(Error::Dropped(_)) => dropped += 1,
                Err(e) => {
                    failed += 1;
                    if failed <= 3 {
                        r.problem(&format!("frame {n}: {e}"));
                    }
                }
            }
            worst = worst.max(one.elapsed());
            if t.elapsed() > Duration::from_secs(40) {
                r.problem("playing was too slow to finish");
                break;
            }
        }
        if dropped > 0 {
            r.line(&format!("note     {dropped} of these {count} frames were dropped by the camera"));
        }
        let speed = count as f64 / t.elapsed().as_secs_f64().max(1e-6);
        r.line(&format!(
            "         {count} frames in a row at 1/{scale}: {speed:.1} a second (the clip has {}), longest wait {} ms",
            info.rate,
            worst.as_millis()
        ));
    }

    // Each setting by itself: taken by the library, and seen in the picture (of the middle frame, or
    // the next one the camera has not dropped).
    let half = info.frames / 2;
    let there = |n: &u64| !matches!(take(*n, 8, &usual, &[]), Err(Error::Dropped(_)));
    let middle = (half..info.frames).chain((0..half).rev()).take(240).find(there).unwrap_or(half);
    let own = |change: &dyn Fn(&mut RawSettings)| {
        settings(&|s| {
            s.decode_using_clip = true;
            s.iso = info.iso.map_or(800, i64::from);
            s.kelvin = info.kelvin.map_or(5600, i64::from);
            s.tint = info.tint.map_or(0.0, f64::from);
            s.exposure = info.exposure.map_or(0.0, f64::from);
            change(s);
        })
    };
    let base = take(middle, 4, &own(&|_| {}), &[]).map(|p| small(&p));
    let iso = info.iso.map_or(800, i64::from);
    type Change<'a> = (&'a str, &'a str, bool, &'a dyn Fn(&mut RawSettings));
    let changes: [Change; 9] = [
        ("ISO", "iso", true, &|s| s.iso = if iso == 400 { 800 } else { 400 }),
        ("exposure +1", "exposure", true, &|s| s.exposure = info.exposure.map_or(0.0, f64::from) + 1.0),
        ("Kelvin", "kelvin", true, &|s| s.kelvin = if info.kelvin.is_some_and(|k| k < 4500) { 7500 } else { 3200 }),
        ("tint", "tint", true, &|s| s.tint = 40.0),
        ("highlight recovery", "highlightRecovery", false, &|s| s.highlight_recovery = true),
        ("gamma Rec.709", "gamma", true, &|s| s.gamma = "rec709".into()),
        ("gamma Extended Video", "gamma", true, &|s| s.gamma = "bmd_extended_video".into()),
        ("colour space Rec.709", "colorSpace", true, &|s| s.color_space = "rec709".into()),
        ("colour space Rec.2020", "colorSpace", true, &|s| s.color_space = "rec2020".into()),
    ];
    match base {
        Err(e) => r.problem(&format!("the clip's own values: {e}")),
        Ok(base) => {
            for (name, key, must_show, change) in changes {
                match take(middle, 4, &own(change), &[]) {
                    Err(e) => r.problem(&format!("{name}: {e}")),
                    Ok(p) if p.unapplied.contains(&key) => r.problem(&format!("{name}: the library did not take it")),
                    Ok(p) => {
                        let s = small(&p);
                        let (off, up) = (apart(&base, &s), mean(&s) - mean(&base));
                        let brighter = key != "exposure" || up > 0.0;
                        r.judge(
                            (off > 1e-6 || !must_show) && brighter,
                            &format!("{name}: the picture changes by {off:.5} (mean {up:+.5})"),
                        );
                    }
                }
            }
        }
    }

    // And the process goes when it is told to.
    let pids = pool().running();
    r.judge(pids.len() == 1, &format!("{} process for the clip", pids.len()));
    pool().end_all();
    let problems = r.problems;
    r.line(&match problems {
        0 => "Everything was right.".to_owned(),
        1 => "There was 1 problem.".to_owned(),
        n => format!("There were {n} problems."),
    });
    problems == 0
}
