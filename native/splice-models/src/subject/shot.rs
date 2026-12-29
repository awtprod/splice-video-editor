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

use super::{CELLS, Eyes, POINTERS, Point, REMEMBERED, Trail};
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
            let o = objects.entry(c.object).or_insert(Object { first: i64::MIN, anchors: BTreeMap::new() });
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
            && self.objects.iter().zip(&was.objects).all(|(a, b)| a.depends(frame) == b.depends(frame))
    }

    /// How many pictures there are to look at for the frames that are `wanted`.
    pub fn work(&self, wanted: &dyn Fn(i64) -> bool) -> usize {
        [false, true].iter().map(|b| self.sweep(*b, wanted).len()).sum()
    }

    /// The frames to go to, one way, and the objects that go there.
    fn sweep(&self, back: bool, wanted: &dyn Fn(i64) -> bool) -> Vec<(i64, Vec<usize>)> {
        let mut out: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
        for (n, o) in self.objects.iter().enumerate() {
            // How many frames before the next wanted one its memory is made again.
            let mut warm = 0;
            let mut add = |f: i64| {
                match o.way(f) {
                    Some(way) if (way.from > f) == back => {
                        warm = if wanted(f) { REMEMBERED + 1 } else { warm };
                        if warm == 0 {
                            return;
                        }
                        warm -= 1;
                    }
                    None if !back && wanted(f) => warm = 0,
                    _ => return warm = 0,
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

/// Gets a frame, its picture and its outline.
pub type Done<'a> = dyn FnMut(i64, &Picture, &[f32]) -> Result<Go, Error> + 'a;
/// The outline in a clicked frame, and what is remembered of it.
type Anchor<M> = (Vec<f32>, Arc<M>);

/// An outline in every frame of `plan` that is `wanted`. `picture` gives a frame's picture; it is asked
/// for the clicked frames, then for runs of frames forwards, then for runs backwards. `done` gets a frame's
/// picture and its outline ([`CELLS`] x [`CELLS`], over 0 is inside) once nothing will change it any more.
/// `side` pictures are looked at side by side. True: it went to the end.
pub fn follow<E: Eyes>(
    eyes: &E,
    plan: &Plan,
    side: usize,
    wanted: &dyn Fn(i64) -> bool,
    picture: &mut dyn FnMut(i64) -> Result<Picture, Error>,
    done: &mut Done,
) -> Result<bool, Error> {
    let sweeps = [false, true].map(|back| (back, plan.sweep(back, wanted)));
    if sweeps.iter().all(|s| s.1.is_empty()) {
        return Ok(true);
    }
    let mut anchors: Vec<HashMap<i64, Anchor<E::Memory>>> = Vec::new();
    let mut seen: HashMap<i64, E::Seen> = HashMap::new();
    for o in &plan.objects {
        let mut made = HashMap::new();
        let mut kept: Vec<(i64, Arc<E::Memory>)> = Vec::new();
        for f in std::iter::once(&o.first).chain(o.anchors.keys().filter(|f| **f != o.first)) {
            if !seen.contains_key(f) {
                // (One at a time: they are large. Objects are mostly clicked in the same frame.)
                seen.clear();
                seen.insert(*f, eyes.see(&picture(*f)?)?);
            }
            let see = &seen[f];
            let outline = Trail::new(kept.clone(), *f < o.first).look(eyes, see, *f, &o.anchors[f])?;
            let memory = Arc::new(eyes.remember(see, &outline, true)?);
            if kept.is_empty() {
                kept.push((*f, memory.clone()));
            }
            made.insert(*f, (outline.cells, memory));
        }
        anchors.push(made);
    }
    drop(seen);

    // What is known of a frame that not all objects have been to, and by how many they were.
    let mut parts: HashMap<i64, (usize, Vec<f32>)> = HashMap::new();
    for (back, sweep) in sweeps {
        let mut trails: Vec<Option<(Way, Trail<E::Memory>)>> = plan.objects.iter().map(|_| None).collect();
        let mut steady: Vec<Option<Steady>> = plan.objects.iter().map(|_| None).collect();
        let look = |f: i64, objects: &[usize]| objects.iter().any(|n| plan.objects[*n].way(f).is_some());
        let went = ahead(eyes, side, &sweep, &look, picture, &mut |f, objects, pic, see| {
            for &n in objects {
                let o = &plan.objects[n];
                let cells = match (o.way(f), see) {
                    (None, _) => anchors[n][&f].0.clone(),
                    (Some(_), None) => return Err(Error::Model("a picture was not looked at".into())),
                    (Some(way), Some(see)) => {
                        if trails[n].as_ref().is_none_or(|t| t.0 != way) {
                            let kept = o.kept(way).into_iter().map(|a| (a, anchors[n][&a].1.clone())).collect();
                            trails[n] = Some((way, Trail::new(kept, back)));
                        }
                        let Some((_, trail)) = &mut trails[n] else { continue };
                        trail.step(eyes, see, f)?.cells
                    }
                };
                let was = steady[n].take();
                let now = Steady::after(was, f, pic, cells);
                let part = parts.entry(f).or_insert_with(|| (0, vec![f32::MIN; CELLS * CELLS]));
                part.0 += 1;
                part.1.iter_mut().zip(&now.cells).for_each(|(a, b)| *a = a.max(*b));
                steady[n] = Some(now);
            }
            if !wanted(f) {
                parts.remove(&f);
            } else if parts.get(&f).is_some_and(|p| p.0 == plan.objects.len())
                && let Some((_, cells)) = parts.remove(&f)
            {
                return done(f, pic, &cells);
            }
            Ok(Go::On)
        })?;
        if !went {
            return Ok(false);
        }
    }
    Ok(true)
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
struct Steady {
    frame: i64,
    /// The picture, a mean for each cell, 0 to 255.
    small: Vec<[f32; 3]>,
    cells: Vec<f32>,
}

impl Steady {
    /// The weight of what was before, where nothing moved.
    const KEEP: f32 = 0.65;
    /// The change of a cell at which that is nearly gone.
    const MOVED: f32 = 6.0;

    fn after(was: Option<Steady>, frame: i64, picture: &Picture, mut cells: Vec<f32>) -> Steady {
        let small = small(picture);
        if let Some(was) = was.filter(|w| (w.frame - frame).abs() == 1) {
            // How much the picture changed round each cell: a thing that comes changes its neighbours first.
            let change: Vec<f32> = small
                .iter()
                .zip(&was.small)
                .map(|(a, b)| (0..3).map(|c| (a[c] - b[c]).abs()).fold(0.0, f32::max))
                .collect();
            let most = |x: usize, y: usize| {
                let (x0, x1) = (x.saturating_sub(1), (x + 1).min(CELLS - 1));
                let (y0, y1) = (y.saturating_sub(1), (y + 1).min(CELLS - 1));
                (y0..=y1).flat_map(|y| change[y * CELLS + x0..=y * CELLS + x1].iter()).fold(0f32, |a, b| a.max(*b))
            };
            for (i, c) in cells.iter_mut().enumerate() {
                // (Far inside or outside there is nothing to steady, and what is gone is gone.)
                let (a, b) = (c.clamp(-LIMIT, LIMIT), was.cells[i].clamp(-LIMIT, LIMIT));
                let still = Self::KEEP * (-(most(i % CELLS, i / CELLS) / Self::MOVED).powi(2)).exp();
                *c = a + (b - a) * still;
            }
        }
        Steady { frame, small, cells }
    }
}

/// Numbers of an outline beyond this mean nothing more.
pub(super) const LIMIT: f32 = 8.0;

/// The mean colour of each cell of a picture.
fn small(p: &Picture) -> Vec<[f32; 3]> {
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
            out.push(sum.map(|s| s / ((y1 - y0) * (x1 - x0)) as f32));
        }
    }
    out
}

const _: () = assert!(REMEMBERED <= POINTERS);

/// The outline in a clicked frame alone, as [`follow`] makes it there (before that steadies it). `seen` is
/// asked for that frame, and for those its objects were first clicked in. True: all of the objects were
/// clicked in it, so there is no more to it than this.
pub fn here<E: Eyes>(
    eyes: &E,
    plan: &Plan,
    frame: i64,
    seen: &mut dyn FnMut(i64) -> Result<Arc<E::Seen>, Error>,
) -> Result<(Vec<f32>, bool), Error> {
    let mut cells = vec![f32::MIN; CELLS * CELLS];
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
        cells.iter_mut().zip(&outline.cells).for_each(|(a, b)| *a = a.max(*b));
    }
    Ok((cells, whole))
}
