//! A whole shot: from the user's clicks, in any of its frames, to an outline in every frame.
//!
//! The clicked frames of an object are its anchors. The first of them stands by itself; the others are
//! drawn with that one in memory. Every other frame is followed to from the nearest anchor, forwards or
//! backwards, with the anchors on both sides in memory. So a correction works both ways from where it is
//! made, and only the frames between its neighbours change ([`Plan::same`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use super::shelf::{Kept, Part, Shelf, Walk};
use super::{CELLS, Eyes, Outline, POINTERS, Point, REMEMBERED, Trail};
use crate::Error;

/// Objects in one mask at most.
pub const OBJECTS: usize = 4;
/// Clicks on one mask at most.
pub const CLICKS: usize = 200;

/// A click on a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Click {
    pub frame: i64,
    pub at: Point,
    /// Which of the objects.
    pub object: u8,
}

/// A picture, RGB, 8 bits each.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

/// What has to be done for the clicks.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// The first frame and the last.
    pub frames: (i64, i64),
    objects: Vec<Object>,
}

#[derive(Clone, Debug, PartialEq)]
struct Object {
    /// Its number in the clicks.
    id: u8,
    /// The anchor that stands by itself.
    first: i64,
    anchors: BTreeMap<i64, Vec<Point>>,
}

/// How an object gets to a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Way {
    from: i64,
    /// The anchor on the other side.
    beyond: Option<i64>,
}

impl Object {
    /// `None`: it is an anchor.
    fn way(&self, frame: i64) -> Option<Way> {
        if self.anchors.contains_key(&frame) {
            return None;
        }
        let before = self.anchors.range(..frame).next_back().map(|a| *a.0);
        let after = self.anchors.range(frame..).next().map(|a| *a.0);
        Some(match (before, after) {
            (Some(b), Some(a)) if frame - b <= a - frame => Way { from: b, beyond: Some(a) },
            (b, Some(a)) => Way { from: a, beyond: b },
            (b, None) => Way { from: b.unwrap_or(self.first), beyond: None },
        })
    }

    /// The anchors that are remembered on this way.
    fn kept(&self, way: Way) -> BTreeSet<i64> {
        [Some(way.from), way.beyond, Some(self.first)].into_iter().flatten().collect()
    }

    /// All that decides what the object is at a frame.
    fn depends(&self, frame: i64) -> (Option<Way>, Vec<(i64, &Vec<Point>)>) {
        let way = self.way(frame);
        let anchors = way.map_or_else(|| BTreeSet::from([self.first, frame]), |w| self.kept(w));
        (way, anchors.into_iter().map(|a| (a, &self.anchors[&a])).collect())
    }
}

impl Plan {
    /// The clicks in the order they were made, for the frames `frames.0` to `frames.1`. Clicks on other
    /// frames count for nothing; an error is a sentence for the user.
    pub fn new(clicks: &[Click], frames: (i64, i64)) -> Result<Plan, String> {
        if clicks.len() > CLICKS {
            return Err(format!("A mask has at most {CLICKS} clicks."));
        }
        let mut objects: BTreeMap<u8, Object> = BTreeMap::new();
        for c in clicks.iter().filter(|c| (frames.0..=frames.1).contains(&c.frame)) {
            let o =
                objects.entry(c.object).or_insert(Object { id: c.object, first: i64::MIN, anchors: BTreeMap::new() });
            if c.at.keep && o.first == i64::MIN {
                o.first = c.frame;
            }
            o.anchors.entry(c.frame).or_default().push(c.at);
        }
        // (Clicks that only leave out have nothing to leave it out of.)
        objects.retain(|_, o| o.first != i64::MIN);
        if objects.is_empty() {
            return Err("Click on the person or thing first: nothing in this clip is marked yet.".into());
        }
        if objects.len() > OBJECTS {
            return Err(format!("A mask follows at most {OBJECTS} things."));
        }
        Ok(Plan { frames, objects: objects.into_values().collect() })
    }

