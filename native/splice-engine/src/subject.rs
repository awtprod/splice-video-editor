//! A thing the user clicked on, found in every frame a clip shows, and kept as a map
//! ([`crate::maps`], kind `Subject`). How it is found is [`splice_models::subject`]'s; here are the
//! file's pictures, the frames that are there already, and the store.
//!
//! A map belongs to the file and the clicks. When a click is added it is another map, which takes over
//! from the one before every frame that comes out the same ([`Plan::same`]): so a correction is followed
//! only as far as the clicks beside it.
//!
//! The nets know the world the right way up. So a phone's picture, which lies on its side in the file, is
//! turned for them, with the clicks on it; the map is turned back and lies as the file's picture does.

mod lost;

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use splice_model::maps::{Click, MAX_CLICKS};
use splice_models::Error;
use splice_models::subject::edge::{Edge, lay};
use splice_models::subject::shot::{self, Found, OBJECTS, Picture, Plan, here};
use splice_models::subject::{Eyes, Point};

use crate::maps::{
    About, Beside, CANCELLED, Content, Control, Data, Frames, Go, Made, Map, Maps, Of, Shows, Upright, Writer,
    click_time,
};

/// What works it out, and the version of that, of how its edge is laid and of what is remembered on the way
/// ([`Beside`]: nothing else says which a file of it is): with another one, all maps are out of date and are made
/// anew.
pub(crate) const MAKER: (&str, u32) = ("EdgeTAM", 2);
/// The longer side of a map at most, samples.
const LONGEST: u32 = 1920;
/// Pictures looked at side by side.
const SIDE: usize = 3;
/// Going backwards, so many pictures are read at once: a file is read forwards only.
const BLOCK: usize = 12;
/// So often it is begun again when something kept of it is gone in the middle.
const TRIES: usize = 3;

/// What is to be found, and where.
pub struct Asked {
    /// The original of the clip's media item, and what it is.
    pub path: PathBuf,
    pub file: Content,
    /// What of it the clip shows.
    pub shows: Shows,
    /// In the order they were made.
    pub clicks: Vec<Click>,
    pub maps: Arc<Maps>,
}

/// The outline in one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Outlined {
    /// The frame's number in the file.
    pub frame: u64,
    pub map: Map,
    /// All that was clicked on was clicked on in this frame: it is in the store as the frame's map.
    pub kept: bool,
    /// The things that were clicked on in it and are not found all the same (bit n: object n).
    pub lost: u8,
}

/// Finds what was clicked on: [`Finding`] with whatever eyes.
pub trait Finder: Send + Sync {
    /// The outline in the frame at `time` (µs in the file), which was clicked on. The picture is looked at
    /// once: with the next click on it this takes a fraction of that.
    fn outline(&self, asked: &Asked, time: i64) -> Result<Outlined, String>;

    /// Looks at the frame at `time` ahead of a click on it.
    fn look(&self, asked: &Asked, time: i64) -> Result<(), String>;

    /// Every frame the clip shows and that is not there yet.
    fn follow(&self, asked: &Asked, control: &Control) -> Result<Made, String>;
}

/// The map that `clicks` on `file` make.
pub fn about(clicks: &[Click], file: &Content) -> About {
    About::new(Of::Subject(clicks), MAKER.0, MAKER.1, file)
}

/// Why nothing can be followed from `clicks`, for the user.
pub fn check(clicks: &[Click]) -> Result<(), String> {
    if clicks.len() > MAX_CLICKS {
        return Err(format!("A mask has at most {MAX_CLICKS} clicks: start over, or take some back."));
    }
    if clicks.iter().any(|c| usize::from(c.object) >= OBJECTS) {
        return Err(format!("A mask follows at most {OBJECTS} things."));
    }
    if !clicks.iter().any(|c| c.keep) {
        return Err("Click on the person or thing first.".into());
    }
    if let Some(c) = clicks.iter().find(|c| !clicks.iter().any(|k| k.keep && k.object == c.object)) {
        return Err(format!("Click on thing {} itself first: there is nothing to leave out of it yet.", c.object + 1));
    }
    Ok(())
}

pub(crate) use lost::asked;
pub use lost::{ASKED_THEN, LIKE_THIS, Lost, Uncovered, lost, told, uncovered};

/// Milliseconds a picture took when something was followed last. Until then what it took on the machine
/// this was made on (1920 wide, 20 processor cores).
static PACE: AtomicU32 = AtomicU32::new(500);

fn paced(pictures: usize, took: Duration) {
    // (Of a few pictures the opening of the nets is most of it.)
    if pictures >= 8 {
        PACE.store((took.as_millis() as u32 / pictures as u32).max(1), Ordering::Relaxed);
    }
}

