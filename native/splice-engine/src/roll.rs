//! Credit rolls and crawls: a title whose text moves up, or to the left or right, over its
//! clip's length.
//!
//! The text is one long picture, of which a frame shows as much as it is large. It is painted in
//! strips across the movement ([`STRIP`]) as they come into view, by the painter of the other
//! titles, so a line looks the same in either; the strips are put together into windows a
//! quarter longer than the frame, and a window is one picture on the GPU for as long as the
//! frame is inside it. So neither the time a frame takes nor the memory depends on how long the
//! text is, and the picture is placed as an animated title is: between pixels, in the monitor and
//! an export alike.
//!
//! In a roll a tab makes two columns (what is before it ends at the anchor, what follows begins
//! after the gap), and a line that begins with `# ` is a heading. Lines stand on their
//! baselines, a line's pitch apart; an ordinary title's rows are placed by their ink, as the
//! reference places them, which two columns would show.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use crate::fonts::{self, FaceStyle, Library};
use crate::plan::{Align, RollPlan, Toward};
use crate::text::{CRAWL_GLYPHS, Faults, Line, Shaper};
use crate::title::{self, Layout, MAX_SIDE, Shapes};

/// The text's strips, in pixels along the movement (more when a shadow reaches further).
const STRIP: i64 = 128;
/// The most pixels of a window (a frame of 8K and a little).
const MAX_WINDOW: i64 = 36 << 20;
/// Glyphs are placed in pieces of this many, so that a long line is exact and only the part of
/// it on the frame is gone through.
const PIECE: usize = 16;
/// The threads that paint strips.
const PAINTERS: usize = 8;
/// How far inside the frame a text that starts or ends on it stays, a share of its side (the
/// action safe area).
const MARGIN: f64 = 0.05;
/// What a heading begins with, and what is between two columns.
pub use splice_model::edit::titles::ROLL_HEADING as HEADING;
pub const COLUMN: char = '\t';

/// How a text goes past, in the sequence's pixels and frames.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Travel {
    /// Where the text's leading edge is before and after, from the frame's own.
    from: f64,
    to: f64,
    /// How far that is at least.
    far: f64,
    /// Frames it moves for, and of them the ones it gets up to speed and comes to rest in.
    steps: i64,
    ramp: (i64, i64),
    /// What whole steps go too far when both ends are on the frame: the coming to rest makes up
    /// for it.
    spare: f64,
    /// Pixels a frame at full speed.
    pub speed: f64,
}

/// How large a text is along its movement, in the sequence's pixels: its lines, and what its
/// outline, shadow or box adds on either side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Extent {
    pub length: f64,
    pub around: f64,
}

/// A clip length that gives a whole number of pixels a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Whole {
    pub speed: i64,
    /// The clip's length in frames.
    pub frames: i64,
}

impl Travel {
    /// Whether every step at full speed is a whole number of pixels: nothing falls between them.
    pub fn is_whole(&self) -> bool {
        self.speed.fract() == 0.0
    }

    /// Where the text's leading edge is `step` frames in.
    pub fn at(&self, step: i64) -> f64 {
        let (n, all) = (step.clamp(0, self.steps) as f64, self.steps as f64);
        let (up, down) = (self.ramp.0 as f64, self.ramp.1 as f64);
        let gone = if n < up {
            self.speed * n * n / (2.0 * up)
        } else if n <= all - down {
            self.speed * (n - up / 2.0)
        } else {
            // From full speed to rest, `spare` shorter than it would be.
            let (left, way) = ((all - n) / down, self.speed * down / 2.0);
            let spare = if way > 3.0 * self.spare { self.spare } else { 0.0 };
            self.speed * (all - (up + down) / 2.0) - spare - left * left * (way - 3.0 * spare + 2.0 * spare * left)
        };
        let far = (self.to - self.from).abs();
        self.from + (self.to - self.from).signum() * gone.min(far)
    }
}

