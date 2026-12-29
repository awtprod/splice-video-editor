//! Corners that go along with something flat: a sign is drawn where a known map has it in each frame,
//! encoded, put in a project, and a pinned title follows it as the program has it do.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use splice_engine::camera::Solving;
use splice_engine::follow::Files;
use splice_engine::pin::{CANCELLED, Found, Job, Keys, keys, lies, prepare, run};
use splice_engine::plan::pin_at;
use splice_model::migrate::open_any;
use splice_model::pin::{CORNERS, between, corners};
use splice_model::schema::Media;
use splice_model::space::{apply, inverse};
use splice_model::{Project, Time};
use splice_testmedia::{ffmpeg_program, scratch};

const SIZE: (usize, usize) = (640, 360);
const RATE: f64 = 24.0;
const FRAMES: usize = 48;

type Quad = [[f64; 2]; 4];

/// The sign's corners in the film's frame `n`, fractions of its picture.
fn sign(n: usize) -> Quad {
    let t = n as f64 / RATE;
    let sway = |k: f64| 0.01 * (k * t).sin();
    let q = [[0.30, 0.24], [0.62, 0.30], [0.60, 0.72], [0.33, 0.78]];
    let to = [[0.42, 0.18], [0.78, 0.20], [0.80, 0.66], [0.40, 0.64]];
    let k = t / 2.0;
    std::array::from_fn(|i| {
        let a = i as f64;
        [q[i][0] + k * (to[i][0] - q[i][0]) + sway(5.0 + a), q[i][1] + k * (to[i][1] - q[i][1]) + sway(4.0 + a)]
    })
}

fn spots(x: f64, y: f64) -> f64 {
    let one = |i: f64| (x * (7.0 + 5.0 * i) + i).sin() * (y * (9.0 + 4.0 * i) - 2.0 * i).cos();
    0.5 + 0.09 * (0..5).map(|i| one(f64::from(i))).sum::<f64>()
}

#[derive(Clone, Copy, PartialEq)]
enum Shows {
    Sign,
    /// Nothing is on the sign, nor on what is behind it.
    Plain,
    /// Something with a pattern of its own goes over the sign from frame 20 on, and stays there.
    Covered,
}

fn film(name: &str, shows: Shows) -> PathBuf {
    let file = scratch(name).join("sign.mp4");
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
    for n in 0..FRAMES {
        let back = inverse(&between(&CORNERS, &sign(n)).unwrap()).unwrap();
        let one = |x: f64, y: f64| {
            let [a, b, c] = apply(&back, [x, y, 1.0]);
            let (u, v) = (a / c, b / c);
            let on = c > 0.0 && (0.0..1.0).contains(&u) && (0.0..1.0).contains(&v);
            let edge = (n as f64 - 20.0) / 16.0;
            match (shows, on) {
                (Shows::Plain, _) => 0.5,
                (Shows::Covered, _) if x < edge => spots(4.0 * (x - edge) + 9.0, 3.0 * y + 2.0),
                (_, true) => spots(6.0 * u, 4.0 * v),
                _ => 0.5 * spots(9.0 * x + 3.0, 5.0 * y),
            }
        };
        let place = |i: usize, d: f64, of: usize| (i as f64 + d) / of as f64;
        let both = |x, y| 0.5 * (one(place(x, 0.25, w), place(y, 0.25, h)) + one(place(x, 0.75, w), place(y, 0.75, h)));
        let picture: Vec<u8> = (0..w * h).map(|i| (255.0 * both(i % w, i / w)) as u8).collect();
        pipe.write_all(&picture).unwrap();
    }
    drop(pipe);
    assert!(child.wait().unwrap().success());
    file
}

