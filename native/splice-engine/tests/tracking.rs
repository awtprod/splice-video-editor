//! Tracking measured against pictures whose movement is known: how far the window is off, in
//! pixels of the file, over every frame of the clip; where it stops, and says so; what the clip's
//! speed, direction, cuts and stabilisation do to it; and that what is drawn follows.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::plan::{Content, Pick, Strictness, plan_frame};
use splice_engine::stabilize::{self, FileIdentity, Motion, Store};
use splice_engine::track::{self, Ended, Found, Go, Lost, Shown, Way};
use splice_engine::{Engine, EngineOptions};
use splice_model::track::{Target, Track};
use splice_model::{Project, Time};
use splice_testmedia::{self as tm, Moving, moving};

const RATE: f64 = 24.0;
const MASK: Target = Target::Mask(0);
const WINDOW: Target = Target::Window(4);

/// H.264 as a camera writes it, or what every ffmpeg has.
fn camera() -> Vec<&'static str> {
    match tm::has_encoder("libx264") {
        true => vec!["-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p", "-g", "24"],
        false => vec!["-c:v", "mpeg4", "-q:v", "3", "-pix_fmt", "yuv420p", "-g", "24"],
    }
}

/// A scene and its file.
struct Film<'a> {
    scene: Moving<'a>,
    path: PathBuf,
    /// Frames a second.
    rate: f64,
    /// When each frame is shown, seconds (Matroska's are whole milliseconds).
    shown: Vec<f64>,
}

fn film<'a>(dir: &Path, name: &str, scene: Moving<'a>, codec: &[&str]) -> Film<'a> {
    let path = dir.join(name);
    moving(&path, &scene, codec);
    let rate = scene
        .rate
        .split_once('/')
        .map_or_else(|| scene.rate.parse().unwrap(), |(a, b)| a.parse::<f64>().unwrap() / b.parse::<f64>().unwrap());
    let shown = tm::ffprobe_frame_times(&path);
    assert_eq!(shown.len(), scene.frames);
    Film { scene, path, rate, shown }
}

fn with(mut a: Value, b: Value) -> Value {
    a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
    a
}

impl Film<'_> {
    /// When frame `i` is, in frames.
    fn time(&self, i: usize) -> f64 {
        self.scene.times.map_or(i as f64, |t| t(i))
    }

    fn at(&self, i: usize) -> [f64; 4] {
        (self.scene.thing)(self.time(i))
    }

    /// The frame shown at a source time.
    fn shown(&self, time: Time, before: bool) -> usize {
        let t = time.as_secs_f64() + if before { -1e-6 } else { 1e-6 };
        self.shown.iter().rposition(|s| *s <= t).unwrap_or(0)
    }

    /// The window round the thing as it is in frame `i`, a little smaller than it.
    fn window(&self, i: usize) -> Value {
        let ([x, y, size, _], w, h) = (self.at(i), self.scene.width as f64, self.scene.height as f64);
        let d = 200.0 * self.scene.radius * size * 0.9;
        json!({"shape": "ellipse", "x": (x + 0.5) / w * 100.0, "y": (y + 0.5) / h * 100.0, "width": d / w, "height": d / h})
    }

    /// A project of one clip (`more`: its fields besides those of one that shows the whole file)
    /// with the window drawn at frame `i` of the file, as its mask and as a correction's window.
    fn project(&self, i: usize, more: Value) -> Project {
        let length = (self.time(self.scene.frames - 1) + 1.0) / self.rate;
        let clip = json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": length, "in": 0,
            "effects": {"masks": [self.window(i)]},
            "color": {"secondaries": [{"id": 4, "window": self.window(i), "correction": {"exposure": -1}}]}});
        let p = json!({"name": "s", "width": self.scene.width, "height": self.scene.height, "fps": RATE,
            "media": [{"id": "m", "name": "m", "src": self.path, "path": self.path, "type": "video", "duration": length}],
            "clips": [with(clip, more)]});
        open(&p)
    }

    /// Tracks from timeline frame `frame`, and puts the track in the project.
    fn follow(&self, p: &mut Project, target: Target, frame: i64, way: Way) -> Result<Found, String> {
        let job = track::prepare(p, "c", target, frame, way, None)?;
        let found = track::run(&job, &self.path, None, &mut |_, _| Go::On)?;
        set(p, target, Some(found.track.clone()));
        Ok(found)
    }

    /// A track that says it stands still in these frames.
    fn still(&self, frames: std::ops::Range<usize>) -> Track {
        let sample = |i: usize| splice_model::track::Sample {
            time: splice_model::track::micros(Time::from_secs_f64(self.shown[i]).unwrap()),
            at: [0.5; 2],
            scale: 1.0,
            rotation: 0.0,
        };
        let path = splice_model::track::Samples::new(&frames.map(sample).collect::<Vec<_>>()).unwrap();
        let runs = vec![splice_model::track::Run { anchor: [0.5; 2], path }];
        let file = track::print(&self.path).unwrap();
        Track { file, scale: None, rotation: None, runs, moved: None, id: None, extra: Default::default() }
    }

    /// The frames of the file a track's parts are of.
    fn spans(&self, t: &Track) -> Vec<(usize, usize)> {
        t.spans().into_iter().map(|(a, b)| (self.shown(a, false), self.shown(b, false))).collect()
    }

    /// The largest error over the timeline frames `frames` that show followed frames: of the
    /// window's middle in pixels, of its size and of its turn (radians). The mask was drawn on
    /// frame `i` of the file.
    fn error(&self, p: &Project, target: Target, i: usize, frames: std::ops::Range<i64>) -> [f64; 3] {
        let (w, h) = (self.scene.width as f64, self.scene.height as f64);
        let from = self.at(i);
        let mut worst = [0f64; 3];
        for f in frames {
            let plan = plan_frame(p, f, Strictness::Monitor).unwrap();
            let l = plan.layers().next().unwrap();
            let Content::Video { time, pick, .. } = l.content else { panic!("{:?}", l.content) };
            let is = self.at(self.shown(time, pick == Pick::Before));
            let pose = l.tracks.iter().find(|t| t.target == target).unwrap().place.pose(w / h);
            let at = pose.map([(from[0] + 0.5) / w, (from[1] + 0.5) / h], w / h);
            let by = [
                (at[0] * w - 0.5 - is[0]).hypot(at[1] * h - 0.5 - is[1]),
                (pose.scale - is[2] / from[2]).abs(),
                (pose.rotation - (is[3] - from[3])).abs(),
            ];
            for (w, b) in worst.iter_mut().zip(by) {
                *w = w.max(b);
            }
        }
        worst
    }
}

fn open(value: &Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("the project opens").project
}

fn set(p: &mut Project, target: Target, track: Option<Track>) {
    change(p, |c| target.of_mut(c).unwrap().track = track);
}

fn change(p: &mut Project, f: impl FnOnce(&mut splice_model::schema::Clip)) {
    let at = p.clips.iter().position(|c| c.id == *"c").unwrap();
    let mut clips: Vec<_> = p.clips.iter().cloned().collect();
    f(std::sync::Arc::make_mut(&mut clips[at]));
    p.clips = splice_model::clips::Clips::from_vec(clips);
}

/// The same by the user's hand, with timeline frame `frame` before them.
fn by_hand(p: &mut Project, frame: i64, f: impl FnOnce(&mut splice_model::schema::Clip)) {
    let time = Shown::of(p, "c").unwrap().0.source(frame).0;
    change(p, |c| {
        let was = c.clone();
        f(c);
        splice_model::track::note_moved(&was, c, Some(time));
    });
}

fn frames(p: &Project) -> std::ops::Range<i64> {
    0..splice_engine::plan::timeline_frames(p)
}

/// The whole clip followed from its first frame: within `most` everywhere.
#[track_caller]
fn holds(dir: &Path, name: &str, scene: Moving, codec: &[&str], most: [f64; 3]) {
    let f = film(dir, name, scene, codec);
    let mut p = f.project(0, json!({}));
    let found = f.follow(&mut p, WINDOW, 0, Way::Forward).unwrap_or_else(|e| panic!("{name}: {e}"));
    let worst = f.error(&p, WINDOW, 0, 0..frames(&p).end.min(found.frames as i64));
    println!("{name}: {} frames, off by {worst:.4?}", found.frames);
    // (All that the timeline's frames show.)
    let (last, before) = Shown::of(&p, "c").unwrap().0.source(frames(&p).end - 1);
    let all = f.shown(last, before) + 1;
    assert_eq!((found.frames, found.on), (all, None), "{name}: it stopped; {worst:.3?}");
    assert!(worst.iter().zip(most).all(|(w, m)| *w <= m), "{name}: off by {worst:.4?}, at most {most:?}");
}

/// Several of them at once: a file's name, its scene, its codec, and [`holds`]'s bounds.
fn all_hold(dir: &Path, cases: Vec<(&str, Moving, Vec<&str>, [f64; 3])>) {
    std::thread::scope(|s| {
        for (name, scene, codec, most) in cases {
            s.spawn(move || holds(dir, name, scene, &codec, most));
        }
    });
}