impl RollPlan {
    /// The frame's side the text moves along.
    fn side(&self, w: u32, h: u32) -> f64 {
        f64::from(if self.toward == Toward::Up { h } else { w })
    }

    /// The path of a text of `extent` past a `w`×`h` frame, over the clip's length.
    ///
    /// When the length is within a frame of one that gives a whole number of pixels, the text
    /// starts (or ends) that little further off the frame and every step is whole.
    pub fn travel(&self, extent: Extent, w: u32, h: u32) -> Travel {
        let side = self.side(w, h);
        let (length, around) = (extent.length.ceil(), extent.around.ceil());
        let margin = (side * MARGIN).round();
        let fits = length <= side - 2.0 * margin;
        // The text's leading edge when its beginning, or its end, is on the frame.
        let middle = ((side - length) / 2.0).round();
        let (first, last) = if fits { (middle, middle) } else { (margin, side - margin - length) };
        let (off_in, off_out) = (side + around, -length - around);
        let (mut from, mut to) = match self.toward {
            Toward::Up | Toward::Left => {
                (if self.starts_on { first } else { off_in }, if self.ends_on { last } else { off_out })
            }
            Toward::Right => (if self.starts_on { last } else { off_out }, if self.ends_on { first } else { off_in }),
        };
        let rest = if self.ends_on { self.hold.max(1) } else { 0 };
        let steps = (self.frames - rest).max(1);
        // (An even number, so that what is gone when it is at speed is whole too.)
        let ease = self.ease.clamp(0, steps / 2) & !1;
        let ramp = (if self.starts_on { ease } else { 0 }, if self.ends_on { ease } else { 0 });
        let full = (steps - (ramp.0 + ramp.1) / 2).max(1) as f64;
        let far = (to - from).abs();
        let (mut speed, mut spare) = (far / full, 0.0);
        if far > 0.0 && (far / speed.ceil()).ceil() == full {
            speed = speed.ceil();
            let more = speed * full - far;
            if !self.starts_on {
                from -= more * (to - from).signum();
            } else if !self.ends_on {
                to += more * (to - from).signum();
            } else {
                spare = more;
            }
        }
        Travel { from, to, far, steps, ramp, spare, speed }
    }

    /// The clip lengths next to this one that give whole pixels a frame: a slower and a faster.
    pub fn whole_lengths(&self, extent: Extent, w: u32, h: u32) -> Vec<Whole> {
        let now = self.travel(extent, w, h);
        let far = now.far;
        let step = if now.is_whole() { 1.0 } else { 0.0 };
        let mut out = Vec::new();
        for speed in [now.speed.floor() - step, now.speed.ceil() + step] {
            if speed < 1.0 || far == 0.0 {
                continue;
            }
            let frames = self.length_at(speed as i64, extent, w, h);
            // (A length too short for its ease comes out otherwise.)
            if (RollPlan { frames, ..self.clone() }).travel(extent, w, h).speed == speed && frames != self.frames {
                out.push(Whole { speed: speed as i64, frames });
            }
        }
        out
    }

    /// The clip length at which the text goes `speed` pixels a frame: the shortest that is no
    /// faster (one too short for its ease can be slower).
    pub fn length_at(&self, speed: i64, extent: Extent, w: u32, h: u32) -> i64 {
        let speed = speed.max(1) as f64;
        let at = |frames: i64| RollPlan { frames, ..self.clone() }.travel(extent, w, h);
        let rest = if self.ends_on { self.hold.max(1) } else { 0 };
        let (mut low, mut high) = (0, (at(1).far / speed).ceil() as i64 + rest + 2 * self.ease.max(0) + 2);
        while high - low > 1 {
            let middle = low + (high - low) / 2;
            if at(middle).speed <= speed {
                high = middle;
            } else {
                low = middle;
            }
        }
        high
    }