/// The film on V1, moved, made smaller and mirrored, from its fourth frame on; a title over it, from
/// frame 2 of the timeline on, its corners at `pin`.
fn project(file: &Path, own: &Value, pin: &[f64; 8]) -> Project {
    let src = file.to_str().unwrap();
    let pins: serde_json::Map<String, Value> =
        splice_model::pin::FIELDS.iter().zip(pin).map(|(f, v)| (f.to_string(), json!(v))).collect();
    let mut film = json!({"id": "film", "mediaId": "m", "type": "video", "track": 1, "start": 0,
        "duration": 40.0 / RATE, "in": 4.0 / RATE});
    own.as_object().unwrap().iter().for_each(|(k, v)| film[k] = v.clone());
    let title = json!({"id": "t", "type": "title", "track": 2, "start": 2.0 / RATE, "duration": 34.0 / RATE, "in": 0,
        "title": "OPEN", "transform": {"scale": 80, "x": 4, "rotation": 5}, "cornerPin": pins});
    let p = json!({"name": "s", "width": 1280, "height": 720, "fps": RATE,
        "media": [{"id": "m", "name": "m", "path": src, "src": src, "type": "video", "duration": 5}],
        "clips": [film, title]});
    open_any(&p.to_string()).unwrap().project
}

fn at(frame: i64) -> Time {
    splice_model::FrameRate::new(24, 1).unwrap().frames(frame)
}

/// Follows the sign from timeline frame `from`, where the corners are put on it.
fn follow(file: &Path, own: &Value, from: i64) -> (Project, Job, Result<Found, String>, Option<Keys>) {
    let path = file.to_path_buf();
    let find = |_: &Media| Some(path.clone());
    let mut files = Files::new(&find, None);
    let p = project(file, own, &[0.0; 8]);
    let there = truth(own, from);
    let lie = lies(&p, "t", at(from), &mut files).unwrap();
    let pin: [f64; 8] =
        std::array::from_fn(|i| 100.0 * (lie.picture(there[i / 2]).unwrap()[i % 2] - CORNERS[i / 2][i % 2]));
    let p = project(file, own, &pin);
    let job = prepare(&p, "t", "film", at(from), &mut files).unwrap();
    let found = run(&job, file, &|_| true);
    let k = found.as_ref().ok().map(|f| keys(&p, &job, f, &mut files).unwrap());
    (p, job, found, k)
}

/// Where the sign is on timeline frame `n`, fractions of the frame.
fn truth(own: &Value, n: i64) -> Quad {
    let source = if own["reverse"] == true { 43 - n } else { n + 4 };
    let moved = own["transform"].is_object();
    sign(source as usize).map(|[x, y]| {
        if !moved {
            return [x, y];
        }
        // Mirrored, half as large, turned by 90 degrees and moved.
        let (x, y) = ((0.5 - x) * 0.5 * 1280.0, (y - 0.5) * 0.5 * 720.0);
        [0.5 + 0.1 - y / 1280.0, 0.5 - 0.05 + x / 720.0]
    })
}

#[test]
fn a_title_stays_on_a_sign() {
    let file = film("pin-sign", Shows::Sign);
    let find = |_: &Media| Some(file.clone());
    let moved = json!({"transform": {"scale": 50, "x": 10, "y": -5, "rotation": 90},
        "finish": {"flip": {"horizontal": true}}});
    for (name, own, from) in
        [("as it is", json!({}), 20), ("moved", moved, 5), ("backwards", json!({"reverse": true}), 34)]
    {
        let (p, _, found, keyed) = follow(&file, &own, from);
        let (found, keyed) = (found.unwrap(), keyed.unwrap());
        assert_eq!((keyed.frames, keyed.all), ((2, 35), (2, 36)), "{name}");
        let mut next = p.clone();
        let i = next.clips.position("t").unwrap();
        next.clips.make_mut(i).keyframes = Some(keyed.keys.iter().cloned().collect());
        let mut worst = 0f64;
        for n in 2..36 {
            let c = next.clip("t").unwrap();
            let q = pin_at(c, (at(n) - c.start).as_secs_f64()).unwrap();
            let lie = lies(&next, "t", at(n), &mut Files::new(&find, None)).unwrap();
            for (q, t) in q.map(|q| lie.frame(q).unwrap()).iter().zip(truth(&own, n)) {
                worst = worst.max(((q[0] - t[0]) * 1280.0).hypot((q[1] - t[1]) * 720.0));
            }
        }
        let count = keyed.keys.iter().map(|k| k.1.len()).max().unwrap();
        println!("{name}: {worst:.2} px of 1280 at most; {count} keyframes; the marks {:.2} px", found.error);
        assert!(worst < 1.0 && !found.by_its_frame, "{name}: {worst}");
    }
}

