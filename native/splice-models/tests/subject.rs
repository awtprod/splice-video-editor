//! Following what was clicked on, without the nets: here the eyes know a thing by its colour. What is
//! tested is what comes round them: which frames are looked at, in what order, with what in memory.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use splice_models::Error;
use splice_models::subject::edge::{Edge, lay};
use splice_models::subject::shelf::{Kept, Shelf};
use splice_models::subject::shot::{Click, Found, Go, Picture, Plan, follow, here};
use splice_models::subject::{CELLS, Eyes, Outline, Point};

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

    fn bytes(&self, m: &Memory, _: bool) -> Vec<u8> {
        [&[m.colour], &m.not[..]].concat().concat()
    }

    fn memory(&self, bytes: &[u8]) -> Option<Memory> {
        let (colour, not) = bytes.split_first_chunk()?;
        Some(Memory { colour: *colour, not: not.as_chunks().0.to_vec(), clicked: false })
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
    all: BTreeMap<i64, Found>,
    /// The frames whose pictures were asked for.
    pictures: Vec<i64>,
    whole: bool,
}

/// A shelf in memory.
#[derive(Default)]
struct Drawer {
    there: BTreeMap<Kept, Vec<u8>>,
}

impl Shelf for Drawer {
    fn has(&mut self, what: Kept) -> bool {
        self.there.contains_key(&what)
    }

    fn get(&mut self, what: Kept) -> Option<Vec<u8>> {
        self.there.get(&what).cloned()
    }

    fn put(&mut self, what: Kept, bytes: &[u8]) -> Result<(), Error> {
        self.there.insert(what, bytes.to_vec());
        Ok(())
    }

    fn drop(&mut self, what: Kept) {
        self.there.remove(&what);
    }
}

fn go(
    eyes: &ByColour,
    plan: &Plan,
    things: &[([u8; 3], At)],
    wanted: &dyn Fn(i64) -> bool,
    stop: usize,
) -> Result<Went, Error> {
    go_on(eyes, plan, things, wanted, stop, &mut Drawer::default())
}

