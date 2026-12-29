//! Pictures, titles and masks that go along with another clip's track: where they are drawn, by
//! the pixels, against the same movement worked out here.

mod common;
#[path = "common/nested.rs"]
mod nested;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::follow::{AWAY, Files, baked, still, thing_at};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions, track};
use splice_model::edit::ops::{Ctx, delete_clips, split};
use splice_model::edit::{Ids, commit};
use splice_model::follow::{Follow, set_of};
use splice_model::schema::Clip;
use splice_model::track::{Run, Sample, Samples, Target, Track};
use splice_model::{Project, Time, ValidProject};
use splice_render::Gpu;
use splice_testmedia as tm;

/// The sequence, and the tracked film's pictures: another shape, so that they are fitted.
const W: f64 = 640.0;
const H: f64 = 360.0;
const FILM: (f64, f64) = (320.0, 240.0);
const FRAMES: usize = 72;
const MASK: Target = Target::Mask(0);

/// Where the thing is in the film's picture (its pixels), its size and its turn (radians).
fn is(i: f64) -> [f64; 4] {
    [110.0 + 1.3 * i, 100.0 + 25.0 * (i * 0.11).sin(), 1.0 + 0.008 * i, 0.012 * i]
}

/// The track that says so, of a mask drawn on it at the film's first frame.
fn known(path: &Path, off: f64) -> Track {
    let sample = |i: usize| {
        let [x, y, scale, rotation] = is(i as f64);
        let time = splice_model::track::micros(Time::from_secs_f64(i as f64 / 24.0).unwrap());
        Sample { time, at: [(x + off) / FILM.0, y / FILM.1], scale, rotation }
    };
    let path_of = Samples::new(&(0..FRAMES).map(sample).collect::<Vec<_>>()).unwrap();
    let runs = vec![Run { anchor: [is(0.0)[0] / FILM.0, is(0.0)[1] / FILM.1], path: path_of }];
    let file = track::print(path).unwrap();
    Track { file, scale: Some(true), rotation: None, runs, moved: None, id: None, extra: Default::default() }
}

struct Set {
    dir: PathBuf,
    film: PathBuf,
}

impl Set {
    fn new(name: &str) -> Set {
        let dir = tm::scratch(name);
        let (film, bar) = (dir.join("film.mkv"), dir.join("bar.png"));
        let (w, h) = FILM;
        let black = format!("color=black:s={w}x{h}:r=24:d=3");
        tm::ffmpeg(&["-f", "lavfi", "-i", &black, "-c:v", "ffv1", film.to_str().unwrap()]);
        // A red bar, 80 by 20, in the middle of a picture that is clear otherwise.
        let bar_of = format!(
            "nullsrc=s={W}x{H}:d=1,format=rgba,geq=r=255:g=0:b=0:a='255*lte(abs(X+.5-{W}/2),40)*lte(abs(Y+.5-{H}/2),10)'"
        );
        tm::ffmpeg(&["-f", "lavfi", "-i", &bar_of, "-frames:v", "1", bar.to_str().unwrap()]);
        Set { dir, film }
    }

    /// The film for two seconds from its half second on, and the bar over all of it.
    fn project(&self, film: Value, bar: Value) -> Project {
        let with = |mut a: Value, b: Value| {
            a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
            a
        };
        let [x, y, ..] = is(0.0);
        let mask = json!({"shape": "ellipse", "x": x / FILM.0 * 100.0, "y": y / FILM.1 * 100.0,
            "width": 15, "height": 20, "enabled": false});
        let camera = json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0.5,
            "effects": {"masks": [mask]}});
        let title = json!({"id": "t", "mediaId": "b", "type": "video", "track": 2, "start": 0, "duration": 2, "in": 0,
            "transform": {"x": 5, "y": -10}});
        let p = json!({"name": "s", "width": W, "height": H, "fps": 24, "media": [
                {"id": "m", "name": "m", "src": self.film, "path": self.film, "type": "video", "duration": 3},
                {"id": "b", "name": "b", "src": self.dir.join("bar.png"), "path": self.dir.join("bar.png"),
                 "type": "video", "still": true, "duration": 5},
                {"id": "a", "name": "a", "src": "", "type": "video", "adjustment": true, "duration": 5}],
            "clips": [with(camera, film), with(title, bar)]});
        let mut p = splice_model::migrate::open_any(&p.to_string()).expect("the project opens").project;
        let track = known(&self.film, 0.0);
        change(&mut p, "c", |c| MASK.of_mut(c).unwrap().track = Some(track));
        p
    }
}