fn hand(t: f64) -> [f64; 2] {
    [6.0 * (t * 0.9).sin() + 4.0 * (t * 2.3).sin(), 5.0 * (t * 1.1).cos() + 3.0 * (t * 2.9).sin()]
}

#[test]
fn a_known_movement_is_followed() {
    let dir = tm::scratch("track-known");
    let pan = |t: f64| [100.0 + 7.3 * t, 200.0 - 2.1 * t, 1.0, 0.0];
    let zoom = |t: f64| [200.0 + 2.0 * t, 180.0, 1.0 + 0.022 * t, 0.0];
    let away = |t: f64| [200.0 + 2.0 * t, 180.0, 1.6 - 0.02 * t, 0.0];
    let turn = |t: f64| [320.0, 180.0 + 3.0 * t, 1.0, 0.09 * t];
    // The camera pans over a scene that stands still, held by hand.
    let shaken = |t: f64| [220.0 + 3.0 * t + hand(t)[0], 180.0 + hand(t)[1], 1.0, 0.012 * (t * 0.7).sin()];
    let world = |t: f64| [3.0 * t + hand(t)[0], hand(t)[1]];
    let of = |thing| Moving { thing, ..Default::default() };
    let squeezed = "-vf scale=480:360:flags=lanczos,setsar=4/3 -c:v ffv1 -pix_fmt yuv420p";
    all_hold(
        &dir,
        vec![
            ("pan.mp4", of(&pan), camera(), [0.3, 0.006, 0.006]),
            ("zoom.mp4", of(&zoom), camera(), [0.4, 0.01, 0.006]),
            ("away.mp4", of(&away), camera(), [0.4, 0.01, 0.006]),
            ("turn.mp4", of(&turn), camera(), [0.3, 0.008, 0.008]),
            ("hand.mp4", Moving { world: &world, ..of(&shaken) }, camera(), [0.3, 0.006, 0.01]),
            // The same picture in pixels a third wider than high.
            ("wide.mkv", of(&turn), squeezed.split(' ').collect(), [0.3, 0.008, 0.008]),
        ],
    );
}

#[test]
fn what_a_camera_adds_is_no_movement() {
    let dir = tm::scratch("track-camera");
    let pan = |t: f64| [100.0 + 8.0 * t, 200.0 - 2.1 * t, 1.0, 0.0];
    // A cloud goes over the sun, and the exposure follows.
    let light = |t: f64| [0.6 + 0.4 * (t * 0.2).cos(), 0.08 * (t * 0.13).sin()];
    let of = || Moving { thing: &pan, ..Default::default() };
    all_hold(
        &dir,
        vec![
            // (Open for half the frame's time.)
            ("blur.mp4", Moving { shutter: 0.5, ..of() }, camera(), [0.4, 0.008, 0.008]),
            // (Of a small sensor at night: a standard deviation of 4 %.)
            ("noise.mp4", Moving { noise: 0.1, ..of() }, camera(), [0.4, 0.01, 0.012]),
            ("light.mp4", Moving { light: &light, ..of() }, camera(), [0.6, 0.012, 0.01]),
        ],
    );
}

#[test]
fn every_kind_of_file_is_followed() {
    let dir = tm::scratch("track-files");
    let path = |t: f64| [120.0 + 6.0 * t, 180.0 + 20.0 * (t * 0.3).sin(), 1.0 + 0.004 * t, 0.004 * t];
    let of = |rate| Moving { thing: &path, rate, frames: 36, ..Default::default() };
    let most = [0.3, 0.006, 0.006];
    let ten = vec!["-c:v", "prores_ks", "-profile:v", "3", "-pix_fmt", "yuv422p10le"];
    let hlg = "-c:v ffv1 -pix_fmt yuv420p10le -color_trc arib-std-b67 -color_primaries bt2020 -colorspace bt2020nc";
    // Two fields half a frame apart: the first is followed.
    let fields = "-c:v mpeg2video -q:v 2 -pix_fmt yuv420p -flags +ildct+ilme -field_order tt";
    all_hold(
        &dir,
        vec![
            ("ten.mov", of("24"), ten, most),
            ("hlg.mkv", of("24"), hlg.split(' ').collect(), most),
            ("rgb.mkv", of("24"), vec!["-c:v", "ffv1", "-pix_fmt", "gbrp"], most),
            ("slow.mp4", of("24000/1001"), camera(), [0.4, 0.008, 0.006]),
            ("fields.mpg", Moving { fields: true, ..of("25") }, fields.split(' ').collect(), most),
        ],
    );
}

/// Frames that stay for different times: each has its own place.
#[test]
fn a_variable_rate_has_its_real_times() {
    let dir = tm::scratch("track-vfr");
    let path = |t: f64| [100.0 + 5.0 * t, 180.0, 1.0, 0.0];
    let times = |i: usize| (i + i / 3 + i / 7) as f64;
    let scene = Moving { thing: &path, times: Some(&times), frames: 40, ..Default::default() };
    let f = film(&dir, "vfr.mkv", scene, &["-c:v", "ffv1", "-pix_fmt", "yuv420p"]);
    let mut p = f.project(0, json!({}));
    let found = f.follow(&mut p, MASK, 0, Way::Forward).unwrap();
    assert_eq!((found.frames, found.on), (40, None));
    let worst = f.error(&p, MASK, 0, frames(&p));
    println!("vfr: {worst:.4?}");
    assert!(worst[0] < 0.4, "{worst:?}");
}

#[test]
fn both_ways_from_the_middle() {
    let dir = tm::scratch("track-both");
    let path = |t: f64| [100.0 + 7.0 * t, 180.0, 1.0 + 0.01 * t, 0.02 * t];
    for (name, codec) in [("long.mp4", camera()), ("intra.mkv", vec!["-c:v", "ffv1", "-pix_fmt", "yuv420p"])] {
        let f = film(&dir, name, Moving { thing: &path, frames: 60, ..Default::default() }, &codec);
        let mut p = f.project(33, json!({}));
        let found = f.follow(&mut p, MASK, 33, Way::Both).unwrap();
        assert_eq!((found.frames, found.back, found.on), (60, None, None));
        assert_eq!(found.track.runs.len(), 1);
        let worst = f.error(&p, MASK, 33, frames(&p));
        println!("both ways, {name}: {worst:.4?}");
        assert!(worst[0] < 0.6 && worst[1] < 0.015 && worst[2] < 0.015, "{worst:?}");
        // Backwards alone: the frames after stand still.
        let mut q = f.project(33, json!({}));
        assert_eq!(f.follow(&mut q, MASK, 33, Way::Backward).unwrap().frames, 34);
        assert!(f.error(&q, MASK, 33, 0..34)[0] < 0.6);
        assert!(f.error(&q, MASK, 33, 50..51)[0] > 60.0);
    }
}

#[test]
fn it_stops_where_the_thing_goes_and_says_why() {
    let dir = tm::scratch("track-lost");
    // Its middle passes the right edge at frame 36, and all of it at 43.
    let out = |t: f64| [280.0 + 10.0 * t, 180.0, 1.0, 0.0];
    // A post comes in from the left: it reaches the disc at frame 20 and hides it at 40.
    let cover = |t: f64| 170.0 + 5.0 * t;
    // Hidden at once, for five frames.
    let blink = |t: f64| if (20.0..25.0).contains(&t) { 640.0 } else { 0.0 };
    let still = |_: f64| [320.0, 180.0, 1.0, 0.0];
    for (name, scene, why, between) in [
        ("out.mp4", Moving { thing: &out, frames: 60, ..Default::default() }, Lost::Out, 30..=43),
        ("covered.mp4", Moving { thing: &still, cover: &cover, ..Default::default() }, Lost::Covered, 27..=40),
        ("hidden.mp4", Moving { thing: &still, cover: &blink, ..Default::default() }, Lost::Covered, 20..=20),
    ] {
        let f = film(&dir, name, scene, &camera());
        let mut p = f.project(0, json!({}));
        let found = f.follow(&mut p, WINDOW, 0, Way::Forward).unwrap();
        let worst = f.error(&p, WINDOW, 0, 0..found.frames as i64);
        println!("{name}: {} frames, then {:?}; off by {worst:.4?}", found.frames, found.on);
        assert_eq!(found.on, Some(Ended::Lost(why)), "{name}");
        assert!(between.contains(&found.frames), "{name}: {}", found.frames);
        assert!(worst[0] < 2.0, "{name}: {worst:?}");
        // It stands still from there.
        let place = |frame| {
            let plan = plan_frame(&p, frame, Strictness::Monitor).unwrap();
            plan.layers().next().unwrap().tracks[0].place
        };
        assert_eq!(place(found.frames as i64 + 2), place(found.frames as i64 - 1));
    }
}

