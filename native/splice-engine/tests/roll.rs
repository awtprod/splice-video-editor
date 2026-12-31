//! Credit rolls and crawls in the frame: the whole text goes past, at one speed, with nothing
//! lost or repeated where the pieces it is drawn in meet; it starts, rests and ends where it is
//! told to; a roll has columns and headings; and it is cropped, masked and nested as any clip is.

mod common;

use serde_json::{Value, json};
use splice_engine::plan::{Content, Op, Strictness, plan_frame};
use splice_engine::{Engine, EngineOptions, ExportOptions};
use splice_model::Project;
use splice_testmedia as tm;

const W: u32 = 320;
const H: u32 = 180;
/// The size, so that a line is 24 pixels high.
const SIZE: f64 = 20.0 / 180.0 * 100.0;
const LINE: usize = 24;

/// One title of `text` that is `frames` long (24 a second), its style and clip changed.
fn project(text: &str, frames: i64, style: Value, with: Value) -> Project {
    sized(W, H, text, frames, style, with)
}

fn sized(w: u32, h: u32, text: &str, frames: i64, style: Value, with: Value) -> Project {
    opened(&json(w, h, text, frames, style, with))
}

fn opened(p: &Value) -> Project {
    splice_model::migrate::open_any(&p.to_string()).expect("project opens").project
}

fn json(w: u32, h: u32, text: &str, frames: i64, style: Value, with: Value) -> Value {
    let mut look = json!({"motion": "roll", "fontSize": SIZE, "shadow": false});
    look.as_object_mut().unwrap().extend(style.as_object().unwrap().clone());
    let mut clip = json!({"id": "t", "mediaId": null, "type": "title", "track": 4, "start": 0, "in": 0,
        "duration": frames as f64 / 24.0, "title": text, "titleStyle": look});
    clip.as_object_mut().unwrap().extend(with.as_object().unwrap().clone());
    json!({"name": "roll", "width": w, "height": h, "fps": 24, "media": [], "clips": [clip]})
}

/// A frame's red channel, 0 to 1.
#[derive(Clone, PartialEq)]
struct Shot {
    px: Vec<f32>,
    w: usize,
}

impl Shot {
    fn at(&self, x: usize, y: usize) -> f32 {
        self.px[y * self.w + x]
    }

    fn row(&self, y: usize) -> &[f32] {
        &self.px[y * self.w..(y + 1) * self.w]
    }

    fn total(&self) -> f32 {
        self.px.iter().sum()
    }

    /// The rows and columns that have anything: left, top, right, bottom.
    fn ink(&self) -> Option<[usize; 4]> {
        let on = self.px.iter().enumerate().filter(|p| *p.1 > 0.02).map(|p| (p.0 % self.w, p.0 / self.w));
        on.fold(None, |b: Option<[usize; 4]>, (x, y)| {
            let b = b.unwrap_or([x, y, x, y]);
            Some([b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)])
        })
    }
}

struct Stage {
    engine: Engine,
    gpu: common::TestGpu,
}

impl Stage {
    fn new() -> Option<Stage> {
        let gpu = common::gpu()?;
        Some(Stage { engine: Engine::new(&gpu, EngineOptions::default()), gpu })
    }

    fn shot(&mut self, p: &Project, frame: i64) -> Shot {
        let (tex, _, report) =
            self.engine.render_frame(&self.gpu, p, frame, p.width, p.height, Strictness::Export).expect("renders");
        assert!(report.notices.is_empty(), "{:?}", report.notices);
        let (w, _, px) = splice_render::read_texture(&self.gpu, &tex).expect("read back");
        Shot { px: px.as_chunks::<4>().0.iter().map(|p| p[0]).collect(), w: w as usize }
    }
}