/// About how long it takes to follow `clicks` through what a clip shows, if so many of its frames
/// are `lacking`. (As long as nothing was clicked on: as if there were a click in it.)
pub fn takes(shows: &Shows, clicks: &[Click], lacking: usize) -> Duration {
    let times: Vec<i64> = shows.times(None).map(click_time).collect();
    let (Some(a), Some(b)) = (times.iter().min(), times.iter().max()) else { return Duration::ZERO };
    let mut things: BTreeMap<u8, Vec<i64>> = BTreeMap::new();
    clicks.iter().filter(|c| c.keep).for_each(|c| things.entry(c.object).or_default().push(c.time));
    let nearest = |of: &Vec<i64>, t: i64| of.iter().copied().min_by_key(|c| (c - t).abs()).unwrap_or(t);
    // A picture is looked at once for the things that come to it forwards, and once for the others.
    let looks = |t: &i64| things.values().map(|of| nearest(of, *t) > *t).collect::<BTreeSet<_>>().len();
    let each = (times.iter().map(looks).sum::<usize>() as f64 / times.len() as f64).max(1.0);
    // (And those between the nearest click and the clip.)
    let off = |of: &Vec<i64>| (a - nearest(of, *a)).max(nearest(of, *b) - b).max(0);
    let way = things.values().map(off).max().unwrap_or(0) as f64;
    let frame = ((b - a) as f64 / times.len() as f64).max(1.0);
    Duration::from_millis(PACE.load(Ordering::Relaxed).into()).mul_f64(lacking as f64 * each + way / frame)
}

/// Finds with `E`. It is opened when something is first clicked on and kept for the next click. Following
/// opens one of its own: that belongs to a thread that lets everything else go first.
pub struct Finding<E: Eyes, F> {
    open: F,
    eyes: Mutex<Option<Arc<E>>>,
    looked: Mutex<Option<Looked<E>>>,
}

/// The file that was clicked in last, and the pictures of it that were looked at last (the newest last).
struct Looked<E: Eyes> {
    file: String,
    frames: Frames,
    pictures: Vec<(usize, Arc<Picture>, Arc<E::Seen>)>,
}

/// So many are kept: they are large.
const LOOKED: usize = 3;

impl<E: Eyes + Send, F: Fn() -> Result<E, String> + Send + Sync> Finding<E, F> {
    pub fn new(open: F) -> Finding<E, F> {
        Finding { open, eyes: Mutex::new(None), looked: Mutex::new(None) }
    }

    fn eyes(&self) -> Result<Arc<E>, String> {
        let mut eyes = self.eyes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = &*eyes {
            return Ok(e.clone());
        }
        let opened = Arc::new((self.open)()?);
        *eyes = Some(opened.clone());
        Ok(opened)
    }

    /// With the file open.
    fn looked<R>(&self, a: &Asked, with: impl FnOnce(&mut Looked<E>) -> Result<R, String>) -> Result<R, String> {
        let mut looked = self.looked.lock().unwrap_or_else(|e| e.into_inner());
        if looked.as_ref().is_none_or(|l| l.file != a.file.name()) {
            let frames = Frames::open(&a.path, LONGEST)?;
            *looked = Some(Looked { file: a.file.name(), frames, pictures: Vec::new() });
        }
        with(looked.as_mut().expect("just put there"))
    }
}

