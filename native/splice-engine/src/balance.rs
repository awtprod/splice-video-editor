//! Auto balance and shot match: ordinary values for a clip's grade, found by measuring its picture.
//!
//! Both work on the pictures the engine itself draws of the clip, a few of them spread over the part
//! in use, small and without what is not its grade (placement, crop, effects, fades, noise reduction).
//! So the input colour or LUT, a camera RAW's development, a nested sequence, a speed ramp and an HDR
//! source count as they do on the monitor. They look for the values of a few controls that bring what
//! is measured to where it should be, by drawing the pictures again with other values
//! (damped least squares: Levenberg and Marquardt), always from the same start, so the same
//! clip gets the same values however often it is asked.
//!
//! * [`auto`]: exposure, contrast, whites and blacks so that the picture reaches from black to white with its
//!   middle in the middle, and temperature and tint so that what is nearly grey is grey. It judges the
//!   picture as the Basic controls leave it: the wheels, the curves, the secondaries and the look are
//!   the user's own on top of it, and stay.
//! * [`near`]: exposure, contrast, highlights, shadows, whites, blacks, temperature and tint so that the clip looks
//!   as another one does, each as it is shown, with all of its grade.
//!
//! What is nearly grey is looked for on the pictures as they are: the colour that many pixels lie
//! round, of different brightnesses, that an ordinary light would make of grey ([`likely`]) and not
//! farther from it than [`REACH`]. A green wood, a blue wall or a face alone has none, and the colours
//! are left alone.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use splice_model::ClipId;
use splice_model::schema::{Clip, ClipColor, Grade, Project};
use splice_render::Gpu;

use crate::plan::Strictness;
use crate::{Engine, EngineError, NoticeKind};

/// A control that is set.
struct Knob {
    name: &'static str,
    neutral: f64,
    /// One unit of the search, in the control's own.
    unit: f64,
    /// The most it is moved, in units.
    most: f64,
    /// How small a step of it a person would type.
    step: f64,
}

const fn knob(name: &'static str, neutral: f64, unit: f64, most: f64, step: f64) -> Knob {
    Knob { name, neutral, unit, most, step }
}

const CONTROLS: [Knob; 8] = [
    knob("exposure", 0.0, 1.0, 2.0, 0.01),
    knob("whites", 0.0, 100.0, 1.0, 0.5),
    knob("blacks", 0.0, 100.0, 1.0, 0.5),
    knob("contrast", 100.0, 100.0, 0.6, 0.5),
    knob("temperature", 0.0, 100.0, 1.0, 0.5),
    knob("tint", 0.0, 100.0, 1.0, 0.5),
    knob("highlights", 0.0, 100.0, 1.0, 0.5),
    knob("shadows", 0.0, 100.0, 1.0, 0.5),
];
/// How many of them [`auto`] sets (the first ones).
const AUTO: usize = 6;
/// And how many when nothing is grey: not the white balance.
const BRIGHTNESS: usize = 4;
/// The width the pictures are measured at.
const WIDTH: u32 = 128;
/// How many pictures, at most.
const FRAMES: usize = 7;
/// How far from grey a cast may be to be one: the length of (ln red/green, ln blue/green). The
/// controls reach a little farther.
const REACH: f64 = 0.4;
/// A pixel is one of the nearly grey ones within this of their middle.
const NEAR: f64 = 0.07;
/// Colours are counted in cells of this size, so many to each side of grey.
const CELL: f64 = 0.02;
const CELLS: i32 = 21;
/// A colour less likely than this to be a light's ([`likely`]) is a thing's own.
const UNLIKELY: f64 = 0.3;
/// The part of the picture they have to be for the cast to count in full.
const ENOUGH: f64 = 0.06;
/// A picture whose brightest parts are under this is black.
const BLACK: f64 = 0.05;
/// Where [`auto`] puts white, black, and the middle at most and at least.
const WHITE: f64 = 0.93;
const DARK: f64 = 0.02;
const MIDDLE: (f64, f64) = (0.22, 0.5);
/// The parts of the brightnesses a match compares.
const PARTS: [f64; 7] = [0.02, 0.1, 0.25, 0.5, 0.75, 0.9, 0.98];
const LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];