/// How the text of `p` goes past.
fn travel(p: &Project) -> (splice_engine::roll::Travel, Vec<splice_engine::roll::Whole>) {
    let plan = plan_frame(p, 0, Strictness::Export).unwrap();
    let Op::Layer(l) = &plan.ops[0] else { panic!("a layer") };
    let Content::Roll(roll, 0) = &l.content else { panic!("a roll: {:?}", l.content) };
    let extent = roll.extent(p.width, p.height).unwrap().unwrap();
    (roll.travel(extent, p.width, p.height), roll.whole_lengths(extent, p.width, p.height))
}

/// `lines` numbered lines.
fn credits(lines: usize) -> String {
    (0..lines).map(|i| format!("Name {i}")).collect::<Vec<_>>().join("\n")
}

/// `p` with the clip length nearest its own that gives whole pixels, and the speed.
fn whole(p: &Project, slower: bool) -> (Project, i64) {
    let of = travel(p).1;
    let pick = if slower { of.first() } else { of.last() }.expect("a whole length");
    let mut p = p.clone();
    let mut clips = p.clips.clone();
    clips.make_mut(0).duration = p.frame_rate.frames(pick.frames);
    p.clips = clips;
    let now = travel(&p).0;
    assert!(now.is_whole() && now.speed == pick.speed as f64, "{now:?} for {pick:?}");
    (p, pick.speed)
}

#[test]
fn a_roll_goes_past_whole_at_one_speed() {
    let Some(mut s) = Stage::new() else { return };
    // (Long enough for several of the windows it is drawn in.)
    let (p, speed) = whole(&project(&credits(40), 400, json!({}), json!({})), false);
    let v = speed as usize;
    let frames = p.frame_rate.frame_ceil(p.clips[0].end());
    assert!((1..10).contains(&v) && frames > 100, "{v} {frames}");
    let mut last = s.shot(&p, 0);
    assert_eq!(last.total(), 0.0, "off the frame at first");
    let mut seen = 0.0;
    for f in 1..frames {
        let now = s.shot(&p, f);
        for y in 0..H as usize - v {
            assert!(now.row(y) == last.row(y + v), "frame {f}, row {y}: the one before, {v} pixels up");
        }
        seen += (0..v).map(|y| now.row(y).iter().sum::<f32>()).sum::<f32>();
        last = now;
    }
    // The next step takes it off: what is left is less than one.
    assert!(last.ink().is_none_or(|i| i[3] < v), "off the frame at last: {:?}", last.ink());
    // All forty lines, no more and no less: as much ink as they have when they stand on a frame.
    let all: f32 = (0..8)
        .map(|k| {
            let text: Vec<String> = (k * 5..k * 5 + 5).map(|i| format!("Name {i}")).collect();
            let still = json!({"motionStart": true, "motionEnd": true});
            s.shot(&project(&text.join("\n"), 10, still, json!({})), 0).total()
        })
        .sum();
    assert!((seen / all - 1.0).abs() < 1e-3, "{seen} {all}");
}

#[test]
fn it_moves_between_pixels_when_it_has_to() {
    let Some(mut s) = Stage::new() else { return };
    // The middle of the ink goes on by the same part of a pixel every frame.
    let middle = |s: &Shot| {
        let rows = (0..H as usize).map(|y| (y as f32, s.row(y).iter().sum::<f32>()));
        let (a, b) = rows.fold((0.0, 0.0), |t, (y, v)| (t.0 + y * v, t.1 + v));
        a / b
    };
    let p = project("Name", 1301, json!({}), json!({}));
    let t = travel(&p).0;
    assert!(!t.is_whole() && t.speed < 1.0, "{t:?}");
    let speed = t.speed as f32;
    let at: Vec<f32> = (600..612).map(|f| middle(&s.shot(&p, f))).collect();
    for w in at.windows(2) {
        assert!((w[0] - w[1] - speed).abs() < 0.02, "{} for {speed}", w[0] - w[1]);
    }
}