#[test]
fn a_flat_wall_gives_a_sentence_and_no_track() {
    let dir = tm::scratch("track-flat");
    let path = |t: f64| [200.0 + 4.0 * t, 180.0, 1.0, 0.0];
    for (name, noise) in [("flat.mp4", 0.0), ("grain.mp4", 0.03)] {
        let f =
            film(&dir, name, Moving { thing: &path, contrast: 0.0, noise, frames: 8, ..Default::default() }, &camera());
        let mut p = f.project(0, json!({}));
        let e = f.follow(&mut p, MASK, 0, Way::Forward).unwrap_err();
        assert!(e.contains("nothing to hold on to") || e.contains("cannot be followed"), "{name}: {e}");
        assert!(MASK.of(p.clip("c").unwrap()).unwrap().track.is_none());
    }
}

/// The clip is cut, trimmed, turned round and retimed after it was tracked: its window stays on
/// the thing, without tracking again.
#[test]
fn a_track_is_of_the_file_whatever_the_clip_does() {
    let dir = tm::scratch("track-edits");
    let path = |t: f64| [80.0 + 7.0 * t, 180.0 + 30.0 * (t * 0.2).sin(), 1.0 + 0.005 * t, 0.01 * t];
    let f = film(&dir, "clip.mp4", Moving { thing: &path, frames: 60, ..Default::default() }, &camera());
    let mut p = f.project(0, json!({}));
    let found = f.follow(&mut p, MASK, 0, Way::Forward).unwrap();
    let ramp = json!({"speed": [{"time": 0, "value": 50}, {"time": 1, "value": 200}]});
    for (what, more) in [
        ("cut in two", json!({"in": 1.0, "start": 3.0, "duration": 1.5})),
        ("backwards", json!({"reverse": true})),
        ("at three times its speed", json!({"speed": 3, "duration": 60.0 / 24.0 / 3.0})),
        ("slowed down, backwards", json!({"speed": 0.4, "duration": 60.0 / 24.0 / 0.4, "reverse": true})),
        ("ramped", json!({"duration": 1.5, "speed": 1.25, "keyframes": ramp})),
    ] {
        let mut q = f.project(0, more);
        set(&mut q, MASK, Some(found.track.clone()));
        let first = plan_frame(&q, 0, Strictness::Monitor).unwrap().layers().next().is_none();
        let shown = if first { 72..108 } else { frames(&q) };
        let worst = f.error(&q, MASK, 0, shown);
        println!("{what}: {worst:.4?}");
        assert!(worst[0] < 0.4 && worst[1] < 0.01 && worst[2] < 0.01, "{what}: {worst:?}");
    }
}

/// What is drawn: the correction and the mask are on the thing (it is orange, what is behind it
/// blue), at the monitor's size, through the clip's own transform and its stabilisation.
#[test]
fn what_is_drawn_follows() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("track-drawn");
    let shaken = |t: f64| [200.0 + 5.0 * t + hand(t)[0], 180.0 + hand(t)[1], 1.0 + 0.012 * t, 0.0];
    let world = |t: f64| hand(t);
    // (Nothing in it so dark or so bright that a correction would not show.)
    let scene = Moving { thing: &shaken, world: &world, contrast: 0.6, ..Default::default() };
    let f = film(&dir, "clip.mp4", scene, &camera());
    let store = dir.join("store");
    // What an analysis would say of this camera's shake.
    let step = |i: usize| match i {
        0 => [0.0; 3],
        _ => [world(i as f64)[0] - world(i as f64 - 1.0)[0], world(i as f64)[1] - world(i as f64 - 1.0)[1], 0.0],
    };
    let motion = Motion {
        version: stabilize::VERSION,
        file: FileIdentity::of(&f.path).unwrap(),
        width: 640,
        height: 360,
        turned: false,
        first: 0,
        source: [0.0, 2.0],
        offset: 0.0,
        steps: (0..48).map(step).collect(),
        tripod: vec![[0.0; 3]; 48],
        shake: 1.0,
    };
    let id = "0123456789abcdef0123456789abcdef";
    Store::new(&store).save(id, &motion).unwrap();
    let options = || EngineOptions { stabilize_store: Some(store.clone()), ..Default::default() };
    let place = json!({"scale": 80, "x": 5, "y": -4, "rotation": 10});
    // On a stabilised picture it is drawn where the thing is seen.
    let settings = stabilize::Settings { smoothing: 12.0, ..Default::default() };
    let inner = stabilize::transforms(&motion, &settings, 640, 360)[12];
    let seen = |mut w: Value| {
        let (x, y) = inner.inverse().unwrap().apply(shaken(12.0)[0] + 0.5, shaken(12.0)[1] + 0.5);
        (w["x"], w["y"]) = (json!(x / 6.4), json!(y / 3.6));
        for side in ["width", "height"] {
            w[side] = json!(w[side].as_f64().unwrap() / inner.a.hypot(inner.b));
        }
        w
    };
    let held = json!({"effects": {"masks": [seen(f.window(12))], "stabilize": {"analysis": id, "smoothing": 12}},
        "color": {"secondaries": [{"id": 4, "window": seen(f.window(12)), "correction": {"exposure": -1}}]}});
    for (what, more) in [
        ("plain", json!({})),
        ("moved and turned", json!({"transform": place})),
        ("stabilised", held.clone()),
        ("stabilised, moved and turned", with(held, json!({"transform": place}))),
    ] {
        let mut p = f.project(12, more);
        let job = track::prepare(&p, "c", MASK, 12, Way::Both, None).unwrap();
        let mut found = track::run(&job, &f.path, Some(&Store::new(&store)), &mut |_, _| Go::On).unwrap();
        assert_eq!(found.frames, 48);
        found.track.scale = Some(true);
        for target in [MASK, WINDOW] {
            set(&mut p, target, Some(found.track.clone()));
        }
        let mut e = Engine::new(&gpu, options());
        for frame in [0, 23, 47] {
            let mut picture = |mask: bool, window: bool| {
                let mut q = p.clone();
                change(&mut q, |c| {
                    let m = c.effects.as_mut().unwrap().masks.as_mut().unwrap();
                    m[0].enabled = Some(mask);
                    let s = c.color.as_mut().unwrap().secondaries.as_mut().unwrap();
                    s[0].enabled = Some(window);
                });
                let tex = e.render_frame(&gpu, &q, frame, 480, 270, Strictness::Export).unwrap().0;
                splice_render::read_texture(&gpu, &tex).unwrap().2
            };
            let (bare, lit, cut) = (picture(false, false), picture(false, true), picture(true, false));
            let px = |v: &[f32], i: usize| [v[4 * i], v[4 * i + 1], v[4 * i + 2]];
            // The middle and the size of what `has` says.
            let blob = |has: &dyn Fn(usize) -> bool| {
                let (mut n, mut x, mut y) = (0.0, 0.0, 0.0);
                for i in (0..480 * 270).filter(|i| has(*i)) {
                    (n, x, y) = (n + 1.0, x + (i % 480) as f64, y + (i / 480) as f64);
                }
                (x / n, y / n, f64::sqrt(n / std::f64::consts::PI))
            };
            let thing = blob(&|i| px(&bare, i)[0] > px(&bare, i)[2] * 1.3);
            let window = blob(&|i| px(&lit, i).iter().sum::<f32>() < 0.75 * px(&bare, i).iter().sum::<f32>());
            let mask = blob(&|i| px(&cut, i).iter().any(|v| *v > 0.004));
            for (which, got) in [("window", window), ("mask", mask)] {
                let off = (got.0 - thing.0).hypot(got.1 - thing.1);
                println!("{what}, {which}, frame {frame}: off by {off:.2}, {:.3} of its size", got.2 / thing.2);
                assert!(off < 1.2, "{what}, {which}, frame {frame}: {got:?} on {thing:?}");
                assert!((got.2 / thing.2 - 0.9).abs() < 0.05, "{what}, {which}, frame {frame}: {got:?} on {thing:?}");
            }
        }
    }
}