/// What was found.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// The controls' values by name. Every other setting of the clip is to stay (its white balance
    /// too, when [`Found::no_grey`]).
    pub values: Vec<(&'static str, f64)>,
    /// The cast could not be judged: nothing in the picture is nearly grey ([`auto`]).
    pub no_grey: bool,
    /// How far the clip is from the other now and was before, in 0..1 of the signal ([`near`]).
    pub left: f64,
    pub before: f64,
}

impl Found {
    /// The values written into a clip's colour.
    pub fn put(&self, color: &mut ClipColor) {
        for (name, v) in &self.values {
            let neutral = CONTROLS.iter().find(|k| k.name == *name).map_or(0.0, |k| k.neutral);
            let v = (*v != neutral).then_some(*v);
            match *name {
                "contrast" => color.contrast = v,
                "exposure" => color.exposure = v,
                "temperature" => color.temperature = v,
                "tint" => color.tint = v,
                name => {
                    if let Some(at) = color.tone_mut(name) {
                        *at = v;
                    }
                }
            }
        }
    }
}

/// Why nothing was found.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// In words for the user.
    Cannot(String),
    Cancelled,
}

impl From<EngineError> for Refusal {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::Cancelled => Refusal::Cancelled,
            e => Refusal::Cannot(e.to_string()),
        }
    }
}

/// How a search goes on, and how it is stopped.
#[derive(Debug, Default)]
pub struct Control {
    pub cancel: AtomicBool,
    /// In thousandths.
    pub done: AtomicU32,
}

fn cannot<T>(why: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal::Cannot(why.into()))
}

/// Why clip `id` cannot be measured (all that is known without its picture).
pub fn check(p: &Project, id: &str) -> Result<(), String> {
    let c = p.clip(id).ok_or("That clip is gone.")?;
    if c.kind == splice_model::schema::ClipKind::Audio {
        return Err("A sound clip has no picture to measure.".into());
    }
    if c.kind == splice_model::schema::ClipKind::Title {
        return Err("A title is not balanced: its colours are the ones chosen for it.".into());
    }
    let media = p.media_of(c).ok_or("The clip has no media.")?;
    if media.adjustment == Some(true) {
        return Err("An adjustment clip has no picture of its own. Balance the clips under it.".into());
    }
    if media.native_generator.is_some() {
        return Err("A generated picture is not balanced: its colours are the ones chosen for it.".into());
    }
    Ok(())
}

/// Why the controls of clip `id` that a search sets cannot be set.
pub fn check_free(p: &Project, id: &str, all: bool) -> Result<(), String> {
    check(p, id)?;
    let Some(c) = p.clip(id) else { return Ok(()) };
    if c.color.as_ref().and_then(|c| c.grade.as_ref()).is_some_and(|g| g.bypass == Some(true)) {
        return Err("The clip's grade is bypassed. Switch Bypass off first.".into());
    }
    let controls = &CONTROLS[..if all { CONTROLS.len() } else { AUTO }];
    let keyed = |name: &str| c.keyframes.as_ref().and_then(|k| k.get(name)).is_some_and(|k| !k.is_empty());
    let keyed: Vec<&str> = controls.iter().map(|k| k.name).filter(|n| keyed(n)).collect();
    if let [first, more @ ..] = keyed.as_slice() {
        let and = if more.is_empty() { String::new() } else { format!(" and {} more", more.len()) };
        return Err(format!(
            "The clip has keyframes of its {first}{and}. Switch their stopwatch off first: one value is found for the \
             whole clip."
        ));
    }
    Ok(())
}

