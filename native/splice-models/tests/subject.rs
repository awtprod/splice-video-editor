//! Following what was clicked on, without the nets: here the eyes know a thing by its colour. What is
//! tested is what comes round them: which frames are looked at, in what order, with what in memory.

use std::collections::BTreeSet;
use std::sync::Mutex;

use splice_models::Error;
use splice_models::subject::edge::{Edge, lay};
use splice_models::subject::shot::{Click, Go, Picture, Plan, follow, here};
use splice_models::subject::{CELLS, Eyes, Outline, Point, REMEMBERED};

const W: usize = 512;
const H: usize = 256;
const RED: [u8; 3] = [220, 40, 40];
const BLUE: [u8; 3] = [40, 60, 220];
const GREY: [u8; 3] = [90, 90, 90];

/// Where a thing is in frame `f`, its middle; `None`: behind something.
type At = fn(i64) -> Option<(f32, f32)>;

/// Squares of 60 pixels on grey.
fn picture(f: i64, things: &[([u8; 3], At)]) -> Picture {
    let mut rgb = GREY.repeat(W * H);
    for (colour, at) in things {
        let Some((x, y)) = at(f) else { continue };
        for (i, p) in rgb.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (px, py) = ((i % W) as f32, (i / W) as f32);
            if (px - x).abs() < 30.0 && (py - y).abs() < 30.0 {
                *p = *colour;
            }
        }
    }
    Picture { width: W, height: H, rgb }
}

/// What is seen of a picture, and which one it was.
struct Seen {
    cells: Vec<[u8; 3]>,
}

#[derive(Clone, PartialEq, Debug)]
struct Memory {
    colour: [u8; 3],
    /// What it was told to leave out.
    not: Vec<[u8; 3]>,
    clicked: bool,
}

#[derive(Default)]
struct ByColour {
    /// How many pictures were looked at, and for each outline: what was remembered whole (how long ago)
    /// and by pointer, and the clicks.
    seen: Mutex<usize>,
    asked: Mutex<Vec<(Vec<usize>, usize, usize)>>,
    /// Looking fails from this one on.
    broken: Option<usize>,
    panics: bool,
}

const NOTHING: [u8; 3] = [0; 3];

impl Eyes for ByColour {
    type Seen = Seen;
    type Memory = Memory;

    fn see(&self, p: &Picture) -> Result<Seen, Error> {
        let mut n = self.seen.lock().unwrap();
        *n += 1;
        let late = self.broken.is_some_and(|b| *n > b);
        drop(n);
        assert!(!(late && self.panics), "a planted panic");
        if late {
            return Err(Error::Model("a planted failure".into()));
        }
        let at = |i: usize| p.rgb[((i / CELLS * H / CELLS) * W + (i % CELLS) * W / CELLS) * 3..].as_chunks::<3>().0[0];
        Ok(Seen { cells: (0..CELLS * CELLS).map(at).collect() })
    }

    fn outline(
        &self,
        seen: &Seen,
        whole: &[(usize, &Memory)],
        pointers: &[&Memory],
        clicks: &[Point],
    ) -> Result<Outline, Error> {
        self.asked.lock().unwrap().push((whole.iter().map(|w| w.0).collect(), pointers.len(), clicks.len()));
        let under = |p: &Point| seen.cells[(p.y * 256.0) as usize * CELLS + (p.x * 256.0) as usize];
        let clicked = clicks.iter().find(|c| c.keep).map(under);
        let colour = clicked.or(whole.iter().find(|w| w.1.colour != NOTHING).map(|w| w.1.colour)).unwrap_or(NOTHING);
        let mut not: Vec<[u8; 3]> = whole.iter().flat_map(|w| w.1.not.clone()).collect();
        not.extend(clicks.iter().filter(|c| !c.keep).map(under));
        let is = |c: &[u8; 3]| *c == colour && !not.contains(c);
        let there = seen.cells.iter().any(is);
        let cells = seen.cells.iter().map(|c| if is(c) { 5.0 } else { -5.0 }).collect();
        let pointer = colour.iter().map(|c| f32::from(*c)).chain(not.concat().iter().map(|c| f32::from(*c))).collect();
        Ok(Outline { cells, there: if there { 1.0 } else { -1.0 }, pointer })
    }

