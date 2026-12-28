//! Titles in the frame: fonts of the computer (the small ones in `tests/fonts`, so that every
//! machine has the same), what is drawn and said when one is missing or damaged, the look, and a
//! title being a clip like any other (moved, faded, graded, cropped and masked) without being
//! drawn again for it.

mod common;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{Value, json};
use splice_engine::fonts::{self, FaceStyle, Fonts};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions, ExportOptions, NoticeKind};
use splice_model::Project;
use splice_testmedia as tm;

const W: u32 = 320;
const H: u32 = 180;
/// Far longer than reading the test fonts takes on any machine.
const LONG: std::time::Duration = std::time::Duration::from_secs(600);

/// A font that is damaged once it has been listed.
const GONE: &str = "Splice Gone Sans";

/// Draws titles in the test fonts, a folder of damaged ones among them.
fn setup() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let own = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fonts");
        let bad = tm::scratch("title-fonts");
        let good = std::fs::read(own.join("sans-regular.ttf")).unwrap();
        std::fs::write(bad.join("empty.ttf"), b"").unwrap();
        std::fs::write(bad.join("text.otf"), b"this is not a font at all, whatever it is called").unwrap();
        std::fs::write(bad.join("half.ttf"), &good[..good.len() / 3]).unwrap();
        std::fs::write(bad.join("endless.ttc"), [&b"ttcf\0\x01\0\0"[..], &[0xff; 4000]].concat()).unwrap();
        // One wrong byte after another, everywhere in the file.
        for (n, i) in (0..good.len()).step_by(good.len() / 60).enumerate() {
            let mut b = good.clone();
            b[i..(i + 8).min(good.len())].fill(0xff);
            std::fs::write(bad.join(format!("bytes{n}.ttf")), b).unwrap();
        }
        let gone = bad.join("gone.ttf");
        std::fs::write(&gone, renamed(&good, "Splice Test Sans", GONE)).unwrap();
        fonts::use_fonts(Fonts::under(vec![own, bad]));
        let library = fonts::fonts().wait(LONG).expect("the fonts are read");
        assert!(library.family(GONE).is_some());
        std::fs::write(&gone, b"overwritten").unwrap();
        gone
    })
}

/// A font's bytes with its family name (of the same length) changed.
fn renamed(font: &[u8], from: &str, to: &str) -> Vec<u8> {
    let wide = |s: &str| s.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>();
    let (from, to) = (wide(from), wide(to));
    assert_eq!(from.len(), to.len());
    let mut out = font.to_vec();
    let mut i = 0;
    while i + from.len() <= out.len() {
        if out[i..].starts_with(&from) {
            out[i..i + to.len()].copy_from_slice(&to);
        }
        i += 1;
    }
    out
}

/// A project of one white title over black, its clip changed by `with`.
fn project(text: &str, style: Value, with: Value) -> Project {
    sized(W, H, &[(text, style, with)])
}

fn sized(w: u32, h: u32, titles: &[(&str, Value, Value)]) -> Project {
    let clips: Vec<Value> = titles
        .iter()
        .enumerate()
        .map(|(i, (text, style, with))| {
            let mut c = json!({"id": format!("t{i}"), "mediaId": null, "type": "title", "track": i + 1, "start": 0,
                "duration": 4, "in": 0, "title": text, "titleStyle": {"fontSize": 20, "y": 50}});
            for (k, v) in style.as_object().unwrap() {
                c["titleStyle"][k] = v.clone();
            }
            for (k, v) in with.as_object().unwrap() {
                c[k] = v.clone();
            }
            c
        })
        .collect();
    let p = json!({"name": "titles", "width": w, "height": h, "fps": 24, "media": [], "clips": clips});
    splice_model::migrate::open_any(&p.to_string()).expect("project opens").project
}

struct Shot {
    px: Vec<f32>,
    notes: Vec<String>,
}

impl Shot {
    fn at(&self, x: u32, y: u32) -> [f32; 3] {
        let i = ((y * W + x) * 4) as usize;
        [self.px[i], self.px[i + 1], self.px[i + 2]]
    }