/// Values that balance clip `id` of `p`.
pub fn auto(engine: &mut Engine, gpu: &Gpu, p: &Project, id: &str, control: &Control) -> Result<Found, Refusal> {
    check_free(p, id, false).map_err(Refusal::Cannot)?;
    let mut shot = Shot::new(p, id, |c| {
        if let Some(color) = &mut c.color {
            // (The pivot is where the contrast turns.)
            color.grade = color.grade.take().map(|g| Grade { pivot: g.pivot, ..Default::default() });
            color.lut = None;
            color.lut_intensity = None;
            color.secondaries = None;
        }
    })?;
    let mut start = shot.pictures(engine, gpu, control, &[0.0; AUTO])?;
    let mut looked = Looked::new(&start, shot.size)?;
    let grey = looked.grey(&start);
    if grey.is_none() {
        // Its colours stay as they are, white balance and all, and it is balanced as it looks with them.
        let own = p.clip(id).and_then(|c| c.color.as_ref()).map(|c| (c.temperature, c.tint));
        shot.edit(|c| (c.color.iter_mut()).for_each(|c| (c.temperature, c.tint) = own.unwrap_or_default()));
        start = shot.pictures(engine, gpu, control, &[0.0; BRIGHTNESS])?;
        looked = Looked::new(&start, shot.size)?;
    }
    let mut halves = [Vec::new(), Vec::new()];
    if let Some(g) = &grey {
        halves[0] = g.pixels.clone();
        halves[0].sort_by(|a, b| luma(start[a.0][a.1]).total_cmp(&luma(start[b.0][b.1])));
        halves[1] = halves[0].split_off(g.pixels.len() / 2);
    }
    let aim = |now: &[Picture]| {
        let light = looked.brightness(now);
        let middle = light.part(0.5);
        let mut r = vec![
            light.part(0.99) - WHITE,
            1.5 * (light.part(0.01) - DARK),
            // A window at night stays one: the middle only holds the exposure back.
            1.2 * (middle - MIDDLE.1).max(0.0),
            0.5 * (MIDDLE.0 - middle).max(0.0),
        ];
        if let Some(g) = &grey {
            // (The dark ones and the light ones by themselves: contrast works before the white balance, so
            // it can pull them apart, and against haze it brings them together.)
            for half in &halves {
                r.extend(looked.cast(now, half).map(|v| v * g.sure * 2.0));
            }
        }
        r
    };
    let hold: [f64; AUTO] = [0.04, 0.06, 0.06, 0.2, 0.02, 0.02];
    let hold = if grey.is_some() { &hold[..] } else { &hold[..BRIGHTNESS] };
    let x = search(engine, gpu, control, &mut shot, start.clone(), hold, &aim)?;
    Ok(Found { no_grey: grey.is_none(), ..found(&x) })
}