/// Tracked while it is already backwards, slow, or ramped: the frames the clip shows, no others,
/// and forward is forward on the timeline.
#[test]
fn the_part_that_is_shown_is_tracked_the_way_it_plays() {
    let dir = tm::scratch("track-played");
    let path = |t: f64| [80.0 + 7.0 * t, 180.0, 1.0, 0.0];
    let f = film(&dir, "clip.mp4", Moving { thing: &path, frames: 60, ..Default::default() }, &camera());
    let at = |p: &Project, frame| {
        let shown = Shown::of(p, "c").unwrap().0;
        let (time, before) = shown.source(frame);
        f.shown(time, before)
    };
    // Frames 12 to 47 of the file, backwards.
    let mut p = f.project(47, json!({"in": 0.5, "duration": 1.5, "reverse": true}));
    assert_eq!((at(&p, 0), at(&p, 35)), (47, 12));
    let found = f.follow(&mut p, MASK, 0, Way::Forward).unwrap();
    assert_eq!((found.frames, found.track.spans().len()), (36, 1));
    assert!(f.error(&p, MASK, 47, 0..36)[0] < 0.4);
    // One frame back and one on, and no further than the clip goes.
    for (frame, way, file) in [(10, Way::Step(true), 36), (10, Way::Step(false), 38)] {
        let mut q = f.project(37, json!({"in": 0.5, "duration": 1.5, "reverse": true}));
        let found = f.follow(&mut q, MASK, frame, way).unwrap();
        assert_eq!(found.frames, 2);
        let (a, b) = found.range;
        let ends = [f.shown(a, false), f.shown(b, false)];
        assert!(ends.contains(&37) && ends.contains(&file), "{ends:?}");
    }
    assert_eq!(f.follow(&mut p, MASK, 35, Way::Forward).unwrap_err(), "This is the clip's last frame.");
    assert_eq!(f.follow(&mut p, MASK, 0, Way::Step(false)).unwrap_err(), "This is the clip's first frame.");
    assert!(f.follow(&mut p, MASK, 36, Way::Forward).unwrap_err().contains("Move the playhead onto the clip"));
    // Four times its speed: every frame between is followed too.
    let mut p = f.project(0, json!({"speed": 4, "duration": 0.5}));
    let found = f.follow(&mut p, MASK, 0, Way::Step(true)).unwrap();
    assert_eq!(found.frames, 5);
    let found = f.follow(&mut p, MASK, 1, Way::Forward).unwrap();
    assert_eq!((found.frames, found.track.runs.len()), (41, 1), "it goes on in the same run");
    assert!(f.error(&p, MASK, 0, 0..12)[0] < 0.4);
    // Half speed: two frames of the timeline are one of the file's.
    let mut p = f.project(0, json!({"speed": 0.5, "duration": 2}));
    assert_eq!(f.follow(&mut p, MASK, 0, Way::Step(true)).unwrap().frames, 1);
    assert_eq!(f.follow(&mut p, MASK, 1, Way::Step(true)).unwrap().frames, 2);
    // A frame held still has nothing to follow.
    let held = json!({"speed": [{"time": 0, "value": 0}, {"time": 2, "value": 0}]});
    let mut p = f.project(0, json!({"speed": 0.1, "duration": 2, "keyframes": held}));
    assert!(f.follow(&mut p, MASK, 0, Way::Forward).unwrap_err().contains("one frame of its file"));
    // The frame a source time is shown at, both ways.
    for more in [
        json!({}),
        json!({"reverse": true}),
        json!({"speed": 2, "duration": 1.25}),
        json!({"speed": 0.5, "in": 0.5, "duration": 2}),
    ] {
        let p = f.project(0, more);
        let shown = Shown::of(&p, "c").unwrap().0;
        for frame in [3, 17, 25] {
            let (time, before) = shown.source(frame);
            let n = f.shown(time, before);
            let back = shown.frame_at(Time::from_secs_f64(f.shown[n]).unwrap());
            let (time, before) = shown.source(back);
            assert_eq!(f.shown(time, before), n, "{frame} -> {back}");
        }
    }
}

/// A dissolve shows frames before the clip's start: they are tracked too.
#[test]
fn the_frames_of_a_transition_are_tracked() {
    let dir = tm::scratch("track-lead");
    let path = |t: f64| [80.0 + 7.0 * t, 180.0, 1.0, 0.0];
    let f = film(&dir, "clip.mp4", Moving { thing: &path, frames: 60, ..Default::default() }, &camera());
    let plain = f.project(24, json!({"start": 1, "in": 1, "duration": 1}));
    let mut value = splice_model::migrate::export_reference(&plain);
    let clip = value["clips"][0].clone();
    let side = |id: &str, start: f64, more: Value| {
        with(clip.clone(), with(json!({"id": id, "start": start, "effects": null, "color": null}), more))
    };
    let dissolve = json!({"transition": "dissolve", "transitionDuration": 0.5, "transitionBefore": 0.25});
    value["clips"] =
        json!([side("before", 0.0, json!({})), with(clip.clone(), dissolve.clone()), side("after", 2.0, dissolve)]);
    let mut p = open(&value);
    let shown = Shown::of(&p, "c").unwrap().0;
    assert_eq!(shown.frames, (18, 54), "six frames before it, six after");
    let found = f.follow(&mut p, MASK, 24, Way::Both).unwrap();
    assert_eq!(found.frames, 36);
}

/// Where the window's middle is drawn at a frame, pixels of the file.
fn drawn(p: &Project, target: Target, frame: i64) -> [f64; 2] {
    let c = p.clip("c").unwrap();
    let m = target.of(c).unwrap();
    let plan = plan_frame(p, frame, Strictness::Monitor).unwrap();
    let l = plan.layers().next().unwrap();
    let pose = l.tracks.iter().find(|t| t.target == target).unwrap().drawn(None, 640.0 / 360.0);
    let at = pose.map([m.x.unwrap() / 100.0, m.y.unwrap() / 100.0], 640.0 / 360.0);
    [at[0] * 640.0 - 0.5, at[1] * 360.0 - 0.5]
}

/// A window that is moved goes on following from there; the track is taken up again, and a part of
/// it replaced, without a jump.
#[test]
fn it_can_be_put_right_by_hand() {
    let dir = tm::scratch("track-by-hand");
    let path = |t: f64| [100.0 + 7.0 * t, 180.0, 1.0, 0.02 * t];
    let f = film(&dir, "clip.mp4", Moving { thing: &path, frames: 60, ..Default::default() }, &camera());
    let mut p = f.project(0, json!({}));
    f.follow(&mut p, WINDOW, 0, Way::Forward).unwrap();
    let before = [10, 30, 50].map(|i| drawn(&p, WINDOW, i));
    // Half a radius to the right, by hand: so much further right in every frame.
    change(&mut p, |c| {
        let w = WINDOW.of_mut(c).unwrap();
        w.x = Some(w.x.unwrap() + 100.0 * 25.0 / 640.0);
    });
    let after = [10, 30, 50].map(|i| drawn(&p, WINDOW, i));
    for (a, b) in before.iter().zip(after) {
        assert!((b[0] - a[0] - 25.0).abs() < 0.01 && (b[1] - a[1]).abs() < 0.01, "{a:?} {b:?}");
    }
    // From frame 30 on again, with the window where it is now: nothing jumps, and the frames
    // before stay as they were.
    let was: Vec<_> = (0..=30).map(|i| drawn(&p, WINDOW, i)).collect();
    let found = f.follow(&mut p, WINDOW, 30, Way::Forward).unwrap();
    assert_eq!(found.frames, 30);
    for frame in [0, 10, 29, 30, 31, 45, 59] {
        let (at, is) = (drawn(&p, WINDOW, frame), f.at(frame as usize));
        assert!((at[0] - is[0] - 25.0).abs() < 7.0 && (at[1] - is[1]).abs() < 20.0, "{frame}: {at:?} on {is:?}");
        if let Some(was) = was.get(frame as usize) {
            assert!((at[0] - was[0]).hypot(at[1] - was[1]) < 0.02, "{frame}: {at:?} {was:?}");
        }
    }
    let step = |i: i64| drawn(&p, WINDOW, i)[0] - drawn(&p, WINDOW, i - 1)[0];
    assert!((step(30) - 7.0).abs() < 0.5 && (step(31) - 7.0).abs() < 1.0, "{} {}", step(30), step(31));
    // Its choices are kept, and only what is chosen is followed.
    change(&mut p, |c| WINDOW.of_mut(c).unwrap().track.as_mut().unwrap().rotation = Some(true));
    let found = f.follow(&mut p, WINDOW, 40, Way::Step(true)).unwrap();
    assert_eq!((found.track.scale, found.track.rotation), (None, Some(true)));
    let turned = |p: &Project| {
        let plan = plan_frame(p, 50, Strictness::Monitor).unwrap();
        plan.layers().next().unwrap().tracks[0].drawn(None, 16.0 / 9.0).rotation
    };
    assert!((turned(&p) - 1.0).abs() < 0.02, "{}", turned(&p));
    change(&mut p, |c| WINDOW.of_mut(c).unwrap().track.as_mut().unwrap().rotation = None);
    assert_eq!(turned(&p), 0.0);
}

/// What hides a thing goes with it, with the grade on and bypassed, on the monitor and in the export.
#[test]
fn a_tracked_cover_stays_on_the_thing_with_the_grade_bypassed() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("track-cover");
    let path = |t: f64| [120.0 + 14.0 * t, 180.0, 1.0, 0.0];
    let f = film(&dir, "clip.mp4", Moving { thing: &path, frames: 24, ..Default::default() }, &camera());
    for bypass in [false, true] {
        let color = json!({"exposure": 0.5, "grade": {"bypass": bypass},
            "secondaries": [{"id": 4, "window": f.window(0), "correction": {"mosaic": 25}}]});
        let mut p = f.project(0, json!({"effects": {}, "color": color}));
        f.follow(&mut p, WINDOW, 0, Way::Forward).unwrap();
        let mut bare = p.clone();
        change(&mut bare, |c| c.color.as_mut().unwrap().secondaries.as_mut().unwrap()[0].enabled = Some(false));
        let mut e = Engine::new(&gpu, EngineOptions::default());
        for (frame, strict) in [(0, Strictness::Export), (20, Strictness::Export), (20, Strictness::Monitor)] {
            let mut read = |p: &Project| {
                let tex = e.render_frame(&gpu, p, frame, 640, 360, strict).unwrap().0;
                splice_render::read_texture(&gpu, &tex).unwrap().2
            };
            let (covered, open) = (read(&p), read(&bare));
            let differs = |i: &usize| (0..3).any(|c| (covered[4 * i + c] - open[4 * i + c]).abs() > 0.02);
            let at: Vec<usize> = (0..640 * 360).filter(differs).collect();
            let mean = |of: &dyn Fn(usize) -> usize| at.iter().map(|i| of(*i) as f64).sum::<f64>() / at.len() as f64;
            let ([x, y, ..], got) = (f.at(frame as usize), [mean(&|i| i % 640), mean(&|i| i / 640)]);
            let what = format!("bypass {bypass}, frame {frame}, {strict:?}: {got:?} covered, the thing at {x}, {y}");
            assert!((got[0] - x).hypot(got[1] - y) < 5.0, "{what}");
        }
    }
}

