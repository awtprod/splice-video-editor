//! Random arrangements of clips with magic masks, each drawn with the thing found and with it lost: where the
//! thing is seen only because it was lost, an export asks.
//!
//! It goes on for `SPLICE_SEARCH_SECONDS` (20) from `SPLICE_SEARCH_SEED` (1). With `SPLICE_SEARCH_ALL` it draws
//! those that ask as well (else only the first few, to know that something is found), and takes strong colours,
//! which can make the thing unreadable: that is not asked about, and is counted by itself (`by colour`).

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use splice_engine::maps::{self, About, Content, Data, Map, Maps, Of, Span};
use splice_engine::{Engine, EngineOptions, Strictness, subject};
use splice_model::maps::Click;
use splice_model::{Project, Time};
use splice_render::Gpu;
use splice_testmedia as tm;

const W: usize = 192;
const H: usize = 108;
const FRAMES: usize = 48;
/// The thing is a disc of this radius.
const R: f64 = 24.0;
const FRAME: f64 = 1.0 / 24.0;

fn centre(n: usize) -> [f64; 2] {
    [70.0 + (n as f64 * 0.9).floor(), 54.0]
}

// ----------------------------------------------------------------------------------- chance

struct Chance(tm::Rng);

impl Chance {
    fn n(&mut self, n: usize) -> usize {
        self.0.below(n as u64) as usize
    }
    fn p(&mut self, percent: usize) -> bool {
        self.n(100) < percent
    }
    fn of<T: Clone>(&mut self, all: &[T]) -> T {
        all[self.n(all.len())].clone()
    }
    fn value(&mut self, all: Value) -> Value {
        self.of(all.as_array().unwrap())
    }
}

// ------------------------------------------------------------------------------------ media

/// The levels of the thing's two kinds of squares: usual, bright, dark, and two colours of one brightness.
const LOOKS: [[[f64; 3]; 2]; 4] = [
    [[0.85, 0.6, 0.25], [0.35, 0.2, 0.05]],
    [[1.0, 1.0, 1.0], [0.72, 0.72, 0.7]],
    [[0.2, 0.2, 0.2], [0.03, 0.03, 0.03]],
    [[0.9, 0.3627, 0.4], [0.3, 0.5377, 0.45]],
];

struct Film {
    dir: PathBuf,
    path: PathBuf,
    other: PathBuf,
    still: PathBuf,
    maps: Arc<Maps>,
    /// Each set's map, found and lost.
    ids: Vec<[String; 2]>,
}

/// The sets of clicks: the film's thing is lost at the end, or in the middle; the picture file's always.
const STILL: usize = 2;

fn is_lost(set: usize, n: usize) -> bool {
    match set {
        0 => n >= 28,
        1 => (16..40).contains(&n),
        _ => true,
    }
}

fn clicks(set: usize, lost: bool) -> Vec<Click> {
    let y = if lost { 50.0 } else { 51.0 };
    vec![Click { time: 0, x: 30.0 + set as f64, y, keep: true, object: 0, extra: Default::default() }]
}

fn map(n: usize, found: bool) -> Map {
    let [x, y] = centre(n);
    let edge = |i: usize| R + 1.5 - ((i % W) as f64 - x).hypot((i / W) as f64 - y);
    let disc = (0..W * H).map(|i| if found { (edge(i).clamp(0.0, 1.0) * 255.0) as u8 } else { 0 });
    Map { width: W as u32, height: H as u32, data: Data::Subject(disc.collect()) }
}