    /// How large the text is along its movement (`None`: there is nothing to see).
    pub fn extent(&self, w: u32, h: u32) -> Result<Option<Extent>, FontsWaiting> {
        let roll = Roll::new(self, w, h, Duration::ZERO);
        if roll.as_ref().is_some_and(|r| r.faults.waiting) {
            return Err(FontsWaiting);
        }
        Ok(roll.map(|r| r.extent))
    }
}

/// The computer's fonts are still being read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontsWaiting;

/// A cell of a row: its pieces, each with where it begins in ems, how it stands, and how far
/// from the text's anchor (% of the frame's width).
type Cell = (Vec<(f64, Shapes)>, Align, f64);

/// Some glyphs of a line, and where they are in the text at its scale.
struct Piece {
    shapes: Shapes,
    px: f32,
    /// Where the pen begins after a whole pixel.
    from: f32,
    /// Their ink: left, top, right, bottom. The text's leading edge is 0 along its movement, and
    /// the frame's edge is 0 across it.
    ink: [i64; 4],
}

/// Part of the text: straight-alpha RGBA8 whose top left is at (`x`, `y`) of the text at its
/// scale.
pub(crate) struct Window {
    pub x: i64,
    pub y: i64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// A painted strip (`None`: there is nothing in it).
type Strip = Option<Vec<u8>>;

/// A text laid out for a frame's size.
pub(crate) struct Roll {
    plan: RollPlan,
    pieces: Vec<Piece>,
    pub extent: Extent,
    /// Pixels drawn for each of the sequence's.
    pub scale: f64,
    boxed: Option<[i64; 5]>,
    border: i64,
    shadow: Option<(i64, i64, f32)>,
    /// How far round the letters the outline and the shadow reach.
    pad: i64,
    /// The part of the frame across the movement that has anything.
    across: (i64, i64),
    /// A strip's width, and how many of them a window has and moves on by.
    strip: i64,
    window: i64,
    onward: i64,
    strips: BTreeMap<i64, Strip>,
    /// Strips painted so far (tests).
    pub painted: usize,
    pub faults: Faults,
}

/// A line of the text as it is laid out.
struct Row {
    /// Its type size, a share of the text's.
    size: f64,
    /// Its columns: the glyphs, what is at the anchor, and how far that is from the text's own
    /// (percent of the frame's width).
    cells: Vec<(Line, Align, f64)>,
}

impl Roll {
    /// Lays the text out (`None`: there is nothing to draw), waiting at most `wait` for the
    /// computer's fonts.
    pub fn new(plan: &RollPlan, w: u32, h: u32, wait: Duration) -> Option<Roll> {
        let (library, waiting) = title::library_for(&plan.title, wait);
        let laid = splice_render::catch_panic(|| Ok(Roll::lay(plan, library, w, h, true)));
        let why = match laid {
            Ok(Ok(roll)) => {
                return roll.map(|mut r| {
                    r.faults.waiting = waiting;
                    r
                });
            }
            Ok(Err(why)) => why,
            Err(e) => {
                log::warn!("a credit roll could not be laid out in its own font: {e}");
                "the file is damaged"
            }
        };
        let mut roll = Roll::lay(plan, fonts::bundled(), w, h, false).ok()??;
        roll.faults.family = false;
        if fonts::BUNDLED.contains(&plan.title.style.font.as_str()) {
            roll.faults.heavy = true;
        } else {
            roll.faults.unreadable = Some(why.into());
        }
        roll.faults.waiting = waiting;
        Some(roll)
    }

