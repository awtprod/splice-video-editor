//! 3D camera tracking of a real file: a room is drawn as a known camera sees it, encoded, put in a
//! project, and tracked the way the program does it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::json;
use splice_engine::camera::{CANCELLED, Movement, Options, prepare, run};
use splice_model::camera::Camera;
use splice_model::migrate::open_any;
use splice_model::space::{M3, V3, add, apply, length, product, sub, times, transposed, turn, turn_of};
use splice_model::{Project, Time};
use splice_testmedia::{ffmpeg_program, scratch};

const SIZE: (usize, usize) = (640, 360);
const RATE: f64 = 24.0;
const FOCAL: f64 = 0.85;

/// A camera: from the world to it, and where it is (x right, y down, z ahead).
type Seen = (M3, V3);

/// A pattern of soft patches, 0 to 1, the same everywhere for the same `seed`.
fn pattern(x: f64, y: f64, seed: u32) -> f64 {
    let spot = |i: f64, j: f64| {
        let mut h = (i as i32 as u32).wrapping_mul(0x9E37_79B1) ^ (j as i32 as u32).wrapping_mul(0x85EB_CA77) ^ seed;
        h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
        h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
        f64::from((h ^ (h >> 15)) & 0xffff) / 65535.0
    };
    let smooth = |f: f64| f * f * (3.0 - 2.0 * f);
    let of = |x: f64, y: f64| {
        let (i, j) = (x.floor(), y.floor());
        let (u, v) = (smooth(x - i), smooth(y - j));
        let row = |j: f64| spot(i, j) * (1.0 - u) + spot(i + 1.0, j) * u;
        row(j) * (1.0 - v) + row(j + 1.0) * v
    };
    0.55 * of(x * 3.0, y * 3.0) + 0.45 * of(x * 8.0 + 9.0, y * 8.0)
}

/// What is seen along a ray from inside a room 8 wide, 3 high (1.5 below the start), 12 long, with a box in it.
fn colour(from: V3, ray: V3) -> f64 {
    let sides = [(-4.0, 4.0), (-1.5, 1.5), (-3.0, 9.0)];
    let (mut far, mut value) = (f64::INFINITY, 0.5);
    for i in 0..3 {
        let wall = if ray[i] > 0.0 { sides[i].1 } else { sides[i].0 };
        let t = (wall - from[i]) / ray[i];
        if t > 0.0 && t < far {
            let p = add(from, times(ray, t));
            far = t;
            value = pattern(p[(i + 1) % 3], p[(i + 2) % 3], 7 * i as u32 + u32::from(ray[i] > 0.0));
        }
    }
    let block = [(0.6, 1.8), (0.3, 1.5), (3.5, 4.6)];
    let (mut near, mut out, mut face) = (0.0, far, 0);
    for i in 0..3 {
        let (a, b) = ((block[i].0 - from[i]) / ray[i], (block[i].1 - from[i]) / ray[i]);
        if a.min(b) > near {
            (near, face) = (a.min(b), i);
        }
        out = out.min(a.max(b));
    }
    if near > 0.0 && near < out {
        let p = add(from, times(ray, near));
        value = pattern(p[(face + 1) % 3], p[(face + 2) % 3], 99 + face as u32);
    }
    0.1 + 0.8 * value
}

/// Writes the film `path` sees, with something of its own going across it if `over` says where.
fn film(name: &str, path: &[Seen], over: Option<fn(f64) -> [f64; 2]>) -> PathBuf {
    let file = scratch(name).join("room.mp4");
    let (w, h) = SIZE;
    let mut child = Command::new(ffmpeg_program())
        .args(["-nostdin", "-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "gray", "-s"])
        .args([format!("{w}x{h}"), "-r".into(), RATE.to_string()])
        .args(["-i", "-", "-c:v", "mpeg4", "-q:v", "2", "-g", "12", "-pix_fmt", "yuv420p"])
        .arg(&file)
        .stdin(Stdio::piped())
        .spawn()
        .expect("run ffmpeg");
    let mut pipe = child.stdin.take().unwrap();
    let picture = |n: usize| -> Vec<u8> {
        let (turn, at) = path[n];
        let back = transposed(&turn);
        let spot = over.map(|f| f(n as f64 / RATE));
        let one = |x: f64, y: f64| {
            if let Some([a, b]) = spot
                && ((x - a) / 0.12).powi(2) + ((y - b) / 0.14).powi(2) < 1.0
            {
                return pattern(12.0 * (x - a), 12.0 * (y - b), 1234);
            }
            colour(at, apply(&back, [x, y, FOCAL]))
        };
        let mut out = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let of = |dx: f64, dy: f64| {
                    one((x as f64 + dx) / w as f64 - 0.5, (y as f64 + dy - h as f64 / 2.0) / w as f64)
                };
                out.push((255.0 * 0.5 * (of(0.25, 0.25) + of(0.75, 0.75))) as u8);
            }
        }
        out
    };
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(6);
    for group in (0..path.len()).collect::<Vec<_>>().chunks(threads) {
        std::thread::scope(|s| {
            let work: Vec<_> = group.iter().map(|&n| s.spawn(move || picture(n))).collect();
            work.into_iter().for_each(|p| pipe.write_all(&p.join().unwrap()).unwrap());
        });
    }
    drop(pipe);
    assert!(child.wait().unwrap().success());
    file
}