/// What goes over the sign pulls the corners along a little before it is lost: those frames are not kept.
#[test]
fn it_ends_before_the_sign_is_covered() {
    let file = film("pin-covered", Shows::Covered);
    let find = |_: &Media| Some(file.clone());
    let (p, _, found, keyed) = follow(&file, &json!({}), 6);
    let keyed = keyed.unwrap();
    let mut next = p.clone();
    let i = next.clips.position("t").unwrap();
    next.clips.make_mut(i).keyframes = Some(keyed.keys.iter().cloned().collect());
    let off = |n: i64| {
        let c = next.clip("t").unwrap();
        let q = pin_at(c, (at(n) - c.start).as_secs_f64()).unwrap();
        let lie = lies(&next, "t", at(n), &mut Files::new(&find, None)).unwrap();
        let there = truth(&json!({}), n);
        q.iter().zip(there).fold(0f64, |w, (q, t)| {
            let q = lie.frame(*q).unwrap();
            w.max(((q[0] - t[0]) * 1280.0).hypot((q[1] - t[1]) * 720.0))
        })
    };
    let all: Vec<f64> = (keyed.frames.0..=keyed.frames.1).map(off).collect();
    println!("{:?} of {:?}: {all:.2?}; {:.2}", keyed.frames, keyed.all, found.unwrap().error);
    assert_eq!((keyed.frames.0, keyed.all), (2, (2, 36)));
    assert!((20..26).contains(&keyed.frames.1), "{:?}", keyed.frames);
    assert!(all.iter().all(|off| *off < 0.5), "{all:.2?}");
}

#[test]
fn what_cannot_be_followed_is_said() {
    let blank = film("pin-blank", Shows::Plain);
    let (p, job, found, _) = follow(&blank, &json!({}), 10);
    let e = found.unwrap_err();
    assert!(e.contains("too little to hold on to"), "{e}");
    assert_eq!(run(&job, &blank, &|done| done < 0.1).unwrap_err().as_str(), e);
    let find = |_: &Media| Some(blank.clone());
    let mut files = Files::new(&find, None);
    let e = |p: &Project, id, under, frame, files: &mut Files<'_>| prepare(p, id, under, at(frame), files).unwrap_err();
    assert!(e(&p, "t", "film", 39, &mut files).contains("playhead"));
    assert!(e(&p, "t", "t", 10, &mut files).contains("another clip"));
    let none = project(&blank, &json!({}), &[0.0; 8]);
    assert!(e(&none, "t", "film", 10, &mut files).contains("four corners"));
    let bent = json!({"cornerPin": {"x1": 5}});
    assert!(e(&project(&blank, &bent, &[3.0; 8]), "t", "film", 10, &mut files).contains("lies"), "lies flat");
    assert_eq!(corners(&[0.0; 8]), CORNERS);
}

#[test]
fn it_is_stopped() {
    let file = film("pin-stop", Shows::Sign);
    let (_, job, ..) = follow(&file, &json!({}), 20);
    let work: std::sync::Arc<Solving<Found>> = splice_engine::pin::start(job, file).unwrap();
    work.cancel();
    let end = std::iter::repeat_with(|| {
        std::thread::sleep(std::time::Duration::from_millis(20));
        work.take()
    });
    assert_eq!(end.take(3000).flatten().next().unwrap().unwrap_err(), CANCELLED);
}