    /// `bounded`: an error says why the text's own font is no use, when drawing it is too much
    /// work.
    fn lay(
        plan: &RollPlan,
        library: Arc<Library>,
        w: u32,
        h: u32,
        bounded: bool,
    ) -> Result<Option<Roll>, &'static str> {
        let (style, look) = (&plan.title.style, &plan.title.look);
        let up = plan.toward == Toward::Up;
        let body = FaceStyle { weight: look.weight, italic: look.italic };
        let head = FaceStyle { weight: plan.head.1, italic: look.italic };
        let mut shaper = Shaper::new(library, &style.font, body, (look.letter_spacing / 100.0) as f32, &style.text);
        shaper.most = CRAWL_GLYPHS;
        shaper.base = None;
        let (ascent, capitals) = (shaper.ascent(), f64::from(shaper.capitals()));
        let mut rows = Vec::new();
        for line in style.text.split('\n') {
            let (line, size) = match line.strip_prefix(HEADING).filter(|_| up) {
                Some(heading) => {
                    shaper.face(head);
                    (heading, plan.head.0 / 100.0)
                }
                None => {
                    shaper.face(body);
                    (line, 1.0)
                }
            };
            let cells = match line.split_once(COLUMN).filter(|_| up) {
                Some((role, name)) => {
                    vec![(role, Align::Right, -plan.gap / 2.0), (name, Align::Left, plan.gap / 2.0)]
                }
                None => vec![(line, style.align, 0.0)],
            };
            let cells = cells.into_iter().filter(|c| !c.0.trim().is_empty());
            rows.push(Row {
                size,
                cells: cells.map(|(text, at, off)| (shaper.line(text.trim_end()), at, off)).collect(),
            });
        }
        let px = (f64::from(h) * style.size / 100.0).round().max(1.0);
        let detail = f64::from(plan.title.detail.max(1));
        let largest = rows.iter().map(|r| r.size).fold(1.0, f64::max);
        let color = style.color.map(|c| f32::from(c) / 255.0);
        let lines = rows.iter().flat_map(|r| r.cells.iter().map(|c| &c.0));
        let glyphs = title::shapes_of(lines, &mut shaper, (px * detail * largest) as f32, color)?;
        // Every line's size, and its glyphs in pieces.
        let mut shaped: Vec<(f64, Vec<Cell>)> = Vec::new();
        for r in rows {
            let pieces = |l: Line| {
                let of = |g: &[crate::text::Glyph]| {
                    let from = g.first().map_or(0.0, |g| g.x);
                    let at =
                        |g: &crate::text::Glyph| Some((glyphs.get(&title::key(g))?.clone()?, (g.x - from) as f32, g.y));
                    (from, Shapes { ascent, glyphs: g.iter().filter_map(at).collect() })
                };
                l.glyphs.chunks(PIECE).map(of).filter(|p| !p.1.glyphs.is_empty()).collect::<Vec<_>>()
            };
            shaped.push((r.size, r.cells.into_iter().map(|(l, at, off)| (pieces(l), at, off)).collect()));
        }
        if shaped.iter().all(|r| r.1.iter().all(|c| c.0.is_empty())) {
            return Ok(None);
        }
        let mut roll = Roll {
            plan: plan.clone(),
            pieces: Vec::new(),
            extent: Extent { length: 0.0, around: 0.0 },
            scale: detail,
            boxed: None,
            border: 0,
            shadow: None,
            pad: 0,
            across: (0, 0),
            strip: STRIP,
            window: 0,
            onward: 0,
            strips: BTreeMap::new(),
            painted: 0,
            faults: shaper.faults.clone(),
        };
        // Smaller until a window of it fits, as an ordinary title's picture.
        for _ in 0..8 {
            let fit = roll.place(&shaped, px, capitals, w, h);
            if fit >= 1.0 {
                break;
            }
            roll.scale *= fit * 0.995;
        }
        if roll.window == 0 {
            return Ok(None);
        }
        for (at, shapes) in shaped.into_iter().flat_map(|r| r.1).flat_map(|c| c.0).map(|p| p.1).enumerate() {
            roll.pieces[at].shapes = shapes;
        }
        // (Pieces with no ink, or beside the frame, are never seen.)
        let (up, (low, high), pad) = (up, roll.across, roll.pad);
        roll.pieces.retain(|p| {
            let (a, b) = if up { (p.ink[0], p.ink[2]) } else { (p.ink[1], p.ink[3]) };
            p.ink[2] > p.ink[0] && b + pad > low && a - pad < high
        });
        if bounded && !roll.is_bounded() {
            return Err(title::TOO_MUCH);
        }
        Ok(Some(roll))
    }