/// A clip of `file` that begins `from` frames into it, with `effects`.
fn project(file: &Path, from: f64, frames: f64, clip: serde_json::Value) -> Project {
    let src = file.to_str().unwrap();
    let mut c = json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0,
        "duration": frames / RATE, "in": from / RATE});
    clip.as_object().unwrap().iter().for_each(|(k, v)| c[k] = v.clone());
    let p = json!({"name": "s", "width": SIZE.0, "height": SIZE.1, "fps": RATE,
        "media": [{"id": "m", "name": "m", "path": src, "src": src, "type": "video", "duration": 5}], "clips": [c]});
    open_any(&p.to_string()).unwrap().project
}

fn track(p: &Project, file: &Path, options: Options) -> Result<Camera, String> {
    run(&prepare(p, "c", options, None)?, file, &|_| true)
}

/// The walk: sideways and ahead, looking about.
fn walk(n: usize) -> Seen {
    let t = n as f64 / RATE;
    (
        turn([0.12 + 0.02 * (2.0 * t).sin(), -0.16 * t, 0.01 * (3.0 * t).sin()]),
        [-0.9 + 0.9 * t, -0.1 * (1.7 * t).sin(), 0.4 * t],
    )
}

/// How far off a camera is over `truth`, whose first frame is its first: degrees of turn, percent of
/// the way of place, percent of the focal length.
fn off(c: &Camera, truth: &[Seen]) -> [f64; 3] {
    let list = c.path.list();
    assert_eq!(list.len(), truth.len());
    let (first, start) = truth[0];
    let mine = |i: usize| (product(&truth[i].0, &transposed(&first)), apply(&first, sub(truth[i].1, start)));
    let (mut both, mut own, mut turned) = (0.0, 0.0, 0f64);
    for (i, s) in list.iter().enumerate() {
        let (r, at) = mine(i);
        turned = turned.max(length(turn_of(&product(&r, &transposed(&s.turn)))).to_degrees());
        both += splice_model::space::dot(at, s.at);
        own += length(s.at).powi(2);
    }
    let k = if own > 0.0 { both / own } else { 0.0 };
    let way: f64 = truth.windows(2).map(|w| length(sub(w[1].1, w[0].1))).sum();
    let place = (0..list.len()).map(|i| length(sub(times(list[i].at, k), mine(i).1))).fold(0.0, f64::max);
    [turned, 100.0 * place / way.max(1e-9), 100.0 * (list[0].focal / FOCAL - 1.0).abs()]
}

#[test]
fn a_walk_through_a_room_is_found_from_its_file() {
    let path: Vec<Seen> = (0..48).map(walk).collect();
    // Somebody stands in the picture's middle and sways, whatever the camera does.
    // (The mask round them is switched off: it is only for this, and does not cut the picture.)
    let file = film("camera-walk", &path, Some(|t| [0.03 * (4.0 * t).sin(), 0.02 * (5.0 * t).cos()]));
    let mask = json!({"effects": {"masks":
        [{"shape": "ellipse", "x": 50, "y": 50, "width": 34, "height": 52, "feather": 0, "enabled": false}]}});
    // A trimmed clip: the camera is its own frames', timed as the file is.
    let p = project(&file, 6.0, 40.0, mask);
    let c = track(&p, &file, Options { outside_masks: true, ..Default::default() }).unwrap();
    let got = off(&c, &path[6..46]);
    println!(
        "turn {:.3} degrees, place {:.2} %, focal length {:.2} %; {:.2} px, {:.0} % fits",
        got[0], got[1], got[2], c.error, c.fits
    );
    assert!(got[0] < 0.4 && got[1] < 3.0 && got[2] < 4.0, "{got:?}");
    assert!(c.moves() && c.zooms.is_none() && c.error < 1.0 && c.fits > 80.0, "{c:?}");
    assert!((60..=500).contains(&c.points.list().len()));
    let times: Vec<i64> = c.path.list().iter().map(|s| s.time).collect();
    assert!((times[0] - 250_000).abs() < 100 && (times[39] - 1_875_000).abs() < 100, "{times:?}");

    // What is known is kept, and what cannot be is said.
    let known = Options { focal: Some(FOCAL * 36.0), outside_masks: true, ..Default::default() };
    let c = track(&p, &file, known).unwrap();
    assert!(off(&c, &path[6..46])[2] < 1e-3);
    let e = track(&project(&file, 0.0, 4.0, json!({})), &file, Options::default()).unwrap_err();
    assert!(e.contains("fewer than 6"), "{e}");
    let e = track(&project(&file, 0.0, 20.0, json!({})), &file, known).unwrap_err();
    assert!(e.contains("no mask"), "{e}");
    let job = prepare(&p, "c", Options::default(), Some((0, 20))).unwrap();
    assert_eq!(run(&job, &file, &|done| done < 0.1).unwrap_err(), CANCELLED);
}

