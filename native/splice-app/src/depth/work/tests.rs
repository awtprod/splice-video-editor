//! The work with a net of the test's own, which knows an orange disc and a green board from a blue
//! background and is wrong about how far away they are, by as much as the real one: another scale for
//! every picture.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use splice_engine::maps::{Content, Kind, Making, Of};
use splice_model::migrate::{ImportOptions, import_reference};
use splice_testmedia::{self as tm, Moving, moving};

use super::*;

const FRAMES: usize = 30;

fn film(dir: &Path) -> PathBuf {
    let path = dir.join("walk.mov");
    let at = |t: f64| [120.0 + 6.0 * t, 120.0, 1.0, 0.0];
    let scene = Moving { thing: &at, frames: FRAMES, contrast: 0.6, ..Default::default() };
    moving(&path, &scene, &["-c:v", "libx264", "-crf", "12", "-pix_fmt", "yuv420p"]);
    path
}

/// The same film with more in it.
#[derive(Default)]
struct More {
    /// From this frame on a board stands before the lens, at the left.
    board: Option<usize>,
    /// From this one on it is another place (and there is a board before the lens too).
    cut: Option<usize>,
    /// A hand right before the lens, at the right.
    hand: std::ops::Range<usize>,
    white: std::ops::Range<usize>,
    black: std::ops::Range<usize>,
}

impl More {
    fn film(&self, dir: &Path) -> PathBuf {
        let path = dir.join("more.mov");
        let there = |t: f64| self.cut.is_some_and(|c| t >= c as f64);
        // (Shutter closed, so that a frame is of one place.)
        let at =
            |t: f64| if there(t) { [500.0 - 6.0 * t, 200.0, 1.0, 2.0] } else { [220.0 + 6.0 * t, 160.0, 1.0, 0.0] };
        let world = |t: f64| if there(t) { [5000.0, 7000.0] } else { [0.0; 2] };
        let raw = dir.join("raw.mov");
        let scene = Moving {
            thing: &at,
            world: &world,
            frames: FRAMES,
            contrast: 0.6,
            shutter: 0.0,
            radius: 80.0,
            ..Default::default()
        };
        let codec = ["-c:v", "libx264", "-crf", "8", "-pix_fmt", "yuv420p"];
        moving(&raw, &scene, &codec);
        let from = self.board.or(self.cut).unwrap_or(FRAMES);
        let whole = |of: &std::ops::Range<usize>, colour: &str| {
            let (a, b) = (of.start, of.end);
            format!("drawbox=w=iw:h=ih:color={colour}:t=fill:enable='gte(n,{a})*lt(n,{b})'")
        };
        let board = format!("drawbox=x=0:y=0:w=70:h=ih:color=0x0a500a:t=fill:enable='gte(n,{from})'");
        let hand = whole(&self.hand, "0xa000a0").replace("drawbox=w=iw", "drawbox=x=580:w=60");
        let all = [board, hand, whole(&self.white, "white"), whole(&self.black, "black")].join(",");
        let name = |p: &Path| p.display().to_string();
        let mut args = vec!["-i".to_string(), name(&raw), "-vf".into(), all];
        args.extend(codec.map(String::from));
        args.push(name(&path));
        tm::ffmpeg(&args.iter().map(String::as_str).collect::<Vec<_>>());
        path
    }
}

/// What a clip of these frames of the film shows.
fn shows(path: &Path, frames: std::ops::Range<usize>) -> Shows {
    let secs = |n: usize| n as f64 / 24.0;
    let p = json!({"name": "D", "width": 640, "height": 360, "fps": 24,
        "media": [{"id": "m", "name": "walk.mov", "src": path, "path": path, "type": "video",
                   "duration": secs(frames.end.max(FRAMES))}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0,
                   "duration": secs(frames.len()), "in": secs(frames.start)}]});
    let p = import_reference(&p, ImportOptions::default()).and_then(|i| i.valid()).unwrap();
    Shows::of(&p, "c").unwrap().0
}

/// The board.
fn green(p: &[u8]) -> bool {
    f32::from(p[1]) > 1.5 * f32::from(p[0]).max(f32::from(p[2]))
}

fn orange(p: &[u8]) -> bool {
    f32::from(p[0]) > 1.3 * f32::from(p[2])
}

struct Lab {
    dir: PathBuf,
    path: PathBuf,
    maps: Arc<Maps>,
    of: About,
    /// Pictures the net has seen, and their sizes.
    seen: Arc<AtomicUsize>,
    sizes: Arc<std::sync::Mutex<HashSet<(u32, u32)>>>,
}