    /// Puts every piece where it goes at `scale`; how much smaller it has to be for a window of
    /// it to fit (1: it does).
    fn place(&mut self, rows: &[(f64, Vec<Cell>)], px: f64, capitals: f64, w: u32, h: u32) -> f64 {
        let (style, look) = (&self.plan.title.style, &self.plan.title.look);
        let up = self.plan.toward == Toward::Up;
        let (scale, px) = (self.scale, px * self.scale);
        let (fw, fh) = (f64::from(w) * scale, f64::from(h) * scale);
        let pitch = px * look.line_spacing / 100.0;
        let all: f64 = rows.iter().map(|r| r.0 * pitch).sum();
        // A roll's first line is at its leading edge; a crawl's lines stand about their anchor.
        let mut top = if up { 0.0 } else { fh * style.y / 100.0 - all / 2.0 };
        self.pieces.clear();
        // Each cell's pieces, and where its ink begins and ends before it is aligned.
        let mut cells = Vec::new();
        for (size, columns) in rows {
            let px = px * size;
            let middle = top + size * pitch / 2.0;
            top += size * pitch;
            for (pieces, align, off) in columns {
                let first = self.pieces.len();
                let (mut low, mut high) = (i64::MAX, i64::MIN);
                for (from, shapes) in pieces {
                    let base = f64::from(shapes.ascent) * px;
                    let line = (middle + capitals * px / 2.0 - base).round() as i64;
                    let begin = from * px;
                    let part = (begin - begin.floor()) as f32;
                    let mut ink = [0; 4];
                    if let Some(i) = shapes.ink_from(px as f32, part) {
                        let (x, y) = (begin.floor() as i64 + i.left, line + i.top);
                        ink = [x, y, x + i.w, y + i.h];
                        (low, high) = (low.min(ink[0]), high.max(ink[2]));
                    }
                    let shapes = Shapes { ascent: shapes.ascent, glyphs: Vec::new() };
                    self.pieces.push(Piece { shapes, px: px as f32, from: part, ink });
                }
                if low < high {
                    cells.push((first..self.pieces.len(), low, high, *align, *off));
                }
            }
        }
        let widest = cells.iter().map(|c| c.2 - c.1).max().unwrap_or(0) as f64;
        let mut room = (f64::MAX, f64::MIN);
        for (pieces, low, high, align, off) in cells {
            // (A crawl's lines are aligned with each other.)
            let anchor = match (up, align) {
                (true, _) => fw * (style.x + off) / 100.0,
                (false, Align::Left) => 0.0,
                (false, Align::Center) => widest / 2.0,
                (false, Align::Right) => widest,
            };
            let wide = (high - low) as f64;
            let x = match align {
                Align::Left => anchor,
                Align::Center => anchor - wide / 2.0,
                Align::Right => anchor - wide,
            };
            room = (room.0.min(x), room.1.max(x + wide));
            let by = x.trunc() as i64 - low;
            for p in &mut self.pieces[pieces] {
                p.ink[0] += by;
                p.ink[2] += by;
            }
        }
        self.border = (style.stroke_width * fh / 180.0).trunc() as i64;
        (self.shadow, self.pad) = title::shadow_of(look, self.border, fh, scale);
        let length = if up { all } else { widest };
        let mut around = self.pad;
        self.boxed = look.boxed.as_ref().map(|b| {
            let pad = (fh * b.padding / 100.0).round() as i64 + self.border;
            around = around.max(pad + 1);
            let (y0, y1) = if up { (0.0, all) } else { (top - all, top) };
            let r = [room.0 as i64 - pad, y0 as i64 - pad, room.1.ceil() as i64 + pad, y1.ceil() as i64 + pad];
            let most = (r[2] - r[0]).min(r[3] - r[1]) / 2;
            [r[0], r[1], r[2], r[3], ((fh * b.radius / 100.0).round() as i64).min(most)]
        });
        self.extent = Extent { length: length / scale, around: around as f64 / scale };
        // What there is across the movement, inside the frame.
        let (side, other) = if up { (fh, fw) } else { (fw, fh) };
        let (mut low, mut high) = (i64::MAX, i64::MIN);
        let seen = |i: &[i64; 4]| if up { (i[0], i[2]) } else { (i[1], i[3]) };
        for p in self.pieces.iter().filter(|p| p.ink[2] > p.ink[0]) {
            let (a, b) = seen(&p.ink);
            (low, high) = (low.min(a - self.pad), high.max(b + self.pad));
        }
        if let Some(b) = &self.boxed {
            let (a, b) = seen(&[b[0], b[1], b[2], b[3]]);
            (low, high) = (low.min(a), high.max(b));
        }
        self.across =
            if self.plan.title.framed { (0, other.ceil() as i64) } else { (low.max(0), high.min(other.ceil() as i64)) };
        let wide = self.across.1 - self.across.0;
        if wide <= 0 {
            // Beside the frame.
            self.window = 0;
            return 1.0;
        }
        self.strip = STRIP * (self.pad + STRIP - 1).div_euclid(STRIP).max(1);
        // The frame, and a pixel more where it is between two.
        let frame = (side.ceil() as i64 + 2 + self.strip - 1) / self.strip;
        // (A shadow that reaches further than a window is wide leaves room for none at this size;
        // the text is made smaller, not left out.)
        let most = (i64::from(MAX_SIDE).min(MAX_WINDOW / wide) / self.strip).max(1);
        self.onward = ((side / 4.0) as i64 / self.strip).clamp(1, (most - frame).max(1));
        self.window = frame + self.onward;
        let fit = |have: i64, need: i64| have as f64 / need as f64;
        fit(most, self.window).min(fit(i64::from(MAX_SIDE), wide)).min(1.0)
    }

