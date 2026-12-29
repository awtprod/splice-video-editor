//! The depth of what a clip shows, as far as it is not there: every frame through the net, held steady
//! ([`Steady`]) and put into the map.
//!
//! How deep a shot is, 0 to 100 percent, is told by its first pictures, and all the others are fitted
//! to those. So that a shot has one scale: what is missing beside something that is there goes on
//! from that, forwards or backwards; and what is missing between two that were worked out apart goes
//! on from the earlier, and then the later is put on its scale ([`Worker::join`]). At a cut all of
//! that begins anew.

use std::collections::HashSet;
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use splice_engine::maps::{
    About, CANCELLED, Control, Data, Frames, Go, Made, Map, Maps, Rgb, Shows, Upright, Writer, depth_of, depth_value,
};
use splice_models::depth::{self, Look, Steady, crisp, range};

/// Pictures looked at to see how deep a shot is, before its first is written.
const AHEAD: usize = 4;
/// So many frames they are taken from, or as many as there are up to the next cut.
const FAR: usize = 48;
/// A flash, or a few black pictures, are no longer than this.
const FLASH: usize = 6;
/// Going backwards, so many pictures are read at once: a file is read forwards only.
const BLOCK: usize = 12;
/// Frames that are looked for between two questions whether to go on.
const PART: usize = 64;
/// Two scales that say the same within this, percent, are left as they are.
const SAME: f32 = 0.5;

/// What is said when distances that were there have changed.
pub(crate) const FITTED: &str =
    "The distances of the later part were fitted to the earlier one: look at Near and Far there.";

/// Milliseconds a frame took when a depth was worked out last. Until then what it took on the machine this
/// was made on (20 processor cores).
static PACE: AtomicU32 = AtomicU32::new(1500);

fn paced(frames: usize, took: Duration) {
    // (Of a few frames the opening of the net is most of it.)
    if frames >= 8 {
        PACE.store((took.as_millis() as u32 / frames as u32).max(1), Ordering::Relaxed);
    }
}

/// About how long it takes to work out so many frames.
pub(crate) fn takes(frames: usize) -> Duration {
    Duration::from_millis(PACE.load(Ordering::Relaxed).into()) * frames as u32
}

/// Works out the depth of what a clip shows, as far as it is not there: `net` gives the disparities of
/// a picture.
pub(super) fn analyze(
    c: &Control,
    path: &Path,
    shows: &Shows,
    maps: &Arc<Maps>,
    of: &About,
    net: impl FnMut(&Rgb) -> Result<Vec<f32>, String>,
) -> Result<Made, String> {
    let mut frames = Frames::open(path, depth::size(16.0 / 9.0).0)?;
    let (first, last) = frames.shown(shows);
    let made = |frames, stopped| Made { id: of.id(), source: shows.range(), frames, stopped };
    // (And the ones beside them, to go on from. Each is read, which takes a while for a long clip.)
    let near = first.saturating_sub(1) as u64..=last as u64 + 1;
    let mut have: HashSet<usize> = HashSet::new();
    for n in near.clone().step_by(PART) {
        match c.step(0, last - first + 1) {
            Go::On => {}
            Go::Stop => return Ok(made(0, true)),
            Go::Cancel => return Err(CANCELLED.into()),
        }
        let part = n..=(n + PART as u64 - 1).min(*near.end());
        have.extend(maps.frames(&of.id(), part).into_iter().map(|n| n as usize));
    }
    if (first..=last).all(|n| have.contains(&n)) {
        return Ok(made(0, false));
    }
    let mut to = maps.write(of)?;
    // (The net sees them upright; what it says is held steady and kept as they are stored.)
    let upright = frames.upright;
    let on_its_side = upright.quarters % 2 == 1;
    let seen = depth::size(if on_its_side { 1.0 / frames.aspect } else { frames.aspect });
    let mut worker = Worker {
        c,
        film: Film { frames: &mut frames, size: upright.size(seen), kept: Vec::new(), last: None },
        upright,
        seen,
        maps,
        to: &mut to,
        net,
        of: (first..=last).filter(|n| !have.contains(n)).count(),
        done: 0,
        fitted: false,
        took: Duration::ZERO,
    };
    let went = parts(first..=last, &have).into_iter().try_for_each(|p| worker.part(p));
    let (done, fitted) = (worker.done, worker.fitted);
    paced(done, worker.took);
    if fitted {
        c.note(FITTED);
    }
    match went {
        Ok(()) => Ok(made(done, false)),
        Err(End::Stopped) => Ok(made(done, true)),
        Err(End::Failed(e)) => {
            if e == CANCELLED {
                to.forget()?;
            }
            Err(e)
        }
    }
}