impl Film {
    fn new(look: usize) -> Film {
        let dir = tm::scratch("maps-random");
        let file = |name: &str| dir.join(name);
        let (path, other, still, raw) = (file("clip.mov"), file("other.mov"), file("still.png"), file("raw"));
        let mut all = Vec::with_capacity(W * H * 3 * FRAMES);
        for n in 0..FRAMES {
            let [cx, cy] = centre(n);
            for i in 0..W * H {
                let (x, y) = ((i % W) as f64, (i / W) as f64);
                let square = |d: f64| ((d + 64.0) / 4.0).floor() as u64;
                let v = match (x - cx).hypot(y - cy) < R {
                    true => LOOKS[look][Chance(tm::Rng::new(square(x - cx) << 8 | square(y - cy))).n(2)],
                    false => [0.1, 0.2 + 0.1 * x / W as f64, 0.5],
                };
                all.extend(v.map(|v| (v * 255.0).round() as u8));
            }
        }
        std::fs::write(&raw, all).unwrap();
        let (size, at) = (format!("{W}x{H}"), |p: &Path| p.to_str().unwrap().to_string());
        let lossless = ["-c:v", "png", "-pix_fmt", "rgb24"];
        let made = ["-f", "rawvideo", "-pix_fmt", "rgb24", "-s", &size, "-r", "24", "-i", &at(&raw)];
        tm::ffmpeg(&[&made[..], &lossless, &[&at(&path)]].concat());
        let plain = format!("color=c=0x406040:s={size}:r=24:d=2");
        tm::ffmpeg(&[&["-f", "lavfi", "-i", &plain], &lossless[..], &[&at(&other)]].concat());
        tm::ffmpeg(&["-i", &at(&path), "-frames:v", "1", &at(&still)]);
        let mut f =
            Film { maps: Maps::new(dir.join("maps")), dir, path, other, still, ids: vec![Default::default(); 3] };
        for (set, lost) in [0, 1, STILL].into_iter().flat_map(|s| [(s, false), (s, true)]) {
            let (file, clicks) = (if set == STILL { &f.still } else { &f.path }, clicks(set, lost));
            let about = About::now(Of::Subject(&clicks), &Content::of(file).unwrap());
            f.ids[set][usize::from(lost)] = about.id();
            let mut w = f.maps.write(&about).unwrap();
            let frames = if set == STILL { 1 } else { FRAMES };
            for n in 0..frames {
                let at = |n: usize| Time::from_secs_f64(n as f64 * FRAME).unwrap();
                let from = if n == 0 { Time::MIN } else { at(n) };
                let span = Span { from, to: if n + 1 == frames { Time::MAX } else { at(n + 1) } };
                let lost = lost && is_lost(set, n);
                w.put_found(n as u64, span, &map(n, !lost), u8::from(lost)).unwrap();
            }
        }
        f
    }

    /// An arrangement with its masks in it: `{"$": set, …}` is one.
    fn fill(&self, v: &Value, lost: bool) -> Value {
        match v {
            Value::Object(o) if o.contains_key("$") => {
                let set = o["$"].as_u64().unwrap() as usize;
                let clicks = clicks(set, lost);
                let map = json!({"id": self.ids[set][usize::from(lost)], "source": [0, 2]});
                let mut m = json!({"shape": "subject", "map": map, "clicks": clicks});
                o.iter().filter(|(k, _)| *k != "$").for_each(|(k, v)| m[k] = v.clone());
                m
            }
            Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), self.fill(v, lost))).collect(),
            Value::Array(a) => a.iter().map(|v| self.fill(v, lost)).collect(),
            v => v.clone(),
        }
    }

    /// What the user has agreed to is forgotten.
    fn unsay(&self) {
        for map in std::fs::read_dir(self.maps.root()).unwrap().map(|m| m.unwrap().path()) {
            let all = std::fs::read_dir(map).into_iter().flatten().map(|f| f.unwrap());
            let said = all.filter(|f| f.file_name().to_string_lossy().starts_with("agreed-"));
            said.for_each(|f| std::fs::remove_file(f.path()).unwrap());
        }
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// -------------------------------------------------------------------------------- the judge

fn open(v: &Value) -> Result<Project, String> {
    splice_model::migrate::open_any(&v.to_string()).map(|o| o.project).map_err(|e| e.message)
}

type Picture = Vec<[f32; 3]>;

/// How much of the detail that `plain` has in these places is in a picture (in its best channel).
fn seen(plain: &Picture, places: &[usize], picture: &Picture) -> f64 {
    let one = |c: usize| {
        let mean = |p: &Picture| places.iter().map(|i| f64::from(p[*i][c])).sum::<f64>() / places.len() as f64;
        let (a, b) = (mean(plain), mean(picture));
        let (mut both, mut own) = (0.0, 0.0);
        for i in places {
            let x = f64::from(plain[*i][c]) - a;
            both += x * (f64::from(picture[*i][c]) - b);
            own += x * x;
        }
        if own / places.len() as f64 > 0.0008 { (both / own).abs() } else { 0.0 }
    };
    (0..3).map(one).fold(0.0, f64::max)
}

/// Every clip of an arrangement by itself with nothing done to it, also those in nested sequences.
fn bare(p: &Value) -> Vec<Value> {
    const DONE: [&str; 10] = [
        "effects",
        "color",
        "finish",
        "opacity",
        "keyframes",
        "transition",
        "transitionDuration",
        "transitionBefore",
        "enabled",
        "track",
    ];
    let mut out = Vec::new();
    let media = p["media"].as_array().unwrap();
    let of = |id: &Value| media.iter().position(|m| m["id"] == *id);
    for c in p["clips"].as_array().unwrap() {
        let Some(mut item) = of(&c["mediaId"]) else { continue };
        if let Some(angles) = media[item]["multicam"]["angles"].as_array() {
            let shown = c["multicamAngle"].as_u64().unwrap_or(0) as usize;
            let Some(angle) = angles.get(shown).and_then(|a| of(&a["mediaId"])) else { continue };
            item = angle;
        }
        let mut c = c.clone();
        DONE.iter().for_each(|k| drop(c.as_object_mut().unwrap().remove(*k)));
        c["track"] = 1.into();
        let mut q = p.clone();
        q["clips"] = json!([c]);
        q.as_object_mut().unwrap().remove("trackState");
        match media[item]["nestedProject"].is_object() {
            false => out.push(q),
            true => out.extend(bare(&media[item]["nestedProject"]).into_iter().map(|child| {
                let mut q = q.clone();
                q["media"][item]["nestedProject"] = child;
                q
            })),
        }
    }
    out
}

struct Judge<'a> {
    film: &'a Film,
    engine: Engine,
    gpu: &'a Gpu,
}