fn change(p: &mut Project, id: &str, f: impl FnOnce(&mut Clip)) {
    let i = p.clips.position(id).unwrap();
    f(&mut p.clips.make_mut(i));
}

fn find(m: &splice_model::schema::Media) -> Option<PathBuf> {
    m.path.as_ref().map(PathBuf::from)
}

/// Joins `what` of clip `id` to the thing at timeline frame `frame`.
fn join(p: &mut Project, id: &str, what: Option<Target>, frame: i64, how: (bool, bool)) {
    let home = splice_model::follow::Thing { at: [0.0; 2], size: 1.0, turn: 0.0 };
    let mut f = Follow::of("c".into(), MASK, home, how.0, how.1);
    f.join(thing_at(p, &f, frame, &mut Files::new(&find, None)).expect("is somewhere"));
    change(p, id, |c| set_of(c, what, Some(f)));
}

/// What is red in a frame: its middle (pixels of the sequence), its length and its turn (degrees).
#[track_caller]
fn red(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64, strict: Strictness) -> [f64; 4] {
    let tex = e.render_frame(gpu, p, frame, W as u32, H as u32, strict).expect("renders").0;
    let (w, _, px) = splice_render::read_texture(gpu, &tex).expect("reads");
    let (mut n, mut sx, mut sy, mut xx, mut xy, mut yy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for (i, c) in px.as_chunks::<4>().0.iter().enumerate() {
        let v = f64::from(c[0]);
        let (x, y) = ((i as u32 % w) as f64 + 0.5, (i as u32 / w) as f64 + 0.5);
        n += v;
        sx += v * x;
        sy += v * y;
        xx += v * x * x;
        xy += v * x * y;
        yy += v * y * y;
    }
    assert!(n > 10.0, "nothing is red at frame {frame}");
    let (x, y) = (sx / n, sy / n);
    let (a, b, c) = (xx / n - x * x, xy / n - x * y, yy / n - y * y);
    let long = (a + c) / 2.0 + (((a - c) / 2.0).powi(2) + b * b).sqrt();
    [x, y, (long * 12.0).sqrt(), 0.5 * (2.0 * b).atan2(a - c).to_degrees()]
}

/// What the monitor says of the frame.
fn said(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> Vec<String> {
    let r = e.render_frame(gpu, p, frame, W as u32, H as u32, Strictness::Monitor).expect("renders").2;
    r.notices.into_iter().map(|n| n.kind.text()).collect()
}

/// The thing on the frame while film frame `i` is shown, the clip scaled by `s` and moved by `by`.
fn on_frame(i: f64, s: f64, by: [f64; 2]) -> [f64; 2] {
    let [x, y, ..] = is(i);
    let k = H / FILM.1;
    let left = (W - FILM.0 * k) / 2.0;
    [W / 2.0 + (left + x * k - W / 2.0) * s + by[0], H / 2.0 + (y * k - H / 2.0) * s + by[1]]
}

/// Where the bar is, joined at film frame `home` to a thing that lies so: its own place is 5 % to
/// the right and 10 % up.
fn wants(i: f64, home: f64, s: f64, by: [f64; 2], how: (bool, bool)) -> [f64; 4] {
    let (a, b) = (on_frame(home, s, by), on_frame(i, s, by));
    let own = [W * 0.55, H * 0.4];
    let grown = if how.0 { is(i)[2] / is(home)[2] } else { 1.0 };
    let turn = if how.1 { is(i)[3] - is(home)[3] } else { 0.0 };
    let (sin, cos) = turn.sin_cos();
    let (dx, dy) = (own[0] - a[0], own[1] - a[1]);
    let at = [b[0] + grown * (cos * dx - sin * dy), b[1] + grown * (sin * dx + cos * dy)];
    [at[0], at[1], 80.0 * grown, turn.to_degrees()]
}

#[track_caller]
fn near(got: [f64; 4], want: [f64; 4], what: &str) {
    let most = [0.15, 0.15, 0.7, 0.35];
    let off: Vec<f64> = got.iter().zip(want).map(|(g, w)| (g - w).abs()).collect();
    assert!(off.iter().zip(most).all(|(o, m)| *o <= m), "{what}: {got:.2?}, not {want:.2?}");
}

#[test]
fn a_picture_goes_along_with_its_place_size_and_turn_on_the_monitor_and_in_an_export() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("follow-picture");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for how in [(false, false), (true, false), (true, true)] {
        let mut p = set.project(json!({}), json!({}));
        join(&mut p, "t", None, 10, how);
        for frame in [0, 10, 23, 47] {
            for strict in [Strictness::Monitor, Strictness::Export] {
                let got = red(&mut e, &gpu, &p, frame, strict);
                near(got, wants(frame as f64 + 12.0, 22.0, 1.0, [0.0; 2], how), &format!("{how:?} frame {frame}"));
            }
        }
    }
}

/// The track is corrected, and its clip slipped, sped up, played backwards, moved and scaled, cut in
/// two: what follows goes with it, and nothing of its own is changed.
#[test]
fn it_goes_on_following_when_the_track_or_its_clip_is_changed() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("follow-changes");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let all = (true, true);
    let mut p = set.project(json!({}), json!({}));
    join(&mut p, "t", None, 10, all);
    let home = on_frame(22.0, 1.0, [0.0; 2]);
    let film = [0.0; 2];

    let mut q = p.clone();
    let track = known(&set.film, 20.0);
    change(&mut q, "c", |c| MASK.of_mut(c).unwrap().track = Some(track));
    let mut want = wants(42.0, 22.0, 1.0, film, all);
    want[0] += 20.0 * H / FILM.1;
    near(red(&mut e, &gpu, &q, 30, Strictness::Monitor), want, "corrected");

    let mut q = p.clone();
    change(&mut q, "c", |c| c.source_in = Time::from_secs_f64(0.25).unwrap());
    near(red(&mut e, &gpu, &q, 30, Strictness::Monitor), wants(36.0, 22.0, 1.0, film, all), "slipped");

    let mut q = p.clone();
    change(&mut q, "c", |c| (c.speed, c.source_in) = (Some(1.5), Time::ZERO));
    near(red(&mut e, &gpu, &q, 30, Strictness::Monitor), wants(45.0, 22.0, 1.0, film, all), "sped up");

    let mut q = p.clone();
    change(&mut q, "c", |c| c.reverse = Some(true));
    near(red(&mut e, &gpu, &q, 30, Strictness::Monitor), wants(29.0, 22.0, 1.0, film, all), "backwards");

    // Half as large and moved to the left: joined where it was, so it grows less and goes there.
    let mut q = p.clone();
    let place = json!({"scale": 50, "x": -20, "y": 10});
    change(&mut q, "c", |c| c.transform = Some(serde_json::from_value(place).unwrap()));
    let to = on_frame(42.0, 0.5, [-0.2 * W, 0.1 * H]);
    let grown = is(42.0)[2] / is(22.0)[2] * 0.5;
    let turn = is(42.0)[3] - is(22.0)[3];
    let (dx, dy) = (W * 0.55 - home[0], H * 0.4 - home[1]);
    let (sin, cos) = turn.sin_cos();
    let want =
        [to[0] + grown * (cos * dx - sin * dy), to[1] + grown * (sin * dx + cos * dy), 80.0 * grown, turn.to_degrees()];
    near(red(&mut e, &gpu, &q, 30, Strictness::Monitor), want, "put elsewhere");

    // Cut: the second piece is another clip, with a track of its own by now.
    let mut q = p.clone();
    let mut piece = q.clip("c").unwrap().as_ref().clone();
    piece.id = "d".into();
    (piece.start, piece.duration) = (Time::from_secs(1), Time::from_secs(1));
    piece.source_in = Time::from_secs_f64(1.5).unwrap();
    change(&mut q, "c", |c| c.duration = Time::from_secs(1));
    let mut clips: Vec<_> = q.clips.iter().cloned().collect();
    clips.push(std::sync::Arc::new(piece));
    q.clips = splice_model::clips::Clips::from_vec(clips);
    near(red(&mut e, &gpu, &q, 40, Strictness::Monitor), wants(52.0, 22.0, 1.0, film, all), "cut");

    // Another clip there with a mask of the same number, tracked on something else, or another film
    // that was tracked alike: no piece of it. It stands where the thing was seen last, and that is said.
    std::fs::copy(&set.film, set.dir.join("other.mkv")).unwrap();
    for other in ["track", "media"] {
        let mut q = q.clone();
        let mut copy = q.media.iter().find(|m| m.id == *"m").unwrap().as_ref().clone();
        let path = set.dir.join("other.mkv").display().to_string();
        (copy.id, copy.src, copy.path) = ("m2".into(), path.clone(), Some(path));
        q.media.push(std::sync::Arc::new(copy));
        change(&mut q, "d", |d| match other {
            "track" => MASK.of_mut(d).unwrap().track = Some(known(&set.film, 60.0)),
            _ => d.media_id = Some("m2".into()),
        });
        near(red(&mut e, &gpu, &q, 40, Strictness::Monitor), wants(35.0, 22.0, 1.0, film, all), other);
        assert_eq!(said(&mut e, &gpu, &q, 40), [AWAY], "{other}");
        assert!(said(&mut e, &gpu, &q, 10).is_empty(), "{other}");
        let t = q.clip("t").unwrap();
        let second = |s| Time::from_secs(s);
        assert_eq!(still(&q, t, t.follow.as_ref().unwrap()), [(second(1), second(2))], "{other}");
    }

    // Trimmed away under it: it stands where the thing was seen last.
    let mut q = p.clone();
    change(&mut q, "c", |c| c.duration = Time::from_secs(1));
    near(red(&mut e, &gpu, &q, 40, Strictness::Monitor), wants(35.0, 22.0, 1.0, film, all), "trimmed");

    // Gone: where the user put it, and said.
    let mut q = p.clone();
    change(&mut q, "c", |c| MASK.of_mut(c).unwrap().track = None);
    let report = e.render_frame(&gpu, &q, 30, 640, 360, Strictness::Monitor).unwrap().2;
    assert!(report.notices.iter().any(|n| n.to_string().contains("is gone")), "{:?}", report.notices);
    near(red(&mut e, &gpu, &q, 30, Strictness::Export), [W * 0.55, H * 0.4, 80.0, 0.0], "gone");
}