    /// Whether no strip asks for too much work.
    fn is_bounded(&self) -> bool {
        let up = self.plan.toward == Toward::Up;
        let mut work: BTreeMap<i64, (u64, f64)> = BTreeMap::new();
        for p in &self.pieces {
            let Some(ink) = p.shapes.ink_from(p.px, p.from) else { continue };
            let cost = p.shapes.cost();
            let (a, b) = if up { (p.ink[1], p.ink[3]) } else { (p.ink[0], p.ink[2]) };
            for k in (a - self.pad).div_euclid(self.strip)..=(b + self.pad).div_euclid(self.strip) {
                let w = work.entry(k).or_default();
                *w = (w.0 + cost, w.1 + ink.drawn);
                if w.0 > title::REPEATED || w.1 > title::DRAWN {
                    return false;
                }
            }
        }
        true
    }

    /// The window that has the frame in it when the text's leading edge is at `at`.
    pub fn window_at(&self, at: f64) -> i64 {
        ((-at * self.scale).floor() as i64).div_euclid(self.onward * self.strip)
    }

    /// The next window, for a text on its way.
    pub fn after(&self, window: i64) -> i64 {
        if self.plan.toward == Toward::Right { window - 1 } else { window + 1 }
    }

    /// What there is across the movement, inside the frame, in the sequence's pixels.
    pub fn seen_across(&self) -> (f64, f64) {
        (self.across.0 as f64 / self.scale, self.across.1 as f64 / self.scale)
    }

    fn strips_of(&self, window: i64) -> std::ops::Range<i64> {
        window * self.onward..window * self.onward + self.window
    }