    fn remember(&self, _: &Seen, o: &Outline, clicked: bool) -> Result<Memory, Error> {
        let of = |v: &[f32]| [v[0] as u8, v[1] as u8, v[2] as u8];
        Ok(Memory { colour: of(&o.pointer), not: o.pointer[3..].chunks(3).map(of).collect(), clicked })
    }
}

fn click(frame: i64, (x, y): (f32, f32), keep: bool, object: u8) -> Click {
    Click { frame, at: Point { x: x / W as f32, y: y / H as f32, keep }, object }
}

/// The middle and the number of the cells inside.
type Middle = (f32, f32, usize);

fn middle(cells: &[f32]) -> Option<Middle> {
    let inside: Vec<usize> = (0..cells.len()).filter(|i| cells[*i] > 0.0).collect();
    let n = inside.len();
    let mean = |of: &dyn Fn(usize) -> usize, size: usize| {
        inside.iter().map(|i| of(*i) as f32 + 0.5).sum::<f32>() / n as f32 * size as f32 / CELLS as f32
    };
    (n > 0).then(|| (mean(&|i| i % CELLS, W), mean(&|i| i / CELLS, H), n))
}

struct Went {
    /// The frames in the order they came out, and the middle of each outline.
    out: Vec<(i64, Option<Middle>)>,
    /// The frames whose pictures were asked for.
    pictures: Vec<i64>,
    whole: bool,
}

fn go(
    eyes: &ByColour,
    plan: &Plan,
    things: &[([u8; 3], At)],
    wanted: &dyn Fn(i64) -> bool,
    stop: usize,
) -> Result<Went, Error> {
    let (mut out, mut pictures) = (Vec::new(), Vec::new());
    let whole = follow(
        eyes,
        plan,
        2,
        wanted,
        &mut |f| {
            pictures.push(f);
            Ok(picture(f, things))
        },
        &mut |f, p, cells| {
            assert_eq!(*p, picture(f, things), "frame {f} comes with its own picture");
            out.push((f, middle(cells)));
            Ok(if out.len() == stop { Go::Stop } else { Go::On })
        },
    )?;
    Ok(Went { out, pictures, whole })
}

fn along(f: i64) -> Option<(f32, f32)> {
    Some((60.0 + 12.0 * f as f32, 100.0))
}

fn below(f: i64) -> Option<(f32, f32)> {
    Some((400.0 - 10.0 * f as f32, 200.0))
}

#[test]
fn a_thing_clicked_in_the_middle_is_followed_both_ways_to_the_ends() {
    let eyes = ByColour::default();
    let plan = Plan::new(&[click(10, along(10).unwrap(), true, 0)], (0, 24)).unwrap();
    let went = go(&eyes, &plan, &[(RED, along), (BLUE, below)], &|_| true, 0).unwrap();
    assert!(went.whole);
    let order: Vec<i64> = went.out.iter().map(|o| o.0).collect();
    assert_eq!(order, (10..=24).chain((0..10).rev()).collect::<Vec<_>>(), "from the click on, then back");
    for (f, m) in &went.out {
        let ((x, y, n), (tx, ty)) = (m.unwrap(), along(*f).unwrap());
        assert!((x - tx).abs() < 3.0 && (y - ty).abs() < 3.0, "frame {f}: {x},{y} is not {tx},{ty}");
        assert!((1500..2100).contains(&n), "frame {f}: {n} cells");
    }
    // The first has nothing to remember. After it the click and what came since, at most six of those whole.
    let asked = eyes.asked.lock().unwrap();
    assert_eq!(asked[0], (vec![], 0, 1));
    assert_eq!(asked[1], (vec![0], 1, 0));
    assert_eq!(asked[4], (vec![0, 3, 2, 1], 4, 0));
    assert_eq!(asked[14], (vec![0, 6, 5, 4, 3, 2, 1], 14, 0));
    assert_eq!(asked[15], (vec![0], 1, 0), "backwards it begins at the click again");
    // One picture is looked at once.
    assert_eq!((*eyes.seen.lock().unwrap(), plan.work(&|_| true)), (25, 25));
}