/// A monitor that decodes a quarter of the picture draws a followed window where a whole one does,
/// also on a stabilised clip (whose movement is then in the small picture's pixels).
#[test]
fn a_reduced_picture_is_followed_as_the_whole_one() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("track-reduced");
    let mut f = film(&dir, "small.mp4", Moving { frames: 4, ..Default::default() }, &["-c:v", "mpeg4", "-q:v", "3"]);
    let big = dir.join("big.mov");
    let name = |p: &Path| p.to_string_lossy().into_owned();
    let scale = ["-vf", "scale=1920:1080,format=yuv422p10le", "-c:v", "prores_ks"];
    tm::ffmpeg(&[&["-i", &name(&f.path)], &scale[..], &[&name(&big)]].concat());
    f.path = big;
    let motion = Motion {
        version: stabilize::VERSION,
        file: FileIdentity::of(&f.path).unwrap(),
        width: 1920,
        height: 1080,
        turned: false,
        first: 0,
        source: [0.0, 0.17],
        offset: 0.0,
        steps: vec![[0.0; 3], [40.0, -30.0, 0.0], [-55.0, 20.0, 0.0], [35.0, 25.0, 0.0]],
        tripod: vec![[0.0; 3]; 4],
        shake: 1.0,
    };
    let (store, id) = (dir.join("store"), "0123456789abcdef0123456789abcdef");
    Store::new(&store).save(id, &motion).unwrap();
    for (what, effects) in [
        ("plain", json!({"masks": [f.window(0)]})),
        ("stabilised", json!({"masks": [f.window(0)], "stabilize": {"analysis": id, "smoothing": 12}})),
    ] {
        let mut p = f.project(0, json!({"effects": effects}));
        for target in [MASK, WINDOW] {
            set(&mut p, target, Some(f.still(0..4)));
        }
        let drawn = |halved: u8| {
            let options = EngineOptions { stabilize_store: Some(store.clone()), ..Default::default() };
            let mut e = Engine::new(&gpu, options);
            e.set_reduce(halved);
            let r = e.render_frame(&gpu, &p, 1, 480, 270, Strictness::Monitor).unwrap().2;
            let corners = r.placed[0].tracks.iter().map(|(_, a)| [a.apply(0.0, 0.0), a.apply(1.0, 1.0)]);
            corners.flatten().collect::<Vec<_>>()
        };
        let (whole, quarter) = (drawn(0), drawn(2));
        assert_eq!((whole.len(), quarter.len()), (4, 4), "{what}");
        // (Something moves it, or there is nothing to compare.)
        assert_eq!(whole[0].0.hypot(whole[0].1) > 1e-3, what == "stabilised", "{whole:?}");
        for (a, b) in whole.iter().zip(&quarter) {
            assert!((a.0 - b.0).hypot(a.1 - b.1) < 1e-6, "{what}: {whole:?}, {quarter:?}");
        }
    }
}

/// Another file under the clip: the track is of the first one, and is not drawn on the second.
#[test]
fn another_file_is_not_followed() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("track-relink");
    let path = |t: f64| [120.0 + 9.0 * t, 180.0, 1.0, 0.0];
    let still = |_: f64| [120.0, 180.0, 1.0, 0.0];
    let f = film(&dir, "one.mp4", Moving { thing: &path, frames: 24, ..Default::default() }, &camera());
    film(&dir, "two.mp4", Moving { thing: &still, frames: 24, ..Default::default() }, &camera());
    let copy = dir.join("moved elsewhere.mp4");
    std::fs::copy(&f.path, &copy).unwrap();
    let mut p = f.project(0, json!({}));
    f.follow(&mut p, WINDOW, 0, Way::Forward).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut place = |p: &Project, strict| {
        let r = e.render_frame(&gpu, p, 20, 640, 360, strict).map_err(|e| e.to_string())?.2;
        let said: Vec<String> = r.notices.iter().map(|n| n.to_string()).collect();
        let at = r.placed[0].tracks.first().map(|(_, a)| (a.apply(0.0, 0.0).0 * 640.0).round());
        Ok::<_, String>((at, said.iter().any(|s| s.contains("another file"))))
    };
    let link = |to: &Path| {
        let mut q = p.clone();
        let m = std::sync::Arc::make_mut(&mut q.media[0]);
        (m.path, m.src) = (Some(to.display().to_string()), to.display().to_string());
        q
    };
    for strict in [Strictness::Monitor, Strictness::Export] {
        assert_eq!(place(&p, strict), Ok((Some(180.0), false)));
        assert_eq!(place(&link(&copy), strict), Ok((Some(180.0), false)), "a copy is the same file");
    }
    let two = link(&dir.join("two.mp4"));
    assert_eq!(place(&two, Strictness::Monitor), Ok((None, true)));
    assert_eq!(place(&two, Strictness::Export), Err(track::OTHER_FILE.to_string()));
    // Tracked again it is the new file's, with the choices made before.
    let mut two = two;
    change(&mut two, |c| WINDOW.of_mut(c).unwrap().track.as_mut().unwrap().scale = Some(true));
    let job = track::prepare(&two, "c", WINDOW, 0, Way::Forward, None).unwrap();
    let found = track::run(&job, &dir.join("two.mp4"), None, &mut |_, _| Go::On).unwrap();
    assert_eq!((found.track.runs.len(), found.track.scale), (1, Some(true)));
    set(&mut two, WINDOW, Some(found.track));
    assert_eq!(place(&two, Strictness::Export), Ok((Some(0.0), false)));
    // Another one written over the copy: known by its name no longer.
    std::fs::copy(dir.join("two.mp4"), &copy).unwrap();
    assert_eq!(place(&link(&copy), Strictness::Monitor), Ok((None, true)), "it is another file now");
    // The monitor plays a proxy: whether it is the file that was tracked goes by the original. With
    // that gone, and only the project's own proxy there, the pictures are the ones that were tracked.
    let proxy = dir.join("two.mp4");
    let seen = |p: &Project, original: Option<&Path>| {
        let (made, original) = (proxy.clone(), original.map(Path::to_path_buf));
        let options = EngineOptions {
            resolver: Some(std::sync::Arc::new(move |_| Some(made.clone()))),
            originals: Some(std::sync::Arc::new(move |_| original.clone())),
            ..Default::default()
        };
        let r = Engine::new(&gpu, options).render_frame(&gpu, p, 20, 640, 360, Strictness::Monitor).unwrap().2;
        (r.placed[0].tracks.len(), r.notices.iter().any(|n| n.to_string().contains("another file")))
    };
    assert_eq!(seen(&p, Some(&f.path)), (1, false));
    assert_eq!(seen(&p, Some(&proxy)), (0, true));
    let mut gone = p.clone();
    let m = std::sync::Arc::make_mut(&mut gone.media[0]);
    (m.path, m.original_src) = (None, Some(dir.join("gone.mov").display().to_string()));
    m.src = proxy.display().to_string();
    assert_eq!(seen(&gone, Some(&proxy)), (1, false));
    assert_eq!(seen(&gone, None), (1, false));
}