    fn all(&self) -> impl Iterator<Item = (u32, u32, [f32; 3])> + '_ {
        (0..H).flat_map(move |y| (0..W).map(move |x| (x, y, self.at(x, y))))
    }

    /// Where pixels brighter than half are: left, top, right, bottom.
    fn ink(&self) -> [u32; 4] {
        let mut b = [W, H, 0, 0];
        for (x, y, _) in self.all().filter(|p| p.2.iter().any(|v| *v > 0.5)) {
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
        b
    }

    /// How much light there is.
    fn light(&self) -> f32 {
        self.all().map(|p| p.2.iter().sum::<f32>() / 3.0).sum()
    }
}

struct Stage {
    engine: Engine,
    gpu: common::TestGpu,
}

impl Stage {
    /// `None` (skip) only where a machine without a GPU is allowed.
    fn new() -> Option<Stage> {
        setup();
        let gpu = common::gpu()?;
        let engine = Engine::new(&gpu, EngineOptions::default());
        Some(Stage { engine, gpu })
    }

    fn shot(&mut self, p: &Project, frame: i64) -> Shot {
        let r = self.engine.render_frame(&self.gpu, p, frame, p.width, p.height, Strictness::Monitor);
        let (tex, _, report) = r.expect("renders");
        let (_, _, px) = splice_render::read_texture(&self.gpu, &tex).expect("read back");
        let notes = report.notices.iter().filter_map(|n| match &n.kind {
            NoticeKind::Warning(w) => Some(w.clone()),
            _ => None,
        });
        Shot { px, notes: notes.collect() }
    }

    fn title(&mut self, text: &str, style: Value, with: Value) -> Shot {
        self.shot(&project(text, style, with), 0)
    }
}

#[test]
fn every_font_is_listed_the_bundled_first_and_damaged_files_are_left_out() {
    setup();
    let l = fonts::fonts().wait(LONG).unwrap();
    let names: Vec<&str> = l.families().iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names[..2], ["DM Sans", "IBM Plex Mono"]);
    assert!(l.families()[..2].iter().all(|f| f.bundled) && l.families()[2..].iter().all(|f| !f.bundled));
    let style = |weight, italic| FaceStyle { weight, italic };
    let sans = l.family("Splice Test Sans").unwrap();
    assert_eq!(sans.styles, [style(400, false), style(400, true), style(700, false)]);
    assert_eq!(l.family("DM Sans").unwrap().styles.len(), 9, "a variable font has its weights");
    for f in ["Splice Test Arabic", "Splice Test Japanese", "Splice Test Emoji"] {
        assert!(names.contains(&f), "{f} in {names:?}");
    }
}

#[test]
fn a_title_is_drawn_in_its_font_weight_and_slant() {
    let Some(mut s) = Stage::new() else { return };
    let mut of = |weight: u32, slant: &str| {
        let shot = s.title(
            "Hello",
            json!({"fontFamily": "Splice Test Sans", "fontWeight": weight, "fontStyle": slant}),
            json!({}),
        );
        assert_eq!(shot.notes, Vec::<String>::new());
        shot
    };
    let (regular, bold, italic) = (of(400, "normal"), of(700, "normal"), of(400, "italic"));
    assert!(bold.light() > regular.light() * 1.15, "{} {}", bold.light(), regular.light());
    assert!(italic.px != regular.px);
    let dm = s.title("Hello", json!({}), json!({}));
    assert!(dm.px != regular.px);
    // A weight the family lacks: the nearest, and said.
    let black = s.title("Hello", json!({"fontFamily": "Splice Test Sans", "fontWeight": 900}), json!({}));
    assert_eq!(black.px, bold.px);
    assert_eq!(black.notes, ["font \"Splice Test Sans\" has no Black; its Bold is used"]);
    // The bundled variable font has every one.
    let heavy = s.title("Hello", json!({"fontWeight": 900}), json!({}));
    assert!(heavy.light() > dm.light() * 1.2 && heavy.notes.is_empty());
}

#[test]
fn a_missing_or_damaged_font_is_drawn_in_dm_sans_and_named_every_frame() {
    let Some(mut s) = Stage::new() else { return };
    let dm = s.title("Hello", json!({}), json!({}));
    let p = project("Hello", json!({"fontFamily": "Fancy Script"}), json!({}));
    for frame in 0..2 {
        let missing = s.shot(&p, frame);
        assert_eq!(missing.px, dm.px);
        assert_eq!(missing.notes, ["font \"Fancy Script\" is not available; DM Sans is used"], "frame {frame}");
    }
    let gone = s.title("Hello", json!({"fontFamily": GONE}), json!({}));
    assert_eq!(gone.px, dm.px);
    assert!(gone.notes[0].starts_with(&format!("font {GONE:?} could not be read")), "{:?}", gone.notes);
}

