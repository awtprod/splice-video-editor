//! What the tracker does where it is hard, on films whose movement is known: something covers the
//! thing (slowly, at once, a part of it, and goes again), patterns that repeat, a window drawn too
//! large before a busy background, the dark, a head that turns; at four widths. Each film says how
//! far off a frame may be that the track has, and between which frames the track may end.
//!
//! What it guards is one promise: **a frame in a track is right.** Ending early is allowed within
//! limits, being wrong without a word is not. So a tolerance of the tracker that is changed for one
//! film shows here what it does to the others.
//!
//! A few films run with the other tests. All of them, in release (about two minutes):
//!
//! ```sh
//! cargo test -p splice-engine --release --test tracking_films -- --ignored --nocapture
//! ```
//!
//! `films_by_chance` makes others by a number (`SPLICE_FILMS=0..430`): of those 430 one is known to be
//! followed wrongly, 396 (a dark, plain thing in a window much larger than it).
//!
//! `SPLICE_FILMS=board` runs those whose name has it; `SPLICE_FILMS_DIR` keeps the files.

use std::ops::RangeInclusive;
use std::path::Path;

use serde_json::json;
use splice_engine::track::{self, Go, Way};
use splice_model::track::Target;
use splice_testmedia::layers::{Film, Layer, Pose, Shape, Surface, held};
use splice_testmedia::{self as tm};

const RATE: u32 = 24;

struct Case {
    name: &'static str,
    width: usize,
    film: Film,
    /// Where the thing is, as [`Pose`] has it, with the camera's part; a head that turns may be
    /// taken for its outline or for what is on it.
    truth: Box<dyn Fn(f64) -> [Pose; 2] + Send + Sync>,
    /// Half the window's width and height at the start.
    window: [f64; 2],
    square: bool,
    /// The farthest off, pixels of a picture 1280 wide.
    most: f64,
    /// Where the track may end: its number of frames.
    ends: RangeInclusive<usize>,
}

/// What a film is made of before it has a width.
struct Plan {
    name: &'static str,
    seconds: f64,
    layers: Vec<Layer>,
    /// The one the window is on.
    thing: usize,
    window: [f64; 2],
    most: f64,
    ends: RangeInclusive<usize>,
    camera: fn(f64) -> [f64; 2],
    light: fn(f64) -> [f64; 2],
    grain: f64,
    shutter: f64,
}

const ALL: usize = usize::MAX;
const HAND: fn(f64) -> [f64; 2] = |t| held(t, 4.0);

/// The frames in which a board whose edge is at `from + speed · t` covers from 28 % to 75 % of a
/// thing 140 wide about x = 640.
fn covered(from: f64, speed: f64) -> RangeInclusive<usize> {
    let at = |x: f64| ((x - from) / speed * f64::from(RATE)) as usize;
    at(612.0)..=at(678.0)
}