/// Through a subclip and a multicam clip the file's own frames are tracked; inside a nested
/// sequence the track is drawn; what has no file of its own is refused with a sentence.
#[test]
fn wherever_the_picture_comes_from() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("track-from");
    let path = |t: f64| [120.0 + 7.0 * t, 180.0, 1.0, 0.0];
    let f = film(&dir, "clip.mp4", Moving { thing: &path, frames: 48, ..Default::default() }, &camera());
    let base = splice_model::migrate::export_reference(&f.project(12, json!({})));
    let with_media = |more: Value, clip: Value| {
        let mut v = base.clone();
        v["media"].as_array_mut().unwrap().push(more);
        v["clips"][0] = with(v["clips"][0].clone(), clip);
        v
    };
    let part = json!({"id": "s", "name": "part", "src": f.path, "path": f.path, "type": "video", "duration": 1.5,
        "parentMediaId": "m", "subclipIn": 0.5, "subclipOut": 2.0});
    let cameras = json!({"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 2.0,
        "multicam": {"angles": [{"mediaId": "m"}, {"mediaId": "m", "offset": 0.25}], "audioMode": "follow"}});
    // Both begin at the file's frame 12.
    for (what, more, clip) in [
        ("a subclip", part, json!({"mediaId": "s", "duration": 1.5})),
        ("an angle", cameras, json!({"mediaId": "mc", "in": 0.75, "duration": 1.25, "multicamAngle": 1})),
    ] {
        let mut p = open(&with_media(more, clip));
        let found = f.follow(&mut p, WINDOW, 0, Way::Forward).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(f.shown(found.range.0, false), 12, "{what}");
        assert!(f.error(&p, WINDOW, 12, 0..found.frames as i64)[0] < 0.4, "{what}");
    }
    // In a nest: tracked in its own sequence, drawn in the one that shows it.
    let mut child = f.project(12, json!({}));
    f.follow(&mut child, WINDOW, 12, Way::Both).unwrap();
    let nest = json!({"id": "n", "name": "nest", "src": "", "type": "video", "duration": 2, "nestedSequence": "child",
        "nestedProject": splice_model::migrate::export_reference(&child)});
    let outer = open(&with_media(nest, json!({"mediaId": "n", "effects": {}, "color": {}})));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for frame in [2, 40] {
        let mut read = |p: &Project| {
            let tex = e.render_frame(&gpu, p, frame, 640, 360, Strictness::Monitor).unwrap().0;
            splice_render::read_texture(&gpu, &tex).unwrap().2
        };
        let (inner, outer) = (read(&child), read(&outer));
        // (From black to white: a nest's frame holds only a little over white, whatever is in it.)
        let part = |v: &f32| v.clamp(0.0, 1.0);
        let off = inner.iter().zip(&outer).map(|(a, b)| (part(a) - part(b)).abs()).fold(0.0, f32::max);
        assert!(off < 0.02, "frame {frame}: {off}");
    }
    let refused = |p: &Project| track::prepare(p, "c", WINDOW, 3, Way::Forward, None).unwrap_err();
    let mut nested = outer.clone();
    change(&mut nested, |c| *c = f.project(0, json!({"mediaId": "m"})).clip("c").unwrap().as_ref().clone());
    change(&mut nested, |c| c.media_id = Some("n".into()));
    assert!(refused(&nested).contains("nested sequence"), "{}", refused(&nested));
    let off = json!({"id": "o", "name": "gone.mov", "src": "", "type": "video", "duration": 2, "offline": true});
    assert!(refused(&open(&with_media(off, json!({"mediaId": "o"})))).contains("offline"));
    let still =
        json!({"id": "i", "name": "still.png", "src": "still.png", "type": "video", "still": true, "duration": 2});
    assert!(refused(&open(&with_media(still, json!({"mediaId": "i"})))).contains("Only a clip of a video file"));
}

#[test]
fn it_can_be_stopped_and_cancelled() {
    let dir = tm::scratch("track-stop");
    let path = |t: f64| [100.0 + 7.0 * t, 180.0, 1.0, 0.0];
    let f = film(&dir, "clip.mp4", Moving { thing: &path, frames: 48, ..Default::default() }, &camera());
    let p = f.project(20, json!({}));
    let job = track::prepare(&p, "c", MASK, 20, Way::Both, None).unwrap();
    let until = |n: usize, word: Go| {
        let mut most = 0;
        let r = track::run(&job, &f.path, None, &mut |done, of| {
            assert_eq!(of, 47);
            assert!(done >= most, "progress goes on: {done} after {most}");
            most = done;
            if done >= n { word } else { Go::On }
        });
        r.map(|f| f.frames)
    };
    assert_eq!(until(10, Go::Stop), Ok(11), "what was followed is kept");
    assert_eq!(until(35, Go::Stop), Ok(36), "going back too");
    assert_eq!(until(0, Go::Stop), Err(track::CANCELLED.into()));
    // Said once: on the way forward it is meant for the way back too.
    for (at, frames) in [(10, 11), (35, 36)] {
        let mut said = false;
        let once = &mut |done: usize, _: usize| match !said && done >= at {
            true => {
                said = true;
                Go::Stop
            }
            false => Go::On,
        };
        let found = track::run(&job, &f.path, None, once).unwrap();
        let on = (at < 27).then_some(Ended::Stopped);
        assert_eq!((found.frames, found.back, found.on), (frames, Some(Ended::Stopped), on));
    }
    assert_eq!(until(10, Go::Cancel), Err(track::CANCELLED.into()));
    assert_eq!(until(99, Go::Cancel), Ok(48));
    let on = track::prepare(&p, "c", MASK, 20, Way::Forward, None).unwrap();
    let cancel = &mut |done, _| if done >= 10 { Go::Cancel } else { Go::On };
    assert_eq!(track::run(&on, &f.path, None, cancel).unwrap_err(), track::CANCELLED);
    // In the background.
    let wait = |t: &track::Tracking| loop {
        if let Some(r) = t.take() {
            return r.map(|f| f.frames);
        }
        std::thread::yield_now();
    };
    let t = track::Tracking::start(job.clone(), f.path.clone(), None).unwrap();
    assert_eq!(wait(&t), Ok(48));
    assert_eq!(t.progress(), 1.0);
    let t = track::Tracking::start(job.clone(), f.path.clone(), None).unwrap();
    t.cancel();
    t.stop();
    assert_eq!(wait(&t), Err(track::CANCELLED.into()));
    let t = track::Tracking::start(job, dir.join("no such file.mp4"), None).unwrap();
    assert!(wait(&t).unwrap_err().contains("no such file.mp4"));
}

/// More frames back than are held at once: each group is followed from where the one after it
/// ended.
#[test]
fn far_back_it_is_the_same_as_on() {
    let dir = tm::scratch("track-far-back");
    let path = |t: f64| {
        let [x, y] = hand(t);
        [100.0 + 4.0 * t + x, 180.0 + y, 1.0 + 0.004 * t, 0.012 * t]
    };
    let scene = || Moving { thing: &path, frames: 40, ..Default::default() };
    // A keyframe every second, one only, and nothing else.
    let mut one = camera();
    *one.last_mut().unwrap() = "250";
    let intra = vec!["-c:v", "ffv1", "-pix_fmt", "yuv420p"];
    for (name, codec) in [("groups.mp4", camera()), ("one.mp4", one), ("intra.mkv", intra)] {
        let f = film(&dir, name, scene(), &codec);
        let p = f.project(39, json!({}));
        let job = track::prepare(&p, "c", MASK, 39, Way::Backward, None).unwrap();
        let follow = |held| {
            let found = track::run(&job.clone().holding(held), &f.path, None, &mut |_, _| Go::On).unwrap();
            assert_eq!((found.frames, found.back.clone()), (40, None), "{name}");
            found.track
        };
        let few = follow(0);
        if name == "groups.mp4" {
            assert_eq!(few, follow(usize::MAX), "{name}");
        }
        let mut p = p;
        set(&mut p, MASK, Some(few));
        let worst = f.error(&p, MASK, 39, 0..40);
        println!("{name}: {worst:.4?}");
        assert!(worst[0] < 0.8 && worst[1] < 0.02 && worst[2] < 0.02, "{name}: {worst:?}");
    }
}

/// A frame that cannot be read ends it there, and what was followed is kept.
#[test]
fn a_damaged_frame_ends_it_and_is_said() {
    let dir = tm::scratch("track-damaged");
    let path = |t: f64| [100.0 + 7.0 * t, 180.0, 1.0, 0.0];
    let codec = ["-c:v", "prores_ks", "-profile:v", "0", "-pix_fmt", "yuv422p10le"];
    let f = film(&dir, "clip.mov", Moving { thing: &path, frames: 48, ..Default::default() }, &codec);
    // Frame 24's header: its size, and all after it.
    let probe = std::process::Command::new(tm::ffprobe_program())
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pos", "-of", "csv=p=0"])
        .arg(&f.path)
        .output()
        .unwrap();
    let places: Vec<usize> =
        String::from_utf8_lossy(&probe.stdout).lines().filter_map(|l| l.trim().parse().ok()).collect();
    let mut bytes = std::fs::read(&f.path).unwrap();
    bytes[places[24] + 8..places[24] + 28].fill(0xff);
    std::fs::write(&f.path, &bytes).unwrap();
    // (From where, which way; the first and last frame followed.)
    for (from, way, (first, last)) in [(10, Way::Forward, (10, 23)), (6, Way::Both, (0, 23)), (40, Way::Both, (25, 47))]
    {
        let mut p = f.project(from as usize, json!({}));
        let job = track::prepare(&p, "c", MASK, from, way, None).unwrap().holding(0);
        let found = track::run(&job, &f.path, None, &mut |_, _| Go::On).unwrap();
        let is = (f.shown(found.range.0, false), f.shown(found.range.1, false));
        assert_eq!((is, found.frames), ((first, last), last - first + 1), "from {from}, {way:?}");
        let (bad, good) = if last == 23 { (&found.on, &found.back) } else { (&found.back, &found.on) };
        assert!(matches!(bad, Some(Ended::Unread(e)) if !e.is_empty()), "{bad:?}");
        assert_eq!(good, &None);
        set(&mut p, MASK, Some(found.track));
        let worst = f.error(&p, MASK, from as usize, first as i64..last as i64 + 1);
        assert!(worst[0] < 0.6, "from {from}, {way:?}: {worst:?}");
    }
    // An old track is not left behind it.
    let mut p = f.project(5, json!({}));
    set(&mut p, MASK, Some(f.still(0..48)));
    let found = f.follow(&mut p, MASK, 5, Way::Forward).unwrap();
    assert_eq!((f.spans(&found.track), found.gone), (vec![(0, 23)], 24));
    // Next to it, the way it is.
    for (from, way) in [(23, Way::Forward), (25, Way::Backward), (23, Way::Step(true))] {
        let mut p = f.project(from as usize, json!({}));
        let e = f.follow(&mut p, MASK, from, way).unwrap_err();
        assert!(e.contains("clip.mov"), "{e}");
    }
}