#[derive(Debug, Clone, Default)]
struct Verdict {
    /// The thing is seen, and would not be if it had been found.
    leaks: bool,
    asks: bool,
    /// How much of it is seen now, and would be then.
    seen: [f64; 2],
}

impl Judge<'_> {
    fn draw(&mut self, p: &Project, frame: i64) -> Result<Picture, String> {
        let drawn = self.engine.render_frame(self.gpu, p, frame, p.width, p.height, Strictness::Monitor);
        let (texture, ..) = drawn.map_err(|e| e.to_string())?;
        let all = splice_render::read_texture(self.gpu, &texture).unwrap().2;
        Ok(all.chunks(4).map(|c| [c[0], c[1], c[2]]).collect())
    }

    fn check(&self, p: &Project, frames: (i64, i64)) -> Result<(), String> {
        maps::check(p, Some(&self.film.maps), &|m| m.path.clone().map(PathBuf::from), frames, &|| true).map(|_| ())
    }

    /// `all`: whether it is drawn also where the export asks. `Err`: it is not a fair arrangement.
    fn judge(&mut self, v: &Value, frame: i64, all: bool) -> Result<Verdict, String> {
        let (found, lost) = (self.film.fill(v, false), open(&self.film.fill(v, true))?);
        let was = open(&found)?;
        self.check(&was, (0, 200))?;
        let mut out = Verdict::default();
        if let Err(e) = self.check(&lost, (frame, frame + 1)) {
            assert!(e.ends_with(subject::LIKE_THIS), "refused as the thing was lost: {e}");
            out.asks = true;
        }
        if out.asks && !all {
            return Ok(out);
        }
        let (then, now) = (self.draw(&was, frame)?, self.draw(&lost, frame)?);
        if same(&then, &now) {
            return Ok(out);
        }
        for plain in bare(&found) {
            let Ok(plain) = open(&plain).and_then(|p| self.draw(&p, frame)) else { continue };
            // (Well inside of the thing: it has nothing of the bluish ground.)
            let ground = |p: &[f32; 3]| p[2] > 1.4 * p[0].max(p[1]) || p.iter().all(|v| *v < 0.004);
            let inside = |i: usize| {
                let (x, y) = (i % W, i / W);
                let fits = x > 2 && y > 2 && x + 3 < W && y + 3 < H;
                fits && (y - 2..=y + 2).all(|y| (x - 2..=x + 2).all(|x| !ground(&plain[y * W + x])))
            };
            let places: Vec<usize> = (0..W * H).filter(|i| inside(*i)).collect();
            if places.len() < 150 {
                continue;
            }
            let [a, b] = [&now, &then].map(|p| seen(&plain, &places, p));
            if a >= 0.45 && b <= 0.15 && a - b > out.seen[0] - out.seen[1] {
                (out.leaks, out.seen) = (true, [a, b]);
            }
        }
        Ok(out)
    }

    /// The same after the user has said yes to `before`, and then changed that. (Where it still looks the same,
    /// the yes is good.)
    fn after_a_yes(&mut self, before: &Value, v: &Value, frame: i64) -> Result<Verdict, String> {
        let was = open(&self.film.fill(before, true))?;
        self.check(&open(&self.film.fill(before, false))?, (0, 200))?;
        for u in subject::uncovered(&was, &self.film.maps, (0, 200)) {
            self.film.maps.agree(&u.map, &u.place, &u.what).unwrap();
        }
        let mut out = self.judge(v, frame, false);
        self.film.unsay();
        if let Ok(o) = &mut out
            && o.leaks
        {
            let now = self.draw(&open(&self.film.fill(v, true))?, frame)?;
            o.leaks = !same(&self.draw(&was, frame)?, &now);
        }
        out
    }
}

fn same(a: &Picture, b: &Picture) -> bool {
    a.iter().zip(b).all(|(x, y)| (0..3).all(|c| (x[c] - y[c]).abs() < 0.02))
}