#[test]
fn a_crawl_goes_left_or_right() {
    let Some(mut s) = Stage::new() else { return };
    let text = "One line of news after another, all of it in one long row that is wider than the frame";
    for (motion, left) in [("crawlLeft", true), ("crawlRight", false)] {
        let (p, speed) = whole(&project(text, 200, json!({"motion": motion, "y": 50}), json!({})), false);
        let v = speed as usize;
        let frames = p.frame_rate.frame_ceil(p.clips[0].end());
        let mut last = s.shot(&p, 0);
        assert_eq!(last.total(), 0.0, "{motion}");
        for f in 1..frames {
            let now = s.shot(&p, f);
            for y in 0..H as usize {
                let (a, b) = (now.row(y), last.row(y));
                let same = if left { a[..a.len() - v] == b[v..] } else { a[v..] == b[..b.len() - v] };
                assert!(same, "{motion} frame {f} row {y}");
            }
            last = now;
        }
        let gone = |i: [usize; 4]| if left { i[2] < v } else { i[0] >= W as usize - v };
        assert!(last.ink().is_none_or(gone), "{motion}: {:?}", last.ink());
        // It stands at the anchor's height all along.
        let i = s.shot(&p, frames / 2).ink().unwrap();
        assert!(i[1] > 75 && i[3] < 105, "{i:?}");
    }
}

#[test]
fn it_starts_and_ends_on_the_frame_rests_and_eases() {
    let Some(mut s) = Stage::new() else { return };
    let on = json!({"motionStart": true, "motionEnd": true, "motionHold": 1.0, "motionEase": 1.0});
    let p = project(&credits(20), 240, on, json!({}));
    let first = s.shot(&p, 0).ink().unwrap();
    // The first line's row begins a twentieth of the frame in, the last one's ends as far in.
    assert!((9..9 + LINE).contains(&first[1]) && first[3] > 160, "{first:?}");
    let last = s.shot(&p, 239);
    let ink = last.ink().unwrap();
    assert!((171 - LINE..=171).contains(&ink[3]) && ink[1] < 20, "{ink:?}");
    assert!(last != s.shot(&p, 215) && last == s.shot(&p, 216) && last == s.shot(&p, 230), "at rest for a second");
    // Up to speed in 24 frames, and down again.
    let t = travel(&p).0;
    let step = |f: i64| t.at(f) - t.at(f + 1);
    assert!(step(0) < t.speed * 0.05 && step(215) < t.speed * 0.05, "{} {}", step(0), step(215));
    for f in 0..240 {
        assert!(step(f) >= 0.0 && step(f) <= t.speed + 1e-9, "{f}: {}", step(f));
        assert!(f < 1 || (step(f) - step(f - 1)).abs() <= t.speed / 24.0 + 1e-9, "{f}: no jump in speed");
    }
    assert!((24..190).all(|f| (step(f) - t.speed).abs() < 1e-9));
    // A text that fits is in the middle and stays.
    let p = project("One\nTwo", 48, json!({"motionStart": true, "motionEnd": true}), json!({}));
    let (a, b) = (s.shot(&p, 0), s.shot(&p, 47));
    let ink = a.ink().unwrap();
    assert!(a == b && (ink[1] + ink[3]).abs_diff(H as usize) < 8, "{ink:?}");
}

