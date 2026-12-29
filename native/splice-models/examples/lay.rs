//! lay FILM.rgb WxH OUT.bin FRAME NEW.a8 : one frame's edge again, from its cells.
use splice_models::subject::edge::{Edge, lay};
use splice_models::subject::shot::Picture;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let env = |k: &str, d: f32| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let (w, h) = a[2].split_once('x').map(|(w, h)| (w.parse::<usize>().unwrap(), h.parse::<usize>().unwrap())).unwrap();
    let (rgb, bin, f) = (std::fs::read(&a[1]).unwrap(), std::fs::read(&a[3]).unwrap(), a[4].parse::<usize>().unwrap());
    let p = Picture { width: w, height: h, rgb: rgb[f * w * h * 3..(f + 1) * w * h * 3].to_vec() };
    let k = 4 * (2 + 65536);
    let cells: Vec<f32> =
        bin[f * k + 8..(f + 1) * k].as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let d = Edge::default();
    let e = Edge {
        reach: env("REACH", d.reach),
        smooth: env("SMOOTH", d.smooth),
        band: env("BAND", d.band as f32) as usize,
        firm: env("FIRM", d.firm),
        times: env("TIMES", Edge::default().times as f32) as usize,
        told: (env("T0", d.told.0), env("T1", d.told.1)),
    };
    std::fs::write(&a[5], lay(&p, &cells, e)).unwrap();
}