/// What a subject mask says is left out as what is in a drawn one is, switched off or not; and where that
/// was not worked out for what the clip shows, it is refused and not left in without a word.
#[test]
fn what_was_found_in_the_picture_is_left_out() {
    use splice_engine::maps::{About, Content, Data, Map, Maps, Of, Span};
    // (It covers a third of the picture and goes across it: more agrees on it than on the room.)
    let across = |t: f64| [0.25 * (3.0 * t).sin(), 0.1 * (2.0 * t).cos()];
    let path: Vec<Seen> = (0..40).map(walk).collect();
    let file = film("camera-subject", &path, Some(across));
    let maps = Maps::new(file.with_file_name("maps"));
    let clicks: Vec<splice_model::maps::Click> =
        serde_json::from_value(json!([{"time": 0, "x": 50, "y": 60, "keep": true, "object": 0}])).unwrap();
    let about = About::new(Of::Subject(&clicks), "by hand", 1, &Content::of(&file).unwrap());
    let (w, h) = (SIZE.0 / 2, SIZE.1 / 2);
    let mut write = maps.write(&about).unwrap();
    let mut put = |frames: std::ops::Range<usize>| {
        for n in frames {
            let [a, b] = across(n as f64 / RATE);
            let on = |i: usize| {
                let (x, y) = ((i % w) as f64 + 0.5, (i / w) as f64 + 0.5 - h as f64 / 2.0);
                let (x, y) = (x / w as f64 - 0.5 - a, y / w as f64 - b);
                if (x / 0.12).powi(2) + (y / 0.14).powi(2) < 1.0 { 255 } else { 0 }
            };
            let at = |n: usize| Time::from_secs_f64(n as f64 / RATE).unwrap();
            let map = Map { width: w as u32, height: h as u32, data: Data::Subject((0..w * h).map(on).collect()) };
            write.put(n as u64, Span { from: at(n), to: at(n + 1) }, &map).unwrap();
        }
    };
    put(0..30);
    let mask = |own: serde_json::Value| {
        let mut m = json!({"shape": "subject", "map": {"id": about.id(), "source": [0, 2]}, "clicks": clicks, "enabled": false});
        own.as_object().unwrap().iter().for_each(|(k, v)| m[k] = v.clone());
        json!({"effects": {"masks": [m]}})
    };
    let go = |p: &Project, goes: &(dyn Fn(f32) -> bool + Sync)| {
        let options = Options { outside_masks: true, ..Default::default() };
        run(&prepare(p, "c", options, None).unwrap().with_maps(maps.clone()), &file, goes)
    };
    let at_once = |_| panic!("it is said before anything is worked out");
    let p = project(&file, 0.0, 40.0, mask(json!({})));
    let e = go(&p, &at_once).unwrap_err();
    assert!(e.starts_with("What is in the clip's masks cannot be left out: ") && e.contains("for all of it"), "{e}");
    put(30..40);
    let other = json!([{"time": 0, "x": 10, "y": 60, "keep": true, "object": 0}]);
    let e = go(&project(&file, 0.0, 40.0, mask(json!({"clicks": other}))), &at_once).unwrap_err();
    assert!(e.contains("before the mask was changed"), "{e}");

    // (With it 78 % fits.)
    let c = go(&p, &|_| true).unwrap();
    let got = off(&c, &path);
    println!("{got:?}, {:.0} % fits", c.fits);
    assert!(got[0] < 0.4 && got[1] < 3.0 && c.fits > 90.0, "{got:?}, {}", c.fits);

    // The other way round all but it is left out, and its rim with that.
    let c = go(&project(&file, 0.0, 40.0, mask(json!({"invert": true}))), &|_| true).unwrap();
    let mut farthest: f64 = 0.0;
    for n in 0..30 {
        let t = n as f64 / RATE;
        let [a, b] = across(t);
        for (_, [u, v]) in c.seen(Time::from_secs_f64(t).unwrap()) {
            // (Its size there is 0.12 by 0.14 of the width, from the middle.)
            let (x, y) = (u - 0.5 - a, (v - 0.5) * h as f64 / w as f64 - b);
            farthest = farthest.max((x / 0.12).hypot(y / 0.14));
        }
    }
    println!("{} points, the farthest {farthest:.3} of the way out", c.points.list().len());
    assert!(farthest < 0.97, "{farthest}");
}