// ----------------------------------------------------------------------------- arrangements

/// What chance makes them of.
struct Maker<'a> {
    r: Chance,
    film: &'a Film,
    /// Colours that can make it unreadable too.
    strong: bool,
}

impl Maker<'_> {
    fn mask(&mut self) -> Value {
        let r = &mut self.r;
        let mut m = json!({"$": r.n(2)});
        if r.p(20) {
            m = json!({"shape": r.of(&["ellipse", "rectangle"]), "x": 40 + r.n(20), "y": 50,
                       "width": 20 + r.n(90), "height": 20 + r.n(90)});
        }
        if r.p(35) {
            m["invert"] = true.into();
        }
        if r.p(12) {
            m["opacity"] = r.value(json!([0, 30, 70, 100]));
        }
        if r.p(10) {
            m["feather"] = r.n(20).into();
        }
        if r.p(10) {
            m["expansion"] = (r.n(30) as i64 - 10).into();
        }
        if r.p(6) {
            m["enabled"] = false.into();
        }
        m
    }

    fn keys(&mut self, values: Value) -> Value {
        let (mut t, many, r) = (0, 1 + self.r.n(3), &mut self.r);
        let one = |_| {
            t += 1 + r.n(16);
            let mut k = json!({"time": t as f64 * FRAME, "value": r.value(values.clone())});
            if r.p(40) {
                k["interp"] = r.value(json!(["hold", "easeIn", "easeInOut"]));
            }
            k
        };
        (0..many).map(one).collect()
    }

    fn colours(&mut self) -> Value {
        let (r, mut c) = (&mut self.r, json!({}));
        for _ in 0..1 + r.n(2) {
            let (name, mild, strong) = match r.n(9) {
                0 => ("exposure", json!([-1, 0.6]), json!([-1.9, 0.8, 1.3, -3])),
                1 => ("temperature", json!([-60, 80]), json!([-60, 80])),
                2 => ("tint", json!([-60, 80]), json!([-60, 80])),
                3 => ("contrast", json!([70, 130]), json!([30, 60, 150, 200, 5])),
                4 => ("saturation", json!([50, 150]), json!([0, 50, 200])),
                5 | 6 => ("hue", json!([90, 180, -60]), json!([90, 180, -60])),
                7 => ("gain", json!([[1, 1, 1, 0.8]]), json!([[1, 1, 1, 1.6], [1, 0.2, 0.2, 1], [1, 1, 1, 0.4]])),
                _ => ("offset", json!([[0, 0, 0, 0.1]]), json!([[0, 0, 0, -0.25], [0, 0, 0, 0.3]])),
            };
            c[name] = r.value(if self.strong { strong } else { mild });
        }
        c
    }

    fn hides(&mut self) -> Value {
        self.r.value(json!([{"mosaic": 14}, {"mosaic": 20}, {"blur": 15}]))
    }

    fn correction(&mut self, hides: usize) -> Value {
        match self.r.n(100) {
            n if n < hides => self.hides(),
            n if n < hides + 5 => json!({"mosaic": 0, "blur": 0}),
            _ => self.colours(),
        }
    }

    /// A range of colours or of brightness.
    fn range(&mut self) -> Value {
        let r = &mut self.r;
        match r.n(3) {
            0 => json!({"luma": {"low": r.n(50), "high": 60 + r.n(40)}}),
            1 => json!({"hue": {"low": r.n(360), "high": r.n(360), "soft": 10}}),
            _ => json!({"saturation": {"low": r.n(40), "high": 50 + r.n(50)}}),
        }
    }

    /// A clip that shows nothing but the thing, hidden.
    fn cover(&mut self, set: usize) -> Value {
        let mut c = json!({"effects": {"masks": [{"$": set}]}});
        match self.r.n(3) {
            0 => c["color"] = json!({"secondaries": [{"id": 1, "correction": self.hides()}]}),
            1 => c["finish"] = json!({"mosaic": {"amount": 16}}),
            _ => c["color"] = json!({"gain": 1, "secondaries": [{"id": 1, "correction": {"gain": [0, 0, 0, 1]}}]}),
        }
        c
    }

    /// Something done to a clip. `film`: it has a picture that a magic mask is of.
    fn paint(&mut self, c: &mut Value, film: bool) {
        let mut keys = serde_json::Map::new();
        if film && self.r.p(60) {
            let all: Vec<Value> = (0..1 + self.r.n(2)).map(|_| self.mask()).collect();
            for i in 0..all.len() {
                if self.r.p(12) {
                    keys.insert(format!("mask.{i}.opacity"), self.keys(json!([0, 0, 100])));
                }
            }
            c["effects"] = json!({ "masks": all });
            if self.r.p(5) {
                c["effects"]["bypass"] = true.into();
            }
        }
        if self.r.p(8) {
            c["effects"]["blend"] = self.r.value(json!(["multiply", "screen", "darken", "lighten", "difference"]));
        }
        if self.r.p(4) {
            let color = self.r.value(json!(["#d99940", "#1a4080", "#e65c66"]));
            c["effects"]["key"] = json!({"color": color, "similarity": 20});
        }
        if self.r.p(50) {
            let list: Vec<Value> = (1..=1 + self.r.n(2)).map(|id| self.secondary(id, film, &mut keys)).collect();
            c["color"] = json!({ "secondaries": list });
            if self.r.p(10) {
                c["color"]["grade"] = json!({"bypass": true});
            }
            if self.r.p(8) {
                c["color"]["exposure"] = self.r.value(json!([-1, 0.5]));
            }
        }
        if self.r.p(20) {
            let low = self.r.n(60);
            c["finish"] = self.r.value(json!([{"mosaic": {"amount": 16}}, {"mosaic": {"amount": 16}},
                {"blur": {"amount": 20}}, {"lumaKey": {"low": low, "high": 100}}]));
        }
        if self.r.p(8) {
            c["opacity"] = self.r.value(json!([0, 50]));
        }
        if !keys.is_empty() {
            c["keyframes"] = Value::Object(keys);
        }
    }

    fn secondary(&mut self, id: usize, film: bool, keys: &mut serde_json::Map<String, Value>) -> Value {
        let mut s = json!({"id": id, "correction": self.correction(45)});
        if film && self.r.p(75) {
            s["window"] = self.mask();
        } else if self.r.p(40) {
            s["window"] = json!({"shape": "ellipse", "x": 50, "y": 50, "width": 90, "height": 90});
        }
        if self.r.p(15) {
            s["invert"] = true.into();
        }
        if self.r.p(5) {
            s["enabled"] = false.into();
        }
        if self.r.p(25) {
            s["qualifier"] = self.range();
        }
        let dark = if self.strong { -4 } else { -1 };
        for (field, values) in [
            ("mosaic", json!([0, 0, 16])),
            ("blur", json!([0, 0, 10])),
            ("window.opacity", json!([0, 0, 100])),
            ("exposure", json!([0, dark])),
            ("saturation", json!([40, 100])),
            ("contrast", json!([if self.strong { 0 } else { 60 }, 100])),
        ] {
            if self.r.p(5) && (field != "window.opacity" || s["window"].is_object()) {
                keys.insert(format!("secondary.{id}.{field}"), self.keys(values));
            }
        }
        s
    }

    fn media(&self) -> Vec<Value> {
        let file =
            |id: &str, p: &Path| json!({"id": id, "name": id, "src": p, "path": p, "type": "video", "duration": 2});
        // (The same film once more, under another spelling of its path.)
        let again = format!("{}/./clip.mov", self.film.dir.display());
        let made = |id: &str, more: Value| with(json!({"id": id, "name": id, "src": "", "type": "video"}), more);
        vec![
            file("film", &self.film.path),
            file("again", Path::new(&again)),
            file("other", &self.film.other),
            with(file("photo", &self.film.still), json!({"duration": 5})),
            made("part", json!({"duration": 1.75, "parentMediaId": "film", "subclipIn": 0.25, "subclipOut": 2})),
            made("layer", json!({"duration": 10, "adjustment": true})),
        ]
    }

    fn nested(&mut self, child: Value) -> Value {
        let id = format!("s-{}", self.r.n(1 << 20));
        json!({"id": "nest", "name": "nest", "src": "", "type": "video", "duration": 2, "nestedSequence": id,
               "nestedProject": child})
    }

    fn cameras(&mut self, a: &str, b: &str) -> Value {
        json!({"id": "cameras", "name": "cameras", "src": "", "type": "video", "duration": 2,
               "multicam": {"angles": [{"mediaId": a, "duration": 1.7}, {"mediaId": b, "duration": 1.7}],
                            "audioMode": "camera1"}})
    }

    /// Anything.
    fn sequence(&mut self, deep: usize) -> Value {
        let mut media = self.media();
        let mut ids = vec!["film", "film", "film", "film", "film", "film", "again", "part", "other", "layer"];
        if deep > 0 && self.r.p(45) {
            let child = self.sequence(deep - 1);
            media.push(self.nested(child));
            ids.extend(["nest"; 3]);
        }
        if self.r.p(if deep > 0 { 40 } else { 15 }) {
            let of: Vec<&str> = ids.iter().copied().filter(|i| *i != "layer").collect();
            let (a, b) = (self.r.of(&of), self.r.of(&of));
            media.push(self.cameras(a, b));
            ids.extend(["cameras"; 2]);
        }
        let mut clips = Vec::new();
        for track in 1..=1 + self.r.n(3) {
            let mut at = if self.r.p(75) { 0 } else { self.r.n(12) };
            for part in 0..1 + self.r.n(2) {
                let id = self.r.of(&ids);
                let rest = 48 - at.min(40);
                let long = if part == 0 && self.r.p(40) { 8 + self.r.n(rest - 8 + 1) } else { rest };
                clips.push(self.clip(id, track, part, at, long));
                at += long + if self.r.p(15) { self.r.n(4) } else { 0 };
                if at > 40 {
                    break;
                }
            }
        }
        let mut p = sequence(media, clips);
        if self.r.p(8) {
            p["trackState"] = json!({"video:2": {"hidden": true}});
        }
        p
    }

    fn clip(&mut self, id: &str, track: usize, part: usize, at: usize, long: usize) -> Value {
        let mut c = clip(id, track, at, long);
        c["id"] = format!("c{track}{part}").into();
        if id == "cameras" {
            c["multicamAngle"] = self.r.n(2).into();
        } else if id != "layer" {
            match self.r.n(100) {
                0..10 => (c["reverse"], c["in"]) = (true.into(), 0.into()),
                10..20 => c["speed"] = self.r.value(json!([0.5, 1.3])),
                20..45 => c["in"] = (self.r.n(20) as f64 * FRAME).into(),
                _ => {}
            }
        }
        if id != "layer" && self.r.p(if part > 0 { 50 } else { 6 }) {
            c["transition"] = self.r.value(json!(["dissolve", "wipe", "fade"]));
            c["transitionDuration"] = ((4 + self.r.n(14)) as f64 * FRAME).into();
            if part > 0 && self.r.p(50) {
                c["transitionBefore"] = ((1 + self.r.n(4)) as f64 * FRAME).into();
                c["in"] = ((6 + self.r.n(10)) as f64 * FRAME).into();
            }
        }
        if self.r.p(4) {
            c["enabled"] = false.into();
        }
        self.paint(&mut c, matches!(id, "film" | "again" | "part"));
        c
    }

    /// One of the ways to hide a thing that go wrong most easily, with anything beside it. They take turns.
    fn hidden(&mut self, way: u64) -> Value {
        let (set, at) = (self.r.n(2), self.r.n(20));
        let mut media = self.media();
        let film = |id: &str, track: usize, more: Value| with(clip(id, track, 0, 48), more);
        let mut clips = match way % 10 {
            // In a nested sequence that is an angle; the item may be a copy of the first angle's, as it once was.
            0 => {
                let first = self.r.p(50);
                let inside = if first { self.hiding(set) } else { json!({}) };
                let child = sequence(self.media(), vec![film(if first { "film" } else { "other" }, 1, inside)]);
                let nest = self.nested(child);
                let mut cameras = self.cameras("nest", "film");
                if self.r.p(50) {
                    cameras["nestedProject"] = nest["nestedProject"].clone();
                }
                media.extend([nest, cameras]);
                let mut all = vec![film("cameras", 1, json!({"multicamAngle": usize::from(!first)}))];
                if !first {
                    let cover = self.cover(set);
                    all.push(film("film", 2, cover));
                }
                all
            }
            // A picture file, from any time on.
            1 => {
                let cover = self.cover(STILL);
                let from = |track: usize| with(clip("photo", track, at, 48 - at), json!({"in": 0}));
                vec![from(1), with(from(2), cover)]
            }
            // A colour, and what goes by it: after it on the clip, on a layer above, or on the nested sequence.
            2..=4 => {
                let tint = self.r.value(json!([{"hue": 100}, {"hue": 120}, {"hue": 180}, {"temperature": -100}]));
                // (Most often one that the thing has with it and not without: it is orange.)
                let range = match tint["hue"].is_i64() && self.r.p(80) {
                    true => json!({"hue": {"low": 60 + self.r.n(50), "high": 240 + self.r.n(60)}}),
                    false => self.range(),
                };
                let first = json!({"id": 1, "window": {"$": set}, "correction": tint});
                let mut then = json!({"id": 2, "qualifier": range, "correction": self.hides()});
                if self.r.p(30) {
                    let field = self.r.of(&["mosaic", "blur"]);
                    then["correction"] = json!({});
                    then["keys"] =
                        json!({format!("secondary.2.{field}"): [{"time": 0, "value": 0}, {"time": 0.5, "value": 18}]});
                }
                let keys = then.as_object_mut().unwrap().remove("keys").unwrap_or(json!({}));
                let does = |list: Value, keys: Value| json!({"color": {"secondaries": list}, "keyframes": keys});
                match way % 10 {
                    2 => vec![film("film", 1, does(json!([first, then]), keys))],
                    3 => vec![
                        film("film", 1, does(json!([first]), json!({}))),
                        film("layer", 2, with(does(json!([then]), keys), json!({"in": 0}))),
                    ],
                    _ => {
                        let child = sequence(self.media(), vec![film("film", 1, does(json!([first]), json!({})))]);
                        media.push(self.nested(child));
                        vec![film("nest", 1, does(json!([then]), keys))]
                    }
                }
            }
            // The other side of a wipe, on the one track.
            5 => {
                let (cut, long) = (18 + self.r.n(14), 10 + self.r.n(8));
                let wipe = json!({"transition": "wipe", "transitionDuration": long as f64 * FRAME});
                let next = with(clip("film", 2, cut, 48 - cut), with(self.cover(set), wipe));
                vec![clip("other", 1, 0, 48), clip("film", 2, 0, cut), next]
            }
            // Over the film: the same item, a subclip of it, or another one of the same file.
            6 | 7 => {
                let (below, cover) = (self.r.of(&["film", "again", "part"]), self.cover(set));
                vec![film(below, 1, json!({})), film(self.r.of(&["film", "again"]), 2, cover)]
            }
            // It is dark, as the same is taken from it.
            8 => vec![
                film("film", 1, json!({"effects": {"masks": [{"$": set}]}})),
                film("film", 2, json!({"effects": {"blend": "difference"}})),
            ],
            _ => {
                let hiding = self.hiding(set);
                vec![film("film", 1, hiding)]
            }
        };
        if self.r.p(25) {
            let id = self.r.of(&["other", "layer"]);
            let (track, at) = (1 + clips.len(), self.r.n(30));
            clips.push(self.clip(id, track, 0, at, 48 - at));
        }
        clips.iter_mut().enumerate().for_each(|(i, c)| c["id"] = format!("c{i}").into());
        sequence(media, clips)
    }

    fn hiding(&mut self, set: usize) -> Value {
        let hides = self.hides();
        json!({"color": {"secondaries": [{"id": 1, "window": {"$": set}, "correction": hides}]}})
    }
}