#[test]
fn what_goes_behind_something_is_nowhere_and_is_found_again() {
    fn hidden(f: i64) -> Option<(f32, f32)> {
        if (8..15).contains(&f) { None } else { along(f) }
    }
    let plan = Plan::new(&[click(0, along(0).unwrap(), true, 0)], (0, 24)).unwrap();
    let went = go(&ByColour::default(), &plan, &[(RED, hidden)], &|_| true, 0).unwrap();
    for (f, m) in went.out {
        assert_eq!(m.is_some(), hidden(f).is_some(), "frame {f}");
    }
}

#[test]
fn several_things_make_one_outline_whichever_way_each_is_followed() {
    // One is clicked at the beginning, the other at the end: every frame between needs both sweeps.
    let clicks = [click(0, along(0).unwrap(), true, 0), click(12, below(12).unwrap(), true, 3)];
    let plan = Plan::new(&clicks, (0, 12)).unwrap();
    let eyes = ByColour::default();
    let went = go(&eyes, &plan, &[(RED, along), (BLUE, below)], &|_| true, 0).unwrap();
    assert_eq!(went.out.iter().map(|o| o.0).collect::<BTreeSet<_>>().len(), 13);
    assert_eq!(went.out.len(), 13, "each frame comes once");
    for (f, m) in went.out {
        let (x, _, n) = m.unwrap();
        let both = (along(f).unwrap().0 + below(f).unwrap().0) / 2.0;
        assert!((x - both).abs() < 4.0 && n > 3000, "frame {f}: {x} of {both}, {n}");
    }
}

#[test]
fn a_later_click_corrects_both_ways_and_only_up_to_its_neighbours() {
    // At 20 the user leaves out what is blue; before it nobody had said anything about blue.
    let red = click(10, along(10).unwrap(), true, 0);
    let more = click(30, along(30).unwrap(), true, 0);
    let was = Plan::new(&[red, more], (0, 40)).unwrap();
    let mend = click(20, below(20).unwrap(), false, 0);
    let plan = Plan::new(&[red, more, mend], (0, 40)).unwrap();
    let changed: Vec<i64> = (0..=40).filter(|f| !plan.same(&was, *f)).collect();
    assert_eq!(changed, (11..30).collect::<Vec<_>>());
    // Frames another clip shows are not the same because their number is.
    assert!(!plan.same(&Plan::new(&[red, more, mend], (5, 40)).unwrap(), 2));
    let eyes = ByColour::default();
    let went = go(&eyes, &plan, &[(RED, along), (BLUE, below)], &|f| changed.contains(&f), 0).unwrap();
    let mut out: Vec<i64> = went.out.iter().map(|o| o.0).collect();
    out.sort();
    assert_eq!(out, changed, "the others are not made again");
    let asked = eyes.asked.lock().unwrap();
    // The clicked ones: the first by itself, the others with it in memory.
    assert_eq!(asked[..3], [(vec![], 0, 1), (vec![0], 1, 1), (vec![0], 1, 1)]);
    // The first one after 10: that click, and the correction that is still to come, which is in no pointer.
    assert_eq!(asked[3], (vec![0, 0], 1, 0));
    // The first one after 20: 20, 30, and 10 that stands by itself.
    assert_eq!(asked[3 + 5], (vec![0, 0, 0], 2, 0));
}

#[test]
fn a_stopped_one_goes_on_with_its_memory_made_again() {
    let plan = Plan::new(&[click(0, along(0).unwrap(), true, 0)], (0, 30)).unwrap();
    let things: &[([u8; 3], At)] = &[(RED, along)];
    let first = go(&ByColour::default(), &plan, things, &|_| true, 12).unwrap();
    assert!(!first.whole && first.out.len() == 12);
    let have: BTreeSet<i64> = first.out.iter().map(|o| o.0).collect();
    let eyes = ByColour::default();
    let rest = go(&eyes, &plan, things, &|f| !have.contains(&f), 0).unwrap();
    assert!(rest.whole);
    assert_eq!(rest.out.iter().map(|o| o.0).collect::<Vec<_>>(), (12..=30).collect::<Vec<_>>());
    // The click's frame, the six before the first new one, and the new ones.
    let looked = 12 - REMEMBERED..=30;
    assert_eq!(rest.pictures, std::iter::once(0).chain(looked).collect::<Vec<_>>());
    assert_eq!(eyes.asked.lock().unwrap()[1 + REMEMBERED as usize], (vec![0, 6, 5, 4, 3, 2, 1], 7, 0));
    // With nothing left there is nothing to do.
    let eyes = ByColour::default();
    assert!(go(&eyes, &plan, things, &|_| false, 0).unwrap().whole && *eyes.seen.lock().unwrap() == 0);
}