fn plans(fine: f64) -> Vec<Plan> {
    let still = |x: f64, y: f64| move |_: f64| [x, y, 1.0, 0.0];
    let behind = Surface::leaves(3, 700.0, fine, (4.0, 160.0), 0.9);
    let busy = Surface::leaves(5, 400.0, fine, (3.0, 14.0), 1.3);
    let board = Surface::leaves(9, 320.0, fine, (3.0, 90.0), 0.9);
    let own = Surface::leaves(12, 110.0, fine, (3.0, 40.0), 0.8);
    let faint = Surface::leaves(14, 110.0, fine, (4.0, 40.0), 0.25);
    let skin = Surface::leaves(21, 250.0, fine, (4.0, 36.0), 0.6);
    let wall = Surface::plain(320.0, fine, 0.55);
    let oval = Shape::Ellipse(70.0, 90.0);
    let all = |s: &Surface| Layer::new(s, Shape::Everywhere, |_| [640.0, 360.0, 1.0, 0.0]);
    let thing = |path: fn(f64) -> Pose| Layer::new(&own, oval, path);
    let here: fn(f64) -> Pose = |_| [640.0, 360.0, 1.0, 0.0];
    let walks: fn(f64) -> Pose = |t| [330.0 + 60.0 * t, 350.0 + 6.0 * (t * 10.0).sin(), 1.0, 0.04 * (t * 3.0).sin()];
    let slab = Shape::Board(300.0, 400.0);
    let fades: fn(f64) -> [f64; 2] = |t| [((5.0 - t) / 2.0).clamp(0.0, 1.0), 0.0];
    let base = |name: &'static str, seconds: f64, layers: Vec<Layer>, ends: RangeInclusive<usize>| Plan {
        name,
        seconds,
        layers,
        thing: 1,
        window: [66.0, 85.0],
        most: 3.0,
        ends,
        camera: HAND,
        light: |_| [1.0, 0.0],
        grain: 0.03,
        shutter: 0.0,
    };
    // (A board from the left, its right edge at `from` and so fast.)
    let slides =
        |s: &Surface, from: f64, speed: f64| Layer::new(s, slab, move |t| [from - 300.0 + speed * t, 360.0, 1.0, 0.0]);
    let mut out = vec![
        // Something comes over it.
        base("board-6", 20.0, vec![all(&behind), thing(here), slides(&board, 565.0, 6.0)], covered(565.0, 6.0)),
        base("board-12", 12.0, vec![all(&behind), thing(here), slides(&board, 550.0, 12.0)], covered(550.0, 12.0)),
        base("board-40", 6.0, vec![all(&behind), thing(here), slides(&board, 520.0, 40.0)], covered(520.0, 40.0)),
        base("board-150", 4.0, vec![all(&behind), thing(here), slides(&board, 400.0, 150.0)], covered(400.0, 150.0)),
        base("wall-15", 10.0, vec![all(&behind), thing(here), slides(&wall, 550.0, 15.0)], covered(550.0, 15.0)),
        base(
            "from-below",
            10.0,
            vec![
                all(&behind),
                thing(here),
                Layer::new(&board, Shape::Board(400.0, 250.0), |t| [640.0, 720.0 - 14.0 * t, 1.0, 0.0]),
            ],
            60..=215,
        ),
        // It walks behind something that stands there.
        base(
            "goes-behind",
            9.0,
            vec![
                all(&behind),
                thing(|t| [430.0 + 30.0 * t, 360.0, 1.0, 0.0]),
                Layer::new(&board, slab, still(880.0, 360.0)),
            ],
            75..=140,
        ),
        // Comes 40 pixels, rests two seconds, and again: at rest it is as true as the thing.
        base(
            "creeps-and-rests",
            14.0,
            vec![
                all(&behind),
                thing(here),
                Layer::new(&board, slab, |t| {
                    let n = (t / 3.0).floor();
                    [570.0 - 300.0 + 40.0 * (n + (t - 3.0 * n).min(1.0)), 360.0, 1.0, 0.0]
                }),
            ],
            60..=170,
        ),
        // The same in steps of a tenth of it, over all of it and away again: no step hides much.
        base(
            "creeps-by-inches",
            26.0,
            vec![
                all(&behind),
                thing(here),
                Layer::new(&board, slab, |t| {
                    let n = (t / 2.0).floor();
                    [570.0 - 300.0 + 14.0 * (n + ((t - 2.0 * n) * 2.0).min(1.0)), 360.0, 1.0, 0.0]
                }),
            ],
            90..=330,
        ),
        // The thing walks, and what goes along with it comes over it in such steps.
        base(
            "creeps-and-walks",
            16.0,
            vec![
                all(&behind),
                thing(walks),
                Layer::new(&skin, Shape::Ellipse(80.0, 100.0), move |t| {
                    let n = (t / 1.5).floor();
                    let by = 170.0 - 20.0 * (n + ((t - 1.5 * n) * 2.0).min(1.0));
                    let [x, y, s, a] = walks(t);
                    [x + by.max(0.0), y, s, a]
                }),
            ],
            60..=230,
        ),
        // Someone comes, stays before it, and goes along with it.
        base(
            "joins-in-front",
            10.0,
            vec![
                all(&behind),
                thing(|t| [330.0 + 45.0 * t, 360.0, 1.0, 0.0]),
                Layer::new(&skin, Shape::Ellipse(80.0, 100.0), |t| {
                    [330.0 + 45.0 * t + (200.0 - 35.0 * t).max(0.0), 365.0, 1.0, 0.0]
                }),
            ],
            60..=130,
        ),
        // Over a third of it, and back.
        base(
            "a-part-and-back",
            9.0,
            vec![
                all(&behind),
                thing(here),
                Layer::new(&board, slab, |t| [540.0 - 300.0 + 80.0 * (t * 0.7).sin().max(0.0), 360.0, 1.0, 0.0]),
            ],
            216..=216,
        ),
        base(
            "railings",
            7.0,
            [all(&behind), thing(walks)]
                .into_iter()
                .chain(
                    (0..12).map(|i| {
                        Layer::new(&wall, Shape::Board(4.0, 400.0), still(260.0 + 70.0 * f64::from(i), 360.0))
                    }),
                )
                .collect(),
            168..=168,
        ),
        base(
            "a-post-goes-by",
            6.0,
            vec![
                all(&behind),
                thing(here),
                Layer::new(&board, Shape::Board(18.0, 400.0), |t| [300.0 + 160.0 * t, 360.0, 1.0, 0.0]),
            ],
            36..=ALL,
        ),
        base(
            "whole-for-two-seconds",
            7.0,
            vec![
                all(&behind),
                thing(walks),
                Layer::new(&board, slab, |t| {
                    if (3.0..5.0).contains(&t) { [600.0, 360.0, 1.0, 0.0] } else { [-900.0, 0.0, 1.0, 0.0] }
                }),
            ],
            72..=72,
        ),
        // Patterns that repeat.
        Plan {
            thing: 0,
            window: [70.0, 60.0],
            camera: |t| [held(t, 5.0)[0] - 100.0 * t, held(t, 5.0)[1]],
            ..base("squares-panned", 5.0, vec![all(&Surface::squares(640.0, fine, 20.0))], 110..=ALL)
        },
        Plan {
            thing: 0,
            window: [90.0, 80.0],
            camera: |t| [held(t, 9.0)[0] + 60.0 * (t * 1.3).sin(), held(t, 9.0)[1]],
            ..base("windows-shaken", 6.0, vec![all(&Surface::front(640.0, fine, 44.0, 60.0))], ALL..=ALL)
        },
        Plan {
            thing: 0,
            window: [60.0, 60.0],
            camera: |t| [held(t, 5.0)[0] - 40.0 * t, held(t, 5.0)[1]],
            ..base("fine-squares", 5.0, vec![all(&Surface::squares(640.0, fine, 8.0))], 0..=ALL)
        },
        Plan {
            window: [80.0, 105.0],
            ..base("before-windows", 7.0, vec![all(&Surface::front(700.0, fine, 44.0, 60.0)), thing(walks)], ALL..=ALL)
        },
        // Drawn too large, before something busier than the thing.
        Plan {
            window: [95.0, 122.0],
            most: 4.0,
            ..base("loose-on-leaves", 7.0, vec![all(&busy), thing(walks)], ALL..=ALL)
        },
        Plan {
            window: [95.0, 122.0],
            most: 5.0,
            ..base(
                "loose-and-late",
                8.0,
                vec![all(&busy), thing(|t| [500.0 + 15.0 * (t - 2.0).max(0.0), 360.0, 1.0, 0.0])],
                ALL..=ALL,
            )
        },
        Plan {
            window: [90.0, 116.0],
            most: 4.0,
            ..base("faint-on-leaves", 7.0, vec![all(&busy), Layer::new(&faint, oval, walks)], ALL..=ALL)
        },
        // What is round a face is its body too, and goes along with it.
        Plan {
            window: [95.0, 122.0],
            most: 4.0,
            ..base(
                "its-body-round-it",
                7.0,
                vec![
                    all(&busy),
                    thing(walks),
                    Layer::new(&board, Shape::Board(300.0, 100.0), move |t| {
                        let [x, y, ..] = walks(t);
                        [x, y + 205.0, 1.0, 0.0]
                    }),
                    Layer::new(&board, Shape::Board(80.0, 130.0), move |t| {
                        let [x, y, ..] = walks(t);
                        [x + 178.0, y, 1.0, 0.0]
                    }),
                    Layer::new(&board, Shape::Board(80.0, 130.0), move |t| {
                        let [x, y, ..] = walks(t);
                        [x - 178.0, y, 1.0, 0.0]
                    }),
                ],
                ALL..=ALL,
            )
        },
        // Dark.
        Plan { light: |_| [0.25, 0.02], most: 5.0, ..base("dark", 7.0, vec![all(&behind), thing(walks)], ALL..=ALL) },
        Plan {
            light: |_| [0.1, 0.02],
            grain: 0.06,
            most: 6.0,
            ..base("darker-than-its-noise", 7.0, vec![all(&behind), thing(walks)], 0..=ALL)
        },
        // To black in two seconds: what the codec leaves standing there is not the thing.
        // (How much of it is left in its last frame is the encoder's: 1.5 to 3.1 pixels off there.)
        Plan { light: fades, most: 5.0, ..base("fades", 8.0, vec![all(&behind), thing(walks)], 96..=121) },
        Plan {
            light: fades,
            most: 5.0,
            ..base("faint-and-fades", 8.0, vec![all(&behind), Layer::new(&faint, oval, walks)], 80..=121)
        },
        // The thing itself changes.
        base(
            "head-turns-30",
            10.0,
            vec![all(&behind), Layer::new(&skin, Shape::Head(75.0, 95.0, |t| 0.52 * (t * 0.9).sin()), walks_slow)],
            ALL..=ALL,
        ),
        // (How long it holds is chance: another encoding of the same film ends after 22 frames.)
        Plan {
            most: 5.0,
            ..base(
                "head-turns-50",
                8.0,
                vec![all(&behind), Layer::new(&skin, Shape::Head(75.0, 95.0, |t| 0.87 * (t * 1.3).sin()), walks_slow)],
                12..=ALL,
            )
        },
        Plan {
            // (Known, and not good: it is off by so much before it ends.)
            most: 11.0,
            ..base(
                "head-turns-away",
                8.0,
                vec![all(&behind), Layer::new(&skin, Shape::Head(75.0, 95.0, |t| 0.5 * t), walks_slow)],
                20..=ALL,
            )
        },
        base(
            "comes-nearer",
            6.0,
            vec![all(&behind), thing(|t| [500.0 + 20.0 * t, 360.0, 1.2f64.powf(t * 0.8), 0.0])],
            ALL..=ALL,
        ),
        base("turns", 6.0, vec![all(&behind), thing(|t| [640.0, 360.0, 1.0, 1.5 * t])], ALL..=ALL),
        Plan {
            shutter: 0.5,
            most: 4.0,
            ..base(
                "blurred",
                5.0,
                vec![all(&behind), thing(|t| [640.0 + 300.0 * (t * 2.2).sin(), 360.0, 1.0, 0.0])],
                0..=ALL,
            )
        },
        Plan {
            light: |t| if (t * 24.0).round() as i64 % 37 == 20 { [2.4, 0.3] } else { [1.0, 0.0] },
            ..base("flashes", 6.0, vec![all(&behind), thing(walks)], ALL..=ALL)
        },
        Plan {
            window: [11.0, 14.0],
            ..base("small", 6.0, vec![all(&behind), Layer::new(&own, Shape::Ellipse(12.0, 15.0), walks)], 1..=ALL)
        },
        base("leaves", 6.0, vec![all(&behind), thing(|t| [1000.0 + 80.0 * t, 360.0, 1.0, 0.0])], 72..=105),
    ];
    for p in &mut out {
        if p.name == "leaves" {
            p.most = 4.0;
        }
    }
    out
}

