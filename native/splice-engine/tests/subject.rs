//! What the user clicked on, found in a film file and kept as a map ([`splice_engine::subject`]). The
//! eyes here know a thing by its colour, so no model is needed: an orange disc goes to the right before
//! a blue background. What is tested is what comes round them: which frames, which pictures, what is
//! kept, taken over, stopped and thrown away.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use splice_engine::maps::{CANCELLED, Content, Data, Made, Making, Map, Maps, Shows, State, state};
use splice_engine::subject::{Asked, Finder, Finding, LIKE_THIS, Uncovered, about, check, takes, uncovered};
use splice_model::Project;
use splice_model::maps::Click;
use splice_models::Error;
use splice_models::subject::shot::Picture;
use splice_models::subject::{CELLS, Eyes, Outline, Point};
use splice_testmedia::{self as tm, Moving, moving};

const W: usize = 320;
const H: usize = 180;
const FRAMES: usize = 48;

/// The disc's middle in frame `n`.
fn middle(n: f64) -> [f64; 2] {
    [60.0 + 4.0 * n, 90.0]
}

/// Orange or not, for each cell; how often it looked, slowly if it is told to.
#[derive(Clone, Default)]
struct ByColour {
    looks: Arc<AtomicUsize>,
    slow: Arc<AtomicBool>,
    /// The width and height of the picture it saw last, and the disc's middle in it (fractions).
    saw: Arc<Mutex<(usize, usize, [f64; 2])>>,
    broken: Arc<AtomicBool>,
    loses: Arc<AtomicBool>,
}

impl Eyes for ByColour {
    type Seen = Vec<bool>;
    /// Whether it is the orange that was clicked on.
    type Memory = bool;

    fn see(&self, p: &Picture) -> Result<Vec<bool>, Error> {
        self.looks.fetch_add(1, Ordering::SeqCst);
        if self.slow.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(30));
        }
        if self.broken.load(Ordering::SeqCst) {
            return Err(Error::Model("a planted failure".into()));
        }
        let at =
            |i: usize| ((i / CELLS * p.height + p.height / 2) / CELLS, (i % CELLS * p.width + p.width / 2) / CELLS);
        let orange = |(y, x): (usize, usize)| {
            let c = &p.rgb[(y * p.width + x) * 3..];
            f32::from(c[0]) > 1.3 * f32::from(c[2])
        };
        let seen: Vec<bool> = (0..CELLS * CELLS).map(|i| orange(at(i))).collect();
        let on = |of: fn(usize) -> usize| {
            let all = seen.iter().enumerate().filter(|c| *c.1).map(|c| of(c.0) as f64 + 0.5);
            all.sum::<f64>() / seen.iter().filter(|s| **s).count() as f64 / CELLS as f64
        };
        *self.saw.lock().unwrap() = (p.width, p.height, [on(|i| i % CELLS), on(|i| i / CELLS)]);
        Ok(seen)
    }

    fn outline(&self, seen: &Vec<bool>, whole: &[(usize, &bool)], _: &[&bool], c: &[Point]) -> Result<Outline, Error> {
        let under = |p: &Point| seen[(p.y * 256.0) as usize * CELLS + (p.x * 256.0) as usize];
        let orange = c.iter().rfind(|c| c.keep).map(under).unwrap_or_else(|| whole.iter().any(|w| *w.1));
        // (In a part of the film it loses the thing, if it is told to.)
        let lost = self.loses.load(Ordering::SeqCst)
            && c.is_empty()
            && seen.iter().enumerate().any(|(i, s)| *s && i % CELLS > 200);
        let cells = seen.iter().map(|s| if *s == orange && !lost { 5.0 } else { -5.0 }).collect();
        Ok(Outline { cells, there: if lost { -1.0 } else { 1.0 }, pointer: vec![f32::from(u8::from(orange))] })
    }

    fn remember(&self, _: &Vec<bool>, o: &Outline, _: bool) -> Result<bool, Error> {
        Ok(o.pointer[0] > 0.0)
    }

    fn bytes(&self, m: &bool, _: bool) -> Vec<u8> {
        vec![u8::from(*m)]
    }

    fn memory(&self, bytes: &[u8]) -> Option<bool> {
        Some(*bytes.first()? != 0)
    }
}

struct Film {
    dir: PathBuf,
    path: PathBuf,
    maps: Arc<Maps>,
    eyes: ByColour,
    finder: Arc<dyn Finder>,
}