fn go_on<E: Eyes>(
    eyes: &E,
    plan: &Plan,
    things: &[([u8; 3], At)],
    wanted: &dyn Fn(i64) -> bool,
    stop: usize,
    shelf: &mut Drawer,
) -> Result<Went, Error> {
    let (mut out, mut pictures, mut all) = (Vec::new(), Vec::new(), BTreeMap::new());
    let whole = follow(
        eyes,
        plan,
        2,
        wanted,
        &mut |f| {
            pictures.push(f);
            Ok(picture(f, things))
        },
        shelf,
        &mut |f, p, found| {
            assert_eq!(*p, picture(f, things), "frame {f} comes with its own picture");
            all.insert(f, found.clone());
            out.push((f, middle(&found.cells)));
            Ok(if out.len() == stop { Go::Stop } else { Go::On })
        },
    )?;
    Ok(Went { out, all, pictures, whole })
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
    assert_eq!((*eyes.seen.lock().unwrap(), plan.work(&|_| true, &mut Drawer::default())), (25, 25));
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

/// Knows red, and of several red things the one that is near where it was last: with only a click far
/// back to go by it takes them all, as the nets do.
struct ByPlace;

impl ByPlace {
    const NEAR: f32 = 45.0;
}

impl Eyes for ByPlace {
    /// The middles of the red things.
    type Seen = Vec<(f32, f32)>;
    /// Where it was, if it was anywhere.
    type Memory = Option<(f32, f32)>;

    fn see(&self, p: &Picture) -> Result<Self::Seen, Error> {
        let red = |x: usize, y: usize| x < W && y < H && p.rgb[(y * W + x) * 3..][..3] == RED;
        let corner = |x: usize, y: usize| red(x, y) && (x == 0 || !red(x - 1, y)) && (y == 0 || !red(x, y - 1));
        let all = (0..W * H).map(|i| (i % W, i / W)).filter(|(x, y)| corner(*x, *y));
        Ok(all.map(|(x, y)| (x as f32 + 30.0, y as f32 + 30.0)).collect())
    }

    fn outline(
        &self,
        seen: &Self::Seen,
        whole: &[(usize, &Self::Memory)],
        pointers: &[&Self::Memory],
        clicks: &[Point],
    ) -> Result<Outline, Error> {
        let near = |a: (f32, f32)| {
            seen.iter().copied().filter(move |b| (b.0 - a.0).hypot(b.1 - a.1) < Self::NEAR).collect::<Vec<_>>()
        };
        let last = whole.iter().filter(|w| w.0 > 0).min_by_key(|w| w.0);
        let took = match (clicks.first(), last, whole.first()) {
            (Some(c), ..) => near((c.x * W as f32, c.y * H as f32)),
            (_, Some((_, m)), _) => m.map(near).unwrap_or_default(),
            (_, _, Some((_, m))) => m.map(near).filter(|n| !n.is_empty()).unwrap_or(seen.clone()),
            _ => Vec::new(),
        };
        let on = |i: usize| {
            let (x, y) = ((i % CELLS) as f32 * 2.0 + 1.0, i as f32 / CELLS as f32);
            took.iter().any(|t| (x - t.0).abs() < 30.0 && (y - t.1).abs() < 30.0)
        };
        // (How sure it is tells how much it remembers, so that the least thing forgotten shows.)
        let sure = 1.0 + 0.1 * (whole.iter().filter(|w| w.1.is_some()).count() + pointers.len()) as f32;
        Ok(Outline {
            cells: (0..CELLS * CELLS).map(|i| if on(i) { sure } else { -sure }).collect(),
            there: if took.is_empty() { -1.0 } else { 1.0 },
            pointer: took.first().map(|t| vec![t.0, t.1]).unwrap_or_default(),
        })
    }

    fn remember(&self, _: &Self::Seen, o: &Outline, _: bool) -> Result<Self::Memory, Error> {
        Ok(o.pointer.first().map(|x| (*x, o.pointer[1])))
    }

    fn bytes(&self, m: &Self::Memory, whole: bool) -> Vec<u8> {
        let at = m.filter(|_| whole).map(|(x, y)| [x.to_le_bytes(), y.to_le_bytes()].concat());
        at.unwrap_or_default()
    }

    fn memory(&self, bytes: &[u8]) -> Option<Self::Memory> {
        let of = |i: usize| Some(f32::from_le_bytes(*bytes.as_chunks().0.get(i)?));
        Some(of(0).zip(of(1)))
    }
}

/// Two red things, one behind the other; the second comes to where the first was.
const LIKE: &[([u8; 3], At)] = &[(RED, along), (RED, behind)];

fn behind(f: i64) -> Option<(f32, f32)> {
    Some((-90.0 + 12.0 * f as f32, 100.0))
}

fn in_one_go(plan: &Plan, things: &[([u8; 3], At)]) -> BTreeMap<i64, Found> {
    let went = go_on(&ByPlace, plan, things, &|_| true, 0, &mut Drawer::default()).unwrap();
    assert!(went.whole);
    went.all
}

#[test]
fn stopped_and_gone_on_with_it_is_still_the_same_thing() {
    let plan = Plan::new(&[click(0, along(0).unwrap(), true, 0)], (0, 34)).unwrap();
    let all = in_one_go(&plan, LIKE);
    assert!(all.iter().all(|(f, a)| (middle(&a.cells).unwrap().0 - along(*f).unwrap().0).abs() < 3.0));
    // Stopped after every so many frames, and gone on with.
    for each in [1, 16] {
        let (mut shelf, mut have, mut pictures) = (Drawer::default(), BTreeMap::new(), 0);
        while have.len() < 35 {
            let went = go_on(&ByPlace, &plan, LIKE, &|f| !have.contains_key(&f), each, &mut shelf).unwrap();
            pictures += went.pictures.len();
            have.extend(went.all);
        }
        assert!(have == all, "stopped after each {each}: it is not the same");
        // It does not begin at the click again: the frames, and for each part the clicked one and those
        // that were looked at ahead.
        assert!(pictures <= 35 + 5 * 35usize.div_ceil(each), "{pictures} pictures, {each} at a time");
        assert_eq!(shelf.there.len(), 0, "at the end nothing is needed any more");
    }
}

#[test]
fn a_piece_that_does_not_show_the_click_is_come_to_from_it() {
    let plan = Plan::new(&[click(3, along(3).unwrap(), true, 0)], (0, 34)).unwrap();
    let all = in_one_go(&plan, LIKE);
    let mut shelf = Drawer::default();
    let went = go_on(&ByPlace, &plan, LIKE, &|f| (20..25).contains(&f), 0, &mut shelf).unwrap();
    assert_eq!(went.out.iter().map(|o| o.0).collect::<Vec<_>>(), (20..25).collect::<Vec<_>>());
    assert!(went.all.iter().all(|(f, a)| *a == all[f]));
    assert_eq!(went.pictures, std::iter::once(3).chain(4..25).collect::<Vec<_>>(), "through what lies between");
    assert_eq!(plan.work(&|f| (20..25).contains(&f), &mut Drawer::default()), 21);
    // The piece made longer goes on from its end; from its beginning it is a new way from the click.
    let went = go_on(&ByPlace, &plan, LIKE, &|f| (25..30).contains(&f), 0, &mut shelf).unwrap();
    assert_eq!(went.pictures, std::iter::once(3).chain(25..30).collect::<Vec<_>>());
    assert!(went.all.iter().all(|(f, a)| *a == all[f]));
    // What is damaged is said, and is not there the next time.
    shelf.there.values_mut().for_each(|b| b.truncate(1000));
    let mut last = || go_on(&ByPlace, &plan, LIKE, &|f| f >= 30, 0, &mut shelf);
    assert!(last().err().unwrap().to_string().contains("Follow it again"));
    assert!(last().unwrap().all.iter().all(|(f, a)| *a == all[f]));
}

#[test]
fn what_waits_for_another_thing_waits_on_the_shelf_and_outlives_a_stop() {
    // One is clicked at the beginning, the other at the end.
    let clicks = [click(0, along(0).unwrap(), true, 0), click(34, behind(34).unwrap(), true, 2)];
    let plan = Plan::new(&clicks, (0, 34)).unwrap();
    let all = in_one_go(&plan, LIKE);
    assert!(all.iter().all(|(f, a)| *f < 10 || a.lost == 0));
    // Stopped in the first half, when no frame is finished yet: the picture is refused.
    let mut shelf = Drawer::default();
    let mut asked = 0;
    let mut until = |f: i64| {
        asked += 1;
        if asked < 20 { Ok(picture(f, LIKE)) } else { Err(Error::Stopped) }
    };
    let stopped = follow(&ByPlace, &plan, 1, &|_| true, &mut until, &mut shelf, &mut |_, _, _| Ok(Go::On));
    assert!(matches!(stopped, Err(Error::Stopped)));
    let parts = shelf.there.keys().filter(|k| matches!(k, Kept::Part { .. })).count();
    assert!((14..18).contains(&parts), "{parts} are kept");
    let mut have = BTreeMap::new();
    let mut first = None;
    while have.len() < 35 {
        let went = go_on(&ByPlace, &plan, LIKE, &|f| !have.contains_key(&f), 7, &mut shelf).unwrap();
        first.get_or_insert(went.pictures.len());
        have.extend(went.all);
    }
    assert!(first.unwrap() < 35, "what was done before the stop is not done again");
    assert!(have == all, "it is not the same");
    assert_eq!(shelf.there.len(), 0, "nothing waits any more");
}

#[test]
fn a_thing_that_is_not_found_is_known() {
    // It leaps farther than anything can go, and later back.
    fn leaps(f: i64) -> Option<(f32, f32)> {
        if (10..20).contains(&f) { None } else { along(f.min(10)) }
    }
    let clicks = [click(0, along(0).unwrap(), true, 1), click(0, below(0).unwrap(), true, 3)];
    let plan = Plan::new(&clicks, (0, 24)).unwrap();
    let went = go(&ByColour::default(), &plan, &[(RED, leaps), (BLUE, below)], &|_| true, 0).unwrap();
    for (f, a) in &went.all {
        let is = if (10..20).contains(f) { 1 << 1 } else { 0 };
        assert_eq!((a.lost, middle(&a.cells).is_some()), (is, true), "frame {f}: the other one is still there");
    }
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
        &mut Drawer::default(),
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
        fn bytes(&self, _: &(), _: bool) -> Vec<u8> {
            Vec::new()
        }
        fn memory(&self, _: &[u8]) -> Option<()> {
            Some(())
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
    let (mut last, mut lost) = (Vec::new(), Vec::new());
    let mut done = |_: i64, _: &Picture, found: &Found| {
        last = found.cells.clone();
        lost.push(found.lost);
        Ok(Go::On)
    };
    follow(&Trembling, &plan, 1, &|_| true, &mut picture, &mut Drawer::default(), &mut done).unwrap();
    let (still, moving) = (last[100 * CELLS + 60], last[100 * CELLS + 200]);
    assert!(still.abs() < 0.4, "where nothing moves it trembles by {still}");
    assert!((moving - 1.0).abs() < 1e-3, "where it moves the new outline counts: {moving}");
    // Nothing is inside in the first one, however sure it is that it is there.
    assert_eq!((lost[0], lost[9]), (1, 0), "{lost:?}");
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
    let mut done = |f: i64, _: &Picture, found: &Found| {
        all.insert(f, found.cells.clone());
        Ok(Go::On)
    };
    follow(&ByColour::default(), &plan, 2, &|_| true, &mut give, &mut Drawer::default(), &mut done).unwrap();
    for (frame, whole, asked) in [(8, true, vec![8, 8]), (2, false, vec![8, 2])] {
        let (eyes, mut looked) = (ByColour::default(), Vec::new());
        let mut seen = |f: i64| {
            looked.push(f);
            Ok(std::sync::Arc::new(eyes.see(&picture(f, &things))?))
        };
        let (Found { cells, .. }, is) = here(&eyes, &plan, frame, &mut seen).unwrap();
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