#[test]
fn a_clip_played_backwards_is_tracked_over_the_frames_it_shows() {
    // Another shot begins with frame 20, which the clip does not show.
    let path: Vec<Seen> =
        (0..26).map(|n| if n < 20 { walk(n) } else { (turn([0.1, 2.0, 0.0]), [1.0, 0.0, 2.0]) }).collect();
    let file = film("camera-back", &path, None);
    let p = project(&file, 0.0, 20.0, json!({"reverse": true}));
    let c = track(&p, &file, Options { focal: Some(FOCAL * 36.0), ..Default::default() }).unwrap();
    let times: Vec<i64> = c.path.list().iter().map(|s| s.time).collect();
    let frame = |n: i64| n * 1_000_000 / 24;
    assert_eq!(times.len(), 20);
    assert!(times[0].abs() < 100 && (times[19] - frame(19)).abs() < 100, "{times:?}");
    let got = off(&c, &path[..20]);
    assert!(got[0] < 0.4 && got[1] < 3.0, "{got:?}");
    // The whole of it is two shots: said by the frame the second begins with. (A swing with the picture
    // smeared looks the same, so both are named.)
    let e = track(&project(&file, 0.0, 26.0, json!({})), &file, Options::default()).unwrap_err();
    assert!(e.contains("cannot be followed past 0.8 s into the clip: another shot begins there, or"), "{e}");
}

#[test]
fn a_camera_that_only_turns_or_stands_still_is_said_to() {
    let path: Vec<Seen> = (0..30).map(|n| (turn([0.1, 0.008 * n as f64, 0.0]), [0.0; 3])).collect();
    let file = film("camera-turn", &path, None);
    let p = project(&file, 0.0, 30.0, json!({}));
    let c = track(&p, &file, Options::default()).unwrap();
    let got = off(&c, &path);
    assert!(!c.moves() && got[0] < 0.1 && got[2] < 2.0, "{got:?}");
    let e = track(&p, &file, Options { movement: Movement::Moves, ..Default::default() });
    println!("said to move: {:?}", e.as_ref().map(|c| c.error));

    let still = film("camera-still", &[walk(0); 12], None);
    let e = track(&project(&still, 0.0, 12.0, json!({})), &still, Options::default()).unwrap_err();
    assert!(e.contains("does not move"), "{e}");
}

/// Films from elsewhere: `FILMS="a.mp4 b.mp4"`, tracked whole and told.
#[test]
#[ignore = "wants FILMS"]
fn films() {
    for f in std::env::var("FILMS").unwrap().split_whitespace() {
        let file = Path::new(f);
        let begun = std::time::Instant::now();
        let d = splice_media::VideoDecoder::open(file, &Default::default()).unwrap();
        let (n, rate) = (d.index().len() as f64, d.info().frame_rate.map_or(RATE, |r| r.to_f64()));
        let p = json!({"name": "s", "width": 1920, "height": 1080, "fps": rate,
            "media": [{"id": "m", "name": "m", "path": f, "src": f, "type": "video", "duration": n / rate}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": n / rate, "in": 0}]});
        let p = open_any(&p.to_string()).unwrap().project;
        match track(&p, file, Options::default()) {
            Err(e) => println!("{f}: {n} frames, {:.1} s: {e}", begun.elapsed().as_secs_f64()),
            Ok(c) => println!(
                "{f}: {n} frames, {:.1} s: moves {}, zooms {:?}, {:.2} px, {:.0} % fits, {} points, focal {:.3}, bend {:.3}, {} bytes",
                begun.elapsed().as_secs_f64(),
                c.moves(),
                c.zooms,
                c.error,
                c.fits,
                c.points.list().len(),
                c.shot(Time::ZERO, false).focal,
                c.bend,
                serde_json::to_string(&c).unwrap().len()
            ),
        }
    }
}