impl Lab {
    fn new(name: &str, path: impl FnOnce(&Path) -> PathBuf) -> Lab {
        let dir = tm::scratch(name);
        let path = path(&dir);
        let of = About::new(Of::Depth, "test", Kind::Depth.version(), &Content::of(&path).unwrap());
        Lab { maps: Maps::new(dir.join("maps")), of, path, dir, seen: Arc::default(), sizes: Arc::default() }
    }

    fn start(&self, frames: std::ops::Range<usize>) -> Making {
        let (path, maps, of, shows) =
            (self.path.clone(), self.maps.clone(), self.of.clone(), shows(&self.path, frames));
        let (seen, sizes) = (self.seen.clone(), self.sizes.clone());
        Making::start(move |c| {
            analyze(c, &path, &shows, &maps, &of, |p| {
                let n = seen.fetch_add(1, Ordering::SeqCst) as f32;
                sizes.lock().unwrap().insert((p.width, p.height));
                let (scale, shift) = (1.0 + 0.2 * (2.1 * n).sin(), 0.4 * (1.7 * n).cos());
                let hand = |p: &[u8]| p[0].min(p[2]) / 2 > p[1].max(20);
                let near = |p: &[u8]| match (orange(p), green(p)) {
                    _ if hand(p) => 36.0,
                    (true, _) => 8.0,
                    (_, true) => 20.0,
                    _ => 2.0,
                };
                Ok(p.data.chunks(3).map(|p| scale * near(p) + shift).collect())
            })
        })
        .unwrap()
    }

    fn end(&self, m: &Making) -> Made {
        let deadline = Instant::now() + Duration::from_secs(200);
        loop {
            if let Some(r) = m.take() {
                return r.unwrap();
            }
            assert!(Instant::now() < deadline, "the analysis does not end");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn have(&self) -> Vec<u64> {
        self.maps.frames(&self.of.id(), ..)
    }

    /// How far away the disc and the background are in a frame: the middle ones of all their places.
    fn told(&self, n: u64) -> [f32; 2] {
        let map = self.maps.frame(&self.of.id(), n).unwrap();
        let Data::Depth(d) = &map.data else { panic!("not a depth") };
        let mut frames = Frames::open(&self.path, map.width).unwrap();
        let picture = frames.read(n as usize, map.width, map.height).unwrap();
        [true, false].map(|disc| {
            let of = picture.data.chunks(3).zip(d).filter(|(p, _)| orange(p) == disc);
            let mut all: Vec<f32> = of.map(|(_, d)| depth_of(*d)).collect();
            all.sort_unstable_by(f32::total_cmp);
            all[all.len() / 2]
        })
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Lab {
    /// The disc and the background are as far away in all of these frames; how far.
    fn level(&self, frames: std::ops::Range<u64>) -> [f32; 2] {
        let told: Vec<_> = frames.map(|n| self.told(n)).collect();
        for i in [0, 1] {
            let (low, high) = told.iter().fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(v[i]), b.max(v[i])));
            assert!(high - low < 3.0, "{told:?}");
        }
        told[0]
    }

    fn files(&self) -> usize {
        std::fs::read_dir(self.maps.root().join(self.of.id())).unwrap().count()
    }
}

fn close(a: [f32; 2], b: [f32; 2]) {
    assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 3.0), "{a:?} and {b:?}");
}

/// Both ends of a shot, and then the gap. In the later part a board stands before the lens: by itself
/// everything else is far away there.
#[test]
fn two_parts_of_a_shot_get_one_scale_when_the_gap_is_filled() {
    let lab = Lab::new("depth-gap", |d| More { board: Some(17), ..More::default() }.film(d));
    lab.end(&lab.start(0..5));
    lab.end(&lab.start(22..30));
    let (early, late) = (lab.level(0..5), lab.level(22..30));
    assert!(early[0] < 20.0 && late[0] > 50.0, "{early:?} {late:?}");
    let others = |frames| lab.maps.others(&lab.of.id(), shows(&lab.path, frames).times(None));
    assert!(others(0..5) && others(24..30), "a scale of its own");
    let (asked, files) = (lab.seen.load(Ordering::SeqCst), lab.files());

    // Stopped while the later part is fitted: its scale is as it was, and a frame is missing.
    let m = lab.start(0..30);
    while m.progress().0 < 16 || m.progress().1 <= 17 {
        assert!(m.take().is_none(), "it was not fitted");
        std::thread::sleep(Duration::from_micros(200));
    }
    m.stop();
    let made = lab.end(&m);
    assert_eq!((made.stopped, made.frames, m.note()), (true, 16, None));
    assert_eq!(lab.have(), (0..21).chain(22..30).collect::<Vec<_>>());
    assert_eq!(lab.level(22..30), late);
    assert_eq!(lab.files(), files + 1, "nothing is left of what was half done");

    let m = lab.start(0..30);
    let made = lab.end(&m);
    assert_eq!((made.stopped, made.frames, m.note().as_deref()), (false, 1, Some(FITTED)));
    assert_eq!(lab.seen.load(Ordering::SeqCst) - asked, 18, "the net is asked for what is missing only");
    close(lab.level(0..30), early);
    assert!(!others(24..30));
    // And that is all: nothing is fitted twice.
    let m = lab.start(0..30);
    assert_eq!((lab.end(&m).frames, m.note()), (0, None));
}

