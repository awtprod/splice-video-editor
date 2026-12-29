//! The real nets, on pictures that are drawn here: runs when `SPLICE_MODELS` names the folder the model
//! files are in, and says so when it does not.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use splice_models::Error;
use splice_models::subject::edge::{Edge, lay};
use splice_models::subject::shelf::{Kept, Shelf};
use splice_models::subject::shot::{Click, Found, Go, Picture, Plan, follow, here};
use splice_models::subject::{CELLS, Eyes, Point, Subject};

const W: usize = 640;
const H: usize = 360;
/// What it is hidden behind: a post.
const POST: std::ops::Range<usize> = 320..402;

/// Whether a pixel is the thing in frame `f`: a round, striped ball that rolls to the right.
fn is(f: i64, x: usize, y: usize) -> bool {
    let (dx, dy) = (x as f32 - (120.0 + 30.0 * f as f32), y as f32 - 190.0);
    dx.hypot(dy) < 34.0 && !POST.contains(&x)
}

fn picture(f: i64) -> Picture {
    let wave = |a: f32, b: f32| ((a.sin() + b.cos()) * 14.0) as i32;
    let mut rgb = Vec::with_capacity(W * H * 3);
    for y in 0..H {
        for x in 0..W {
            let grain = (x * 31 + y * 57 + f as usize * 13) as i32 * 7919 % 7;
            let (fx, fy) = (x as f32, y as f32);
            let c = if is(f, x, y) {
                let stripe = (fx - 30.0 * f as f32 + fy) as i32 / 12 % 2 == 0;
                if stripe { [205, 60, 40] } else { [235, 225, 205] }
            } else if POST.contains(&x) {
                [120 + (x % 9) as i32, 118, 112]
            } else if y > 226 {
                [96 + wave(fx / 9.0, fy / 5.0), 84, 70]
            } else {
                [70, 96 + wave(fx / 40.0, fy / 31.0), 118]
            };
            rgb.extend(c.map(|v| (v + grain).clamp(0, 255) as u8));
        }
    }
    Picture { width: W, height: H, rgb }
}

/// What the outline and the thing have in common, of what either has (1 where neither is there).
fn common(f: i64, mask: &[u8]) -> f64 {
    let (mut both, mut any) = (0, 0);
    for (i, m) in mask.iter().enumerate() {
        let (a, b) = (*m > 127, is(f, i % W, i / W));
        both += usize::from(a && b);
        any += usize::from(a || b);
    }
    if any == 0 { 1.0 } else { both as f64 / any as f64 }
}

fn nets() -> Option<Subject> {
    let Some(folder) = std::env::var_os("SPLICE_MODELS").map(PathBuf::from) else {
        eprintln!("skipped: SPLICE_MODELS does not say where the models are");
        return None;
    };
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    Some(Subject::open(&folder, cores, &AtomicBool::new(false)).unwrap())
}

/// A shelf in memory.
#[derive(Default)]
struct Drawer(BTreeMap<Kept, Vec<u8>>);

impl Shelf for Drawer {
    fn has(&mut self, what: Kept) -> bool {
        self.0.contains_key(&what)
    }

    fn get(&mut self, what: Kept) -> Option<Vec<u8>> {
        self.0.get(&what).cloned()
    }

    fn put(&mut self, what: Kept, bytes: &[u8]) -> Result<(), Error> {
        self.0.insert(what, bytes.to_vec());
        Ok(())
    }

    fn drop(&mut self, what: Kept) {
        self.0.remove(&what);
    }
}