    /// The frames that were clicked on.
    pub fn anchors(&self) -> BTreeSet<i64> {
        self.objects.iter().flat_map(|o| o.anchors.keys().copied()).collect()
    }

    /// Whether a frame comes out the same as in `was`.
    pub fn same(&self, was: &Plan, frame: i64) -> bool {
        (was.frames.0..=was.frames.1).contains(&frame)
            && self.objects.len() == was.objects.len()
            && self.objects.iter().zip(&was.objects).all(|(a, b)| a.id == b.id && a.depends(frame) == b.depends(frame))
    }

    /// Whether what `was` kept of an object's way to a frame is good for this one too.
    pub fn same_way(&self, was: &Plan, object: u8, frame: i64) -> bool {
        let of = |p: &Plan| p.objects.iter().position(|o| o.id == object);
        let (Some(a), Some(b)) = (of(self), of(was)) else { return false };
        let (a, b) = (&self.objects[a], &was.objects[b]);
        a.way(frame).is_some() && a.depends(frame) == b.depends(frame)
    }

    /// How many pictures there are to look at for the frames that are `wanted`, with what is on the shelf.
    pub fn work(&self, wanted: &dyn Fn(i64) -> bool, shelf: &mut dyn Shelf) -> usize {
        [false, true].iter().map(|b| self.sweep(*b, wanted, shelf).len()).sum()
    }

    /// The frames to go to, one way, and the objects that go there. An object comes to a frame it is
    /// wanted in from its clicks, whatever lies between: only so is it still the same one there. What is
    /// kept of its way saves it that much of it.
    fn sweep(&self, back: bool, wanted: &dyn Fn(i64) -> bool, shelf: &mut dyn Shelf) -> Vec<(i64, Vec<usize>)> {
        let mut out: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
        let part = |o: &Object, frame| Kept::Part { object: o.id, frame };
        let several = self.objects.len() > 1;
        for (n, o) in self.objects.iter().enumerate() {
            let mut on = false;
            let mut add = |f: i64| {
                // (Has every object been there, then one goes again and puts them together.)
                let lacks = wanted(f)
                    && (!several
                        || !shelf.has(part(o, f))
                        || n == 0 && self.objects.iter().all(|o| shelf.has(part(o, f))));
                match o.way(f) {
                    Some(way) if (way.from > f) == back => {
                        if !lacks && on && shelf.has(Kept::Way { object: o.id, back, frame: f }) {
                            on = false;
                        }
                        on |= lacks;
                        if !on {
                            return;
                        }
                    }
                    None if !back && lacks => on = false,
                    _ => return on = false,
                }
                out.entry(f).or_default().push(n);
            };
            // (Against the way, so that what comes before a wanted frame is met after it.)
            let (a, b) = self.frames;
            if back { (a..=b).for_each(&mut add) } else { (a..=b).rev().for_each(&mut add) }
        }
        if back { out.into_iter().rev().collect() } else { out.into_iter().collect() }
    }
}

/// What the caller wants after a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Go {
    On,
    Stop,
}

/// The outline in one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// [`CELLS`] x [`CELLS`], over 0 is inside.
    pub cells: Vec<f32>,
    /// The objects that were not found in it: bit n for the clicks' object n.
    pub lost: u8,
}

/// Gets a frame, its picture and what was found.
pub type Done<'a> = dyn FnMut(i64, &Picture, &Found) -> Result<Go, Error> + 'a;

/// An object in a frame it was clicked in.
struct Anchor<M> {
    steady: Steady,
    memory: Arc<M>,
}

/// What is remembered of a way is kept after so many frames, should nobody be there to stop it properly.
const OFTEN: usize = 250;