impl Film {
    fn new(name: &str) -> Film {
        Film::lying(name, None)
    }

    /// The same film; if so, a phone's: it is to be turned by so many degrees (and mirrored) to stand upright.
    fn lying(name: &str, turned: Option<(&str, bool)>) -> Film {
        let dir = tm::scratch(name);
        let path = dir.join("clip.mov");
        let thing = |t: f64| [middle(t)[0], middle(t)[1], 1.0, 0.0];
        let scene = Moving {
            width: W,
            height: H,
            radius: 30.0,
            frames: FRAMES,
            thing: &thing,
            contrast: 0.6,
            ..Default::default()
        };
        // (One key frame: going backwards has to read the file from its beginning.)
        moving(&path, &scene, &["-c:v", "libx264", "-crf", "8", "-g", "300", "-pix_fmt", "yuv420p"]);
        if let Some((by, mirrored)) = turned {
            let plain = dir.join("plain.mov");
            std::fs::rename(&path, &plain).unwrap();
            let (from, to) = (plain.to_str().unwrap(), path.to_str().unwrap());
            let mut how = vec!["-display_rotation", by];
            how.extend(mirrored.then_some("-display_hflip"));
            how.extend(["-i", from, "-c", "copy", to]);
            tm::ffmpeg(&how);
        }
        let eyes = ByColour::default();
        let own = eyes.clone();
        let finder = Arc::new(Finding::new(move || Ok(own.clone())));
        Film { maps: Maps::new(dir.join("maps")), dir, path, eyes, finder }
    }