/// Why it ends before everything is done.
enum End {
    Stopped,
    Failed(String),
}

impl From<String> for End {
    fn from(e: String) -> End {
        End::Failed(e)
    }
}

/// The film's pictures, with the last few of them: they are looked at ahead, and then again.
struct Film<'a> {
    frames: &'a mut Frames,
    size: (u32, u32),
    kept: Vec<(usize, Arc<Rgb>)>,
    /// The one asked for last.
    last: Option<usize>,
}

impl Film<'_> {
    fn read(&mut self, n: usize) -> Result<Arc<Rgb>, String> {
        let back = self.last.replace(n) == Some(n + 1);
        if let Some((_, p)) = self.kept.iter().find(|k| k.0 == n) {
            return Ok(p.clone());
        }
        let first = if back { n.saturating_sub(BLOCK - 1) } else { n };
        for n in first..n {
            // (One that nobody has asked for yet may be damaged.)
            if let Ok(p) = self.frames.read(n, self.size.0, self.size.1) {
                self.kept.push((n, Arc::new(p)));
            }
        }
        let p = Arc::new(self.frames.read(n, self.size.0, self.size.1)?);
        self.kept.push((n, p.clone()));
        let old = self.kept.len().saturating_sub(BLOCK + FLASH + 2);
        self.kept.drain(..old);
        Ok(p)
    }

    fn look(&mut self, n: usize) -> Result<Look, String> {
        let p = self.read(n)?;
        Ok(Look::of(&p.data, p.width, p.height))
    }

    /// The frames that come after `n`, or before it, as far as a flash may last.
    fn next(&self, n: usize, back: bool) -> impl Iterator<Item = usize> + use<> {
        let all = self.frames.len();
        let one = move |i| if back { n.checked_sub(i) } else { Some(n + i).filter(|n| *n < all) };
        (1..=FLASH).map_while(one)
    }
}

struct Worker<'a, N> {
    c: &'a Control,
    film: Film<'a>,
    upright: Upright,
    /// The size of what the net sees.
    seen: (u32, u32),
    maps: &'a Arc<Maps>,
    to: &'a mut Writer,
    net: N,
    /// Frames that are missing, and those of them that are done.
    of: usize,
    done: usize,
    fitted: bool,
    /// Without the waiting for an export.
    took: Duration,
}

/// Frames that are missing, one after the other, and which of the two beside them are there.
#[derive(Debug, PartialEq)]
struct Part {
    frames: RangeInclusive<usize>,
    before: Option<usize>,
    after: Option<usize>,
}

/// A frame that is worked out and not written yet.
type Last = Option<(usize, Map)>;