/// An outline in every frame of `plan` that is `wanted`. `picture` gives a frame's picture; it is asked
/// for the clicked frames, then for runs of frames forwards, then for runs backwards, also for frames that
/// only lie on the way to a wanted one. `done` gets what was found once nothing will change it any more.
/// `side` pictures are looked at side by side. True: it went to the end.
///
/// However often it is stopped and gone on with, with the same `shelf` it finds the same.
pub fn follow<E: Eyes>(
    eyes: &E,
    plan: &Plan,
    side: usize,
    wanted: &dyn Fn(i64) -> bool,
    picture: &mut dyn FnMut(i64) -> Result<Picture, Error>,
    shelf: &mut dyn Shelf,
    done: &mut Done,
) -> Result<bool, Error> {
    let sweeps = [false, true].map(|back| (back, plan.sweep(back, wanted, shelf)));
    if sweeps.iter().all(|s| s.1.is_empty()) {
        return Ok(true);
    }
    let mut anchors: Vec<HashMap<i64, Anchor<E::Memory>>> = Vec::new();
    let mut seen: Option<(i64, Picture, E::Seen)> = None;
    for o in &plan.objects {
        let mut made = HashMap::new();
        let mut kept: Vec<(i64, Arc<E::Memory>)> = Vec::new();
        for f in std::iter::once(&o.first).chain(o.anchors.keys().filter(|f| **f != o.first)) {
            // (One at a time: they are large. Objects are mostly clicked in the same frame.)
            if seen.as_ref().is_none_or(|s| s.0 != *f) {
                let pic = picture(*f)?;
                let see = eyes.see(&pic)?;
                seen = Some((*f, pic, see));
            }
            let Some((_, pic, see)) = &seen else { continue };
            let outline = Trail::new(kept.clone(), *f < o.first).look(eyes, see, *f, &o.anchors[f])?;
            let memory = Arc::new(eyes.remember(see, &outline, true)?);
            if kept.is_empty() {
                kept.push((*f, memory.clone()));
            }
            made.insert(*f, Anchor { steady: Steady::new(pic, outline), memory });
        }
        anchors.push(made);
    }
    drop(seen);

    // (Two objects may both come to a frame that is finished already.)
    let mut over: BTreeSet<i64> = BTreeSet::new();
    for (back, sweep) in sweeps {
        let after = |f: i64| if back { f - 1 } else { f + 1 };
        let before = |f: i64| if back { f + 1 } else { f - 1 };
        let mut ways: Vec<Option<OnWay<E::Memory>>> = plan.objects.iter().map(|_| None).collect();
        let look = |f: i64, objects: &[usize]| objects.iter().any(|n| plan.objects[*n].way(f).is_some());
        // Keeps what an object remembers, if its way goes on from where it is.
        let keep = |n: usize, on: &mut OnWay<E::Memory>, shelf: &mut dyn Shelf| {
            let (o, at) = (&plan.objects[n], on.walk.at);
            let goes_on = (plan.frames.0..=plan.frames.1).contains(&after(at)) && o.way(after(at)) == Some(on.way);
            if on.kept == Some(at) {
                return Ok(());
            }
            if goes_on {
                shelf.put(Kept::Way { object: o.id, back, frame: at }, &on.walk.bytes(eyes))?;
            }
            // (The one before it was only for the frames that are there now.)
            if let Some(frame) = std::mem::replace(&mut on.kept, goes_on.then_some(at)) {
                shelf.drop(Kept::Way { object: o.id, back, frame });
            }
            Ok::<_, Error>(())
        };
        let went = ahead(eyes, side, &sweep, &look, picture, &mut |f, objects, pic, see| {
            let mut found = None;
            for &n in objects {
                let o = &plan.objects[n];
                let steady = match (o.way(f), see) {
                    (None, _) => &anchors[n][&f].steady,
                    (Some(_), None) => return Err(Error::Model("a picture was not looked at".into())),
                    (Some(way), Some(see)) => {
                        if ways[n].as_ref().is_none_or(|w| w.way != way || w.walk.at != before(f)) {
                            if let Some(mut gone) = ways[n].take() {
                                keep(n, &mut gone, shelf)?;
                            }
                            let asked = o.kept(way).into_iter().map(|a| (a, anchors[n][&a].memory.clone())).collect();
                            ways[n] = Some(if before(f) == way.from {
                                let steady = anchors[n][&way.from].steady.clone();
                                OnWay::new(way, Walk { at: way.from, trail: Trail::new(asked, back), steady })
                            } else {
                                let what = Kept::Way { object: o.id, back, frame: before(f) };
                                let walk = shelf.get(what).and_then(|b| Walk::read(eyes, &b, asked, back, before(f)));
                                let Some(walk) = walk else {
                                    // (Then it is not there the next time.)
                                    shelf.drop(what);
                                    return Err(Error::Gone);
                                };
                                // (It may still be needed if this frame is only passed through.)
                                OnWay { kept: wanted(f).then_some(before(f)), ..OnWay::new(way, walk) }
                            });
                        }
                        let Some(on) = &mut ways[n] else { continue };
                        on.walk.step(eyes, see, pic, f)?;
                        on.steps += 1;
                        if on.steps % OFTEN == 0 {
                            keep(n, on, shelf)?;
                        }
                        &on.walk.steady
                    }
                };
                if !wanted(f) || over.contains(&f) {
                    continue;
                }
                let (cells, lost) = (&steady.cells, steady.nowhere());
                if plan.objects.len() == 1 {
                    found = Some(Found { cells: cells.clone(), lost: u8::from(lost) << o.id });
                    continue;
                }
                let part = Part::new(cells, lost);
                let what = |o: &Object| Kept::Part { object: o.id, frame: f };
                let others = || plan.objects.iter().enumerate().filter(|(m, _)| *m != n).map(|(_, o)| o);
                if !others().all(|o| shelf.has(what(o))) {
                    shelf.put(what(o), &part.bytes())?;
                    continue;
                }
                let mut all = Found { cells: vec![f32::MIN; CELLS * CELLS], lost: u8::from(lost) << o.id };
                part.onto(&mut all.cells);
                for o in others() {
                    let Some(part) = shelf.get(what(o)).and_then(|b| Part::read(&b)) else {
                        shelf.drop(what(o));
                        return Err(Error::Gone);
                    };
                    part.onto(&mut all.cells);
                    all.lost |= u8::from(part.lost) << o.id;
                }
                over.insert(f);
                found = Some(all);
            }
            let Some(found) = found else { return Ok(Go::On) };
            let go = done(f, pic, &found)?;
            if plan.objects.len() > 1 {
                plan.objects.iter().for_each(|o| shelf.drop(Kept::Part { object: o.id, frame: f }));
            }
            Ok(go)
        });
        // (Also when it was stopped or failed: the next one goes on from here.)
        for (n, on) in ways.iter_mut().enumerate() {
            if let Some(on) = on {
                keep(n, on, shelf)?;
            }
        }
        if !went? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// An object on one of its ways.
struct OnWay<M> {
    way: Way,
    walk: Walk<M>,
    steps: usize,
    /// The frame after which it was kept, if the next one to be kept makes that needless.
    kept: Option<i64>,
}

impl<M> OnWay<M> {
    fn new(way: Way, walk: Walk<M>) -> OnWay<M> {
        OnWay { way, walk, steps: 0, kept: None }
    }
}

/// Gets a frame, the objects that go to it, its picture, and what is seen in that if they need it.
type Each<'a, S> = dyn FnMut(i64, &[usize], &Picture, Option<&S>) -> Result<Go, Error> + 'a;
type Looked<S> = (Arc<Picture>, Option<Receiver<Result<S, Error>>>);

/// Goes through the frames of a sweep in their order, their pictures looked at `side` by side before
/// their turn comes.
fn ahead<E: Eyes>(
    eyes: &E,
    side: usize,
    sweep: &[(i64, Vec<usize>)],
    look: &dyn Fn(i64, &[usize]) -> bool,
    picture: &mut dyn FnMut(i64) -> Result<Picture, Error>,
    each: &mut Each<E::Seen>,
) -> Result<bool, Error> {
    let side = side.max(1);
    type Job<S> = (Arc<Picture>, Sender<Result<S, Error>>);
    let (jobs, next) = channel::<Job<E::Seen>>();
    let next = Mutex::new(next);
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        // (Whatever way this ends, what waits is not begun.)
        struct Over<'a>(&'a AtomicBool);
        impl Drop for Over<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let _over = Over(&over);
        for _ in 0..side {
            scope.spawn(|| {
                loop {
                    let job = next.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    let Ok((picture, give)) = job else { return };
                    if over.load(Ordering::Relaxed) {
                        return;
                    }
                    // (A panic is this picture's failure, not everybody's.)
                    let seen = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| eyes.see(&picture)));
                    let failed = |_| Err(Error::Model("looking at a picture failed unexpectedly".into()));
                    let _ = give.send(seen.unwrap_or_else(failed));
                }
            });
        }
        let jobs = jobs;
        let mut waiting: std::collections::VecDeque<Looked<E::Seen>> = Default::default();
        let mut asked = 0;
        for (n, (f, objects)) in sweep.iter().enumerate() {
            while asked < sweep.len() && asked <= n + side {
                let (f, objects) = &sweep[asked];
                let pic = Arc::new(picture(*f)?);
                let seen = look(*f, objects).then(|| {
                    let (give, take) = channel();
                    let _ = jobs.send((pic.clone(), give));
                    take
                });
                waiting.push_back((pic, seen));
                asked += 1;
            }
            let Some((pic, seen)) = waiting.pop_front() else { break };
            let ended = |_| Error::Model("looking at the pictures ended unexpectedly".into());
            let seen = seen.map(|s| s.recv().map_err(ended)?).transpose()?;
            if each(*f, objects, &pic, seen.as_ref())? == Go::Stop {
                return Ok(false);
            }
        }
        Ok(true)
    })
}

