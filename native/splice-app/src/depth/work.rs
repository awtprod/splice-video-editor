//! The depth of what a clip shows, as far as it is not there: every frame through the net, held steady
//! ([`Steady`]) and put into the map.
//!
//! How deep a shot is, 0 to 100 percent, is told by its first pictures, and all the others are fitted
//! to those. So that a shot has one scale: what is missing beside something that is there goes on
//! from that, forwards or backwards; and what is missing between two that were worked out apart goes
//! on from the earlier, and then the later is put on its scale ([`Worker::join`]). At a cut all of
//! that begins anew. A few pictures in the middle of a shot that do not go on from it are a flash, which
//! gets what was there before it, or a short shot of another place, which gets a scale of its own; the
//! shot goes on behind them ([`On`]).

use std::collections::HashSet;
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use splice_engine::maps::{
    About, CANCELLED, Control, Data, Frames, Go, Made, Map, Maps, Other, Rgb, Shows, Upright, Writer, depth_of,
    depth_value,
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

/// What is said when another window of Splice is at it. (It would begin the same shot on another scale.)
const ELSEWHERE: &str =
    "Another window of Splice is working out the depth of this film: when it is done, start this again.";
/// How often it is looked whether the one before has ended.
const ENDS: Duration = Duration::from_millis(20);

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
    let go = || match go(c, 0, last - first + 1) {
        Ok(()) => Ok(()),
        Err(End::Stopped) => Err(Ok(made(0, true))),
        Err(End::Failed(e)) => Err(Err(e)),
    };
    let look = || {
        let mut have: HashSet<usize> = HashSet::new();
        for n in near.clone().step_by(PART) {
            go()?;
            let part = n..=(n + PART as u64 - 1).min(*near.end());
            have.extend(maps.frames(&of.id(), part).into_iter().map(|n| n as usize));
        }
        let all = (first..=last).all(|n| have.contains(&n));
        if all { Err(Ok(made(0, false))) } else { Ok(have) }
    };
    let claimed = look().and_then(|_| {
        let claim = loop {
            match maps.claim(&of.id()) {
                Ok(c) => break c,
                Err(Other::Elsewhere) => return Err(Err(ELSEWHERE.into())),
                Err(Other::Here) => {
                    go()?;
                    std::thread::sleep(ENDS);
                }
            }
        };
        // (What the one before has done until now is there.)
        Ok((claim, look()?))
    });
    let (_claim, have) = match claimed {
        Ok(c) => c,
        Err(over) => return over,
    };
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
        took: Duration::ZERO,
    };
    let went = parts(first..=last, &have).into_iter().try_for_each(|p| worker.part(p));
    let done = worker.done;
    paced(done, worker.took);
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