#[test]
fn an_export_names_the_fonts_it_replaced() {
    let Some(mut s) = Stage::new() else { return };
    let out = tm::scratch("title-export").join("out.mkv");
    let p = project("Hello", json!({"fontFamily": "Fancy Script"}), json!({"duration": 0.25}));
    let options = ExportOptions::picture(splice_media::encode::VideoCodec::parse("ffv1_444").unwrap());
    let report = splice_engine::export(&mut s.engine, &s.gpu, &p, &out, options).expect("exports");
    let said: Vec<String> = report.notices.iter().map(|n| format!("{n:?}")).collect();
    assert!(said.iter().any(|n| n.contains("Fancy Script")), "{said:?}");
}

#[test]
fn other_scripts_and_emoji_are_drawn_beside_the_font() {
    let Some(mut s) = Stage::new() else { return };
    for text in ["日本語", "سلام", "हिन्दी"] {
        let shot = s.title(text, json!({}), json!({}));
        assert_eq!(shot.notes, Vec::<String>::new(), "{text}");
        assert!(shot.light() > 100.0, "{text}");
    }
    let mut colours = |text: &str| {
        let shot = s.title(text, json!({"shadow": false, "fontSize": 40}), json!({}));
        assert_eq!(shot.notes, Vec::<String>::new());
        shot.all().filter(|(_, _, c)| (c[0] - c[2]).abs() > 0.2).count()
    };
    let (vector, picture) = (colours("😀"), colours("🍎"));
    assert!(vector > 500, "a COLR emoji is in colour: {vector}");
    assert!(picture > 100, "a CBDT emoji is in colour: {picture}");
    let shot = s.title("ᚠ", json!({}), json!({}));
    assert_eq!(shot.notes, ["no font on this computer has some of this title's characters; boxes are drawn"]);
}

#[test]
fn a_line_of_a_roll_is_read_from_the_side_of_its_first_letter() {
    let Some(mut s) = Stage::new() else { return };
    // Read from the right, the full stop is at the left end: where it is when it is written
    // first in a line that a mark says is read from the left.
    let mut same = |motion: &str| {
        let with = json!({"motion": motion, "motionStart": true, "shadow": false,
            "fontFamily": "Splice Test Arabic"});
        let (a, b) = (s.title("سلام.", with.clone(), json!({})), s.title("\u{200e}.سلام", with, json!({})));
        assert!(a.light() > 100.0);
        a.px == b.px
    };
    assert_eq!((same("roll"), same("crawlRight"), same("none")), (true, true, false), "a still title as the reference");
}

#[test]
fn a_broken_caption_goes_on_from_the_side_it_began_at() {
    let Some(mut s) = Stage::new() else { return };
    s.engine.set_captions(true);
    let mut shot = |text: &str| {
        let p = json!({"name": "captions", "width": W, "height": H, "fps": 24, "media": [],
            "clips": [{"id": "t", "mediaId": null, "type": "title", "track": 1, "start": 0, "duration": 4, "in": 0,
                "title": ".", "titleStyle": {"fontSize": 2, "color": "#000000"}}],
            "captions": [{"id": "c", "text": text, "start": 0, "duration": 1}],
            "captionStyle": {"fontFamily": "Splice Test Arabic", "captionChars": 10}});
        s.shot(&splice_model::migrate::open_any(&p.to_string()).unwrap().project, 0)
    };
    // The full stop is at the left end of the second line, as where a mark says it is read from
    // the right.
    let broken = shot("سلام سلام abc.");
    assert!(broken.light() > 100.0 && broken.px == shot("سلام سلام\n\u{200f}abc.").px);
}