#[test]
fn whole_lengths_are_the_next_slower_and_faster_one() {
    for style in [
        json!({}),
        json!({"motionStart": true, "motionEase": 0.5}),
        json!({"motionEnd": true, "motionHold": 2.0, "motionEase": 1.0}),
        json!({"motion": "crawlLeft"}),
        json!({"motion": "crawlRight", "motionEnd": true}),
    ] {
        let p = project(&credits(33), 431, style.clone(), json!({}));
        let (now, of) = travel(&p);
        assert!(!now.is_whole(), "{style}");
        let speeds: Vec<i64> = of.iter().map(|w| w.speed).collect();
        let near = [now.speed.floor() as i64, now.speed.ceil() as i64];
        assert_eq!(speeds, near.iter().copied().filter(|v| *v > 0).collect::<Vec<_>>(), "{style}: {}", now.speed);
        for (slower, w) in of.iter().enumerate().map(|(i, w)| (i == 0, w)) {
            assert_eq!(w.speed as f64 > now.speed, w.frames < 431, "{style}: faster is shorter");
            let (q, _) = whole(&p, slower);
            // From there, the ones on either side of it.
            let next: Vec<i64> = travel(&q).1.iter().map(|w| w.speed).collect();
            assert!(next.contains(&(w.speed + 1)) && !next.contains(&w.speed), "{style}: {next:?}");
            // Each step in full motion is a whole number of pixels, from one whole pixel to another.
            let t = travel(&q).0;
            let middle = p.frame_rate.frame_ceil(q.clips[0].end()) / 2;
            for f in middle..middle + 5 {
                assert_eq!((t.at(f) - t.at(f + 1)).abs(), w.speed as f64, "{style}");
                assert_eq!(t.at(f).fract(), 0.0, "{style}");
            }
        }
    }
}

#[test]
fn a_roll_has_two_columns_and_headings() {
    let Some(mut s) = Stage::new() else { return };
    let still = |more: Value| {
        let mut o = json!({"motionStart": true, "motionEnd": true, "motionGap": 10});
        o.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        o
    };
    // (Either side of the middle of the frame, 5 % of its width away.)
    let ink = |s: &mut Stage, text: &str, more: Value| s.shot(&project(text, 10, still(more), json!({})), 0).ink();
    let role = ink(&mut s, "Producer\t", json!({})).unwrap();
    let name = ink(&mut s, "\tNEMO", json!({})).unwrap();
    assert!((140..=144).contains(&role[2]) && role[0] < 100, "{role:?}");
    assert!((176..=180).contains(&name[0]) && name[2] > 200, "{name:?}");
    // On one baseline, whatever their letters.
    let both = s.shot(&project("Nose\tnose gypsy", 10, still(json!({})), json!({})), 0);
    let bottom = |s: &Shot, from: usize, to: usize| {
        (0..H as usize).rev().find(|y| (from..to).any(|x| s.at(x, *y) > 0.5)).unwrap()
    };
    let gypsy = both.ink().unwrap();
    let n = bottom(&both, 0, 160);
    let first = bottom(&both, 176, 190);
    assert_eq!(n, first, "{gypsy:?}");
    assert!(gypsy[3] > n + 3, "and letters below it: {gypsy:?} {n}");
    // Without a tab it is one line, where the alignment says.
    let one = ink(&mut s, "NEMO", json!({})).unwrap();
    assert!((one[0] + one[2]).abs_diff(W as usize) < 6, "{one:?}");
    // A heading is larger and heavier, and its mark is not there.
    let head = ink(&mut s, "# NEMO", json!({"motionHeadSize": 200})).unwrap();
    let (tall, wide) = (head[3] - head[1], head[2] - head[0]);
    assert!(tall.abs_diff(2 * (one[3] - one[1])) <= 2 && wide > 2 * (one[2] - one[0]), "{head:?} {one:?}");
    assert!(wide * 10 < 26 * (one[2] - one[0]), "only the word: {head:?} {one:?}");
    let weight = |s: &mut Stage, w: i64| {
        s.shot(&project("# NEMO", 10, still(json!({"motionHeadWeight": w})), json!({})), 0).total()
    };
    assert!(weight(&mut s, 900) > weight(&mut s, 400) * 1.2);
    // A blank line is a line.
    let gap = ink(&mut s, "NEMO\n\n\nNEMO", json!({})).unwrap();
    assert!((gap[3] - gap[1]).abs_diff(3 * LINE + one[3] - one[1]) <= 1, "{gap:?}");
}