fn walks_slow(t: f64) -> Pose {
    [520.0 + 20.0 * t, 350.0, 1.0, 0.05 * (t * 0.8).sin()]
}

fn case(p: Plan, width: usize) -> Case {
    let thing = p.layers[p.thing].clone();
    let camera = p.camera;
    let truth = move |t: f64| {
        let [x, y, size, turn] = (thing.path)(t);
        let c = camera(t);
        let outline = [x + c[0], y + c[1], size, turn];
        let mut own = outline;
        if let Shape::Head(w, _, yaw) = thing.shape {
            let by = w * size * (yaw(t).clamp(-1.57, 1.57).sin() - yaw(0.0).sin());
            own[0] += by * turn.cos();
            own[1] += by * turn.sin();
        }
        [outline, own]
    };
    let film = Film {
        width,
        rate: RATE,
        seconds: p.seconds,
        layers: p.layers,
        camera: p.camera,
        light: p.light,
        grain: p.grain,
        shutter: p.shutter,
    };
    Case {
        name: p.name,
        width,
        film,
        truth: Box::new(truth),
        window: p.window,
        square: p.thing == 0,
        most: p.most,
        ends: p.ends,
    }
}

/// Follows it from the first frame. (What it says, what is wrong with it.)
fn follow(c: &Case, dir: &Path) -> (String, Option<String>) {
    let path = dir.join(format!("{}-{}.mkv", c.name, c.width));
    if !path.exists() {
        // (As a camera or a phone might: not clean.)
        let codec = match tm::has_encoder("libx264") {
            // (As many threads everywhere: they change what it makes of a picture.)
            true => "-c:v libx264 -threads 4 -preset veryfast -crf 26 -pix_fmt yuv420p -g 120",
            false => "-c:v mpeg4 -q:v 5 -pix_fmt yuv420p -g 120",
        };
        c.film.write(&path, &codec.split(' ').collect::<Vec<_>>());
    }
    let (w, h) = (1280.0, 720.0);
    let start = (c.truth)(0.0)[0];
    let shape = if c.square { "rectangle" } else { "ellipse" };
    let mask = json!({"shape": shape, "x": (start[0] + 0.5) / w * 100.0, "y": (start[1] + 0.5) / h * 100.0,
        "width": c.window[0] / w * 200.0, "height": c.window[1] / h * 200.0});
    let project = json!({"name": "film", "width": c.width, "height": c.width * 9 / 16, "fps": RATE,
        "media": [{"id": "m", "name": "m", "src": path, "path": path, "type": "video", "duration": c.film.seconds}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": c.film.seconds,
            "in": 0, "effects": {"masks": [mask]}}]});
    let project = splice_model::migrate::open_any(&project.to_string()).expect("the project opens").project;
    let job = track::prepare(&project, "c", Target::Mask(0), 0, Way::Forward, None).expect("there is something to do");
    let all = c.film.frames();
    let head = format!("{:<24}{:>5}", c.name, c.width);
    let (list, why) = match track::run(&job, &path, None, &mut |_, _| Go::On) {
        Ok(f) => {
            let list: Vec<_> = f.track.runs.iter().flat_map(|r| r.path.list().iter().copied()).collect();
            (list, f.on.map_or("to the end".to_string(), |l| format!("{l:?}")))
        }
        Err(e) => (Vec::new(), e.chars().take(60).collect()),
    };
    let (mut worst, mut last, mut size) = ((0.0f64, 0), 0.0, 0.0f64);
    for s in &list {
        let n = (s.time as f64 / 1e6 * f64::from(RATE)).round();
        let [a, b] = (c.truth)(n / f64::from(RATE));
        let p = [s.at[0] * w - 0.5, s.at[1] * h - 0.5];
        // (To the way from the one to the other.)
        let d = [b[0] - a[0], b[1] - a[1]];
        let along = ((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / (d[0] * d[0] + d[1] * d[1]).max(1e-9);
        let near = [a[0] + d[0] * along.clamp(0.0, 1.0), a[1] + d[1] * along.clamp(0.0, 1.0)];
        last = (p[0] - near[0]).hypot(p[1] - near[1]);
        if last > worst.0 {
            worst = (last, n as usize);
        }
        size = size.max((s.scale / (a[2] / start[2]) - 1.0).abs() * 100.0);
    }
    let ends = (*c.ends.start()).min(all)..=(*c.ends.end()).min(all);
    let said = format!(
        "{head}  {:>3} of {all:<3}  worst {:>6.2} at {:>3}  last {last:>6.2}  size {size:>4.1} %  {why}",
        list.len(),
        worst.0,
        worst.1
    );
    let bad = if worst.0 > c.most {
        Some(format!("wrong without a word: {:.1} px at frame {}, {} allowed", worst.0, worst.1, c.most))
    } else if !ends.contains(&list.len()) {
        Some(format!("it ends after {} frames, not after {ends:?}", list.len()))
    } else {
        None
    };
    (said, bad)
}

fn run(cases: Vec<Case>, dir: &Path) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let said = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some(c) = cases.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    let (text, bad) = follow(c, dir);
                    println!("{text}{}", bad.as_ref().map_or(String::new(), |b| format!("   <<< {b}")));
                    said.lock().unwrap().extend(bad.map(|b| format!("{} {}: {b}", c.name, c.width)));
                }
            });
        }
    });
    let said = said.into_inner().unwrap();
    assert!(said.is_empty(), "{} of {} films:\n{}", said.len(), cases.len(), said.join("\n"));
}

