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

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use splice_model::maps::{Click, MAX_CLICKS};
use splice_models::Error;
use splice_models::subject::edge::{Edge, lay};
use splice_models::subject::shot::{self, OBJECTS, Picture, Plan, here};
use splice_models::subject::{Eyes, Point};

use crate::maps::{About, CANCELLED, Content, Control, Data, Frames, Go, Kind, Made, Map, Maps, Shows, Upright};

/// What works it out, and the version of that and of how its edge is laid: with another one, all maps are
/// made anew.
const BY: &str = "EdgeTAM";
const VERSION: u32 = 1;
/// The longer side of a map at most, samples.
const LONGEST: u32 = 1920;
/// Pictures looked at side by side.
const SIDE: usize = 3;
/// Going backwards, so many pictures are read at once: a file is read forwards only.
const BLOCK: usize = 12;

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
    let short: Vec<_> = clicks.iter().map(|c| (c.time, c.x, c.y, c.keep, c.object)).collect();
    About::new(Kind::Subject, BY, VERSION, &serde_json::to_string(&short).expect("numbers"), file)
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
    Ok(())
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
            let (cells, whole) = here(&*eyes, &plan, n as i64, &mut seen).map_err(said)?;
            let (picture, _) = looked.at(&*eyes, n).map_err(said)?;
            let map = laid(&picture, &cells, looked.frames.upright);
            if whole {
                let about = about(&a.clicks, &a.file);
                if !a.maps.frames(&about.id()).contains(&(n as u64)) {
                    a.maps.write(&about)?.put(n as u64, looked.frames.span(n), &map)?;
                }
            }
            Ok(Outlined { frame: n as u64, map, kept: whole })
        })
    }

    fn follow(&self, a: &Asked, control: &Control) -> Result<Made, String> {
        check(&a.clicks)?;
        let mut frames = Frames::open(&a.path, LONGEST)?;
        let plan = plan(&frames, &a.clicks)?;
        let about = about(&a.clicks, &a.file);
        let id = about.id();
        let (first, last) = frames.shown(&a.shows);
        let have = a.maps.frames(&id);
        let mut left: BTreeSet<i64> = (first as i64..=last as i64).filter(|n| !have.contains(&(*n as u64))).collect();
        let made = |frames, stopped| Made { id: id.clone(), source: a.shows.range(), frames, stopped };
        let mut writer = a.maps.write(&about)?;
        let of = left.len();
        // What comes out as it did before the last click, or the last few.
        for before in (1..a.clicks.len()).rev() {
            let Ok(was) = self::plan(&frames, &a.clicks[..before]) else { continue };
            let old = self::about(&a.clicks[..before], &a.file).id();
            for n in a.maps.frames(&old) {
                if !left.contains(&(n as i64)) || !plan.same(&was, n as i64) {
                    continue;
                }
                match control.step(writer.written(), of) {
                    Go::On => {}
                    Go::Stop => return Ok(made(writer.written(), true)),
                    Go::Cancel => return cancelled(writer),
                }
                if let Some(map) = a.maps.frame(&old, n) {
                    writer.put(n, frames.span(n as usize), &map)?;
                    left.remove(&(n as i64));
                }
            }
        }
        if left.is_empty() {
            return Ok(made(writer.written(), false));
        }
        let eyes = (self.open)()?;
        let (word, done) = (Cell::new(Go::On), Cell::new(writer.written()));
        let ask = || {
            word.set(control.step(done.get(), of));
            word.get() == Go::On
        };
        let (upright, size) = (frames.upright, size(&frames));
        let spans = left.iter().map(|n| (*n, frames.span(*n as usize)));
        let spans: BTreeMap<i64, _> = spans.collect();
        let mut block = Block::default();
        let mut picture = |n: i64| if ask() { block.read(&mut frames, n as usize, size) } else { Err(Error::Stopped) };
        let mut keep = |n: i64, picture: &Picture, cells: &[f32]| {
            writer.put(n as u64, spans[&n], &laid(picture, cells, upright)).map_err(Error::Model)?;
            done.set(writer.written());
            Ok(if ask() { shot::Go::On } else { shot::Go::Stop })
        };
        let went = shot::follow(&eyes, &plan, SIDE, &|n| left.contains(&n), &mut picture, &mut keep);
        match (word.get(), went) {
            (Go::Cancel, _) => cancelled(writer),
            (Go::Stop, _) => Ok(made(writer.written(), writer.written() < of)),
            (Go::On, went) => went.map(|_| made(writer.written(), false)).map_err(said),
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

fn cancelled(writer: crate::maps::Writer) -> Result<Made, String> {
    writer.forget()?;
    Err(CANCELLED.into())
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