/// The film is cut under what follows it, then the track of one piece made anew: each piece's own
/// track counts over its own time, wherever the follower was joined, and in the keyframes too.
#[test]
fn a_track_made_anew_on_one_piece_leaves_no_other_standing() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("follow-pieces");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let all = (true, true);
    let mut p = set.project(json!({}), json!({}));
    join(&mut p, "t", None, 10, all);
    let ctx = |t: f64| Ctx { time: Time::from_secs_f64(t).unwrap(), selected: Some("c"), linking: true, block: None };
    let p = ValidProject::check(p).unwrap();
    let cut = split(&p, ctx(1.0), &mut Ids::counter("s-")).unwrap().unwrap();
    let there = |frame: i64, off: f64| {
        let mut want = wants(frame as f64 + 12.0, 22.0, 1.0, [0.0; 2], all);
        want[0] += off * H / FILM.1;
        want
    };
    for anew in ["c", "s-1"] {
        let mut q = cut.to_project();
        change(&mut q, anew, |c| {
            // (As the tracker gives it: the old one's number is the edit's to keep.)
            MASK.of_mut(c).unwrap().track = Some(known(&set.film, 6.0));
        });
        let q = commit(&cut, q, ctx(0.0)).unwrap().unwrap();
        let of = |frame| if (frame < 24) == (anew == "c") { 6.0 } else { 0.0 };
        for frame in [0, 15, 23, 24, 40, 47] {
            for strict in [Strictness::Monitor, Strictness::Export] {
                let what = format!("{anew} at {frame}, {strict:?}");
                near(red(&mut e, &gpu, &q, frame, strict), there(frame, of(frame)), &what);
            }
            assert!(said(&mut e, &gpu, &q, frame).is_empty());
        }
        let t = q.clip("t").unwrap();
        assert!(still(&q, t, t.follow.as_ref().unwrap()).is_empty());
        // The first piece deleted: the other's own track, still.
        let left = delete_clips(&q, &["c".into()], false, ctx(0.0), &mut Ids::counter("z-")).unwrap().unwrap();
        assert_eq!(left.clip("t").unwrap().follow.as_ref().unwrap().clip, *"s-1");
        near(red(&mut e, &gpu, &left, 40, Strictness::Monitor), there(40, of(40)), "the second piece alone");
        assert_eq!(said(&mut e, &gpu, &left, 10), [AWAY], "before it begins");
        // As keyframes the same.
        let b = baked(&q, "t", None, &mut Files::new(&find, None)).unwrap();
        let mut r = q.to_project();
        change(&mut r, "t", |c| {
            c.keyframes.get_or_insert_default().extend(b.keys);
            c.follow = None;
        });
        // (A picture placed by keyframes lies on whole pixels.)
        let (got, want) = (red(&mut e, &gpu, &r, 40, Strictness::Monitor), there(40, of(40)));
        assert!((got[0] - want[0]).abs() < 2.1 && (got[1] - want[1]).abs() < 1.1, "keyframes: {got:?}, not {want:?}");
    }
}