#[test]
fn a_crop_and_a_mask_stay_on_the_frame() {
    let Some(mut s) = Stage::new() else { return };
    let text = credits(60);
    let of = |with: Value| project(&text, 600, json!({}), with);
    let (plain, half) = (
        of(json!({})),
        of(json!({"effects": {"crop": {"left": 0, "right": 0, "top": 25, "bottom": 25, "feather": 0}}})),
    );
    let mask = json!({"shape": "rectangle", "x": 50, "y": 50, "width": 200, "height": 50, "rotation": 0, "feather": 0,
        "expansion": 0, "opacity": 100, "invert": false});
    let masked = of(json!({"effects": {"masks": [mask.clone()]}}));
    // (A secondary correction's window is a mask's twin: four stops down inside it.)
    let list = json!([{"id": 1, "window": mask, "correction": {"exposure": -4}}]);
    let corrected = of(json!({"color": {"secondaries": list}}));
    let soft = of(json!({"effects": {"crop": {"left": 0, "right": 0, "top": 10, "bottom": 0, "feather": 20}}}));
    for f in [150, 260, 377, 450] {
        let all = s.shot(&plain, f);
        for (what, p) in [("crop", &half), ("mask", &masked)] {
            let cut = s.shot(p, f);
            for y in 0..H as usize {
                let want = if (45..135).contains(&y) { all.row(y).to_vec() } else { vec![0.0; W as usize] };
                let off = cut.row(y).iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(off < 0.01 || (what == "mask" && (y == 44 || y == 135)), "{what}, frame {f}, row {y}: {off}");
            }
        }
        let dark = s.shot(&corrected, f);
        for y in (0..H as usize).filter(|y| ![44, 45, 134, 135].contains(y)) {
            let (a, b) = (dark.row(y).iter().sum::<f32>(), all.row(y).iter().sum::<f32>());
            let share = if (45..135).contains(&y) { 0.0..0.3 } else { 0.99..1.01 };
            assert!(b == 0.0 || share.contains(&(a / b)), "window, frame {f}, row {y}: {}", a / b);
        }
        // A soft edge is a fifth of the frame's height.
        let cut = s.shot(&soft, f);
        for y in [2usize, 20, 27, 36, 45, 60, 90] {
            let share = ((y as f32 + 0.5 - 18.0) / 36.0).clamp(0.0, 1.0);
            let (a, b) = (cut.row(y).iter().sum::<f32>(), all.row(y).iter().sum::<f32>());
            assert!(b == 0.0 || (a / b - share).abs() < 0.06, "frame {f}, row {y}: {} for {share}", a / b);
        }
    }
}