#[test]
fn the_look_is_drawn() {
    let Some(mut s) = Stage::new() else { return };
    let plain = s.title("Hello", json!({}), json!({}));
    let [x0, _, x1, y1] = plain.ink();

    // A box, its opacity, its padding (percent of the height: 18 pixels) and its corners.
    let boxed = |radius: u32| json!({"box": true, "boxColor": "#ff0000", "boxOpacity": 50, "boxPadding": 10, "boxRadius": radius});
    let sharp = s.title("Hello", boxed(0), json!({}));
    let red = |c: [f32; 3]| (c[0] - 0.5).abs() < 0.02 && c[1] < 0.02;
    let edge = (0..W).find(|x| red(sharp.at(*x, H / 2))).unwrap();
    assert!((i64::from(x0) - i64::from(edge) - 18).abs() <= 3, "padding: {edge} beside {x0}");
    let top = (0..H).find(|y| red(sharp.at(W / 2, *y))).unwrap();
    assert!(red(sharp.at(edge + 1, top + 1)));
    let round = s.title("Hello", boxed(8), json!({}));
    assert!(round.at(edge + 1, top + 1)[0] < 0.1 && red(round.at(W / 2, top + 1)), "rounded");

    // Letter spacing widens, line spacing parts the lines.
    let wide = s.title("Hello", json!({"letterSpacing": 25}), json!({})).ink();
    assert!((i64::from(wide[2] - wide[0]) - i64::from(x1 - x0) - 36).abs() <= 2, "four gaps of 9: {wide:?}");
    let two = s.title("H\nH", json!({}), json!({})).ink();
    let far = s.title("H\nH", json!({"lineSpacing": 200}), json!({})).ink();
    assert!((i64::from(far[3] - far[1]) - i64::from(two[3] - two[1]) - 29).abs() <= 2, "{two:?} {far:?}");

    // The shadow: off, coloured, away and soft. (On black only a coloured one shows.)
    let blue =
        |s: &Shot| s.all().filter(|(_, _, c)| c[2] > 0.1 && c[0] < c[2] * 0.5).map(|p| (p.0, p.1)).collect::<Vec<_>>();
    let set = |more: Value| {
        let mut v = json!({"shadowColor": "#0000ff", "shadowX": 20, "shadowY": 15});
        for (k, x) in more.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    };
    let hard = s.title("Hello", set(json!({})), json!({}));
    let shade = blue(&hard);
    let low = shade.iter().map(|p| p.1).max().unwrap();
    let right = shade.iter().map(|p| p.0).max().unwrap();
    assert!((i64::from(right) - i64::from(x1) - 36).abs() <= 2, "{right} right of {x1}");
    assert!((i64::from(low) - i64::from(y1) - 27).abs() <= 2, "{low} below {y1}");
    assert!(blue(&s.title("Hello", set(json!({"shadow": false})), json!({}))).is_empty());
    let half = s.title("Hello", set(json!({"shadowOpacity": 50})), json!({}));
    let most = |s: &Shot| s.all().filter(|p| p.2[0] < 0.01).map(|p| p.2[2]).fold(0.0, f32::max);
    assert!((most(&half) - 0.5).abs() < 0.02 && most(&hard) > 0.98);
    let soft = s.title("Hello", set(json!({"shadowBlur": 5})), json!({}));
    assert!(blue(&soft).len() > shade.len() && most(&soft) < 0.9, "{} {}", blue(&soft).len(), most(&soft));

    // An outline.
    let lined = s.title("Hello", json!({"strokeWidth": 4, "strokeColor": "#00ff00", "shadow": false}), json!({}));
    let green = lined.all().filter(|(_, _, c)| c[1] > 0.9 && c[0] < 0.1).count();
    assert!(green > 300, "{green}");
}