/// Nothing of a cancelled run is kept, what was fitted neither.
#[test]
fn a_run_that_is_cancelled_takes_back_what_it_fitted() {
    let lab = Lab::new("depth-gap-cancel", |d| More { board: Some(9), ..More::default() }.film(d));
    lab.end(&lab.start(0..5));
    lab.end(&lab.start(11..15));
    let (before, late) = (lab.files(), lab.level(11..15));
    let m = lab.start(0..30);
    // (The last frame of the gap comes with what was fitted.)
    while !lab.have().contains(&10) {
        std::thread::sleep(Duration::from_millis(1));
    }
    close(lab.told(12), lab.told(0));
    assert!((late[0] - lab.told(12)[0]).abs() > 30.0);
    m.cancel();
    while m.take().is_none() {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!((lab.have(), lab.files()), ((0..5).chain(11..15).collect(), before));
    assert_eq!(lab.level(11..15), late);
}

/// Up to the cut it goes on from the earlier part, and behind it back from the later one, which stays.
#[test]
fn a_gap_with_a_cut_in_it_is_of_both_shots() {
    // (With the hand before the lens that shot would begin on another scale than its later part has.)
    let lab = Lab::new("depth-gap-cut", |d| More { cut: Some(14), hand: 14..18, ..More::default() }.film(d));
    lab.end(&lab.start(0..9));
    lab.end(&lab.start(20..26));
    let late = lab.level(20..26);
    let m = lab.start(0..26);
    assert_eq!((lab.end(&m).frames, m.note()), (11, None));
    assert!(lab.level(0..14)[0] < 20.0 && late[0] > 50.0);
    close(lab.level(14..26), late);
}

/// The later part is put on the scale of the earlier up to its next cut, over a flash.
#[test]
fn what_is_fitted_ends_at_the_next_cut() {
    let more = More { board: Some(12), cut: Some(24), white: 20..21, ..More::default() };
    let lab = Lab::new("depth-gap-then-cut", |d| more.film(d));
    lab.end(&lab.start(0..5));
    lab.end(&lab.start(16..30));
    let (late, other) = (lab.level(16..20), lab.level(24..30));
    let m = lab.start(0..30);
    assert_eq!((lab.end(&m).frames, m.note().as_deref()), (11, Some(FITTED)));
    let first = lab.level(0..20);
    close(lab.level(21..24), first);
    assert!((late[0] - first[0]).abs() > 30.0 && lab.level(24..30) == other, "{late:?} {first:?} {other:?}");
}

/// How deep a shot is, its own pictures say; and behind a cut it begins anew.
#[test]
fn a_shot_does_not_look_past_the_cut() {
    let lab = Lab::new("depth-past-cut", |d| More { cut: Some(16), ..More::default() }.film(d));
    lab.end(&lab.start(0..30));
    let (one, other) = (lab.level(0..16), lab.level(16..30));
    assert!(one[0] < 20.0 && one[1] > 75.0 && other[0] > 50.0, "{one:?} {other:?}");
}

/// A photographer's flash and two black frames, while a board stands before the lens that was not there
/// when the shot began: a new beginning would have another scale.
#[test]
fn a_flash_does_not_change_the_scale() {
    let more = More { board: Some(12), white: 15..16, black: 20..22, ..More::default() };
    let lab = Lab::new("depth-flash", |d| more.film(d));
    lab.end(&lab.start(0..26));
    let first = lab.level(0..15);
    for n in [16, 18, 19, 22, 25] {
        close(lab.told(n), first);
    }
    // In a picture of nothing everything is where it was.
    let map = |n| match lab.maps.frame(&lab.of.id(), n).unwrap().data {
        Data::Depth(d) => d,
        _ => panic!("not a depth"),
    };
    assert_eq!((map(15) == map(14), map(20) == map(19), map(21) == map(19)), (true, true, true));
}

#[test]
fn what_was_stopped_goes_on_and_a_longer_clip_adds_to_both_ends() {
    let lab = Lab::new("depth-goes-on", film);
    let m = lab.start(8..22);
    while m.progress().0 < 3 {
        std::thread::sleep(Duration::from_millis(2));
    }
    m.stop();
    let made = lab.end(&m);
    let first = lab.have();
    assert!(made.stopped && made.frames == first.len() && first.len() < 14, "{made:?}");
    assert_eq!(first, (8..8 + first.len() as u64).collect::<Vec<_>>());
    let made = lab.end(&lab.start(8..22));
    assert_eq!((made.stopped, made.frames, lab.have().len()), (false, 14 - first.len(), 14));
    assert_eq!(lab.seen.load(Ordering::SeqCst), 14 + 2, "each once, and two to see how deep the shot is");
    // The same again: nothing to do, and the net is not asked.
    let files = || std::fs::read_dir(lab.maps.root().join(lab.of.id())).unwrap().count();
    let before = files();
    assert_eq!(lab.end(&lab.start(10..20)).frames, 0);
    assert_eq!(files(), before, "and no empty file is left");
    assert_eq!(lab.end(&lab.start(4..26)).frames, 8);
    assert_eq!(lab.seen.load(Ordering::SeqCst), 14 + 2 + 8, "on from what is there, both ways");
    assert_eq!(lab.have(), (4..26).collect::<Vec<_>>());
    let id = lab.of.id();
    let packs = |m: Map| matches!(m.data, Data::Depth(d) if d.iter().all(|v| v % 16 == 0));
    assert!(lab.have().into_iter().all(|n| packs(lab.maps.frame(&id, n).unwrap())));
    // One measure for all of them, though the net is off by a fifth from picture to picture.
    let all: Vec<[f32; 2]> = lab.have().into_iter().map(|n| lab.told(n)).collect();
    for (what, i) in [("the disc", 0), ("the background", 1)] {
        let (low, high) = all.iter().fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(v[i]), b.max(v[i])));
        assert!(high - low < 3.0, "{what} is {low} to {high}% away");
    }
    assert!(all[0][0] < 20.0 && all[0][1] > 75.0, "{:?}", all[0]);
}