    /// Paints the strips of `window` that are not there yet, and lets those go that are not near.
    fn paint_all(&mut self, window: i64) {
        let of = self.strips_of(window);
        let near = of.start - self.onward..of.end + self.onward;
        self.strips.retain(|k, _| near.contains(k));
        let missing: Vec<i64> = of.filter(|k| !self.strips.contains_key(k)).collect();
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(PAINTERS).min(missing.len());
        let this = &*self;
        let next = std::sync::atomic::AtomicUsize::new(0);
        let made = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    while let Some(k) = missing.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        let strip = splice_render::catch_panic(|| Ok(this.paint(*k))).unwrap_or(None);
                        made.lock().unwrap_or_else(|e| e.into_inner()).push((*k, strip));
                    }
                });
            }
        });
        self.painted += missing.len();
        self.strips.extend(made.into_inner().unwrap_or_else(|e| e.into_inner()));
    }

    /// Paints one strip `window` will need, if there is one: called while the one before it is
    /// shown, so that going on to it is no work.
    pub fn ahead(&mut self, window: i64) -> bool {
        let next = self.strips_of(window).find(|k| !self.strips.contains_key(k));
        if let Some(k) = next {
            let strip = self.paint(k);
            self.strips.insert(k, strip);
            self.painted += 1;
        }
        next.is_some()
    }

    /// Lets its painted strips go (they are painted again when it is shown again).
    pub fn rest(&mut self) {
        self.strips.clear();
    }

    fn paint(&self, k: i64) -> Strip {
        let up = self.plan.toward == Toward::Up;
        let (a, b) = (k * self.strip, (k + 1) * self.strip);
        // With as much round it as reaches into it.
        let (low, high) = (self.across.0 - self.pad, self.across.1 + self.pad);
        let area = if up { [low, a - self.pad, high, b + self.pad] } else { [a - self.pad, low, b + self.pad, high] };
        let apart = |r: &[i64]| r[2] <= area[0] || r[0] >= area[2] || r[3] <= area[1] || r[1] >= area[3];
        let on = self.pieces.iter().filter(|p| !apart(&p.ink));
        let lines: Vec<_> = on.filter_map(|p| Some((p.ink[0], p.ink[1], p.shapes.ink_from(p.px, p.from)?))).collect();
        if lines.is_empty() && self.boxed.is_none_or(|b| apart(&b[..4])) {
            return None;
        }
        let laid = Layout { lines, boxed: self.boxed, border: self.border, shadow: self.shadow, area };
        let whole = title::paint(&self.plan.title.style, &self.plan.title.look, &laid);
        let (across, along) = ((high - low) as usize, (b - a + 2 * self.pad) as usize);
        let (wide, pad) = (if up { across } else { along }, self.pad as usize);
        let rows = whole.chunks_exact(wide * 4).skip(pad).take(if up { along } else { across } - 2 * pad);
        Some(rows.flat_map(|r| &r[pad * 4..(wide - pad) * 4]).copied().collect())
    }

    /// A window as a picture (`None`: there is nothing in it).
    pub fn picture(&mut self, window: i64) -> Option<Window> {
        self.paint_all(window);
        let up = self.plan.toward == Toward::Up;
        let of = self.strips_of(window);
        let framed = self.plan.title.framed;
        if !framed && of.clone().all(|k| self.strips.get(&k).is_none_or(|s| s.is_none())) {
            return None;
        }
        let (along, across) = ((self.window * self.strip) as usize, (self.across.1 - self.across.0) as usize);
        let (width, height) = if up { (across, along) } else { (along, across) };
        let mut rgba = vec![0u8; width * height * 4];
        for (i, k) in of.clone().enumerate() {
            let Some(Some(strip)) = self.strips.get(&k) else { continue };
            let at = i * self.strip as usize * 4;
            if up {
                rgba[at * width..][..strip.len()].copy_from_slice(strip);
            } else {
                let wide = self.strip as usize * 4;
                for (row, part) in rgba.chunks_exact_mut(width * 4).zip(strip.chunks_exact(wide)) {
                    row[at..at + wide].copy_from_slice(part);
                }
            }
        }
        let from = of.start * self.strip;
        let (x, y) = if up { (self.across.0, from) } else { (from, self.across.0) };
        Some(Window { x, y, width: width as u32, height: height as u32, rgba })
    }
}