#[test]
fn a_line_has_its_own_size_and_weight_and_stands_under_the_one_before() {
    let Some(mut s) = Stage::new() else { return };
    let of = |s: &mut Stage, text: &str, lines: Value, more: Value| {
        let mut style = json!({"fontSize": 20, "shadow": false, "lines": lines});
        style.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        s.title(text, style, json!({}))
    };
    let height = |i: [u32; 4]| i[3] - i[1];
    let (none, plain) = (json!({}), json!([{}]));
    let whole = of(&mut s, "H", plain.clone(), none.clone());
    let half = of(&mut s, "\nH", json!([{}, {"size": 50}]), none.clone());
    assert!((f64::from(height(half.ink())) / f64::from(height(whole.ink())) - 0.5).abs() < 0.05);
    // Two lines are each drawn as they are alone, whatever the other's size, a line apart by
    // their own sizes: 36 px of 43.2 and 18 px of 21.6.
    let both = of(&mut s, "H\nH", json!([{}, {"size": 50}]), none.clone());
    let first = of(&mut s, "H\n", json!([{}, {"size": 50}]), none.clone());
    assert_eq!(both.ink()[1], first.ink()[1]);
    assert_eq!(both.ink()[3], half.ink()[3]);
    let (a, b) = (first.ink(), half.ink());
    let apart = f64::from(b[1] + b[3]) / 2.0 - f64::from(a[1] + a[3]) / 2.0;
    assert!((apart - (43.2 + 21.6) / 2.0).abs() <= 1.5, "{apart}");
    // Centred on the title's place as a whole.
    let middle = f64::from(a[1] + a[3]) / 2.0 - 43.2 / 2.0 + (43.2 + 21.6) / 2.0;
    assert!((middle - 90.0).abs() <= 1.5, "{middle}");
    // The letters of a line do not move it.
    let low = of(&mut s, "x\nx", plain.clone(), none.clone());
    let high = of(&mut s, "xH\nx", plain.clone(), none.clone());
    let deep = of(&mut s, "xg\nx", plain, none.clone());
    assert_eq!(low.ink()[3], high.ink()[3]);
    assert_eq!(low.ink()[3], deep.ink()[3]);
    // Lines after the last entry are as it is.
    let given = of(&mut s, "H\nH\nH", json!([{}, {"size": 50}, {"size": 50}]), none.clone());
    let short = of(&mut s, "H\nH\nH", json!([{}, {"size": 50}]), none.clone());
    assert_eq!(given.ink(), short.ink());
    assert_ne!(given.ink(), of(&mut s, "H\nH\nH", json!([{}, {"size": 50}, {}]), none.clone()).ink());
    // A weight of its own; the title's where it has none.
    let family = json!({"fontFamily": "Splice Test Sans"});
    let light = |s: &mut Stage, line: Value| of(s, "Hamburg", json!([line]), family.clone()).light();
    let (regular, bold) = (light(&mut s, json!({})), light(&mut s, json!({"weight": 700})));
    assert!(bold > regular * 1.15, "{regular} {bold}");
    let shot = of(&mut s, "Ha\nHa", json!([{}, {"weight": 100}]), json!({"fontFamily": "IBM Plex Mono"}));
    assert!(shot.notes.iter().any(|n| n.contains("has no Thin")), "a weight it lacks is said: {:?}", shot.notes);
}

#[test]
fn the_box_goes_round_lines_of_every_size() {
    let Some(mut s) = Stage::new() else { return };
    let boxed = json!({"fontSize": 20, "shadow": false, "color": "#000000", "box": true, "boxColor": "#ffffff",
        "boxOpacity": 100, "boxPadding": 2, "lines": [{}, {"size": 50}]});
    let ink = |s: &mut Stage, text: &str| s.title(text, boxed.clone(), json!({})).ink();
    // 43.2 + 21.6 of lines, 3.6 around them on each side.
    let b = ink(&mut s, "Hg\nHg");
    assert!((f64::from(b[3] - b[1] + 1) - 72.0).abs() <= 1.5, "{b:?}");
    assert_eq!([b[1], b[3]], [ink(&mut s, "xx\nxx")[1], ink(&mut s, "xx\nxx")[3]], "whatever their letters");
}