#[test]
fn it_is_a_clip_like_any_other() {
    let Some(mut s) = Stage::new() else { return };
    let p = project(&credits(60), 600, json!({}), json!({}));
    let all = s.shot(&p, 300);
    // Half as strong; and moved, scaled about the frame's middle and cut at its frame's edges.
    let faded = s.shot(&project(&credits(60), 600, json!({}), json!({"opacity": 50})), 300);
    assert!((faded.total() / all.total() - 0.5).abs() < 0.02);
    let small = json!({"transform": {"scale": 50, "x": 0, "y": 0, "rotation": 0}});
    let i = s.shot(&project(&credits(60), 600, json!({}), small), 300).ink().unwrap();
    assert!((44..60).contains(&i[1]) && (120..=135).contains(&i[3]), "{i:?}");
    let moved = json!({"transform": {"scale": 100, "x": 0, "y": 50, "rotation": 0}});
    let m = s.shot(&project(&credits(60), 600, json!({}), moved), 300);
    assert!((0..90).all(|y| m.row(y).iter().all(|v| *v == 0.0)));
    assert!((90..180).all(|y| m.row(y) == all.row(y - 90)));
    // In a nested sequence.
    let inner = json(W, H, &credits(60), 600, json!({}), json!({}));
    let outer = json!({"name": "nest", "width": W, "height": H, "fps": 24,
        "media": [{"id": "n", "name": "Nest", "src": "", "type": "video", "duration": 25, "nestedProject": inner}],
        "clips": [{"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 25, "in": 0}]});
    let n = s.shot(&opened(&outer), 300);
    let off = n.px.iter().zip(&all.px).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(off < 0.02, "{off}");
}

#[test]
fn a_box_and_a_soft_shadow_have_no_seams() {
    let Some(mut s) = Stage::new() else { return };
    let look = json!({"box": true, "boxColor": "#808080", "boxOpacity": 50, "shadow": true, "shadowColor": "#ffffff",
        "shadowX": 0, "shadowY": 0, "shadowBlur": 8});
    let (p, speed) = whole(&project(&credits(40), 400, look, json!({})), true);
    let v = speed as usize;
    let mut last = s.shot(&p, 40);
    for f in 41..220 {
        let now = s.shot(&p, f);
        for y in 0..H as usize - v {
            assert!(now.row(y) == last.row(y + v), "frame {f}, row {y}");
        }
        last = now;
    }
}

#[test]
fn a_text_over_the_limit_says_that_its_end_is_left_out() {
    let said = |text: &str, style: Value| {
        let plan = plan_frame(&project(text, 100, style, json!({})), 0, Strictness::Export).unwrap();
        plan.notices.iter().map(ToString::to_string).collect::<Vec<_>>()
    };
    let (still, crawl) = (json!({"motion": "none"}), json!({"motion": "crawlLeft"}));
    for (text, style) in
        [("a\n".repeat(1999), json!({})), ("é".repeat(32 << 10), crawl.clone()), ("é".repeat(500), still.clone())]
    {
        assert_eq!(said(&text, style), [""; 0]);
    }
    for (text, style, most) in [
        ("a\n".repeat(2000), json!({}), "2000 lines or 64 KB"),
        ("é".repeat((32 << 10) + 1), crawl, "2000 lines or 64 KB"),
        ("é".repeat(501), still, "500 characters"),
    ] {
        let said = said(&text, style);
        assert!(said.len() == 1 && said[0].contains(most) && said[0].contains("left out"), "{said:?}");
    }
}

#[test]
fn a_roll_with_both_ends_on_the_frame_comes_to_rest_on_its_last_step() {
    let style = json!({"motionStart": true, "motionEnd": true, "motionEase": 2});
    // (Texts whose way is more or less short of whole pixels.)
    for lines in 60..72 {
        let (p, v) = whole(&project(&credits(lines), 231, style.clone(), json!({})), false);
        let (t, end) = (travel(&p).0, p.frame_rate.frame_ceil(p.clips[0].end()) - 1);
        let steps: Vec<f64> = (0..end).map(|f| t.at(f) - t.at(f + 1)).collect();
        assert!(steps.iter().all(|s| *s > 0.0), "{lines}: it moves to the end: {:?}", &steps[steps.len() - 5..]);
        let down = &steps[steps.len() - 48..];
        assert!(down.windows(2).all(|w| w[1] < w[0]) && down[0] <= v as f64, "{lines}: slower and slower: {down:?}");
        assert_eq!((t.at(end), steps[100]), (t.at(end + 100), v as f64));
    }
}

#[test]
fn a_length_for_every_speed_asked_for() {
    for style in [
        json!({}),
        json!({"motionEnd": true, "motionHold": 2.0, "motionEase": 1.0}),
        json!({"motionStart": true, "motionEnd": true, "motionEase": 1.0}),
        json!({"motion": "crawlRight", "motionStart": true}),
    ] {
        let p = project(&credits(60), 431, style.clone(), json!({}));
        let plan = plan_frame(&p, 0, Strictness::Export).unwrap();
        let Op::Layer(l) = &plan.ops[0] else { panic!("a layer") };
        let Content::Roll(roll, 0) = &l.content else { panic!("a roll") };
        let e = roll.extent(W, H).unwrap().unwrap();
        for speed in 1..=12 {
            let frames = roll.length_at(speed, e, W, H);
            let at = |frames| splice_engine::plan::RollPlan { frames, ..(**roll).clone() }.travel(e, W, H).speed;
            assert_eq!(at(frames), speed as f64, "{style}: {frames} frames");
            assert!(at(frames - 1) > speed as f64, "the shortest: {style}");
        }
    }
}

#[test]
fn a_change_of_the_column_gap_or_the_heading_is_a_change_of_the_picture() {
    let Some(mut s) = Stage::new() else { return };
    let mut shot = |more: Value| {
        let mut style = json!({"motionStart": true, "motionEnd": true, "motionGap": 5});
        style.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        s.shot(&project("# Crew\nRole\tNEMO", 10, style, json!({})), 0)
    };
    let first = shot(json!({}));
    for more in [json!({"motionGap": 25}), json!({"motionHeadSize": 200}), json!({"motionHeadWeight": 900})] {
        assert!(shot(more.clone()) != first, "{more}");
    }
}

#[test]
fn nothing_of_a_box_is_on_the_frame_before_the_text_comes_and_after_it_has_gone() {
    let Some(mut s) = Stage::new() else { return };
    for motion in ["roll", "crawlLeft", "crawlRight"] {
        let look = json!({"motion": motion, "box": true, "boxColor": "#ffffff", "boxOpacity": 100, "boxPadding": 8});
        let p = project("NEMO", 100, look, json!({}));
        assert_eq!(s.shot(&p, 0).total(), 0.0, "{motion}: not on the first frame");
        assert!(s.shot(&p, 50).total() > 100.0);
        assert!(s.shot(&p, 99).total() > 0.0, "{motion}: still going off on the last");
        // The step after the last one has nothing left.
        let t = travel(&p).0;
        assert!(t.at(99) != t.at(100));
    }
}

#[test]
fn a_very_long_text_is_cut_at_the_limit_and_drawn_in_pieces() {
    let Some(mut s) = Stage::new() else { return };
    let lines = |p: &Project| {
        let plan = plan_frame(p, 0, Strictness::Export).unwrap();
        let Op::Layer(l) = &plan.ops[0] else { panic!("a layer") };
        let Content::Roll(r, _) = &l.content else { panic!("a roll") };
        (r.title.style.text.lines().count(), r.title.style.text.len())
    };
    assert_eq!(lines(&project(&"a\n".repeat(5000), 100, json!({}), json!({}))).0, 2000);
    let (_, bytes) = lines(&project(&"é".repeat(50_000), 100, json!({"motion": "crawlLeft"}), json!({})));
    assert_eq!(bytes, 65_536);
    // Two thousand lines are laid out, and one window of them is drawn for a frame.
    let p = project(&credits(2000), 24_000, json!({}), json!({}));
    let before = s.engine.titles_drawn();
    assert!(s.shot(&p, 12_000).total() > 0.0);
    assert!(s.shot(&p, 23_000).total() > 0.0);
    assert_eq!(s.engine.titles_drawn() - before, 2);
    // Sixty-five thousand letters in one line, exact at its end.
    let text = "The end of a long line. ".repeat(2700);
    let (p, v) = whole(&project(&text, 20_000, json!({"motion": "crawlLeft"}), json!({})), true);
    let frames = p.frame_rate.frame_ceil(p.clips[0].end());
    let (a, b) = (s.shot(&p, frames - 40), s.shot(&p, frames - 39));
    let v = v as usize;
    assert!(a.total() > 0.0);
    assert!((0..H as usize).all(|y| a.row(y)[v..] == b.row(y)[..W as usize - v]));
}

#[test]
fn an_export_has_what_the_monitor_shows() {
    let Some(mut s) = Stage::new() else { return };
    let p = project(&credits(9), 37, json!({"motionEnd": true, "motionHold": 0.25}), json!({}));
    let out = tm::scratch("roll-export").join("out.mkv");
    let options = ExportOptions::picture(splice_media::encode::VideoCodec::parse("ffv1_444").unwrap());
    splice_engine::export(&mut s.engine, &s.gpu, &p, &out, options).expect("exports");
    let file = json!({"name": "check", "width": W, "height": H, "fps": 24,
        "media": [{"id": "m", "name": "out", "src": out, "type": "video", "duration": 37.0 / 24.0}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 37.0 / 24.0, "in": 0}]});
    let file = opened(&file);
    for f in [5, 20, 30, 36] {
        let (a, b) = (s.shot(&p, f), s.shot(&file, f));
        let off = a.px.iter().zip(&b.px).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(a.total() > 0.0 && off < 0.02, "frame {f}: {off}");
    }
    let _ = std::fs::remove_dir_all(out.parent().unwrap());
}

/// What a five-minute roll of 1000 lines costs at 4K. Run with `cargo test -p splice-engine --test
/// roll -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn cost_of_a_long_roll_at_4k() {
    let Some(mut s) = Stage::new() else { return };
    let text: Vec<String> =
        (0..1000)
            .map(|i| {
                if i % 25 == 0 {
                    format!("# Department {i}")
                } else {
                    format!("Assistant number {i}\tSomebody Else {i}")
                }
            })
            .collect();
    let look = json!({"fontSize": 3.5, "shadow": true, "shadowBlur": 0.4});
    let p = sized(3840, 2160, &text.join("\n"), 7200, look, json!({}));
    let mut timed = |f: i64| {
        let t = std::time::Instant::now();
        let r = s.engine.render_frame(&s.gpu, &p, f, 3840, 2160, Strictness::Monitor).unwrap().2;
        s.gpu.wait();
        (t.elapsed().as_secs_f64() * 1e3, r.timings.decode_ms, r.timings.upload_ms)
    };
    let memory = || {
        let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let of = |k: &str| {
            s.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
        };
        (of("VmRSS").unwrap_or(0) / 1024, of("VmHWM").unwrap_or(0) / 1024)
    };
    let before = memory();
    let first = timed(3000);
    let early = memory();
    let mut all: Vec<_> = (3001..3400).map(&mut timed).collect();
    let after = memory();
    let mean = all.iter().map(|t| t.0).sum::<f64>() / all.len() as f64;
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    println!("{:?}", travel(&p));
    println!(
        "first frame {first:.0?} ms (all, drawing, upload), then {mean:.1} ms a frame; the slowest {:.0?}",
        &all[..8]
    );
    println!("memory before, after one frame and after 400 (now, most; MB): {before:?} {early:?} {after:?}");
}

#[test]
fn a_huge_shadow_makes_a_roll_smaller_not_gone() {
    let Some(mut s) = Stage::new() else { return };
    // A 4K roll at 400%, whose shadow reaches further than the largest picture is wide.
    let text = "DIRECTED BY\nALICE SMITH\nPRODUCED BY\nBOB JONES";
    let look = |blur: f64| {
        json!({"fontSize": 6, "color": "#ffffff", "shadow": true, "shadowBlur": blur,
        "shadowX": 20, "shadowY": 20, "shadowColor": "#000000"})
    };
    let mut at = |blur: f64| {
        let p = sized(3840, 2160, text, 48, look(blur), json!({"transform": {"scale": 400}}));
        let (tex, _, report) = s.engine.render_frame(&s.gpu, &p, 24, 320, 180, Strictness::Export).expect("renders");
        let (_, _, px) = splice_render::read_texture(&s.gpu, &tex).expect("read back");
        (report, px.as_chunks::<4>().0.iter().filter(|q| q[0] > 0.5).count())
    };
    let (_, plain) = at(0.0);
    assert!(plain > 0, "the roll without that shadow is on the frame");
    let (report, soft) = at(100.0);
    assert!(report.layers == 1 && soft > 0, "the roll is drawn: {} layers, {soft} bright pixels", report.layers);
}