fn go(c: &Control, done: usize, of: usize) -> Result<(), End> {
    match c.step(done, of) {
        Go::On => Ok(()),
        Go::Stop => Err(End::Stopped),
        Go::Cancel => Err(End::Failed(CANCELLED.into())),
    }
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

    /// Whether the shot of `look` goes on with one of the frames behind `n` (before it, with `back`), as far
    /// as a flash may last.
    fn comes_back(
        &mut self,
        look: &Look,
        n: usize,
        back: bool,
        mut go: impl FnMut() -> Result<(), End>,
    ) -> Result<bool, End> {
        for next in self.next(n, back) {
            go()?;
            if look.goes_on(&self.look(next)?) {
                return Ok(true);
            }
        }
        Ok(false)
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

/// What the next frame goes on from.
#[derive(Default)]
struct On {
    shot: Steady,
    /// The few pictures of another place in the middle of it.
    inside: Option<Steady>,
}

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
                    (on, None) => self.join(&on, last, after)?,
                }
            }
        }
        Ok(())
    }

    fn go(&self) -> Result<(), End> {
        go(self.c, self.done, self.of)
    }

    /// What a frame beside `n`, which is there, goes on from. (It may be the end of a flash or of a short
    /// shot in the middle of another: then of what was before that too.)
    fn on_from(&mut self, n: usize, back: bool) -> Result<On, End> {
        let (w, h) = self.film.size;
        let Some(percent) = self.there(n) else { return Ok(On::default()) };
        let own = Steady::after(percent, &self.film.read(n)?.data, w, h);
        let Some(mut last) = own.look().cloned() else { return Ok(On::default()) };
        for before in self.film.next(n, !back) {
            self.go()?;
            let Some(percent) = self.there(before) else { break };
            let shot = Steady::after(percent, &self.film.read(before)?.data, w, h);
            let Some(look) = shot.look() else { break };
            if !look.goes_on(&last) {
                let (c, done, of) = (self.c, self.done, self.of);
                if self.film.comes_back(look, n, back, || go(c, done, of))? {
                    let inside = (!look.drowned(&last)).then_some(own);
                    return Ok(On { shot, inside });
                }
                break;
            }
            last = look.clone();
        }
        Ok(On { shot: own, inside: None })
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
    ) -> Result<(On, Option<usize>), End> {
        let (w, h) = self.film.size;
        let mut on = beside.map_or_else(|| Ok(On::default()), |n| self.on_from(n, back))?;
        for (k, n) in order.iter().enumerate() {
            self.go()?;
            let began = Instant::now();
            let picture = self.film.read(*n)?;
            let disparity = self.disparity(&picture)?;
            let mut percent = on.shot.next(&disparity, &picture.data, w, h);
            match &mut on.inside {
                inside if percent.is_some() => *inside = None,
                Some(s) => percent = s.next(&disparity, &picture.data, w, h),
                None => {}
            }
            // A flash or a short shot in the middle of this one, or a cut?
            if percent.is_none()
                && let Some(look) = on.shot.look()
                && self.film.comes_back(look, *n, back, || go(self.c, self.done, self.of))?
            {
                percent = on.shot.between(&disparity, &picture.data, w, h);
                if percent.is_none() {
                    let shot = self.depth_of_shot(&disparity, order, k)?;
                    percent = Some(on.inside.insert(Steady::default()).begin(&disparity, &picture.data, w, h, shot));
                }
            }
            let mut percent = match percent {
                Some(p) => p,
                None if last.is_some() => return Ok((on, Some(k))),
                None => {
                    let shot = self.depth_of_shot(&disparity, order, k)?;
                    on = On::default();
                    on.shot.begin(&disparity, &picture.data, w, h, shot)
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
        Ok((on, None))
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
    fn join(&mut self, on: &On, last: Last, after: usize) -> Result<(), End> {
        let Some((n, last)) = last else { return Ok(()) };
        let mut found = None;
        // (A flash or a short shot may be just there.)
        for n in after..=after + FLASH {
            found = self.onto(&on.shot, n)?;
            if found.is_some() || self.maps.frame(self.to.id(), n as u64).is_none() {
                break;
            }
        }
        // (At a cut there is none.)
        let other = |[by, plus]: &Line| plus.abs().max((100.0 * (by - 1.0) + plus).abs()) > SAME;
        let (Some(line), Some(look)) = (found.filter(other), on.shot.look()) else {
            return Ok(self.put(n, &last)?);
        };
        // (Of the short shot, the pictures that are there already are on a scale of their own too.)
        let inside = on.inside.as_ref().map(|s| self.onto(s, after)).transpose()?.flatten();
        let mut all = self.to.apart()?;
        all.put(n as u64, self.film.frames.span(n), &last)?;
        let later = self.maps.row(self.to.id(), after as u64);
        let (c, mut look, mut short) = (self.c, look.clone(), inside.is_some());
        let mut fitted = self.film.frames.span(after);
        for n in after..after + later {
            let step = || go(c, self.done + n - after, self.of + later);
            step()?;
            let next = self.film.look(n)?;
            let mut line = Some(line);
            if look.goes_on(&next) {
                (look, short) = (next, false);
            } else if !self.film.comes_back(&look, n, false, step)? {
                break;
            } else if !look.drowned(&next) {
                line = inside.filter(|_| short);
            }
            let Some(d) = self.there(n) else { break };
            let d = d.into_iter().map(|d| match line {
                // (What is beyond the end of the scale stays there: how far, nobody knows.)
                Some([by, plus]) if !depth::cut_off(d) => d * by + plus,
                _ => d,
            });
            let map = self.map(d.collect());
            fitted.to = self.film.frames.span(n).to;
            all.put(n as u64, self.film.frames.span(n), &map)?;
        }
        self.go()?;
        self.to.join(all)?;
        self.done += 1;
        c.fitted(fitted);
        Ok(())
    }

    /// What puts the depths of frame `n`, which is there, on the scale of what it goes on from.
    fn onto(&mut self, on: &Steady, n: usize) -> Result<Option<Line>, End> {
        let (w, h) = self.film.size;
        let Some(d) = self.there(n) else { return Ok(None) };
        Ok(on.onto(&d, &self.film.read(n)?.data, w, h))
    }
}

/// A factor and an offset.
type Line = [f32; 2];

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