/// Values that bring clip `id` of `p` near to how clip `to` looks.
pub fn near(
    engine: &mut Engine,
    gpu: &Gpu,
    p: &Project,
    (id, to): (&str, &str),
    control: &Control,
) -> Result<Found, Refusal> {
    if id == to {
        return cannot("Choose another clip to match this one to.");
    }
    check_free(p, id, true).map_err(Refusal::Cannot)?;
    check(p, to).map_err(Refusal::Cannot)?;
    let there = Shot::new(p, to, |_| {})?.pictures(engine, gpu, control, &[])?;
    let its = Shot::new(p, to, |_| {})?.size;
    let model = Looked::new(&there, its).map_err(|e| of_the_other(p, to, e))?;
    let mut shot = Shot::new(p, id, |_| {})?;
    let start = shot.pictures(engine, gpu, control, &[0.0; CONTROLS.len()])?;
    let looked = Looked::new(&start, shot.size)?;
    let parts = |light: &Brightness| PARTS.map(|q| light.part(q));
    let want = parts(&model.brightness(&there));
    // The cast by what is nearly grey in both; without that, by all of their colours, for less.
    let (cast, pixels, weight) = match (model.grey(&there), looked.grey(&start)) {
        (Some(a), Some(b)) => (model.cast(&there, &a.pixels), b.pixels, a.sure.min(b.sure)),
        _ => {
            let all = looked.coloured(&start);
            (model.cast(&there, &model.coloured(&there)), all, 0.5)
        }
    };
    let aim = |now: &[Picture]| {
        let have = parts(&looked.brightness(now));
        let mut r: Vec<f64> = have.iter().zip(want).map(|(a, b)| a - b).collect();
        r.extend(looked.cast(now, &pixels).iter().zip(cast).map(|(a, b)| (a - b) * weight));
        r
    };
    let far = |now: &[Picture]| aim(now).iter().map(|v| v.abs()).fold(0.0, f64::max);
    let hold = [0.02, 0.03, 0.03, 0.15, 0.01, 0.01, 0.05, 0.05];
    // (As the clip is now, for the report.)
    let as_is = Shot::as_it_is(p, id)?.pictures(engine, gpu, control, &[])?;
    let x = search(engine, gpu, control, &mut shot, start.clone(), &hold, &aim)?;
    let found = found(&x);
    shot.edit(|c| found.put(c.color.get_or_insert_with(Default::default)));
    let last = shot.pictures(engine, gpu, control, &[])?;
    // (Behind a LUT with steps the search may see no slope. It never makes a clip worse than it was.)
    let off = |now: &[Picture]| aim(now).iter().map(|v| v * v).sum::<f64>();
    if off(&last) >= off(&as_is) {
        let own = p.clip(id).and_then(|c| c.color.clone()).unwrap_or_default();
        let values = CONTROLS.iter().map(|k| (k.name, value_of(&own, k))).collect();
        return Ok(Found { values, left: far(&as_is), before: far(&as_is), ..found });
    }
    Ok(Found { left: far(&last), before: far(&as_is), ..found })
}

/// What a clip's colour has a control at.
fn value_of(c: &ClipColor, k: &Knob) -> f64 {
    let v = match k.name {
        "contrast" => c.contrast,
        "exposure" => c.exposure,
        "temperature" => c.temperature,
        "tint" => c.tint,
        name => splice_model::grade::TONE
            .iter()
            .any(|t| t.0 == name)
            .then(|| c.clone().tone_mut(name).and_then(|v| *v))
            .flatten(),
    };
    v.unwrap_or(k.neutral)
}

fn of_the_other(p: &Project, id: &str, e: Refusal) -> Refusal {
    let name = p.clip(id).and_then(|c| p.media_of(c)).map(|m| m.name.clone()).unwrap_or_default();
    match e {
        Refusal::Cannot(why) => Refusal::Cannot(format!("{name}: {why}")),
        e => e,
    }
}

/// The search's place in the controls' own units, in steps a person would type.
fn found(x: &[f64]) -> Found {
    let values = CONTROLS.iter().zip(x).map(|(k, x)| {
        let v = ((k.neutral + x * k.unit) / k.step).round() * k.step;
        // (Not the other zero, and no digits a person would not type.)
        (k.name, if v == 0.0 { 0.0 } else { (v * 100.0).round() / 100.0 })
    });
    Found { values: values.collect(), no_grey: false, left: 0.0, before: 0.0 }
}

/// A clip alone in its sequence, at its own time.
struct Shot {
    project: Project,
    id: ClipId,
    frames: Vec<i64>,
    size: (u32, u32),
}

/// One measured picture: its signal, three values a pixel.
type Picture = Vec<[f32; 3]>;