#[test]
fn a_title_moves_turns_scales_and_fades_as_any_clip_does_and_is_drawn_once() {
    let Some(mut s) = Stage::new() else { return };
    let centre = |s: &Shot| {
        let b = s.ink();
        (f64::from(b[0] + b[2]) / 2.0, f64::from(b[1] + b[3]) / 2.0)
    };
    let still = s.title("HOH", json!({}), json!({}));
    let (cx, cy) = centre(&still);
    let moved = s.title("HOH", json!({}), json!({"transform": {"x": 25, "y": -20}}));
    let (mx, my) = centre(&moved);
    assert!((mx - cx - 80.0).abs() <= 0.5 && (my - cy + 36.0).abs() <= 0.5, "{mx} {my}");
    let big = s.title("HOH", json!({}), json!({"transform": {"scale": 200}})).ink();
    let b = still.ink();
    let ratio = f64::from(big[2] - big[0]) / f64::from(b[2] - b[0]);
    assert!((ratio - 2.0).abs() < 0.05, "{ratio}");
    let turned = s.title("HOH", json!({}), json!({"transform": {"rotation": 90}})).ink();
    assert!((i64::from(turned[3] - turned[1]) - i64::from(b[2] - b[0])).abs() <= 1, "{turned:?} {b:?}");
    // Clockwise, as a picture turns: what comes first is on top.
    let turned = s.title("HHH   I", json!({}), json!({"transform": {"rotation": 90}}));
    let half = |top: bool| turned.all().filter(|p| (p.1 < H / 2) == top && p.2[0] > 0.5).count();
    assert!(half(true) > half(false) * 2, "{} {}", half(true), half(false));

    let keys = |a: f64, b: f64| json!([{"time": 0, "value": a}, {"time": 4, "value": b}]);
    let p = project(
        "HOP",
        json!({}),
        json!({"keyframes": {"x": keys(-20.0, 20.0), "scale": keys(50.0, 190.0), "rotation": keys(0.0, 40.0),
            "opacity": keys(100.0, 0.0)}}),
    );
    let before = s.engine.titles_drawn();
    let shots: Vec<Shot> = [0, 24, 48, 72].map(|f| s.shot(&p, f)).into();
    assert_eq!(s.engine.titles_drawn() - before, 1, "drawn once, whatever moves");
    assert!(shots.windows(2).all(|w| w[0].px != w[1].px));
    let peak = |s: &Shot| s.px.chunks(4).map(|c| c[0]).fold(0.0, f32::max);
    assert!((peak(&shots[2]) - 0.5).abs() < 0.03, "half faded: {}", peak(&shots[2]));
    // Slow movement does not step from pixel to pixel.
    let slow = project("HOH", json!({}), json!({"keyframes": {"x": keys(0.0, 1.0)}}));
    let (a, b) = (s.shot(&slow, 30), s.shot(&slow, 33));
    assert!(a.px != b.px, "a tenth of a pixel moves it");
}

#[test]
fn a_title_is_graded_cropped_masked_and_blended_as_any_clip_is() {
    let Some(mut s) = Stage::new() else { return };
    let still = s.title("HOH", json!({}), json!({}));
    let graded = s.title("HOH", json!({"color": "#808080"}), json!({"color": {"exposure": 1}}));
    let grey = s.title("HOH", json!({"color": "#808080"}), json!({}));
    assert!(graded.light() > grey.light() * 1.2, "{} {}", graded.light(), grey.light());
    // The left half of the frame, not of the letters' own picture.
    let cropped = s.title("HOH", json!({"x": 40}), json!({"effects": {"crop": {"right": 50}}}));
    assert!(cropped.ink()[2] < W / 2 && cropped.ink()[2] >= W / 2 - 3, "{:?}", cropped.ink());
    let mask = json!({"masks": [{"shape": "rectangle", "x": 25, "y": 50, "width": 50, "height": 100}]});
    let masked = s.title("HOH", json!({"x": 40}), json!({"effects": mask}));
    assert!(masked.light() < still.light() && masked.ink()[2] <= W / 2 + 1, "{:?}", masked.ink());
}

#[test]
fn a_chroma_key_on_a_title_is_not_drawn() {
    let Some(mut s) = Stage::new() else { return };
    let blue = json!({"color": "#0000ff"});
    let plain = s.title("HOH", blue.clone(), json!({}));
    let keyed = s.title("HOH", blue, json!({"effects": {"key": {"color": "#0000ff", "similarity": 30}}}));
    assert!(plain.light() > 100.0 && keyed.px == plain.px, "{} {}", plain.light(), keyed.light());
}

#[test]
fn a_title_enlarged_four_times_is_as_sharp_as_a_large_one() {
    let Some(mut s) = Stage::new() else { return };
    let blurred = |s: &Shot| s.all().filter(|p| (0.1..0.9).contains(&p.2[0])).count() as f64;
    let large = blurred(&s.title("HOH", json!({"fontSize": 40}), json!({})));
    let scaled = blurred(&s.title("HOH", json!({"fontSize": 10}), json!({"transform": {"scale": 400}})));
    assert!(large > 50.0 && scaled < large * 1.6, "{scaled} edge pixels, {large} at that size");
}