    fn project(&self, start: f64, long: f64, clicks: &[Click]) -> Project {
        let map = about(clicks, &Content::of(&self.path).unwrap()).id();
        let mask = json!({"shape": "subject", "clicks": clicks, "map": {"id": map, "source": [0, 2]}});
        let p = json!({"name": "s", "width": W, "height": H, "fps": 24,
            "media": [{"id": "m", "name": "clip.mov", "src": self.path, "path": self.path, "type": "video", "duration": 2}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": long, "in": start,
                "effects": {"masks": [mask]}}]});
        splice_model::migrate::open_any(&p.to_string()).unwrap().project
    }

    fn asked(&self, p: &Project, clicks: &[Click]) -> Asked {
        Asked {
            path: self.path.clone(),
            file: Content::of(&self.path).unwrap(),
            shows: Shows::of(p, "c").unwrap().0,
            clicks: clicks.to_vec(),
            maps: self.maps.clone(),
        }
    }

    fn start(&self, p: &Project, clicks: &[Click]) -> Making {
        let (finder, asked) = (self.finder.clone(), self.asked(p, clicks));
        Making::start(move |c| finder.follow(&asked, c)).unwrap()
    }

    fn follow(&self, p: &Project, clicks: &[Click]) -> Result<Made, String> {
        ended(&self.start(p, clicks))
    }

    fn state(&self, p: &Project) -> State {
        let mask = &p.clips[0].effects.as_ref().unwrap().masks.as_ref().unwrap()[0];
        state(p, "c", mask, &self.maps, Some(&Content::of(&self.path).unwrap()), None)
    }

    fn looks(&self) -> usize {
        self.eyes.looks.swap(0, Ordering::SeqCst)
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn ended(job: &Making) -> Result<Made, String> {
    loop {
        if let Some(r) = job.take() {
            return r;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The time of frame `n`, microseconds.
fn time(n: usize) -> i64 {
    (n as f64 / 24.0 * 1e6).round() as i64
}

fn click(n: usize, keep: bool, object: u8) -> Click {
    let [x, y] = middle(n as f64);
    Click { time: time(n), x: x / W as f64 * 100.0, y: y / H as f64 * 100.0, keep, object, ..Default::default() }
}

/// The map of frame `n` is the disc where it is then.
fn is_the_disc(map: &Map, n: usize) {
    is_a_disc(map, (W, H), middle(n as f64).to_vec(), n);
}

/// With its middle at `is`, in a picture of that size.
fn is_a_disc(map: &Map, size: (usize, usize), is: Vec<f64>, n: usize) {
    let Data::Subject(d) = &map.data else { panic!("a subject") };
    assert_eq!((map.width as usize, map.height as usize), size);
    let (mut sum, mut all) = ([0.0; 2], 0.0);
    for (i, v) in d.iter().enumerate() {
        let v = f64::from(*v);
        (sum[0], sum[1], all) = (sum[0] + v * (i % size.0) as f64, sum[1] + v * (i / size.0) as f64, all + v);
    }
    let at = sum.map(|s| s / all);
    assert!((at[0] - is[0]).abs() < 1.5 && (at[1] - is[1]).abs() < 1.5, "frame {n}: {at:?}, not {is:?}");
    let area = all / 255.0 / (std::f64::consts::PI * 900.0);
    assert!((0.9..1.1).contains(&area), "frame {n}: {area} of the disc");
}

#[test]
fn a_click_is_outlined_at_once_and_followed_through_what_the_clip_shows() {
    let f = Film::new("subject-follow");
    let clicks = [click(20, true, 0)];
    let p = f.project(0.25, 1.5, &clicks);
    let id = about(&clicks, &Content::of(&f.path).unwrap()).id();
    // Looked at ahead of the click, it is not looked at again for that and for the next one.
    f.finder.look(&f.asked(&p, &[]), time(20)).unwrap();
    let one = f.finder.outline(&f.asked(&p, &clicks), time(20)).unwrap();
    is_the_disc(&one.map, 20);
    assert_eq!((one.frame, one.kept, f.looks()), (20, true, 1));
    assert_eq!((f.maps.frames(&id, ..), f.maps.frame(&id, 20)), (vec![20], Some(one.map)));
    assert_eq!(f.state(&p), State::Lacking(35));
    let made = f.follow(&p, &clicks).unwrap();
    assert_eq!((made.id.as_str(), made.frames, made.stopped), (id.as_str(), 35, false));
    assert_eq!(f.state(&p), State::Whole);
    assert_eq!(f.maps.frames(&id, ..), (6..42).collect::<Vec<u64>>());
    (6..42).for_each(|n| is_the_disc(&f.maps.frame(&id, n as u64).unwrap(), n));
    // Nothing is left to do, and a longer clip needs only the rest, on both sides: what was remembered
    // at either end was kept.
    f.looks();
    assert_eq!((f.follow(&p, &clicks).unwrap().frames, f.looks()), (0, 0));
    let longer = f.project(0.0, 2.0, &clicks);
    assert_eq!(f.follow(&longer, &clicks).unwrap().frames, 12);
    assert_eq!(f.looks(), 1 + 12, "it goes on from where it was");
    assert_eq!(f.state(&longer), State::Whole);
    [0, 5, 42, 47].into_iter().for_each(|n| is_the_disc(&f.maps.frame(&id, n as u64).unwrap(), n));
}

#[test]
fn a_correction_takes_over_what_it_does_not_change() {
    let f = Film::new("subject-correct");
    let mut clicks = vec![click(10, true, 0), click(30, true, 0)];
    let p = f.project(0.0, 2.0, &clicks);
    f.follow(&p, &clicks).unwrap();
    let was = about(&clicks, &Content::of(&f.path).unwrap()).id();
    f.looks();
    clicks.push(click(40, true, 0));
    let p = f.project(0.0, 2.0, &clicks);
    let id = about(&clicks, &Content::of(&f.path).unwrap()).id();
    assert_ne!(id, was);
    assert_eq!(f.state(&p), State::Missing);
    let made = f.follow(&p, &clicks).unwrap();
    // All 48 are there, but only what is beyond 30 was looked at: 17 frames, and the three clicked ones.
    assert_eq!((made.frames, f.state(&p)), (48, State::Whole));
    assert!((17..=20).contains(&f.looks()));
    let same = |n: u64| f.maps.frame(&id, n) == f.maps.frame(&was, n);
    assert!((0..=30).all(same));
    // A thing that was clicked in another frame than the rest: that frame alone is not the whole outline.
    let two = [click(10, true, 0), click(12, true, 1)];
    let one = f.finder.outline(&f.asked(&p, &two), time(12)).unwrap();
    assert!(!one.kept && f.maps.frames(&about(&two, &Content::of(&f.path).unwrap()).id(), ..).is_empty());
}

#[test]
fn a_phone_s_picture_is_clicked_on_and_kept_upright() {
    // (By which angle it is to be turned against the clock, whether it is mirrored too, and where
    // FFmpeg shows the disc of frame 0 then.)
    let (x, y) = (60.0 / W as f64, 0.5);
    for (by, mirrored, at) in
        [("90", false, [y, 1.0 - x]), ("-90", false, [1.0 - y, x]), ("180", false, [1.0 - x, y]), ("-90", true, [y, x])]
    {
        let f = Film::lying(&format!("subject-lying{by}{mirrored}"), Some((by, mirrored)));
        let mut clicks = [click(0, true, 0)];
        (clicks[0].x, clicks[0].y) = (100.0 * at[0], 100.0 * at[1]);
        let p = f.project(0.0, 0.5, &clicks);
        let one = f.finder.outline(&f.asked(&p, &clicks), time(0)).unwrap();
        // One of a project in which the film still lay on its side means the same thing.
        let mut lay = [click(0, true, 0)];
        (lay[0].x, lay[0].y) = (100.0 * x, 100.0 * y);
        lay[0].extra.insert(splice_model::upright::LAY.into(), true.into());
        assert_eq!(f.finder.outline(&f.asked(&p, &lay), time(0)).unwrap().map, one.map, "{by} {mirrored}");
        let id = |c: &[Click]| about(c, &Content::of(&f.path).unwrap()).id();
        assert_ne!(id(&lay), id(&[click(0, true, 0)]));
        let (w, h, saw) = *f.eyes.saw.lock().unwrap();
        let size = if by == "180" { (W, H) } else { (H, W) };
        assert_eq!((w, h), size, "{by}");
        assert!((saw[0] - at[0]).abs() < 0.02 && (saw[1] - at[1]).abs() < 0.02, "{by} {mirrored}: {saw:?}, not {at:?}");
        // (It lies on the thing in frame `n`, where that is shown.)
        let is_on_it = |map: &Map, n: usize| {
            let (map_x, map_y) = (middle(n as f64)[0] / W as f64, 0.5);
            let is = match (by, mirrored) {
                ("90", _) => [map_y, 1.0 - map_x],
                ("180", _) => [1.0 - map_x, map_y],
                (_, false) => [1.0 - map_y, map_x],
                (_, true) => [map_y, map_x],
            };
            is_a_disc(map, size, is.iter().zip([size.0, size.1]).map(|(a, n)| a * n as f64).collect(), n);
        };
        is_on_it(&one.map, 0);
        assert_eq!(f.follow(&p, &clicks).unwrap().frames, 11);
        (0..12).for_each(|n| {
            is_on_it(&f.maps.frame(&about(&clicks, &Content::of(&f.path).unwrap()).id(), n).unwrap(), n as usize)
        });
    }
}

fn files(f: &Film, id: &str, of: &str) -> usize {
    let all = std::fs::read_dir(f.maps.root().join(id)).unwrap();
    all.filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with(of)).count()
}

/// What is not found is known, frame by frame, also in the map of a later click that takes the frame over,
/// and is thrown away with the map.
#[test]
fn where_a_thing_was_not_found_is_kept_with_the_map() {
    let f = Film::new("subject-lost");
    f.eyes.loses.store(true, Ordering::SeqCst);
    let mut clicks = vec![click(10, true, 2)];
    let p = f.project(0.0, 2.0, &clicks);
    let id = |c: &[Click]| about(c, &Content::of(&f.path).unwrap()).id();
    let first = id(&clicks);
    f.follow(&p, &clicks).unwrap();
    assert_eq!(f.state(&p), State::Whole);
    // (The disc's right edge is behind column 200 of 256 from x = 251 on: 90 + 4 n.)
    let lost = f.maps.lost(&first);
    let (from, to) = (*lost.keys().next().unwrap(), *lost.keys().last().unwrap());
    assert!((39..=42).contains(&from) && to == 47 && lost.len() as u64 == to - from + 1, "{lost:?}");
    assert!(lost.values().all(|w| *w == 1 << 2));
    // On the timeline, from the clip's place there and at its trim.
    let mut q = f.project(0.5, 1.5, &clicks);
    let mask = |p: &Project| p.clips[0].effects.as_ref().unwrap().masks.as_ref().unwrap()[0].clone();
    let at = splice_engine::subject::lost(&q, "c", &mask(&q), &f.maps, None);
    assert_eq!((at.stretches(), at.things()), (vec![(from as i64 - 12, 35)], [(2, lost.len())].into()));
    // Cut out it is simply not there; taken away, it is seen again. An export of that asks, until the
    // user has agreed to it for this map.
    let all = (0, i64::MAX);
    let turned = |q: &mut Project, on: bool| {
        let mut c = (*q.clips[0]).clone();
        c.effects.as_mut().unwrap().masks.as_mut().unwrap()[0].invert = on.then_some(true);
        q.clips.set(0, Arc::new(c));
    };
    assert_eq!(uncovered(&q, &f.maps, all), vec![]);
    turned(&mut q, true);
    let asks = uncovered(&q, &f.maps, all);
    assert_eq!((asks.len(), asks[0].map.as_str(), asks[0].frames), (1, first.as_str(), lost.len()));
    assert!(asks[0].at.ends_with(" to 00:00:01:11") && asks[0].clip.contains("clip.mov"), "{asks:?}");
    assert_eq!(uncovered(&q, &f.maps, (0, 20)), vec![], "that part of it has it everywhere");
    // Every export asks so before it begins, and says it beside what refuses it.
    let ready = |q: &Project, frames| {
        splice_engine::maps::check(q, Some(&f.maps), &|_| Some(f.path.clone()), frames, &|| true).map(|_| ())
    };
    let mut two = q.clone();
    let mut c = (*two.clips[0]).clone();
    let other = serde_json::from_value(json!({"shape": "depth", "far": 50})).unwrap();
    c.effects.as_mut().unwrap().masks.as_mut().unwrap().push(other);
    two.clips.set(0, Arc::new(c));
    let e = ready(&q, all).unwrap_err();
    assert!(e.contains(&format!("was not found in {} frames", lost.len())) && e.ends_with(LIKE_THIS), "{e}");
    assert_eq!(ready(&q, (0, 20)), Ok(()));
    let e = ready(&two, all).unwrap_err();
    assert!(e.contains("press Analyze") && e.contains("was not found in") && !e.contains(LIKE_THIS), "{e}");
    // What the user agrees to is what was named, and nothing more: not the rest of it, not the same in another
    // sequence or another clip.
    let agree = |u: &Uncovered| f.maps.agree(&u.map, &u.place, &u.what).unwrap();
    let part = uncovered(&q, &f.maps, (0, from as i64 - 12 + 1));
    assert_eq!((part.len(), part[0].frames, &part[0].what[..]), (1, 1, &[(from - 12, 1 << 2)][..]));
    agree(&part[0]);
    assert_eq!(ready(&q, (0, from as i64 - 12 + 1)), Ok(()));
    let rest = uncovered(&q, &f.maps, all);
    assert_eq!((rest[0].frames, rest[0].what[0].0), (lost.len() - 1, from - 11), "the others were not named yet");
    agree(&rest[0]);
    assert_eq!((uncovered(&q, &f.maps, all), ready(&q, all)), (vec![], Ok(())));
    let mut other = q.clone();
    other.name = "another".into();
    assert_eq!(uncovered(&other, &f.maps, all)[0].frames, lost.len());
    other = q.clone();
    let mut c = (*other.clips[0]).clone();
    c.id = "another".into();
    other.clips.set(0, Arc::new(c));
    assert_eq!(uncovered(&other, &f.maps, all)[0].frames, lost.len());
    // Inside another sequence it is asked as well: what is done to that one may be what hides it.
    let nest = |inside: &Project| {
        let empty = json!({"name": "inside", "width": W, "height": H, "fps": 24, "media": [], "clips": []});
        let p = json!({"name": "outside", "width": W, "height": H, "fps": 24,
            "media": [{"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedProject": empty}],
            "clips": [{"id": "x", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]});
        let mut p = splice_model::migrate::open_any(&p.to_string()).unwrap().project;
        Arc::make_mut(&mut p.media[0]).nested_project = Some(Box::new(inside.clone()));
        p
    };
    let nested = uncovered(&nest(&q), &f.maps, all);
    assert_eq!((nested.len(), nested[0].frames), (1, lost.len()));
    assert!(ready(&nest(&q), all).unwrap_err().ends_with(LIKE_THIS));
    agree(&nested[0]);
    assert_eq!(ready(&nest(&q), all), Ok(()));
    // An agreement that is damaged is none.
    let said = |of: &str| {
        let all = std::fs::read_dir(f.maps.root().join(&first)).unwrap().map(|e| e.unwrap().path());
        all.filter(|p| p.to_string_lossy().contains(of)).collect::<Vec<_>>()
    };
    for path in said("agreed-") {
        let was = std::fs::read(&path).unwrap();
        // (Not the one to the nested sequence.)
        if !String::from_utf8_lossy(&was).contains(&part[0].place) {
            continue;
        }
        for byte in [was.len() / 2, was.len() - 3] {
            let mut bytes = was.clone();
            bytes[byte] ^= 1;
            std::fs::write(&path, bytes).unwrap();
            assert!(!uncovered(&q, &f.maps, all).is_empty(), "byte {byte} of {}", was.len());
        }
        std::fs::write(&path, was).unwrap();
    }
    assert_eq!(ready(&q, all), Ok(()));
    // (With another mask the clip is not what it was agreed to for.)
    uncovered(&two, &f.maps, all).iter().for_each(agree);
    let e = ready(&two, all).unwrap_err();
    assert!(e.contains("press Analyze") && !e.contains("was not found"), "{e}");
    // The same through a window that blurs, and one that blurs everything else: that is not on the list of what is
    // harmless.
    let window = |invert: bool| {
        let s = json!([{"id": 1, "window": mask(&q), "correction": {"blur": 3}}]);
        let mut c = (*q.clips[0]).clone();
        c.effects = None;
        c.color = Some(serde_json::from_value(json!({"secondaries": s})).unwrap());
        splice_model::secondary::find_mut(&mut c, 1).unwrap().window.as_mut().unwrap().invert = Some(invert);
        let mut p = q.clone();
        p.clips.set(0, Arc::new(c));
        p
    };
    said("agreed-").iter().for_each(|p| std::fs::remove_file(p).unwrap());
    assert_eq!([false, true].map(|i| uncovered(&window(i), &f.maps, all).len()), [1, 1]);
    // A correction before that: frames of before it are taken over, these are made again.
    clicks.push(click(4, true, 2));
    f.follow(&f.project(0.0, 2.0, &clicks), &clicks).unwrap();
    assert_eq!(f.maps.lost(&id(&clicks)), lost);
    // Where it was lost is under the frame's own checksum: when that is damaged the frame is not there, and it
    // is never taken for found.
    turned(&mut q, false);
    let run = &said(".frames")[0];
    let (mut bytes, mut at) = (std::fs::read(run).unwrap(), 0);
    while bytes[at + 11] == 0 {
        at += 40 + u32::from_le_bytes(bytes[at + 32..at + 36].try_into().unwrap()) as usize;
    }
    bytes[at + 11] = 0;
    std::fs::write(run, bytes).unwrap();
    let again = Maps::new(f.maps.root());
    // (They were put there from the click on, and behind what is damaged nothing is read.)
    assert_eq!((again.frames(&first, ..), again.lost(&first)), ((10..from).collect(), [].into()));
    let e = splice_engine::maps::check(&q, Some(&again), &|_| Some(f.path.clone()), all, &|| true).unwrap_err();
    assert!(e.contains("press Follow through the clip"), "{e}");
    f.maps.delete(&first).unwrap();
    assert!(!f.maps.root().join(&first).exists() && f.maps.lost(&first).is_empty());
}

/// Two things, clicked at the two ends: no frame is finished before the way back. What was done until a
/// stop is kept on the disk, and thrown away when it is needed no more.
#[test]
fn what_one_thing_had_waits_on_the_disk_for_the_other() {
    let f = Film::new("subject-parts");
    f.eyes.slow.store(true, Ordering::SeqCst);
    let clicks = [click(0, true, 0), click(47, true, 1)];
    let p = f.project(0.0, 2.0, &clicks);
    let id = about(&clicks, &Content::of(&f.path).unwrap()).id();
    let job = f.start(&p, &clicks);
    // (It does not stand at nothing meanwhile.)
    while job.progress().0 < 16 {
        std::thread::sleep(Duration::from_millis(2));
    }
    job.stop();
    let made = ended(&job).unwrap();
    assert!(made.stopped && made.frames < 3, "{made:?}");
    assert_eq!((files(&f, &id, "parts-"), files(&f, &id, "way-")), (1, 1));
    // One that is cancelled leaves what was there, and nothing of its own.
    let job = f.start(&p, &clicks);
    while job.progress().0 < 12 {
        std::thread::sleep(Duration::from_millis(2));
    }
    job.cancel();
    assert_eq!(ended(&job).unwrap_err(), CANCELLED);
    assert_eq!((files(&f, &id, "parts-"), files(&f, &id, "way-")), (1, 1));
    f.looks();
    f.eyes.slow.store(false, Ordering::SeqCst);
    assert_eq!(f.follow(&p, &clicks).unwrap().frames, 48 - made.frames);
    // (Both ways it is 96 pictures and the two clicked ones.)
    assert!(f.looks() < 98 - 14, "the first half is not done again");
    assert_eq!((files(&f, &id, "parts-"), files(&f, &id, "way-"), f.state(&p)), (0, 0, State::Whole));
    (0..48).for_each(|n| is_the_disc(&f.maps.frame(&id, n).unwrap(), n as usize));
}

/// Something kept beside the map is damaged, or another window throws it away in the middle: it is made
/// again, and what comes of it is the same.
#[test]
fn what_was_kept_and_is_damaged_or_gone_is_made_again() {
    let clicks = [click(0, true, 0), click(47, true, 1)];
    for gone in [false, true] {
        let f = Film::new(&format!("subject-damaged-{gone}"));
        f.eyes.slow.store(true, Ordering::SeqCst);
        let p = f.project(0.0, 2.0, &clicks);
        let id = about(&clicks, &Content::of(&f.path).unwrap()).id();
        let until = |job: &Making, n: usize| {
            while job.progress().0 < n {
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let job = f.start(&p, &clicks);
        until(&job, 16);
        job.stop();
        assert!(ended(&job).unwrap().stopped);
        let kept = |of: &str| {
            let all = std::fs::read_dir(f.maps.root().join(&id)).unwrap().map(|e| e.unwrap().path());
            all.filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(of)).collect::<Vec<_>>()
        };
        if gone {
            let job = f.start(&p, &clicks);
            until(&job, 24);
            [kept("parts-"), kept("way-")].concat().iter().for_each(|p| std::fs::remove_file(p).unwrap());
            assert!(!ended(&job).unwrap().stopped);
        } else {
            for path in [kept("parts-"), kept("way-")].concat() {
                let mut bytes = std::fs::read(&path).unwrap();
                // (Of the parts: the last byte of the first one's outline, zlib's own checksum before it.)
                let at = if path.to_string_lossy().contains("parts-") {
                    16 + u32::from_le_bytes(bytes[9..13].try_into().unwrap()) as usize
                } else {
                    bytes.len() / 2
                };
                bytes[at] ^= 4;
                std::fs::write(path, bytes).unwrap();
            }
            f.eyes.slow.store(false, Ordering::SeqCst);
            assert!(!f.follow(&p, &clicks).unwrap().stopped);
        }
        assert_eq!((kept("parts-").len(), f.state(&p)), (0, State::Whole));
        assert!(gone || kept("way-").is_empty(), "what is damaged is thrown away");
        (0..48).for_each(|n| is_the_disc(&f.maps.frame(&id, n).unwrap(), n as usize));
    }
}

/// What was remembered of a thing on its way is good for a later click only if it means the same thing: one
/// that says in the same frame that something else is meant begins again there.
#[test]
fn what_was_remembered_before_a_correction_is_not_gone_on_with() {
    let f = Film::new("subject-other-thing");
    let mut clicks = vec![click(6, true, 0)];
    let id = |c: &[Click]| about(c, &Content::of(&f.path).unwrap()).id();
    f.follow(&f.project(0.5, 0.75, &clicks), &clicks).unwrap();
    assert_eq!(files(&f, &id(&clicks), "way-"), 1, "for a clip that is made longer");
    // Kept as it was, a later piece goes on from there; damaged, it comes from the click again.
    f.looks();
    f.follow(&f.project(1.25, 0.25, &clicks), &clicks).unwrap();
    assert_eq!(f.looks(), 1 + 6);
    let folder = f.maps.root().join(id(&clicks));
    for e in std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
        if e.file_name().unwrap().to_string_lossy().starts_with("way-") {
            let mut bytes = std::fs::read(&e).unwrap();
            let at = bytes.len() / 2;
            bytes[at] ^= 1;
            std::fs::write(e, bytes).unwrap();
        }
    }
    f.follow(&f.project(1.5, 0.25, &clicks), &clicks).unwrap();
    assert_eq!(f.looks(), 1 + (41 - 6));
    // Not the disc, but what is round it.
    clicks.push(Click { x: 90.0, y: 10.0, ..click(6, true, 0) });
    f.follow(&f.project(1.75, 0.25, &clicks), &clicks).unwrap();
    for n in 42..48 {
        let Data::Subject(d) = f.maps.frame(&id(&clicks), n).unwrap().data else { panic!("a subject") };
        let [x, y] = middle(n as f64).map(|v| v as usize);
        assert!(d[y * W + x.min(W - 1)] < 9 && d[5 * W + 5] > 246, "frame {n}: it is still the disc");
    }
}

#[test]
fn how_long_it_takes_goes_by_the_pictures_there_are_to_look_at() {
    let f = Film::new("subject-takes");
    let long = |start: f64, long: f64, clicks: &[Click], lacking: usize| {
        let p = f.project(start, long, clicks);
        takes(&Shows::of(&p, "c").unwrap().0, clicks, lacking).as_secs_f64()
    };
    let whole = long(0.0, 2.0, &[click(0, true, 0)], 48);
    assert!(whole > 0.0);
    let share = |s: f64, want: f64| assert!((s / whole - want).abs() < 0.1, "{} for {want}", s / whole);
    share(long(0.0, 2.0, &[click(20, true, 0)], 24), 0.5);
    // The way from the click to a piece that does not show it.
    share(long(1.5, 0.5, &[click(0, true, 0)], 12), 1.0);
    // Two things that come from both ends.
    share(long(0.0, 2.0, &[click(0, true, 0), click(47, true, 1)], 48), 2.0);
}

#[test]
fn stopped_it_keeps_what_it_has_and_cancelled_nothing() {
    let f = Film::new("subject-stop");
    f.eyes.slow.store(true, Ordering::SeqCst);
    let clicks = [click(24, true, 0)];
    let p = f.project(0.0, 2.0, &clicks);
    let id = about(&clicks, &Content::of(&f.path).unwrap()).id();
    let until = |n: usize| {
        let job = f.start(&p, &clicks);
        while job.progress().0 < n {
            std::thread::sleep(Duration::from_millis(2));
        }
        job
    };
    let job = until(4);
    job.cancel();
    assert_eq!(ended(&job).unwrap_err(), CANCELLED);
    assert!(f.maps.frames(&id, ..).is_empty());
    let job = until(6);
    job.stop();
    let made = ended(&job).unwrap();
    assert!(made.stopped && (6..48).contains(&made.frames), "{made:?}");
    let have: BTreeSet<u64> = f.maps.frames(&id, ..).into_iter().collect();
    assert_eq!((have.len(), f.state(&p)), (made.frames, State::Lacking(48 - made.frames)));
    f.eyes.slow.store(false, Ordering::SeqCst);
    assert_eq!(f.follow(&p, &clicks).unwrap().frames, 48 - made.frames);
    (0..48).for_each(|n| is_the_disc(&f.maps.frame(&id, n as u64).unwrap(), n));
}

#[test]
fn what_cannot_be_is_said_in_words() {
    let f = Film::new("subject-refused");
    let p = f.project(0.0, 2.0, &[]);
    let why = |clicks: &[Click]| f.follow(&p, clicks).unwrap_err();
    assert!(why(&[]).contains("Click on the person"));
    assert!(why(&[click(0, false, 0)]).contains("Click on the person"));
    assert!(why(&[click(0, true, 4)]).contains("at most 4 things"));
    assert!(why(&[click(0, true, 0), click(0, false, 1)]).contains("Click on thing 2 itself first"));
    assert!(check(&vec![click(0, true, 0); 201]).unwrap_err().contains("at most 200 clicks"));
    let clicks = [click(3, true, 0)];
    assert!(f.finder.outline(&f.asked(&p, &clicks), time(4)).unwrap_err().contains("Nothing was clicked"));
    f.eyes.broken.store(true, Ordering::SeqCst);
    assert_eq!(why(&clicks), "The subject could not be followed: a planted failure");
    let no_eyes = Finding::<ByColour, _>::new(|| Err("the model is not there".to_string()));
    assert_eq!(no_eyes.outline(&f.asked(&p, &clicks), time(3)).unwrap_err(), "the model is not there");
    // A map of other values is another map: clicks, their order, the thing they mean.
    let id = |c: &[Click]| about(c, &Content::of(&f.path).unwrap()).id();
    let all = [id(&[click(3, true, 0)]), id(&[click(3, false, 0)]), id(&[click(3, true, 1)]), id(&[click(4, true, 0)])];
    assert_eq!(all.iter().collect::<BTreeSet<_>>().len(), 4);
}