/// What an arrangement may have been before.
fn earlier(r: &mut Chance, v: &Value) -> Value {
    fn turn(v: &mut Value) {
        match v {
            Value::Object(o) if o.contains_key("$") => {
                let turned = o.get("invert") != Some(&true.into());
                o.insert("invert".into(), turned.into());
            }
            Value::Object(o) => o.values_mut().for_each(turn),
            Value::Array(a) => a.iter_mut().for_each(turn),
            _ => {}
        }
    }
    let (mut was, clips) = (v.clone(), v["clips"].as_array().unwrap());
    match r.n(3) {
        // The masks the other way round.
        0 => turn(&mut was),
        // All of it under something else.
        1 => {
            let mut top = clip("other", 9, 0, 48);
            top["id"] = "top".into();
            was["clips"].as_array_mut().unwrap().push(top);
        }
        _ if clips.is_empty() => {}
        _ => was["clips"] = r.of(&less(&v["clips"])),
    }
    was
}

fn with(mut v: Value, more: Value) -> Value {
    more.as_object().unwrap().iter().for_each(|(k, m)| v[k] = m.clone());
    v
}

/// `long` frames from frame `at` on, in time with its file.
fn clip(id: &str, track: usize, at: usize, long: usize) -> Value {
    let from = if id == "layer" { 0.0 } else { at as f64 * FRAME };
    json!({"id": format!("{id}{track}"), "mediaId": id, "type": "video", "track": track, "start": at as f64 * FRAME,
           "duration": long as f64 * FRAME, "in": from})
}