impl<E: Eyes + Send, F: Fn() -> Result<E, String> + Send + Sync> Finder for Finding<E, F>
where
    E::Seen: Send,
{
    fn look(&self, a: &Asked, time: i64) -> Result<(), String> {
        let eyes = self.eyes()?;
        self.looked(a, |looked| {
            let n = looked.frames.at(time);
            looked.at(&*eyes, n).map(drop).map_err(said)
        })
    }

    fn outline(&self, a: &Asked, time: i64) -> Result<Outlined, String> {
        check(&a.clicks)?;
        let eyes = self.eyes()?;
        self.looked(a, |looked| {
            let plan = plan(&looked.frames, &a.clicks)?;
            let n = looked.frames.at(time);
            if !plan.anchors().contains(&(n as i64)) {
                return Err("Nothing was clicked on in this frame.".into());
            }
            let mut seen = |f: i64| Ok(looked.at(&*eyes, f as usize)?.1);
            let (found, whole) = here(&*eyes, &plan, n as i64, &mut seen).map_err(said)?;
            let (picture, _) = looked.at(&*eyes, n).map_err(said)?;
            let map = laid(&picture, &found.cells, looked.frames.upright);
            if whole {
                let about = about(&a.clicks, &a.file);
                if a.maps.frames(&about.id(), n as u64..=n as u64).is_empty() {
                    let mut writer = a.maps.write(&about)?;
                    writer.put_found(n as u64, looked.frames.span(n), &map, found.lost)?;
                }
            }
            Ok(Outlined { frame: n as u64, map, kept: whole, lost: found.lost })
        })
    }

    fn follow(&self, a: &Asked, control: &Control) -> Result<Made, String> {
        check(&a.clicks)?;
        let mut frames = Frames::open(&a.path, LONGEST)?;
        let plan = plan(&frames, &a.clicks)?;
        let about = about(&a.clicks, &a.file);
        let id = about.id();
        let (first, last) = frames.shown(&a.shows);
        let mut writer = a.maps.write(&about)?;
        let mut beside: Option<Beside> = None;
        let mut tries = 0;
        let went = loop {
            let have: BTreeSet<u64> = a.maps.frames(&id, ..).into_iter().collect();
            let mut left = (first as i64..=last as i64).filter(|n| !have.contains(&(*n as u64))).collect();
            let there = |n| have.contains(&n);
            let beside = match &mut beside {
                Some(b) => {
                    b.again(&a.maps, &id, &there);
                    b
                }
                none => none.insert(a.maps.beside(&id, &there)),
            };
            tries += 1;
            match self.run(a, &plan, &mut frames, &mut left, (&mut writer, beside), control) {
                // (Another window has followed the same thing, and thrown away what it needs no more.)
                Ok(None) if tries < TRIES => {}
                Ok(None) => break Err(said(Error::Gone)),
                Ok(Some(word)) => break Ok(word),
                Err(e) => break Err(e),
            }
        };
        let beside = beside.expect("made in the loop");
        if let Ok(Go::Cancel) = went {
            beside.forget();
            writer.forget()?;
            return Err(CANCELLED.into());
        }
        beside.end();
        Ok(Made { id, source: a.shows.range(), frames: writer.written(), stopped: went? == Go::Stop })
    }
}

impl<E: Eyes, F: Fn() -> Result<E, String>> Finding<E, F> {
    /// Puts all that is `left` to do into the map: what earlier clicks made and these do not change, then
    /// what has to be looked for. `None`: something kept of it was gone, and another go is needed.
    fn run(
        &self,
        a: &Asked,
        plan: &Plan,
        frames: &mut Frames,
        left: &mut BTreeSet<i64>,
        (writer, beside): (&mut Writer, &mut Beside),
        control: &Control,
    ) -> Result<Option<Go>, String> {
        let of = writer.written() + left.len();
        for before in (1..a.clicks.len()).rev() {
            let Ok(was) = self::plan(frames, &a.clicks[..before]) else { continue };
            let old = about(&a.clicks[..before], &a.file).id();
            let (Some(first), Some(last)) = (left.first(), left.last()) else { return Ok(Some(Go::On)) };
            let not = a.maps.lost(&old);
            for n in a.maps.frames(&old, *first as u64..=*last as u64) {
                if !left.contains(&(n as i64)) || !plan.same(&was, n as i64) {
                    continue;
                }
                match control.step(writer.written(), of) {
                    Go::On => {}
                    word => return Ok(Some(word)),
                }
                if let Some(map) = a.maps.frame(&old, n) {
                    let lost = not.get(&n).copied().unwrap_or(0);
                    writer.put_found(n, frames.span(n as usize), &map, lost)?;
                    left.remove(&(n as i64));
                }
            }
            beside.take_over(&a.maps.beside(&old, &|_| true), &|object, n| plan.same_way(&was, object, n));
        }
        if left.is_empty() {
            return Ok(Some(Go::On));
        }
        let eyes = (self.open)()?;
        // (How far it is counts the pictures, also those that only lie on the way.)
        let (wanted, copied) = (|n: i64| left.contains(&n), writer.written());
        let all = plan.work(&wanted, beside).max(1);
        let (begun, waited) = (Instant::now(), Cell::new(Duration::ZERO));
        let (word, read, done) = (Cell::new(Go::On), Cell::new(0usize), Cell::new(copied));
        let ask = || {
            // (Not the clicked ones and those read ahead.)
            let looked = read.get().saturating_sub(plan.anchors().len() + SIDE + 1);
            let way = (looked * left.len() / all).min(left.len().saturating_sub(1));
            let asked = Instant::now();
            word.set(control.step(done.get().max(copied + way), of));
            waited.set(waited.get() + asked.elapsed());
            word.get() == Go::On
        };
        let (upright, size) = (frames.upright, size(frames));
        let spans: BTreeMap<i64, _> = left.iter().map(|n| (*n, frames.span(*n as usize))).collect();
        let mut block = Block::default();
        let mut picture = |n: i64| {
            if !ask() {
                return Err(Error::Stopped);
            }
            read.set(read.get() + 1);
            block.read(frames, n as usize, size)
        };
        let mut keep = |n: i64, picture: &Picture, found: &Found| {
            let map = laid(picture, &found.cells, upright);
            writer.put_found(n as u64, spans[&n], &map, found.lost).map_err(Error::Model)?;
            done.set(writer.written());
            Ok(if ask() { shot::Go::On } else { shot::Go::Stop })
        };
        let went = shot::follow(&eyes, plan, SIDE, &wanted, &mut picture, beside, &mut keep);
        paced(read.get(), begun.elapsed().saturating_sub(waited.get()));
        match (word.get(), went) {
            (Go::Cancel, _) => Ok(Some(Go::Cancel)),
            (Go::Stop, _) => Ok(Some(if writer.written() < of { Go::Stop } else { Go::On })),
            (Go::On, Err(Error::Gone)) => Ok(None),
            (Go::On, went) => went.map(|_| Some(Go::On)).map_err(said),
        }
    }
}