fn cases(width: usize, want: &dyn Fn(&str) -> bool) -> Vec<Case> {
    let fine = width as f64 / 1280.0;
    plans(fine).into_iter().filter(|p| want(p.name)).map(|p| case(p, width)).collect()
}

/// A film by chance: what the thing is, how it moves and what it is before; and, in most, what comes
/// over it: from any side, in any steps and with any rests.
fn by_chance(seed: u64) -> Plan {
    let mut rng = tm::Rng::new(seed + 1);
    let mut any = |a: f64, b: f64| a + (b - a) * rng.below(1 << 20) as f64 / f64::from(1 << 20);
    let fine = 0.75;
    let s = seed * 7 + 100;
    let behind = match any(0.0, 6.0) as u32 {
        0 => Surface::front(700.0, fine, any(24.0, 70.0), any(24.0, 90.0)),
        1 => Surface::leaves(s, 400.0, fine, (3.0, 14.0), 1.3),
        2 => Surface::squares(640.0, fine, any(8.0, 40.0)),
        _ => Surface::leaves(s, 700.0, fine, (4.0, 160.0), 0.9),
    };
    let own = Surface::leaves(s + 1, 250.0, fine, (4.0, any(20.0, 50.0)), any(0.3, 0.9));
    let over = Surface::leaves(s + 2, 320.0, fine, (3.0, any(20.0, 120.0)), any(0.3, 1.0));
    let (hw, hh) = (any(45.0, 110.0), any(45.0, 110.0));
    let (px, py, wx, wy) = (any(-45.0, 45.0), any(-15.0, 15.0), any(0.0, 60.0), any(0.0, 30.0));
    let (f, g, near, tilt) = (any(0.5, 2.5), any(0.5, 2.5), any(-0.06, 0.08), any(0.0, 0.2));
    let path = move |t: f64| {
        let at = [640.0 + px * (t - 4.0) + wx * (f * t).sin(), 360.0 + py * (t - 4.0) + wy * (g * t).cos()];
        [at[0], at[1], (near * t).exp(), tilt * (g * t).sin()]
    };
    let shape = if any(0.0, 1.0) < 0.4 {
        // (One of a few ways to turn: these are plain functions.)
        let ways: [fn(f64) -> f64; 4] =
            [|t| 0.3 * (t * 1.1).sin(), |t| 0.6 * (t * 0.8).sin(), |t| 0.9 * (t * 0.5).sin(), |t| 0.12 * t];
        Shape::Head(hw, hh, ways[any(0.0, 4.0) as usize])
    } else {
        Shape::Ellipse(hw, hh)
    };
    let mut layers =
        vec![Layer::new(&behind, Shape::Everywhere, |_| [640.0, 360.0, 1.0, 0.0]), Layer::new(&own, shape, path)];
    if any(0.0, 1.0) < 0.75 {
        // It comes from this side, and has covered so much of it after each step.
        let side = any(0.0, std::f64::consts::TAU);
        let far = hw.max(hh) + 6.0;
        let mut at = vec![(0.0, any(-0.2, 0.1))];
        while at.len() < 12 {
            let (t, c) = at[at.len() - 1];
            let rest = t + if any(0.0, 1.0) < 0.5 { any(0.2, 2.5) } else { 0.01 };
            let more = any(-0.15, 0.6);
            at.push((rest, c));
            at.push((rest + (more.abs() * 2.0 * far) / 10f64.powf(any(0.7, 2.3)), c + more));
        }
        let with_it = any(0.0, 1.0) < 0.6;
        layers.push(Layer::new(&over, Shape::Board(300.0, 420.0), move |t| {
            let i = at.partition_point(|a| a.0 <= t).clamp(1, at.len() - 1);
            let ((a, c), (b, d)) = (at[i - 1], at[i]);
            let covered = c + (d - c) * ((t - a) / (b - a)).clamp(0.0, 1.0);
            let [x, y, ..] = path(if with_it { t } else { 0.0 });
            let off = 300.0 + far - 2.0 * far * covered;
            [x + off * side.cos(), y + off * side.sin(), 1.0, side]
        }));
    }
    let loose = any(0.7, 1.4);
    let cameras: [fn(f64) -> [f64; 2]; 4] =
        [|_| [0.0; 2], HAND, |t| held(t, 10.0), |t| [held(t, 5.0)[0] - 30.0 * t, held(t, 5.0)[1]]];
    let lights: [fn(f64) -> [f64; 2]; 4] =
        [|_| [1.0, 0.0], |_| [0.4, 0.05], |_| [0.18, 0.02], |t| [0.7 + 0.3 * (t * 1.7).sin(), 0.05]];
    Plan {
        name: Box::leak(format!("chance-{seed}").into_boxed_str()),
        seconds: 7.0,
        layers,
        thing: 1,
        window: [hw * loose, hh * loose],
        most: 6.0,
        ends: 0..=ALL,
        camera: cameras[any(0.0, 4.0) as usize],
        light: lights[any(0.0, 4.0) as usize],
        grain: any(0.01, 0.06),
        shutter: if any(0.0, 1.0) < 0.3 { 0.5 } else { 0.0 },
    }
}