impl Shot {
    fn as_it_is(p: &Project, id: &str) -> Result<Shot, Refusal> {
        let mut project = p.clone();
        let Some(clip) = p.clip(id) else { return cannot("That clip is gone.") };
        let mut c: Clip = (**clip).clone();
        // What is not its grade (its speed, its angle and its RAW settings stay).
        c.enabled = None;
        c.opacity = None;
        c.transform = None;
        c.transition = None;
        c.transition_clock = None;
        c.picture_dip = None;
        c.fade_clock = None;
        c.fade_in = None;
        c.fade_out = None;
        c.effects = None;
        c.finish = None;
        c.denoise = None;
        // (Where it is, too: alone here, what it follows or stands in would be gone.)
        (c.placed, c.corner_pin) = (None, None);
        splice_model::follow::set_of(&mut c, None, None);
        if let Some(k) = &mut c.keyframes {
            let place = |n: &str| ["opacity", "x", "y", "scale", "rotation"].contains(&n) || n.starts_with("pin.");
            k.retain(|name, _| !place(name));
        }
        let (start, stop) = (project.frame_rate.frame_floor(c.start), project.frame_rate.frame_floor(c.end()));
        let id = c.id.clone();
        project.clips = std::iter::once(std::sync::Arc::new(c)).collect();
        project.track_state = None;
        project.captions = None;
        let n = (stop - start).max(1);
        let many = FRAMES.min(n as usize) as i64;
        let frames = (0..many).map(|i| start + (n * (2 * i + 1)) / (2 * many)).collect();
        let height = (u64::from(WIDTH) * u64::from(p.height)).div_ceil(u64::from(p.width.max(1)));
        // (No sequence is a hundred times as high as wide.)
        Ok(Shot { project, id, frames, size: (WIDTH, height.clamp(16, 1024) as u32) })
    }

    /// With the controls a search sets at 0.
    fn new(p: &Project, id: &str, change: impl FnOnce(&mut Clip)) -> Result<Shot, Refusal> {
        let mut shot = Shot::as_it_is(p, id)?;
        shot.edit(change);
        Ok(shot)
    }

    fn edit(&mut self, change: impl FnOnce(&mut Clip)) {
        if let Some(i) = self.project.clips.position(&self.id) {
            change(&mut self.project.clips.make_mut(i));
        }
    }

    /// The pictures with the controls at `x` (as many of them as it has).
    fn pictures(
        &mut self,
        engine: &mut Engine,
        gpu: &Gpu,
        control: &Control,
        x: &[f64],
    ) -> Result<Vec<Picture>, Refusal> {
        if !x.is_empty() {
            let values = CONTROLS.iter().zip(x).map(|(k, x)| (k.name, k.neutral + x * k.unit)).collect();
            let found = Found { values, no_grey: false, left: 0.0, before: 0.0 };
            self.edit(|c| found.put(c.color.get_or_insert_with(Default::default)));
        }
        // (The same few frames are drawn some sixty times.)
        let kept = std::mem::replace(&mut engine.keep_passed, false);
        let pictures = self.drawn(engine, gpu, control);
        engine.keep_passed = kept;
        pictures
    }

    fn drawn(&self, engine: &mut Engine, gpu: &Gpu, control: &Control) -> Result<Vec<Picture>, Refusal> {
        let mut out = Vec::with_capacity(self.frames.len());
        for frame in &self.frames {
            if control.cancel.load(Ordering::Relaxed) {
                return Err(Refusal::Cancelled);
            }
            let (w, h) = self.size;
            let (tex, _, report) = engine.render_frame(gpu, &self.project, *frame, w, h, Strictness::Monitor)?;
            if let Some(why) = report.notices.iter().find_map(|n| match &n.kind {
                NoticeKind::NoPicture(why) => Some(why.clone()),
                // (A window that follows another clip is where it was put.)
                NoticeKind::Warning(why) if n.clip.is_some() => Some(why.clone()),
                _ => None,
            }) {
                return cannot(format!("Its picture cannot be measured: {why}."));
            }
            let (_, _, px) = splice_render::read_texture(gpu, &tex).map_err(EngineError::from)?;
            out.push(px.as_chunks::<4>().0.iter().map(|p| [p[0], p[1], p[2]]).collect());
        }
        Ok(out)
    }
}

fn luma(p: [f32; 3]) -> f64 {
    (0..3).map(|c| LUMA[c] * f64::from(p[c])).sum()
}

/// The brightnesses of pictures, in order.
struct Brightness(Vec<f32>);

impl Brightness {
    /// The brightness that part `q` of the pixels are under.
    fn part(&self, q: f64) -> f64 {
        let at = q * (self.0.len() - 1) as f64;
        let i = (at as usize).min(self.0.len() - 2);
        let (a, b) = (f64::from(self.0[i]), f64::from(self.0[i + 1]));
        a + (b - a) * (at - i as f64)
    }
}