/// Where a new track loses the thing the old one is not left behind it as if it were right;
/// stopped by the user, or up to the marks, it is.
#[test]
fn an_old_track_does_not_go_on_where_the_thing_was_lost() {
    let dir = tm::scratch("track-old");
    // A post hides it from frame 16 on, for good.
    let post = |t: f64| if t >= 16.0 { 640.0 } else { 0.0 };
    let still = |_: f64| [320.0, 180.0, 1.0, 0.0];
    let scene = Moving { thing: &still, cover: &post, frames: 40, ..Default::default() };
    let f = film(&dir, "clip.mp4", scene, &camera());
    // Wrong all the way: it goes off to the right.
    let sample = |i: usize| splice_model::track::Sample {
        time: splice_model::track::micros(Time::from_secs_f64(f.shown[i]).unwrap()),
        at: [0.5 + 0.004 * i as f64, 0.5],
        scale: 1.0,
        rotation: 0.0,
    };
    let old = |parts: &[std::ops::Range<usize>]| Track {
        file: track::print(&f.path).unwrap(),
        scale: None,
        rotation: None,
        runs: parts
            .iter()
            .map(|r| splice_model::track::Run {
                anchor: [0.5; 2],
                path: splice_model::track::Samples::new(&r.clone().map(sample).collect::<Vec<_>>()).unwrap(),
            })
            .collect(),
        moved: None,
        id: None,
        extra: Default::default(),
    };
    let spans = |t: &Track| f.spans(t);
    let whole = || old(std::slice::from_ref(&(0..40)));
    for (what, was, within, stop, are, gone) in [
        ("lost", whole(), None, false, vec![(0, 15)], 24),
        ("a part for itself", old(&[0..24, 30..40]), None, false, vec![(0, 15), (30, 39)], 8),
        ("begins where it is lost", old(std::slice::from_ref(&(16..40))), None, false, vec![(5, 15)], 24),
        ("up to the Out point", whole(), Some((3, 30)), false, vec![(0, 15), (30, 39)], 14),
        ("an Out point past the end", whole(), Some((3, 500)), false, vec![(0, 15)], 24),
        ("stopped", whole(), None, true, vec![(0, 39)], 0),
    ] {
        // (A clip of its first second only: what the file has beyond goes too.)
        let short = within.is_some_and(|w| w.1 > 40);
        let mut p = f.project(0, if short { json!({"duration": 1.0}) } else { json!({}) });
        set(&mut p, MASK, Some(was));
        // (The mask is where the thing is at frame 5.)
        let off = drawn(&p, MASK, 5)[0] - 320.0;
        change(&mut p, |c| {
            let m = MASK.of_mut(c).unwrap();
            m.x = Some(m.x.unwrap() - off / 6.4);
        });
        let job = track::prepare(&p, "c", MASK, 5, Way::Forward, within).unwrap();
        let word = &mut |done, _| if stop && done == 4 { Go::Stop } else { Go::On };
        let found = track::run(&job, &f.path, None, word).unwrap();
        assert_eq!((spans(&found.track), found.gone), (are, gone), "{what}");
        let ended = if stop { Ended::Stopped } else { Ended::Lost(Lost::Covered) };
        assert_eq!((found.back, found.on), (None, Some(ended)), "{what}");
        set(&mut p, MASK, Some(found.track));
        for frame in 5..if stop { 10 } else { 16 } {
            assert!((drawn(&p, MASK, frame)[0] - 320.0).abs() < 1.0, "{what}: frame {frame}");
        }
    }
    // Lost at once: nothing is found, and nothing of the old one is to be changed.
    let mut p = f.project(0, json!({}));
    set(&mut p, MASK, Some(whole()));
    assert!(f.follow(&mut p, MASK, 15, Way::Forward).is_err());
}

/// Dragged back onto the thing at one frame, made larger and turned, and tracked on from there:
/// what is on the other side of that frame is drawn as it was before the drag.
#[test]
fn put_right_at_a_frame_the_part_before_it_stays() {
    let dir = tm::scratch("track-put-right");
    let path = |t: f64| [100.0 + 7.0 * t, 180.0, 1.0 + 0.004 * t, 0.02 * t];
    let f = film(&dir, "clip.mp4", Moving { thing: &path, frames: 30, ..Default::default() }, &camera());
    for flags in [Some(true), None] {
        let mut p = f.project(0, json!({}));
        let mut found = f.follow(&mut p, MASK, 0, Way::Forward).unwrap();
        (found.track.scale, found.track.rotation) = (flags, flags);
        set(&mut p, MASK, Some(found.track));
        // What is drawn: the middle, the width and the angle.
        let is = |p: &Project, frame: i64| {
            let plan = plan_frame(p, frame, Strictness::Monitor).unwrap();
            let pose =
                plan.layers().next().unwrap().tracks.iter().find(|t| t.target == MASK).unwrap().drawn(None, 16.0 / 9.0);
            let m = MASK.of(p.clip("c").unwrap()).unwrap();
            let [x, y] = drawn(p, MASK, frame);
            [x, y, m.width.unwrap() * 6.4 * pose.scale, m.rotation.unwrap_or(0.0).to_radians() + pose.rotation]
        };
        let was: Vec<_> = (0..30).map(|i| is(&p, i)).collect();
        by_hand(&mut p, 15, |c| {
            let m = MASK.of_mut(c).unwrap();
            (m.x, m.y) = (Some(m.x.unwrap() + 3.0), Some(m.y.unwrap() - 4.0));
            (m.width, m.height) = (Some(m.width.unwrap() * 1.2), Some(m.height.unwrap() * 1.2));
            m.rotation = Some(25.0);
        });
        let put = is(&p, 15);
        for (way, within, stay) in [
            (Way::Forward, None, 0..15),
            (Way::Backward, None, 16..30),
            (Way::Both, Some((10, 21)), 0..10),
            (Way::Both, Some((10, 21)), 21..30),
        ] {
            let mut p = p.clone();
            let job = track::prepare(&p, "c", MASK, 15, way, within).unwrap();
            let found = track::run(&job, &f.path, None, &mut |_, _| Go::On).unwrap();
            assert_eq!((found.back, found.on, found.gone), (None, None, 0));
            set(&mut p, MASK, Some(found.track));
            let near = |a: [f64; 4], b: [f64; 4], by: f64| {
                (a[0] - b[0]).hypot(a[1] - b[1]) < by && (a[2] / b[2] - 1.0).abs() < 0.01 && (a[3] - b[3]).abs() < 0.01
            };
            for frame in stay {
                // (The size of a mask that follows the place only is its own, in all frames.)
                let mut old = was[frame as usize];
                if flags.is_none() {
                    (old[2], old[3]) = (put[2], put[3]);
                }
                assert!(near(is(&p, frame), old, 0.05), "{way:?}, {frame}: {:?}, not {old:?}", is(&p, frame));
            }
            assert!(near(is(&p, 15), put, 0.05), "{way:?}: {:?}, not {put:?}", is(&p, 15));
        }
    }
}