/// An outline that does not tremble where the picture stands still: there it is the mean of this frame's
/// and those before.
#[derive(Clone)]
pub(super) struct Steady {
    /// The picture, a mean for each cell.
    small: Vec<[u8; 3]>,
    pub cells: Vec<f32>,
    /// The object was not found in it.
    pub lost: bool,
}

impl Steady {
    /// The weight of what was before, where nothing moved.
    const KEEP: f32 = 0.65;
    /// The change of a cell at which that is nearly gone.
    const MOVED: f32 = 6.0;

    fn new(picture: &Picture, outline: Outline) -> Steady {
        Steady { small: small(picture), cells: outline.cells, lost: outline.there <= 0.0 }
    }

    /// Nothing of it is in the outline: it was not found, or nothing is inside.
    fn nowhere(&self) -> bool {
        self.lost || empty(&self.cells)
    }

    pub fn next(&mut self, picture: &Picture, outline: Outline) {
        let Steady { small, mut cells, lost } = Steady::new(picture, outline);
        // (What is gone is gone, and what comes back is there at once.)
        if lost || self.lost {
            return *self = Steady { small, cells, lost };
        }
        // How much the picture changed round each cell: a thing that comes changes its neighbours first.
        let change: Vec<u8> =
            small.iter().zip(&self.small).map(|(a, b)| (0..3).map(|c| a[c].abs_diff(b[c])).fold(0, u8::max)).collect();
        let most = |x: usize, y: usize| {
            let (x0, x1) = (x.saturating_sub(1), (x + 1).min(CELLS - 1));
            let (y0, y1) = (y.saturating_sub(1), (y + 1).min(CELLS - 1));
            (y0..=y1).flat_map(|y| change[y * CELLS + x0..=y * CELLS + x1].iter()).fold(0, |a, b| a.max(*b))
        };
        for (i, c) in cells.iter_mut().enumerate() {
            // (Far inside or outside there is nothing to steady.)
            let (a, b) = (c.clamp(-LIMIT, LIMIT), self.cells[i].clamp(-LIMIT, LIMIT));
            let still = Self::KEEP * (-(f32::from(most(i % CELLS, i / CELLS)) / Self::MOVED).powi(2)).exp();
            *c = a + (b - a) * still;
        }
        *self = Steady { small, cells, lost };
    }