/// The pixels that are measured, by their picture and place: always the same ones.
struct Looked {
    pixels: Vec<(usize, usize)>,
}

/// The nearly grey ones.
struct Grey {
    pixels: Vec<(usize, usize)>,
    /// From 0 to 1.
    sure: f64,
}

impl Looked {
    /// Leaves out pictures that are black and black bars round them.
    fn new(pictures: &[Picture], (w, h): (u32, u32)) -> Result<Looked, Refusal> {
        let (w, h) = (w as usize, h as usize);
        let top = |p: &Picture| {
            let mut v: Vec<f32> = p.iter().map(|p| luma(*p) as f32).collect();
            v.sort_by(f32::total_cmp);
            f64::from(v[(v.len() - 1) * 99 / 100])
        };
        let lit: Vec<usize> = (0..pictures.len()).filter(|i| top(&pictures[*i]) > BLACK).collect();
        if lit.is_empty() {
            return cannot("The picture is black in the part of the clip in use: there is nothing to judge.");
        }
        let dark = |x: usize, y: usize| lit.iter().all(|i| luma(pictures[*i][y * w + x]) < 0.02);
        let row = |y: &usize| !(0..w).all(|x| dark(x, *y));
        let column = |x: &usize| !(0..h).all(|y| dark(*x, y));
        let ends = |a: Option<usize>, b: Option<usize>| a.unwrap_or(0)..b.map_or(0, |b| b + 1);
        let rows = ends((0..h).find(row), (0..h).rev().find(row));
        let columns = ends((0..w).find(column), (0..w).rev().find(column));
        let mut pixels = Vec::new();
        for i in lit {
            for y in rows.clone() {
                pixels.extend(columns.clone().map(|x| (i, y * w + x)));
            }
        }
        let looked = Looked { pixels };
        let light = looked.brightness(pictures);
        if light.part(0.99) - light.part(0.01) < 0.02 {
            return cannot("The picture is one even colour in the part of the clip in use: there is nothing to judge.");
        }
        Ok(looked)
    }

    fn brightness(&self, pictures: &[Picture]) -> Brightness {
        let mut v: Vec<f32> = self.pixels.iter().map(|(i, at)| luma(pictures[*i][*at]) as f32).collect();
        v.sort_by(f32::total_cmp);
        Brightness(v)
    }

    /// The pixels whose colour can be told: not too dark, and no channel at its end.
    fn coloured(&self, pictures: &[Picture]) -> Vec<(usize, usize)> {
        let good = |p: [f32; 3]| p.iter().all(|c| (0.02..0.99).contains(c)) && luma(p) > 0.06;
        self.pixels.iter().copied().filter(|(i, at)| good(pictures[*i][*at])).collect()
    }

    /// The mean colour of `pixels` as (ln red/green, ln blue/green).
    fn cast(&self, pictures: &[Picture], pixels: &[(usize, usize)]) -> [f64; 2] {
        let sum = pixels.iter().fold([0.0; 2], |sum, (i, at)| {
            let r = ratios(pictures[*i][*at]);
            [sum[0] + r[0], sum[1] + r[1]]
        });
        sum.map(|v| v / pixels.len().max(1) as f64)
    }