/// Keyframes made of it say the same without the track, few enough to edit.
#[test]
fn baked_to_keyframes_it_does_the_same() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("follow-baked");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut p = set.project(json!({}), json!({}));
    join(&mut p, "t", None, 10, (true, true));
    let made = baked(&p, "t", None, &mut Files::new(&find, None)).expect("bakes");
    assert_eq!((made.limited, made.from), (0, None));
    let keys = made.keys;
    let count = |k: &str| keys.iter().find(|l| l.0 == k).unwrap().1.len();
    assert!(count("scale") <= 6 && count("rotation") <= 6 && count("x") < 40, "{:?}", keys.iter().map(|k| k.1.len()));
    let mut q = p.clone();
    change(&mut q, "t", |c| {
        let list = c.keyframes.get_or_insert_default();
        keys.into_iter().for_each(|(k, l)| drop(list.insert(k, l)));
        c.follow = None;
    });
    for frame in [0, 7, 31, 47] {
        let (a, b) =
            (red(&mut e, &gpu, &p, frame, Strictness::Export), red(&mut e, &gpu, &q, frame, Strictness::Export));
        // (A picture placed by keyframes lies on whole pixels, as it always did.)
        assert!((a[0] - b[0]).abs() < 2.1 && (a[1] - b[1]).abs() < 1.1, "frame {frame}: {a:?} {b:?}");
        assert!((a[2] - b[2]).abs() < 1.0 && (a[3] - b[3]).abs() < 0.4, "frame {frame}: {a:?} {b:?}");
    }
}