/// A phone's file: the net sees it upright, and what it says lies on the picture as it is stored.
#[test]
fn the_net_sees_a_turned_file_upright() {
    let turned = |dir: &Path| {
        let (from, to) = (film(dir), dir.join("phone.mov"));
        let name = |p: &Path| p.display().to_string();
        tm::ffmpeg(&["-display_rotation", "90", "-i", &name(&from), "-c", "copy", &name(&to)]);
        to
    };
    let lab = Lab::new("depth-turned", turned);
    assert_eq!(lab.end(&lab.start(0..3)).frames, 3);
    let (w, h) = depth::size(9.0 / 16.0);
    assert_eq!(*lab.sizes.lock().unwrap(), HashSet::from([(w, h)]));
    let map = lab.maps.frame(&lab.of.id(), 1).unwrap();
    assert_eq!((map.width, map.height), (h, w), "as it is stored");
    let [disc, behind] = lab.told(1);
    assert!(disc < 20.0 && behind > 75.0, "{disc} and {behind}");
}

#[test]
fn missing_frames_are_found_with_what_is_beside_them() {
    let have = |n: &[usize]| n.iter().copied().collect::<HashSet<_>>();
    let part = |frames, before, after| Part { frames, before, after };
    assert_eq!(parts(3..=6, &have(&[])), [part(3..=6, None, None)]);
    assert_eq!(parts(3..=6, &have(&[2])), [part(3..=6, Some(2), None)]);
    assert_eq!(parts(3..=6, &have(&[7])), [part(3..=6, None, Some(7))]);
    assert_eq!(
        parts(0..=9, &have(&[3, 4, 8])),
        [part(0..=2, None, Some(3)), part(5..=7, Some(4), Some(8)), part(9..=9, Some(8), None)]
    );
    assert!(parts(1..=2, &have(&[1, 2])).is_empty());
}

#[test]
fn a_few_later_pictures_tell_how_deep_a_shot_is() {
    for n in 0..60 {
        let some: Vec<usize> = ahead(n).collect();
        assert!(some.len() <= AHEAD && some.len() <= n / 6, "of {n}: {some:?}");
        assert!(some.iter().all(|i| (1..=n).contains(i)) && some.is_sorted_by(|a, b| a < b), "of {n}: {some:?}");
    }
    assert_eq!(ahead(40).collect::<Vec<_>>(), [10, 20, 30, 40]);
}

#[test]
fn a_depth_is_stored_near_enough() {
    let ends = splice_models::depth::STORED;
    assert_eq!([depth_of(0), depth_of(u16::MAX)], [*ends.start(), *ends.end()]);
    for i in -400..=1400 {
        let p = i as f32 / 10.0;
        assert!((depth_of(stored(p)) - p).abs() < 0.03, "{p}");
    }
    assert_eq!((stored(-1000.0), stored(1000.0)), (0, 65520));
}