    /// The nearly grey pixels (`None`: there are none to speak of).
    ///
    /// Colours in groups, each as likely as it is big, as the light that would make a grey of it is
    /// ordinary ([`likely`]), and as it has light and dark in it. The nearest to grey need not be it:
    /// under a lamp's light a blue sky is.
    fn grey(&self, pictures: &[Picture]) -> Option<Grey> {
        let all = self.coloured(pictures);
        let colours: Vec<[f64; 2]> = all.iter().map(|(i, at)| ratios(pictures[*i][*at])).collect();
        let middle = |i: i32| f64::from(i) * CELL;
        let mut cells = vec![0u32; (2 * CELLS + 1).pow(2) as usize];
        let cell = |x: i32, y: i32| ((y + CELLS) * (2 * CELLS + 1) + x + CELLS) as usize;
        for c in &colours {
            let [x, y] = c.map(|v| (v / CELL).round() as i32);
            if x.abs() <= CELLS && y.abs() <= CELLS {
                cells[cell(x, y)] += 1;
            }
        }
        let reach = (NEAR / CELL) as i32;
        let count = |x: i32, y: i32| -> u32 {
            let part = |dy: i32| {
                let wide = f64::from(reach * reach - dy * dy).sqrt() as i32;
                (-wide..=wide)
                    .filter(|dx| (x + dx).abs() <= CELLS && (y + dy).abs() <= CELLS)
                    .map(|dx| cells[cell(x + dx, y + dy)])
                    .sum::<u32>()
            };
            (-reach..=reach).map(part).sum()
        };
        let mut groups: Vec<(f64, [f64; 2])> = Vec::new();
        for y in -CELLS..=CELLS {
            for x in -CELLS..=CELLS {
                let at = [middle(x), middle(y)];
                let light = likely(at);
                if at[0].hypot(at[1]) < REACH && light > UNLIKELY {
                    groups.push((f64::from(count(x, y)) * light, at));
                }
            }
        }
        groups.sort_by(|a, b| b.0.total_cmp(&a.0));
        // The best few that are not the same one.
        let mut best: Vec<(f64, [f64; 2])> = Vec::new();
        for g in groups {
            if best.len() < 4 && best.iter().all(|b| (b.1[0] - g.1[0]).hypot(b.1[1] - g.1[1]) > 2.0 * NEAR) {
                best.push(g);
            }
        }
        let round = |at: [f64; 2]| {
            let is = move |c: &[f64; 2]| (c[0] - at[0]).hypot(c[1] - at[1]) < NEAR;
            all.iter().zip(&colours).filter(move |(_, c)| is(c))
        };
        let of = |(weight, at): (f64, [f64; 2])| {
            // (The cell may be at the edge of a group: its middle is what counts.)
            let (n, sum) = round(at).fold((0usize, [0.0; 2]), |(n, s), (_, c)| (n + 1, [s[0] + c[0], s[1] + c[1]]));
            let at = sum.map(|v| v / n.max(1) as f64);
            if likely(at) <= UNLIKELY {
                return None;
            }
            let pixels: Vec<_> = round(at).map(|(p, _)| *p).collect();
            if pixels.len() < 64 {
                return None;
            }
            let part = pixels.len() as f64 / self.pixels.len() as f64;
            // Greys are light and dark ones; a painted wall is one of them.
            let light = Looked { pixels: pixels.clone() }.brightness(pictures);
            let varied = ((light.part(0.95) - light.part(0.05) - 0.04) / 0.1).clamp(0.0, 1.0);
            let sure = (part / ENOUGH).min(1.0) * varied;
            (sure > 0.1).then_some((weight * varied, Grey { pixels, sure }))
        };
        best.into_iter().filter_map(of).max_by(|a, b| a.0.total_cmp(&b.0)).map(|g| g.1)
    }
}

/// How ordinary a light is that shows a grey as this colour, 1 for one that shows it grey. Lamps and
/// shade go from amber to blue; tubes a way to green. To the other side, red and pink, lie faces.
fn likely(c: [f64; 2]) -> f64 {
    let along = 0.45 * c[0] - 0.89 * c[1];
    let across = 0.89 * c[0] + 0.45 * c[1];
    let wide = if across > 0.0 { 0.09 } else { 0.2 };
    (-0.5 * ((along / 0.35).powi(2) + (across / wide).powi(2))).exp()
}

fn ratios(p: [f32; 3]) -> [f64; 2] {
    let ln = |v: f32| f64::from(v.max(0.004)).ln();
    [ln(p[0]) - ln(p[1]), ln(p[2]) - ln(p[1])]
}