fn sequence(media: Vec<Value>, clips: Vec<Value>) -> Value {
    json!({"name": "s", "width": W, "height": H, "fps": 24, "media": media, "clips": clips})
}

/// The same with one thing less, in every way.
fn less(v: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    match v {
        Value::Object(o) => {
            for (k, own) in o {
                let mut w = o.clone();
                w.remove(k);
                out.push(Value::Object(w));
                out.extend(less(own).into_iter().map(|s| with(v.clone(), json!({ k: s }))));
            }
        }
        Value::Array(a) => {
            for (i, own) in a.iter().enumerate() {
                let mut w = a.clone();
                w.remove(i);
                out.push(Value::Array(w));
                out.extend(less(own).into_iter().map(|s| {
                    let mut w = a.clone();
                    w[i] = s;
                    Value::Array(w)
                }));
            }
        }
        _ => {}
    }
    out
}

/// Without what hides by anything but its colour.
fn only_colours(v: &Value) -> Value {
    const OTHERS: [&str; 5] = ["mosaic", "blur", "qualifier", "lumaKey", "key"];
    match v {
        Value::Object(o) => {
            let kept = o.iter().filter(|(k, _)| !OTHERS.iter().any(|n| k.rsplit('.').next() == Some(n)));
            kept.map(|(k, v)| (k.clone(), only_colours(v))).collect()
        }
        Value::Array(a) => a.iter().map(only_colours).collect(),
        v => v.clone(),
    }
}