/// A sequence in which something goes along that another sequence plays: the same picture.
#[test]
fn it_goes_along_in_a_nested_sequence() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("follow-nested");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mask = json!({"effects": {"masks": [{"shape": "rectangle", "x": 50, "y": 50, "width": 10, "height": 4}]}});
    for (what, own, joined) in
        [("a picture", json!({}), None), ("a masked picture", mask.clone(), None), ("a mask", mask, Some(MASK))]
    {
        let flat = set.project(json!({}), own);
        let mut p = flat.clone();
        join(&mut p, "t", joined, 30, (true, true));
        nested::is_the_same(&mut e, &gpu, (&p, &flat), what);
    }
}

/// A hidden part that goes along with something else than before hides another part: the picture from before
/// is not left on screen.
#[test]
fn a_hidden_part_that_goes_along_hides_another_part() {
    use splice_engine::secondary::hides_more;
    let set = Set::new("follow-hides");
    let part = json!({"id": 1, "window": {"shape": "ellipse", "x": 50, "y": 50, "width": 20, "height": 20, "feather": 0},
        "correction": {"mosaic": 20}});
    let still = set.project(json!({}), json!({"color": {"secondaries": [part]}}));
    let mut along = still.clone();
    join(&mut along, "t", Some(Target::Window(1)), 10, (true, true));
    let at = Time::from_secs(1);
    assert!(hides_more(&still, &along, at) && hides_more(&along, &still, at));
    assert!(!hides_more(&along, &along, at) && !hides_more(&still, &still, at));
}