/// The place of the controls at which `aim` is nearest to nothing, each held back by its part of
/// `hold`; from 0.
fn search(
    engine: &mut Engine,
    gpu: &Gpu,
    control: &Control,
    shot: &mut Shot,
    start: Vec<Picture>,
    hold: &[f64],
    aim: &dyn Fn(&[Picture]) -> Vec<f64>,
) -> Result<Vec<f64>, Refusal> {
    const ROUNDS: usize = 7;
    let n = hold.len();
    let full = |x: &[f64], now: &[Picture]| {
        let mut r = aim(now);
        r.extend(x.iter().zip(hold).map(|(x, h)| x * h));
        r
    };
    let cost = |r: &[f64]| r.iter().map(|v| v * v).sum::<f64>();
    let most: Vec<f64> = CONTROLS.iter().take(n).map(|k| k.most).collect();
    let mut x = vec![0.0; n];
    let mut r = full(&x, &start);
    let mut damp = 0.001;
    let ticks = (ROUNDS * (n + 1)) as u32;
    let mut tick = 0;
    let mut count = || {
        tick += 1;
        control.done.store((tick * 1000 / ticks).min(999), Ordering::Relaxed);
    };
    for round in 0..ROUNDS {
        // The slope of each control, by a step to the side where the picture is not cut.
        let mut slopes = Vec::with_capacity(n);
        for i in 0..n {
            let step = if ["exposure", "whites", "highlights"].contains(&CONTROLS[i].name) { -0.2 } else { 0.2 };
            let step = if (x[i] + step).abs() > most[i] { -step } else { step };
            let mut there = x.clone();
            there[i] += step;
            let s = full(&there, &shot.pictures(engine, gpu, control, &there)?);
            slopes.push(s.iter().zip(&r).map(|(a, b)| (a - b) / step).collect::<Vec<f64>>());
            count();
        }
        let mut better = false;
        for _ in 0..4 {
            let step = solve(&slopes, &r, damp);
            let there: Vec<f64> = (0..n).map(|i| (x[i] - step[i]).clamp(-most[i], most[i])).collect();
            let s = full(&there, &shot.pictures(engine, gpu, control, &there)?);
            if cost(&s) < cost(&r) {
                let far = there.iter().zip(&x).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
                (x, r) = (there, s);
                damp = (damp * 0.3).max(1e-5);
                better = far > 0.003;
                break;
            }
            damp *= 8.0;
        }
        count();
        if !better {
            break;
        }
        log::debug!("balance round {round}: {:.5} left", cost(&r));
    }
    control.done.store(1000, Ordering::Relaxed);
    Ok(x)
}

/// The step of a damped least-squares search: (J'J + damp) step = J'r, with `slopes` J's columns.
fn solve(slopes: &[Vec<f64>], r: &[f64], damp: f64) -> Vec<f64> {
    let n = slopes.len();
    let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
    let mut m: Vec<Vec<f64>> = (0..n)
        .map(|i| {
            let mut row: Vec<f64> = (0..n).map(|k| dot(&slopes[i], &slopes[k])).collect();
            row[i] += damp;
            row.push(dot(&slopes[i], r));
            row
        })
        .collect();
    // (Symmetric and positive: no row has to be changed for another.)
    for i in 0..n {
        for k in i + 1..n {
            let f = m[k][i] / m[i][i];
            for c in i..=n {
                m[k][c] -= f * m[i][c];
            }
        }
    }
    let mut x = vec![0.0; n];
    for i in (0..n).rev() {
        let known: f64 = (i + 1..n).map(|k| m[i][k] * x[k]).sum();
        x[i] = (m[i][n] - known) / m[i][i];
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_solves_its_equations() {
        // 2a + b = 5, a - b = 1, and no damping to speak of.
        let x = solve(&[vec![2.0, 1.0], vec![1.0, -1.0]], &[5.0, 1.0], 1e-12);
        assert!((x[0] - 2.0).abs() < 1e-6 && (x[1] - 1.0).abs() < 1e-6, "{x:?}");
    }
}