impl<N: FnMut(&Rgb) -> Result<Vec<f32>, String>> Worker<'_, N> {
    fn part(&mut self, p: Part) -> Result<(), End> {
        let ahead: Vec<usize> = p.frames.collect();
        let back = |from: usize| ahead[from..].iter().rev().copied().collect::<Vec<_>>();
        match (p.before, p.after) {
            (before, None) => _ = self.row(&ahead, before, false, None)?,
            (None, after) => _ = self.row(&back(0), after, true, None)?,
            (before, Some(after)) => {
                let mut last = None;
                match self.row(&ahead, before, false, Some(&mut last))? {
                    // (What is behind a cut is of the later one's shot.)
                    (_, Some(k)) => _ = self.row(&back(k), Some(after), true, None)?,
                    (steady, None) => self.join(&steady, last, after)?,
                }
            }
        }
        Ok(())
    }

    fn go(&self) -> Result<(), End> {
        self.step(self.done, self.of)
    }

    fn step(&self, done: usize, of: usize) -> Result<(), End> {
        match self.c.step(done, of) {
            Go::On => Ok(()),
            Go::Stop => Err(End::Stopped),
            Go::Cancel => Err(End::Failed(CANCELLED.into())),
        }
    }

    /// What the net says of a picture, as that is stored.
    fn disparity(&mut self, p: &Rgb) -> Result<Vec<f32>, String> {
        Ok(self.upright.back_values(&(self.net)(&self.upright.turned(p))?, self.seen))
    }

    /// The depths of a frame that is there, percent.
    fn there(&self, n: usize) -> Option<Vec<f32>> {
        let map = self.maps.frame(self.to.id(), n as u64)?;
        let fits = (map.width, map.height) == self.film.size;
        let Data::Depth(d) = map.data else { return None };
        fits.then(|| d.into_iter().map(depth_of).collect())
    }

    fn map(&self, percent: Vec<f32>) -> Map {
        let (width, height) = self.film.size;
        Map { width, height, data: Data::Depth(percent.into_iter().map(stored).collect()) }
    }

    fn put(&mut self, n: usize, map: &Map) -> Result<(), String> {
        self.to.put(n as u64, self.film.frames.span(n), map)?;
        self.done += 1;
        Ok(())
    }

    /// Works out the frames of `order` (`back`: from the last to the first), on from `beside`. With `last` it
    /// ends at a cut, and says at which of them; else the last frame is not written but put there.
    fn row(
        &mut self,
        order: &[usize],
        beside: Option<usize>,
        back: bool,
        mut last: Option<&mut Last>,
    ) -> Result<(Steady, Option<usize>), End> {
        let (w, h) = self.film.size;
        let mut steady = Steady::default();
        if let Some((n, percent)) = beside.and_then(|n| Some((n, self.there(n)?))) {
            steady = Steady::after(percent, &self.film.read(n)?.data, w, h);
        }
        for (k, n) in order.iter().enumerate() {
            self.go()?;
            let began = Instant::now();
            let picture = self.film.read(*n)?;
            let disparity = self.disparity(&picture)?;
            let mut percent = steady.next(&disparity, &picture.data, w, h);
            if percent.is_none() && (k > 0 || beside.is_some()) {
                // A flash, or a cut?
                for next in self.film.next(*n, back) {
                    self.go()?;
                    if steady.goes_on(&self.film.read(next)?.data, w, h) {
                        percent = steady.between(&disparity, &picture.data, w, h);
                        break;
                    }
                }
            }
            let mut percent = match percent {
                Some(p) => p,
                None if last.is_some() => return Ok((steady, Some(k))),
                None => {
                    let shot = self.depth_of_shot(&disparity, order, k)?;
                    steady.begin(&disparity, &picture.data, w, h, shot)
                }
            };
            crisp(&mut percent, w);
            let map = self.map(percent);
            match &mut last {
                Some(last) if k + 1 == order.len() => **last = Some((*n, map)),
                _ => self.put(*n, &map)?,
            }
            self.took += began.elapsed();
        }
        Ok((steady, None))
    }

    /// How deep a shot is that begins with frame `k` of `order` ([`Steady::begin`]): a little of what comes
    /// counts too, up to the next cut, but not a thing that comes so near that all there is now would
    /// lie at the far end.
    fn depth_of_shot(&mut self, first: &[f32], order: &[usize], k: usize) -> Result<[f32; 2], End> {
        let mut shot = 0;
        let mut look = self.film.look(order[k])?;
        for n in order[k + 1..].iter().take(FAR) {
            self.go()?;
            let next = self.film.look(*n)?;
            if !look.goes_on(&next) {
                break;
            }
            (look, shot) = (next, shot + 1);
        }
        let [mut far, near] = range(first);
        let mut nearest = near;
        for i in ahead(shot) {
            self.go()?;
            let picture = self.film.read(order[k + i])?;
            let [a, b] = range(&self.disparity(&picture)?);
            (far, nearest) = (far.min(a), nearest.max(b));
        }
        Ok([far, nearest.min(2.0 * near)])
    }

    /// Writes the last frame of a part that goes on from an earlier one, and puts the depths that were
    /// there from `after` on, up to the next cut, on its scale. All at once: whoever stops it before
    /// that has a frame that is missing, and not two scales in one shot.
    fn join(&mut self, steady: &Steady, last: Last, after: usize) -> Result<(), End> {
        let Some((n, last)) = last else { return Ok(()) };
        let (w, h) = self.film.size;
        let mut found = None;
        // (A flash may be just there.)
        for n in after..=after + FLASH {
            let Some(d) = self.there(n) else { break };
            found = steady.onto(&d, &self.film.read(n)?.data, w, h).map(|scale| (n, scale));
            if found.is_some() {
                break;
            }
        }
        // (At a cut there is none.)
        let other = |by: f32, plus: f32| plus.abs().max((100.0 * (by - 1.0) + plus).abs()) > SAME;
        let Some((from, [by, plus])) = found.filter(|(_, [by, plus])| other(*by, *plus)) else {
            return Ok(self.put(n, &last)?);
        };
        let mut all = self.to.apart()?;
        all.put(n as u64, self.film.frames.span(n), &last)?;
        let later = self.maps.row(self.to.id(), after as u64);
        let mut look = None;
        for n in after..after + later {
            self.step(self.done + n - after, self.of + later)?;
            if n >= from {
                let next = self.film.look(n)?;
                if look.as_ref().is_none_or(|l: &Look| l.goes_on(&next)) {
                    look = Some(next);
                } else if let Some(l) = &look
                    && !self.comes_back(l, n)?
                {
                    break;
                }
            }
            let Some(d) = self.there(n) else { break };
            let map = self.map(d.into_iter().map(|d| d * by + plus).collect());
            all.put(n as u64, self.film.frames.span(n), &map)?;
        }
        self.go()?;
        self.to.join(all)?;
        self.done += 1;
        self.fitted = true;
        Ok(())
    }

    /// Whether the shot of `look` goes on behind frame `n`.
    fn comes_back(&mut self, look: &Look, n: usize) -> Result<bool, End> {
        for n in self.film.next(n, false) {
            if look.goes_on(&self.film.look(n)?) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// A depth in steps of a twentieth of a percent, a tenth of what the net is off from one picture to the
/// next: that packs to less than half.
pub(super) fn stored(percent: f32) -> u16 {
    depth_value(percent).saturating_add(8) & !15
}

/// The frames of `of` that are not there, in unbroken parts.
fn parts(of: RangeInclusive<usize>, have: &HashSet<usize>) -> Vec<Part> {
    let missing: Vec<usize> = of.filter(|n| !have.contains(n)).collect();
    let part = |p: &[usize]| {
        let (first, last) = (p[0], p[p.len() - 1]);
        let before = first.checked_sub(1).filter(|n| have.contains(n));
        Part { frames: first..=last, before, after: Some(last + 1).filter(|n| have.contains(n)) }
    };
    missing.chunk_by(|a, b| a + 1 == *b).map(part).collect()
}

/// Which of the next `n` frames of a shot are looked at when it begins: spread over them (of a few
/// frames, fewer).
fn ahead(n: usize) -> impl Iterator<Item = usize> {
    let some = AHEAD.min(n / 6);
    (1..=some).map(move |i| n * i / some)
}

#[cfg(test)]
mod tests;
