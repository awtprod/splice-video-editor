//! Titles against the reference export: the engine's rasteriser and FFmpeg's `drawtext` with
//! the filter `render_movie.py` `_draw_title` builds (same font, size, anchor and shadow; paths
//! escaped for the filter graph as it does, [`splice_testmedia::filter_path`]), on a
//! black 640×360 frame. The ink (pixels over 64) must have the same bounds within 2 pixels on
//! every edge and overlap mostly: a size off by the em-to-height factor (about 1.3) or a
//! right-to-left run left in logical order fails it. Skipped (said) when the FFmpeg found has no
//! `drawtext`.

use std::path::Path;
use std::process::Command;

use splice_engine::plan::{Align, TitleStyle};
use splice_testmedia as tm;

const W: u32 = 640;
const H: u32 = 360;

fn has_drawtext() -> bool {
    Command::new(tm::ffmpeg_program())
        .args(["-hide_banner", "-filters"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("drawtext"))
        .unwrap_or(false)
}

fn font_file() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("assets").join("fonts").join("dm-sans.ttf")
}

/// The reference's picture of `text` (white, default style: 8 %, x 50, y 78, centred), grey.
fn reference(dir: &Path, name: &str, text: &str) -> Vec<u8> {
    let lines: Vec<&str> = text.split('\n').collect();
    let size = (H as f64 * 8.0 / 100.0).round();
    let mut filters = Vec::new();
    for (row, line) in lines.iter().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let file = dir.join(format!("{name}-{row}.txt"));
        std::fs::write(&file, line).unwrap();
        let offset = (row as f64 - (lines.len() as f64 - 1.0) / 2.0) * size * 1.2;
        filters.push(format!(
            "drawtext=fontfile={}:textfile={}:expansion=none:fontsize={size}:fontcolor=0xffffff:borderw=0:\
             bordercolor=0x000000:shadowcolor=black:shadowx=3:shadowy=3:x=w*0.50000-text_w/2:\
             y=h*0.78000+({offset:.3})-text_h/2",
            tm::filter_path(&font_file()),
            tm::filter_path(&file)
        ));
    }
    tm::ffmpeg_output(&[
        "-f",
        "lavfi",
        "-i",
        &format!("color=black:s={W}x{H}:d=1"),
        "-vf",
        &filters.join(","),
        "-frames:v",
        "1",
        "-pix_fmt",
        "gray",
        "-f",
        "rawvideo",
        "-",
    ])
}

/// The engine's picture of `text`, composited on black, grey.
fn native(text: &str) -> Vec<u8> {
    let style = TitleStyle {
        text: text.into(),
        font: "DM Sans".into(),
        size: 8.0,
        color: [255, 255, 255],
        x: 50.0,
        y: 78.0,
        align: Align::Center,
        stroke_width: 0.0,
        stroke_color: [0, 0, 0],
    };
    let img = splice_engine::title::render(&style, W, H).expect("drawn");
    let mut out = vec![0u8; (W * H) as usize];
    for y in 0..img.height as i32 {
        for x in 0..img.width as i32 {
            let (fx, fy) = (img.x + x, img.y + y);
            if fx < 0 || fy < 0 || fx >= W as i32 || fy >= H as i32 {
                continue;
            }
            let i = ((y as u32 * img.width + x as u32) * 4) as usize;
            let v = f32::from(img.rgba[i]) * f32::from(img.rgba[i + 3]) / 255.0;
            out[(fy as u32 * W + fx as u32) as usize] = v.round() as u8;
        }
    }
    out
}

/// The ink's bounds (x0, y0, x1, y1), inclusive.
fn bounds(px: &[u8]) -> (u32, u32, u32, u32) {
    let (mut x0, mut y0, mut x1, mut y1) = (W, H, 0, 0);
    for y in 0..H {
        for x in 0..W {
            if px[(y * W + x) as usize] > 64 {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            }
        }
    }
    (x0, y0, x1, y1)
}

/// The share of ink pixels in either picture that are ink in both, with a pixel of slack.
fn overlap(a: &[u8], b: &[u8]) -> f64 {
    let ink = |p: &[u8], x: i64, y: i64| {
        (-1..=1).any(|dy| {
            (-1..=1).any(|dx| {
                let (sx, sy) = (x + dx, y + dy);
                sx >= 0 && sy >= 0 && sx < W as i64 && sy < H as i64 && p[(sy as u32 * W + sx as u32) as usize] > 64
            })
        })
    };
    let (mut both, mut any) = (0usize, 0usize);
    for y in 0..H as i64 {
        for x in 0..W as i64 {
            let (ia, ib) = (a[(y as u32 * W + x as u32) as usize] > 64, b[(y as u32 * W + x as u32) as usize] > 64);
            if ia || ib {
                any += 1;
                if (ia && ink(b, x, y)) || (ib && ink(a, x, y)) {
                    both += 1;
                }
            }
        }
    }
    both as f64 / any.max(1) as f64
}

#[test]
fn titles_have_the_reference_size_place_and_bidirectional_order() {
    if !has_drawtext() {
        eprintln!("this FFmpeg has no drawtext: the title reference comparison is skipped");
        return;
    }
    let dir = tm::scratch("title-reference");
    for (name, text) in
        [("latin", "Splice"), ("multiline", "Splice\ntitles"), ("mixed-rtl", "ABC שלום 123"), ("rtl-first", "שלום ABC")]
    {
        let r = reference(&dir, name, text);
        let n = native(text);
        let (rb, nb) = (bounds(&r), bounds(&n));
        let share = overlap(&r, &n);
        println!(
            "{name}: native {nb:?} ({}×{}), reference {rb:?} ({}×{}), overlap {share:.3}",
            nb.2 - nb.0 + 1,
            nb.3 - nb.1 + 1,
            rb.2 - rb.0 + 1,
            rb.3 - rb.1 + 1
        );
        let near = |a: u32, b: u32| a.abs_diff(b) <= 2;
        assert!(
            near(nb.0, rb.0) && near(nb.1, rb.1) && near(nb.2, rb.2) && near(nb.3, rb.3),
            "{name}: ink bounds native {nb:?} against the reference {rb:?} (2 px each edge)"
        );
        assert!(share > 0.8, "{name}: the ink overlaps the reference's: {share:.3}");
    }
}

#[test]
fn a_line_is_laid_out_in_display_order() {
    // An LTR paragraph: the Hebrew run reversed, the numbers after it kept left to right and
    // placed before it (they belong to the right-to-left run that ends the line).
    assert_eq!(splice_engine::title::visual_order("ABC שלום 123"), "ABC 123 םולש");
    assert_eq!(splice_engine::title::visual_order("Plain text"), "Plain text");
}