#[test]
fn a_ball_is_outlined_followed_lost_behind_a_post_and_found_again() {
    let Some(nets) = nets() else { return };
    // One click, in the third frame.
    let click = Click { frame: 2, at: Point { x: 185.0 / W as f32, y: 185.0 / H as f32, keep: true }, object: 0 };
    let plan = Plan::new(&[click], (0, 13)).unwrap();
    let mut found = BTreeMap::new();
    let mut done = |f: i64, p: &Picture, Found { cells, .. }: &Found| {
        found.insert(f, (common(f, &lay(p, cells, Edge::default())), cells.iter().any(|c| *c > 0.0)));
        Ok(Go::On)
    };
    assert!(follow(&nets, &plan, 2, &|_| true, &mut |f| Ok(picture(f)), &mut Drawer::default(), &mut done).unwrap());
    println!("{found:.3?}");
    for (f, (common, there)) in &found {
        let whole = (0..W * H).filter(|i| is(*f, i % W, i / W)).count();
        // (A sliver at the post's edge may be missed: that is no error here.)
        match whole {
            0 => assert!(!there, "frame {f}: there is nothing to see"),
            3000.. => assert!(*common > 0.93, "frame {f}: {common}"),
            _ => {}
        }
    }
    assert!((0..W * H).all(|i| !is(8, i % W, i / W)), "the ball is behind the post in frame 8");
    // The clicked frame by itself is the same outline.
    let (Found { cells, .. }, whole) = here(&nets, &plan, 2, &mut |f| Ok(Arc::new(nets.see(&picture(f))?))).unwrap();
    assert!(whole && common(2, &lay(&picture(2), &cells, Edge::default())) > 0.93);
}

/// Two balls that look the same, one behind the other, the first of them clicked on at the start: gone on
/// with after a stop it must be that one alone, as it is in one go.
#[test]
fn stopped_and_gone_on_with_it_is_the_same_of_two_like_things() {
    const BALLS: i64 = 24;
    let Some(nets) = nets() else { return };
    let at = |ball: i64, f: i64| (120.0 + 200.0 * (f as f32 / (BALLS - 1) as f32 - ball as f32), 180.0);
    let picture = |f: i64| {
        let wave = |a: f32, b: f32| ((a.sin() + b.cos()) * 14.0) as i32;
        let pixel = |i: usize| {
            let (x, y) = (i % W, i / W);
            let grain = (x * 31 + y * 57 + f as usize * 13) as i32 * 7919 % 7;
            let off = |b| (x as f32 - at(b, f).0, y as f32 - at(b, f).1);
            let c = match (0..2).map(off).find(|d| d.0.hypot(d.1) < 34.0) {
                Some((dx, dy)) if (dx + dy + 200.0) as i32 / 12 % 2 == 0 => [205, 60, 40],
                Some(_) => [235, 225, 205],
                None => [70, 96 + wave(x as f32 / 40.0, y as f32 / 31.0), 118],
            };
            c.map(|v| (v + grain).clamp(0, 255) as u8)
        };
        Picture { width: W, height: H, rgb: (0..W * H).flat_map(pixel).collect() }
    };
    let click = Click { frame: 0, at: Point { x: 120.0 / W as f32, y: 0.5, keep: true }, object: 0 };
    let plan = Plan::new(&[click], (0, BALLS - 1)).unwrap();
    let run = |wanted: &dyn Fn(i64) -> bool, stop: usize, shelf: &mut Drawer| {
        let mut out = BTreeMap::new();
        let mut done = |f: i64, _: &Picture, found: &Found| {
            out.insert(f, found.clone());
            Ok(if out.len() == stop { Go::Stop } else { Go::On })
        };
        follow(&nets, &plan, 2, wanted, &mut |f| Ok(picture(f)), shelf, &mut done).unwrap();
        out
    };
    let all = run(&|_| true, 0, &mut Drawer::default());
    let mut shelf = Drawer::default();
    let mut parts = run(&|_| true, 16, &mut shelf);
    let time = std::time::Instant::now();
    let kept: Vec<usize> = shelf.0.values().map(Vec::len).collect();
    parts.extend(run(&|f| f >= 16, 0, &mut shelf));
    println!("kept {kept:?} bytes; the rest took {:.1?}", time.elapsed());
    for (f, found) in &all {
        let (x, y) = at(1, *f);
        let other = |i: usize| {
            let (cx, cy) = ((i % CELLS) as f32 * 2.5 + 1.25, (i / CELLS) as f32 * H as f32 / 256.0 + 0.7);
            (cx - x).hypot(cy - y) < 30.0
        };
        let inside = |c: &&usize| found.cells[**c] > 0.0;
        let on: Vec<usize> = (0..CELLS * CELLS).collect();
        let (mine, wrong) = (on.iter().filter(inside).count(), on.iter().filter(inside).filter(|c| other(**c)).count());
        assert!(mine > 800 && wrong == 0, "frame {f}: {mine} cells, {wrong} of the other one");
        assert!(parts[f] == *found, "frame {f} is another one after the stop");
    }
}