/// Films by chance (`SPLICE_FILMS=0..120`).
#[test]
#[ignore = "a hunt, not a check"]
fn films_by_chance() {
    let want = std::env::var("SPLICE_FILMS").unwrap_or("0..60".into());
    let (a, b) = want.split_once("..").expect("a range");
    let seeds = a.parse::<u64>().unwrap()..b.parse::<u64>().unwrap();
    let dir = std::env::var_os("SPLICE_FILMS_DIR").map_or_else(|| tm::scratch("films"), Into::into);
    run(seeds.map(|s| case(by_chance(s), 960)).collect(), &dir);
}

/// The most telling ones, small.
#[test]
fn a_frame_in_a_track_is_right() {
    let few = ["board-40", "creeps-and-rests", "squares-panned", "loose-on-leaves", "head-turns-30", "flashes"];
    run(cases(960, &|n| few.contains(&n)), &tm::scratch("films"));
}

#[test]
#[ignore = "two minutes, and only in release"]
fn every_film_at_every_width() {
    let want = std::env::var("SPLICE_FILMS").unwrap_or_default();
    let dir = std::env::var_os("SPLICE_FILMS_DIR").map_or_else(|| tm::scratch("films"), Into::into);
    let mut list = cases(1280, &|n| n.contains(&want));
    let wide = [
        "board-12",
        "creeps-and-rests",
        "fades",
        "head-turns-30",
        "head-turns-50",
        "loose-on-leaves",
        "windows-shaken",
    ];
    for width in [960, 1920, 3840] {
        list.extend(cases(width, &|n| wide.contains(&n) && n.contains(&want)));
    }
    // (Found by chance: something round the thing goes along with it, in the first frames only.)
    list.extend(Some(case(by_chance(241), 960)).filter(|c| c.name.contains(&want)));
    run(list, &dir);
}
