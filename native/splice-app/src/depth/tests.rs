//! The work with a net of the test's own, which knows an orange disc from a blue background and is
//! wrong about how far away both are, by as much as the real one: another scale for every picture.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use splice_engine::maps::{Content, Making};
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

/// What a clip of these frames of the film shows.
fn shows(path: &Path, frames: std::ops::Range<usize>) -> Shows {
    let secs = |n: usize| n as f64 / 24.0;
    let p = json!({"name": "D", "width": 640, "height": 360, "fps": 24,
        "media": [{"id": "m", "name": "walk.mov", "src": path, "path": path, "type": "video",
                   "duration": secs(FRAMES)}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0,
                   "duration": secs(frames.len()), "in": secs(frames.start)}]});
    let p = import_reference(&p, ImportOptions::default()).and_then(|i| i.valid()).unwrap();
    Shows::of(&p, "c").unwrap().0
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
        let of = About::new(Of::Depth, "test", 1, &Content::of(&path).unwrap());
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
                Ok(p.data.chunks(3).map(|p| scale * if orange(p) { 8.0 } else { 2.0 } + shift).collect())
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
fn missing_frames_go_on_from_the_ones_beside_them() {
    let have = |n: &[usize]| n.iter().copied().collect::<HashSet<_>>();
    assert_eq!(parts(3..=6, &have(&[])), [(vec![3, 4, 5, 6], None)]);
    assert_eq!(parts(3..=6, &have(&[2])), [(vec![3, 4, 5, 6], Some(2))]);
    assert_eq!(parts(3..=6, &have(&[7])), [(vec![6, 5, 4, 3], Some(7))]);
    assert_eq!(
        parts(0..=9, &have(&[3, 4, 8])),
        [(vec![2, 1, 0], Some(3)), (vec![5, 6, 7], Some(4)), (vec![9], Some(8))]
    );
    assert!(parts(1..=2, &have(&[1, 2])).is_empty());
}

#[test]
fn a_few_later_pictures_tell_how_deep_a_shot_is() {
    for n in 1..60 {
        for k in 0..n {
            let some: Vec<usize> = ahead(k, n).collect();
            assert!(some.len() <= AHEAD && some.len() <= (n - k) / 6, "{k} of {n}: {some:?}");
            assert!(
                some.iter().all(|i| (k + 1..n).contains(i)) && some.is_sorted_by(|a, b| a < b),
                "{k} of {n}: {some:?}"
            );
        }
    }
    assert_eq!(ahead(0, 41).collect::<Vec<_>>(), [10, 20, 30, 40]);
}

#[test]
fn a_distance_is_taken_with_what_is_round_it() {
    // (Open at one end: a tenth of the depth either way.)
    assert_eq!(round_a(50.0, [0.0, 100.0, 0.0]), [40.0, 60.0]);
    assert_eq!(round_a(50.0, [30.0, 100.0, 5.0]), [40.0, 60.0]);
    assert_eq!(round_a(50.0, [20.0, 30.0, 5.0]), [45.0, 55.0], "as wide as it was");
    assert_eq!(round_a(3.0, [0.0, 100.0, 0.0]), [0.0, 13.0]);
    // Beyond the measured ends there is still something taken.
    assert_eq!(round_a(-20.0, [0.0, 100.0, 0.0]), [0.0, 10.0]);
    assert_eq!(round_a(120.0, [0.0, 100.0, 0.0]), [90.0, 100.0]);
}

#[test]
fn the_distance_at_a_place_is_the_middle_one_there() {
    let mut d = vec![depth_value(70.0); 20 * 10];
    // (A speck, and the left half's lower part.)
    d[5 * 20 + 15] = depth_value(5.0);
    (0..200).filter(|i| i % 20 < 10 && i / 20 >= 5).for_each(|i| d[i] = depth_value(30.0));
    let map = Map { width: 20, height: 10, data: Data::Depth(d) };
    let near = |at, v: f64| assert!((there(&map, at).unwrap() - v).abs() < 0.1, "{at:?}");
    near([0.775, 0.55], 70.0);
    near([0.2, 0.9], 30.0);
    near([0.0, 0.0], 70.0);
    near([0.999, 0.999], 70.0);
    for out in [[-0.01, 0.5], [0.5, 1.0], [1.0, 0.5]] {
        assert_eq!(there(&map, out), None, "{out:?}");
    }
}

#[test]
fn a_depth_is_stored_near_enough() {
    for i in -400..=1400 {
        let p = i as f32 / 10.0;
        assert!((depth_of(stored(p)) - p).abs() < 0.03, "{p}");
    }
    assert_eq!((stored(-1000.0), stored(1000.0)), (0, 65520));
}