    pub fn bytes(&self) -> Vec<u8> {
        let small = self.small.iter().flatten().copied();
        small.chain(self.cells.iter().flat_map(|c| c.to_le_bytes())).chain([u8::from(self.lost)]).collect()
    }

    /// And what comes after it.
    pub fn read(bytes: &[u8]) -> Option<(Steady, &[u8])> {
        let (small, rest) = bytes.split_at_checked(3 * CELLS * CELLS)?;
        let (cells, rest) = rest.split_at_checked(4 * CELLS * CELLS)?;
        let (lost, rest) = rest.split_first()?;
        let cells = cells.as_chunks().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        Some((Steady { small: small.as_chunks().0.to_vec(), cells, lost: *lost != 0 }, rest))
    }
}

fn empty(cells: &[f32]) -> bool {
    cells.iter().all(|c| *c <= 0.0)
}

/// Numbers of an outline beyond this mean nothing more.
pub(super) const LIMIT: f32 = 8.0;

/// The mean colour of each cell of a picture.
fn small(p: &Picture) -> Vec<[u8; 3]> {
    let edge = |i: usize, of: usize| i * of / CELLS;
    let mut out = Vec::with_capacity(CELLS * CELLS);
    for y in 0..CELLS {
        let (y0, y1) = (edge(y, p.height), edge(y + 1, p.height).max(edge(y, p.height) + 1).min(p.height));
        for x in 0..CELLS {
            let (x0, x1) = (edge(x, p.width), edge(x + 1, p.width).max(edge(x, p.width) + 1).min(p.width));
            let mut sum = [0f32; 3];
            for line in y0..y1 {
                for q in p.rgb[(line * p.width + x0) * 3..(line * p.width + x1) * 3].as_chunks::<3>().0 {
                    (0..3).for_each(|c| sum[c] += f32::from(q[c]));
                }
            }
            out.push(sum.map(|s| (s / ((y1 - y0) * (x1 - x0)) as f32).round() as u8));
        }
    }
    out
}