impl<E: Eyes> Looked<E> {
    /// Frame `n`, and what is seen of it.
    fn at(&mut self, eyes: &E, n: usize) -> Result<(Arc<Picture>, Arc<E::Seen>), Error> {
        let there = self.pictures.iter().position(|p| p.0 == n).map(|at| self.pictures.remove(at));
        let one = match there {
            Some(one) => one,
            None => {
                let size = size(&self.frames);
                let picture = read(&mut self.frames, n, size)?;
                let seen = eyes.see(&picture)?;
                self.pictures.drain(..(self.pictures.len() + 1).saturating_sub(LOOKED));
                (n, Arc::new(picture), Arc::new(seen))
            }
        };
        self.pictures.push(one.clone());
        Ok((one.1, one.2))
    }
}

fn laid(picture: &Picture, cells: &[f32], upright: Upright) -> Map {
    let data = Data::Subject(lay(picture, cells, Edge::default()));
    let map = Map { width: picture.width as u32, height: picture.height as u32, data };
    if upright == Upright::default() { map } else { upright.back(&map) }
}

fn said(e: Error) -> String {
    match e {
        Error::Model(e) => format!("The subject could not be followed: {e}"),
        e => e.to_string(),
    }
}

/// What the clicks mean in the file's frames (all of them, whatever the clip shows: so a trim changes
/// nothing of what was followed).
fn plan(frames: &Frames, clicks: &[Click]) -> Result<Plan, String> {
    let at = |c: &Click| {
        let (x, y) = frames.upright.place(((c.x / 100.0) as f32, (c.y / 100.0) as f32));
        Point { x, y, keep: c.keep }
    };
    let clicks: Vec<_> =
        clicks.iter().map(|c| shot::Click { frame: frames.at(c.time) as i64, at: at(c), object: c.object }).collect();
    Plan::new(&clicks, (0, frames.len() as i64 - 1))
}

/// The size of the pictures as they are read, and of the maps.
fn size(frames: &Frames) -> (u32, u32) {
    let (w, h) = frames.size;
    let by = (f64::from(LONGEST) / f64::from(w.max(h).max(1))).min(1.0);
    let of = |n: u32| ((f64::from(n) * by).round() as u32).max(1);
    (of(w), of(h))
}

fn read(frames: &mut Frames, n: usize, (w, h): (u32, u32)) -> Result<Picture, Error> {
    let mut rgb = frames.read(n, w, h).map_err(Error::Model)?;
    if frames.upright != Upright::default() {
        rgb = frames.upright.turned(&rgb);
    }
    Ok(Picture { width: rgb.width as usize, height: rgb.height as usize, rgb: rgb.data })
}

/// Pictures read ahead on the way back.
#[derive(Default)]
struct Block {
    ready: BTreeMap<usize, Picture>,
    last: Option<usize>,
}

impl Block {
    fn read(&mut self, frames: &mut Frames, n: usize, size: (u32, u32)) -> Result<Picture, Error> {
        let back = self.last.is_some_and(|l| (n + 1..=n + BLOCK).contains(&l));
        self.last = Some(n);
        if let Some(p) = self.ready.remove(&n) {
            return Ok(p);
        }
        self.ready.clear();
        if back {
            for before in (n + 1).saturating_sub(BLOCK)..n {
                self.ready.insert(before, read(frames, before, size)?);
            }
        }
        read(frames, n, size)
    }
}