/// A mask of another clip goes along in that clip's own picture, wherever that lies on the frame;
/// so does an adjustment's; baked they do the same.
#[test]
fn a_mask_on_another_clip_goes_along() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("follow-mask");
    let red_film = set.dir.join("red.mkv");
    let red_of = format!("color=red:s={W}x{H}:r=24:d=3");
    tm::ffmpeg(&["-f", "lavfi", "-i", &red_of, "-c:v", "ffv1", red_film.to_str().unwrap()]);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    // 80 by 20 pixels where the bar lies in the other tests.
    let mask = json!({"shape": "rectangle", "x": 55, "y": 40, "width": 80.0 / W * 100.0, "height": 20.0 / H * 100.0});
    let mut p = set.project(json!({}), json!({"transform": null, "effects": {"masks": [mask]}}));
    let mut media: Vec<_> = p.media.to_vec();
    let film = media.iter_mut().find(|m| m.id == *"b").unwrap();
    let film = std::sync::Arc::make_mut(film);
    (film.src, film.path, film.still) = (red_film.display().to_string(), Some(red_film.display().to_string()), None);
    p.media = media;
    join(&mut p, "t", Some(MASK), 10, (true, true));
    let want = |f: i64| wants(f as f64 + 12.0, 22.0, 1.0, [0.0; 2], (true, true));
    for frame in [10, 40] {
        near(red(&mut e, &gpu, &p, frame, Strictness::Export), want(frame), "a mask");
    }
    // The masked clip mirrored, turned, half as large and moved: the mask is where the thing is all the same.
    let mut q = p.clone();
    change(&mut q, "t", |c| {
        set_of(c, Some(MASK), None);
        c.transform = Some(serde_json::from_value(json!({"scale": 110, "x": -4, "y": 20, "rotation": 30})).unwrap());
        c.finish = Some(serde_json::from_value(json!({"flip": {"horizontal": true}})).unwrap());
    });
    let before = red(&mut e, &gpu, &q, 10, Strictness::Monitor);
    join(&mut q, "t", Some(MASK), 10, (true, true));
    near(red(&mut e, &gpu, &q, 10, Strictness::Monitor), before, "where it was joined");
    let (a, b) = (on_frame(22.0, 1.0, [0.0; 2]), on_frame(52.0, 1.0, [0.0; 2]));
    let (grown, turn) = (is(52.0)[2] / is(22.0)[2], is(52.0)[3] - is(22.0)[3]);
    let (sin, cos) = turn.sin_cos();
    let (dx, dy) = (before[0] - a[0], before[1] - a[1]);
    let to = [b[0] + grown * (cos * dx - sin * dy), b[1] + grown * (sin * dx + cos * dy)];
    let want = [to[0], to[1], before[2] * grown, before[3] + turn.to_degrees()];
    near(red(&mut e, &gpu, &q, 40, Strictness::Monitor), want, "on a turned and mirrored clip");
    let keys = baked(&q, "t", Some(MASK), &mut Files::new(&find, None)).expect("bakes").keys;
    change(&mut q, "t", |c| {
        let list = c.keyframes.get_or_insert_default();
        keys.into_iter().for_each(|(k, l)| drop(list.insert(k, l)));
        set_of(c, Some(MASK), None);
    });
    let got = red(&mut e, &gpu, &q, 40, Strictness::Monitor);
    assert!((0..4).all(|i| (got[i] - want[i]).abs() < 0.5), "baked: {got:?}, not {want:?}");
}