#[test]
fn a_failure_ends_it_with_its_reason_and_so_does_a_panic() {
    let plan = Plan::new(&[click(0, along(0).unwrap(), true, 0)], (0, 30)).unwrap();
    for (panics, says) in [(false, "a planted failure"), (true, "failed unexpectedly")] {
        let eyes = ByColour { broken: Some(5), panics, ..Default::default() };
        let e = go(&eyes, &plan, &[(RED, along)], &|_| true, 0).err().unwrap();
        assert!(e.to_string().contains(says), "{e}");
    }
    let gone = follow(
        &ByColour::default(),
        &plan,
        2,
        &|_| true,
        &mut |f| if f < 9 { Ok(picture(f, &[(RED, along)])) } else { Err(Error::Model("no picture".into())) },
        &mut |_, _, _| Ok(Go::On),
    );
    assert!(gone.unwrap_err().to_string().contains("no picture"));
}

#[test]
fn clicks_that_make_no_sense_are_refused_in_words() {
    let no = |clicks: &[Click]| Plan::new(clicks, (0, 9)).unwrap_err();
    assert!(no(&[]).contains("Click on the person"));
    assert!(no(&[click(3, (10.0, 10.0), false, 0)]).contains("Click on the person"));
    assert!(no(&[click(12, (10.0, 10.0), true, 0)]).contains("Click on the person"), "in another part of the file");
    let five: Vec<Click> = (0..5).map(|o| click(1, (10.0, 10.0), true, o)).collect();
    assert!(no(&five).contains("at most 4"));
    assert!(no(&[click(1, (10.0, 10.0), true, 0); 201]).contains("at most 200"));
}

#[test]
fn an_outline_holds_still_where_the_picture_does_and_not_where_it_moves() {
    /// Everything is there in every second frame a little more.
    struct Trembling;
    impl Eyes for Trembling {
        type Seen = bool;
        type Memory = ();
        fn see(&self, p: &Picture) -> Result<bool, Error> {
            Ok(p.rgb[0] == 1)
        }
        fn outline(&self, odd: &bool, _: &[(usize, &())], _: &[&()], _: &[Point]) -> Result<Outline, Error> {
            Ok(Outline { cells: vec![if *odd { 1.0 } else { -1.0 }; CELLS * CELLS], there: 1.0, pointer: vec![] })
        }
        fn remember(&self, _: &bool, _: &Outline, _: bool) -> Result<(), Error> {
            Ok(())
        }
    }
    let plan = Plan::new(&[click(0, (1.0, 1.0), true, 0)], (0, 9)).unwrap();
    let mut picture = |f: i64| {
        // The right half flashes; the first pixel tells the frames apart and changes nothing.
        let mut p = Picture { width: W, height: H, rgb: vec![80; W * H * 3] };
        for (i, v) in p.rgb.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            if i % W >= W / 2 {
                *v = if f % 2 == 0 { [20; 3] } else { [200; 3] };
            }
        }
        p.rgb[0] = (f % 2) as u8;
        Ok(p)
    };
    let mut last = Vec::new();
    let mut done = |_: i64, _: &Picture, c: &[f32]| {
        last = c.to_vec();
        Ok(Go::On)
    };
    follow(&Trembling, &plan, 1, &|_| true, &mut picture, &mut done).unwrap();
    let (still, moving) = (last[100 * CELLS + 60], last[100 * CELLS + 200]);
    assert!(still.abs() < 0.4, "where nothing moves it trembles by {still}");
    assert!((moving - 1.0).abs() < 1e-3, "where it moves the new outline counts: {moving}");
}