/// Only between In and Out, in clips that play either way and at other speeds: put right there and
/// tracked both ways, no frame outside changes that does not show the same picture as one inside.
#[test]
fn nothing_outside_the_marks_changes() {
    let dir = tm::scratch("track-outside");
    let still = |_: f64| [320.0, 180.0, 1.0, 0.0];
    let f = film(&dir, "clip.mp4", Moving { thing: &still, frames: 60, ..Default::default() }, &camera());
    for (more, frame, marks) in [
        (json!({}), 25, (15, 36)),
        (json!({"reverse": true}), 35, (25, 46)),
        (json!({"reverse": true, "speed": 2, "duration": 1.25}), 17, (12, 24)),
        (json!({"reverse": true, "speed": 0.5, "duration": 5}), 80, (60, 101)),
        (json!({"speed": 0.5, "duration": 5}), 80, (60, 101)),
    ] {
        let mut p = f.project(0, more.clone());
        // An old track that goes off to the right.
        let mut old = f.still(0..60);
        let list: Vec<_> = old.runs[0].path.list().to_vec();
        let of = |(i, s): (usize, &splice_model::track::Sample)| splice_model::track::Sample {
            at: [0.5 + 0.002 * i as f64, 0.5],
            ..*s
        };
        old.runs[0].path =
            splice_model::track::Samples::new(&list.iter().enumerate().map(of).collect::<Vec<_>>()).unwrap();
        set(&mut p, MASK, Some(old));
        let shown = Shown::of(&p, "c").unwrap().0;
        let file = |i: i64| {
            let (time, before) = shown.source(i);
            f.shown(time, before)
        };
        let is = |p: &Project| -> Vec<f64> { frames(p).map(|i| drawn(p, MASK, i)[0]).collect() };
        let was = is(&p);
        by_hand(&mut p, frame, |c| {
            let m = MASK.of_mut(c).unwrap();
            m.x = Some(m.x.unwrap() - (was[frame as usize] - 320.0) / 6.4);
        });
        let job = track::prepare(&p, "c", MASK, frame, Way::Both, Some(marks)).unwrap();
        // All of it, and stopped soon.
        for stop in [usize::MAX, 3] {
            let mut p = p.clone();
            let word = &mut |done, _| if done >= stop { Go::Stop } else { Go::On };
            let found = track::run(&job, &f.path, None, word).unwrap();
            assert_eq!(found.gone, 0);
            set(&mut p, MASK, Some(found.track));
            let now = is(&p);
            let inside: Vec<usize> = (marks.0..marks.1).map(file).collect();
            for i in frames(&p) {
                let by = (now[i as usize] - was[i as usize]).abs();
                if !inside.contains(&file(i)) {
                    assert!(by < 0.05, "{more}, stop {stop}: frame {i} moved by {by:.1} px");
                } else if stop > 60 {
                    assert!((now[i as usize] - 320.0).abs() < 1.0, "{more}: frame {i} at {}", now[i as usize]);
                } else {
                    // (The old track goes on from where it was stopped, up to the marks.)
                    assert!(by > 10.0, "{more}, stopped: frame {i} is left where it was");
                }
            }
        }
    }
}

/// A mask that is switched off, or whose clip's effects are bypassed, draws nothing, so what it
/// was tracked in does not stop an export; a mask that is drawn still does.
#[test]
fn a_mask_that_is_not_drawn_does_not_refuse_an_export_for_its_file() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("track-off");
    let path = |t: f64| [120.0 + 9.0 * t, 180.0, 1.0, 0.0];
    let still = |_: f64| [120.0, 180.0, 1.0, 0.0];
    let f = film(&dir, "one.mp4", Moving { thing: &path, frames: 24, ..Default::default() }, &camera());
    film(&dir, "two.mp4", Moving { thing: &still, frames: 24, ..Default::default() }, &camera());
    let mut p = f.project(0, json!({}));
    f.follow(&mut p, MASK, 0, Way::Forward).unwrap();
    // The file under the clip is another one than the mask was tracked in.
    let m = std::sync::Arc::make_mut(&mut p.media[0]);
    let two = dir.join("two.mp4").display().to_string();
    (m.path, m.src) = (Some(two.clone()), two);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut export =
        |p: &Project| e.render_frame(&gpu, p, 20, 640, 360, Strictness::Export).map(|_| ()).map_err(|e| e.to_string());
    assert_eq!(export(&p), Err(track::OTHER_FILE.to_string()), "drawn: refused");
    let mut off = p.clone();
    change(&mut off, |c| c.effects.as_mut().unwrap().masks.as_mut().unwrap()[0].enabled = Some(false));
    assert_eq!(export(&off), Ok(()), "switched off");
    let mut bypassed = p.clone();
    change(&mut bypassed, |c| c.effects.as_mut().unwrap().bypass = Some(true));
    assert_eq!(export(&bypassed), Ok(()), "effects bypassed");
    // The window of a correction the same way, though the window itself is on.
    let two = p.media[0].clone();
    let mut w = f.project(0, json!({}));
    f.follow(&mut w, WINDOW, 0, Way::Forward).unwrap();
    w.media[0] = two;
    assert_eq!(export(&w), Err(track::OTHER_FILE.to_string()), "a correction that is drawn");
    let with = |f: &dyn Fn(&mut splice_model::secondary::Secondary)| {
        let mut q = w.clone();
        change(&mut q, |c| f(&mut c.color.as_mut().unwrap().secondaries.as_mut().unwrap()[0]));
        q
    };
    assert_eq!(export(&with(&|s| s.enabled = Some(false))), Ok(()), "a correction switched off");
    assert_eq!(export(&with(&|s| s.correction = None)), Ok(()), "a correction that changes nothing");
    // A bypassed grade: its look is not drawn, what it hides is.
    let grade = |hides: bool| {
        let mut q = w.clone();
        change(&mut q, |c| {
            let color = c.color.as_mut().unwrap();
            color.grade.get_or_insert_default().bypass = Some(true);
            color.secondaries.as_mut().unwrap()[0].correction.as_mut().unwrap().mosaic = hides.then_some(10.0);
        });
        q
    };
    assert_eq!(export(&grade(false)), Ok(()), "a correction of a bypassed grade");
    assert_eq!(export(&grade(true)), Err(track::OTHER_FILE.to_string()), "a bypassed grade hides all the same");
}

/// A mask tracked in the file that was under the clip before stays where it is, with one notice; a
/// window tracked in the file there now follows it all the same.
#[test]
fn a_track_of_another_file_does_not_stop_the_clips_other_tracks() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("track-one-of-two");
    let path = |t: f64| [120.0 + 9.0 * t, 180.0, 1.0, 0.0];
    let slow = |t: f64| [120.0 + 4.0 * t, 180.0, 1.0, 0.0];
    let f = film(&dir, "one.mp4", Moving { thing: &path, frames: 24, ..Default::default() }, &camera());
    let g = film(&dir, "two.mp4", Moving { thing: &slow, frames: 24, ..Default::default() }, &camera());
    let mut p = f.project(0, json!({}));
    f.follow(&mut p, MASK, 0, Way::Forward).unwrap();
    let mut on = g.project(0, json!({}));
    g.follow(&mut on, WINDOW, 0, Way::Forward).unwrap();
    let mut stale = None;
    change(&mut p, |c| stale = MASK.of_mut(c).unwrap().track.clone());
    set(&mut on, MASK, stale);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let r = e.render_frame(&gpu, &on, 20, 640, 360, Strictness::Monitor).unwrap().2;
    let moved: Vec<_> = r.placed[0].tracks.iter().map(|(t, a)| (*t, (a.apply(0.0, 0.0).0 * 640.0).round())).collect();
    assert_eq!(moved, [(WINDOW, 80.0)]);
    assert_eq!(r.notices.iter().filter(|n| n.to_string().contains(track::OTHER_FILE)).count(), 1);
}

/// A proxy that was refused for climbing out of the media root is no proxy: the original is the
/// file the pictures are of.
#[test]
fn an_original_is_the_file_when_its_proxy_was_refused() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("track-refused-proxy");
    let path = |t: f64| [120.0 + 9.0 * t, 180.0, 1.0, 0.0];
    let still = |_: f64| [120.0, 180.0, 1.0, 0.0];
    let f = film(&dir, "one.mp4", Moving { thing: &path, frames: 24, ..Default::default() }, &camera());
    film(&dir, "two.mp4", Moving { thing: &still, frames: 24, ..Default::default() }, &camera());
    let mut p = f.project(0, json!({}));
    f.follow(&mut p, MASK, 0, Way::Forward).unwrap();
    let m = std::sync::Arc::make_mut(&mut p.media[0]);
    m.path = None;
    m.original_src = Some(dir.join("two.mp4").display().to_string());
    m.src = "/media/../escaped_proxy.mp4".into();
    let root = dir.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let options = EngineOptions { media_root: Some(root), ..Default::default() };
    let drawn = Engine::new(&gpu, options).render_frame(&gpu, &p, 20, 640, 360, Strictness::Export);
    assert_eq!(drawn.map(|_| ()).map_err(|e| e.to_string()), Err(track::OTHER_FILE.to_string()));
}

/// A file whose pictures change size part-way is followed up to there, with a sentence.
#[test]
fn a_picture_that_changes_size_in_the_file_ends_the_track_there() {
    let dir = tm::scratch("track-size");
    let piece = |i: usize, size: &str| {
        let path = dir.join(format!("{i}.ts"));
        tm::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size={size}:rate=24:duration=0.5"),
            "-c:v",
            "mpeg2video",
            "-q:v",
            "4",
            "-f",
            "mpegts",
            &path.display().to_string(),
        ]);
        std::fs::read(path).unwrap()
    };
    let both = dir.join("both.ts");
    std::fs::write(&both, [piece(0, "1280x720"), piece(1, "320x180")].concat()).unwrap();
    let p = open(&json!({"name": "s", "width": 1280, "height": 720, "fps": RATE,
        "media": [{"id": "m", "name": "m", "src": both, "path": both, "type": "video", "duration": 1}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
                   "effects": {"masks": [{"shape": "ellipse", "x": 30, "y": 30, "width": 40, "height": 40}]}}]}));
    let job = track::prepare(&p, "c", MASK, 0, Way::Forward, None).unwrap();
    let found = track::run(&job, &both, None, &mut |_, _| Go::On);
    let said = match found {
        Ok(f) => format!("{:?}", f.on),
        Err(e) => e,
    };
    assert!(said.contains("changes size"), "{said}");
}