const _: () = assert!(REMEMBERED <= POINTERS);

/// What was found in a clicked frame alone, as [`follow`] finds it there. `seen` is asked for that frame,
/// and for those its objects were first clicked in. True: all of the objects were clicked in it, so there
/// is no more to it than this.
pub fn here<E: Eyes>(
    eyes: &E,
    plan: &Plan,
    frame: i64,
    seen: &mut dyn FnMut(i64) -> Result<Arc<E::Seen>, Error>,
) -> Result<(Found, bool), Error> {
    let mut found = Found { cells: vec![f32::MIN; CELLS * CELLS], lost: 0 };
    let mut whole = true;
    for o in &plan.objects {
        let Some(clicks) = o.anchors.get(&frame) else {
            whole = false;
            continue;
        };
        let mut kept = Vec::new();
        if frame != o.first {
            let see = seen(o.first)?;
            let outline = Trail::new(Vec::new(), false).look(eyes, &see, o.first, &o.anchors[&o.first])?;
            kept.push((o.first, Arc::new(eyes.remember(&see, &outline, true)?)));
        }
        let outline = Trail::new(kept, frame < o.first).look(eyes, &*seen(frame)?, frame, clicks)?;
        found.lost |= u8::from(outline.there <= 0.0 || empty(&outline.cells)) << o.id;
        if plan.objects.len() == 1 {
            found.cells = outline.cells;
        } else {
            Part::new(&outline.cells, false).onto(&mut found.cells);
        }
    }
    Ok((found, whole))
}