#[test]
fn the_edge_is_laid_on_the_pictures_own() {
    // A disc of one colour on another, and an outline that is most of a cell too large.
    let (w, h) = (1024, 1024);
    let far = |x: f32, y: f32| ((x - 500.0).powi(2) + (y - 520.0).powi(2)).sqrt();
    let noise = |i: usize| (i * 7919 % 23) as u8;
    let of = |i: usize| far((i % w) as f32, (i / w) as f32);
    let rgb = (0..w * h).flat_map(|i| if of(i) < 200.0 { [180, 90 + noise(i), 60] } else { [60, 80 + noise(i), 150] });
    let p = Picture { width: w, height: h, rgb: rgb.collect() };
    let cells: Vec<f32> = (0..CELLS * CELLS)
        .map(|i| (203.0 - far((i % CELLS) as f32 * 4.0 + 2.0, (i / CELLS) as f32 * 4.0 + 2.0)) / 2.0)
        .collect();
    let out = lay(&p, &cells, Edge::default());
    let wrong = |out: &[u8]| (0..w * h).filter(|i| (out[*i] > 127) != (of(*i) < 200.0)).count();
    let plain = wrong(&(0..w * h).map(|i| if of(i) < 203.0 { 255 } else { 0 }).collect::<Vec<u8>>());
    assert!(plain > 3500 && wrong(&out) * 5 < plain, "{} pixels wrong of {plain}", wrong(&out));
    // Where the picture does not tell the two apart, the outline stays as it was.
    let one = Picture { rgb: (0..w * h).flat_map(|i| [120, 80 + noise(i), 60]).collect(), ..p };
    let left = lay(&one, &cells, Edge::default());
    let off = (0..w * h).filter(|i| (left[*i] > 127) != (of(*i) < 203.0)).count();
    assert!(off < 800, "{off} pixels moved with nothing to go by");
    // Far from the outline nothing is touched, and all inside or nothing stays that.
    assert!((0..w * h).all(|i| (of(i) > 150.0 || out[i] == 255) && (of(i) < 250.0 || out[i] == 0)));
    let same = |v: f32, to: u8| lay(&one, &vec![v; CELLS * CELLS], Edge::default()).iter().all(|o| *o == to);
    assert!(same(9.0, 255) && same(-1024.0, 0));
    // Pictures of any size, also smaller than the cells.
    for (w, h) in [(1, 1), (3, 700), (255, 40), (1920, 2)] {
        let p = Picture { width: w, height: h, rgb: vec![9; w * h * 3] };
        assert_eq!(lay(&p, &cells, Edge::default()).len(), w * h);
    }
}

#[test]
fn a_clicked_frame_alone_is_outlined_as_it_will_be_when_all_is_followed() {
    let things: [([u8; 3], At); 2] =
        [(RED, |f| Some((60.0 + 20.0 * f as f32, 60.0))), (BLUE, |f| Some((60.0 + 20.0 * f as f32, 180.0)))];
    let (red, blue) = (|f: i64| (things[0].1)(f).unwrap(), |f: i64| (things[1].1)(f).unwrap());
    // Red is clicked first in frame 8 and again in 2; blue in 8 only.
    let clicks = [click(8, red(8), true, 0), click(8, blue(8), true, 1), click(2, red(2), true, 0)];
    let plan = Plan::new(&clicks, (0, 12)).unwrap();
    let mut all = std::collections::BTreeMap::new();
    let mut give = |f: i64| Ok(picture(f, &things));
    let mut done = |f: i64, _: &Picture, c: &[f32]| {
        all.insert(f, c.to_vec());
        Ok(Go::On)
    };
    follow(&ByColour::default(), &plan, 2, &|_| true, &mut give, &mut done).unwrap();
    for (frame, whole, asked) in [(8, true, vec![8, 8]), (2, false, vec![8, 2])] {
        let (eyes, mut looked) = (ByColour::default(), Vec::new());
        let mut seen = |f: i64| {
            looked.push(f);
            Ok(std::sync::Arc::new(eyes.see(&picture(f, &things))?))
        };
        let (cells, is) = here(&eyes, &plan, frame, &mut seen).unwrap();
        assert_eq!((is, looked), (whole, asked), "frame {frame}");
        // The correction is drawn with the first click's frame in memory, that one by itself.
        let remembered = eyes.asked.lock().unwrap().last().unwrap().0.clone();
        assert_eq!(remembered, if frame == 2 { vec![0] } else { vec![] });
        let inside =
            |c: &[f32], low: bool| c.iter().enumerate().filter(|(i, v)| **v > 0.0 && (i / CELLS >= 120) == low).count();
        assert_eq!(inside(&cells, false), inside(&all[&frame], false), "red in {frame}");
        assert_eq!(inside(&cells, true), if whole { inside(&all[&frame], true) } else { 0 }, "blue in {frame}");
        assert!(inside(&cells, false) > 100);
    }
}