fn animated(w: u32, h: u32) -> Project {
    let keys = |a: f64, b: f64| json!([{"time": 0, "value": a}, {"time": 4, "value": b}]);
    let with =
        |a: f64| json!({"keyframes": {"x": keys(-a, a), "scale": keys(80.0, 120.0), "opacity": keys(20.0, 100.0)}});
    let boxed = json!({"y": 78, "fontSize": 8, "box": true, "boxRadius": 2, "shadowBlur": 2});
    sized(
        w,
        h,
        &[
            ("Opening title", json!({"y": 25, "strokeWidth": 4}), with(10.0)),
            ("A second line\nof two", json!({"y": 50, "fontSize": 10, "shadowBlur": 1}), with(-10.0)),
            ("Lower third", boxed, with(5.0)),
        ],
    )
}

/// Renders frames of `p` as the monitor would and says what each took in all and in drawing
/// letters, ms.
fn timed(s: &mut Stage, p: &Project, frames: i64) -> Vec<(f64, f64)> {
    let mut one = |frame| {
        let t = std::time::Instant::now();
        let r = s.engine.render_frame(&s.gpu, p, frame, p.width, p.height, Strictness::Monitor).expect("renders");
        s.gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        (t.elapsed().as_secs_f64() * 1e3, r.2.timings.decode_ms)
    };
    (0..frames).map(&mut one).collect()
}

#[test]
fn several_animated_titles_are_drawn_once_each() {
    let Some(mut s) = Stage::new() else { return };
    let times = timed(&mut s, &animated(W, H), 12);
    assert_eq!(s.engine.titles_drawn(), 3);
    assert!(times[0].1 > 0.0 && times[1..].iter().all(|t| t.1 == 0.0), "only the first frame: {times:?}");
}

/// The cost at 4K, for a person to read: `cargo test --release -p splice-engine --test titles --
/// --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn cost_of_three_animated_titles_at_4k() {
    let Some(mut s) = Stage::new() else { return };
    let times = timed(&mut s, &animated(3840, 2160), 12);
    let rest = times[1..].iter().map(|t| t.0).sum::<f64>() / 11.0;
    let bare = timed(&mut s, &sized(3840, 2160, &[("", json!({}), json!({}))]), 12);
    let bare = bare[1..].iter().map(|t| t.0).sum::<f64>() / 11.0;
    println!(
        "4K, three animated titles: first frame {:.0} ms ({:.0} ms drawing the letters), then {rest:.1} ms a frame \
         (an empty one {bare:.1} ms)",
        times[0].0, times[0].1
    );
}

#[test]
fn a_matte_looked_at_in_the_monitor_does_not_change_an_export() {
    let Some(gpu) = common::gpu() else { return };
    // The text stands half out of the frame and is moved in: cut to the frame before it is
    // moved, the matte view would chop off its left half.
    let clip = |motion: &str| {
        json!({"id": "t1", "type": "title", "track": 1, "start": 0, "duration": 2, "in": 0,
            "title": "WWWWWWWW", "transform": {"x": 40},
            "titleStyle": {"x": 0, "y": 50, "align": "center", "fontSize": 25, "color": "#ffffff", "motion": motion}})
    };
    for motion in ["none", "roll"] {
        let p = splice_model::migrate::open_any(
            &json!({"name": "m", "width": W, "height": H, "fps": 24, "media": [], "clips": [clip(motion)]}).to_string(),
        )
        .expect("opens")
        .project;
        let draw = |matte: bool, strict: Strictness| {
            let mut e = Engine::new(&gpu, EngineOptions::default());
            e.set_matte_view(matte.then(|| "t1".into()));
            let (tex, _, _) = e.render_frame(&gpu, &p, 24, W, H, strict).unwrap();
            splice_render::read_texture(&gpu, &tex).unwrap().2
        };
        assert!(draw(false, Strictness::Export) == draw(true, Strictness::Export), "{motion}: the export changed");
        // (The monitor does show it.)
        assert!(draw(false, Strictness::Monitor) != draw(true, Strictness::Monitor), "{motion}: no matte shown");
    }
}