// ------------------------------------------------------------------------------- the search

#[test]
fn an_export_asks_wherever_a_lost_thing_is_seen() {
    let Some(gpu) = common::gpu() else { return };
    let number = |name: &str, or: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let (seed, seconds) = (number("SPLICE_SEARCH_SEED", 1), number("SPLICE_SEARCH_SECONDS", 20));
    let all = std::env::var_os("SPLICE_SEARCH_ALL").is_some();
    let film = Film::new(if all { seed as usize % LOOKS.len() } else { 0 });
    let options = EngineOptions { maps: Some(film.maps.clone()), ..Default::default() };
    let mut j = Judge { film: &film, engine: Engine::new(&gpu, options), gpu: &gpu };
    let (begun, long) = (Instant::now(), Duration::from_secs(seconds));
    let [mut arrangements, mut unfair, mut frames, mut leaks, mut asked, mut calm, mut by_colour, mut yes] = [0; 8];
    let mut missed: Vec<String> = Vec::new();
    for n in 0.. {
        if begun.elapsed() > long || missed.len() > 4 {
            break;
        }
        let mut m = Maker { r: Chance(tm::Rng::new(seed * 1_000_000 + n)), film: &film, strong: all };
        let v = if n % 3 == 0 { m.sequence(2) } else { m.hidden(n - n / 3) };
        if !v.to_string().contains("\"$\"") {
            continue;
        }
        arrangements += 1;
        for _ in 0..3 {
            let frame = if m.r.p(70) { 26 + m.r.n(16) } else { m.r.n(FRAMES) } as i64;
            let look = all || asked < 5;
            let (mut found, asks);
            match j.judge(&v, frame, look) {
                Err(_) => {
                    unfair += 1;
                    break;
                }
                Ok(o) => {
                    (frames, asks) = (frames + 1, o.asks);
                    found = (o.leaks && !o.asks).then(|| (v.clone(), None));
                    leaks += usize::from(o.leaks);
                    asked += usize::from(o.leaks && o.asks);
                    calm += usize::from(look && !o.leaks && o.asks);
                }
            }
            // It asks: also if the user has said yes to what it was before a change.
            if asks {
                let was = earlier(&mut m.r, &v);
                if let Ok(o) = j.after_a_yes(&was, &v, frame) {
                    yes += 1;
                    if o.leaks && !o.asks {
                        found = Some((v.clone(), Some(was)));
                    }
                }
            }
            let Some((is, was)) = found else { continue };
            let still = |j: &mut Judge<'_>, v: &Value| {
                let o = match &was {
                    Some(was) => j.after_a_yes(was, v, frame),
                    None => j.judge(v, frame, false),
                };
                o.is_ok_and(|o| o.leaks && !o.asks)
            };
            if all && still(&mut j, &only_colours(&is)) {
                by_colour += 1;
                let text = only_colours(&is["clips"]);
                println!("By colour: seed {}, frame {frame}: {text}", seed * 1_000_000 + n);
                continue;
            }
            // (As small as it gets in a while. After a yes the change is what counts.)
            let (mut small, since) = (is, Instant::now());
            while was.is_none()
                && let Some(s) = less(&small)
                    .into_iter()
                    .take_while(|_| since.elapsed() < Duration::from_secs(12))
                    .find(|s| still(&mut j, s))
            {
                small = s;
            }
            let text = |v: &Value| v.to_string().replace(film.dir.to_str().unwrap(), "");
            let after = was.as_ref().map_or(String::new(), |w| format!("\n  after a yes to {}", text(w)));
            missed.push(format!("seed {}, frame {frame}: {}{after}", seed * 1_000_000 + n, text(&small)));
            break;
        }
    }
    println!(
        "SEARCH seed {seed}: {arrangements} arrangements ({unfair} not fair), {frames} frames; seen only as it was lost \
         {leaks}: asked {asked}, by colour {by_colour}, NOT {}; asked though not seen {calm}; changed after a yes {yes}",
        missed.len()
    );
    assert!(missed.is_empty(), "something hidden is seen and nobody is asked:\n{}", missed.join("\n"));
    assert!(asked > 0 || seconds < 20, "it was to be seen in a few");
}
