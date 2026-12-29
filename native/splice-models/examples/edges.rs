//! edges FILM.rgb WxH OUT.bin TRUTH.a8 [reach,smooth,band,firm]... : how far the laid edge is from the truth.
use splice_models::subject::edge::{Edge, lay};
use splice_models::subject::shot::Picture;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (w, h) = a[2].split_once('x').map(|(w, h)| (w.parse::<usize>().unwrap(), h.parse::<usize>().unwrap())).unwrap();
    let (rgb, bin, truth) =
        (std::fs::read(&a[1]).unwrap(), std::fs::read(&a[3]).unwrap(), std::fs::read(&a[4]).unwrap());
    let n = rgb.len() / (w * h * 3);
    let frames: Vec<usize> = (0..n)
        .step_by(5)
        .filter(|f| truth[f * w * h..(f + 1) * w * h].iter().filter(|v| **v > 128).count() > 2000)
        .collect();
    let run = |e: Edge| {
        let (mut sad, mut both, mut any, mut soft) = (0.0f64, 0usize, 0usize, 0.0f64);
        let t = std::time::Instant::now();
        let res: Vec<Vec<u8>> = std::thread::scope(|s| {
            let v: Vec<_> = frames
                .iter()
                .map(|&f| {
                    let (rgb, bin) = (&rgb, &bin);
                    s.spawn(move || {
                        let p = Picture { width: w, height: h, rgb: rgb[f * w * h * 3..(f + 1) * w * h * 3].to_vec() };
                        let k = 4 * (2 + 65536);
                        let cells: Vec<f32> = bin[f * k + 8..(f + 1) * k]
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|b| f32::from_le_bytes(*b))
                            .collect();
                        lay(&p, &cells, e)
                    })
                })
                .collect();
            v.into_iter().map(|v| v.join().unwrap()).collect()
        });
        let took = t.elapsed();
        let mut area = 0.0;
        for (&f, r) in frames.iter().zip(&res) {
            for (a, b) in r.iter().zip(&truth[f * w * h..]) {
                let d = (f64::from(*a) - f64::from(*b)).abs() / 255.0;
                sad += d;
                area += f64::from(*b) / 255.0;
                both += (*a > 127 && *b > 127) as usize;
                any += (*a > 127 || *b > 127) as usize;
                if (13..243).contains(b) {
                    soft += d
                }
            }
        }
        println!(
            "{e:?}: error {:.4} of the area, in the soft part {:.4}, IoU {:.4}  ({took:?})",
            sad / area,
            soft / area,
            both as f64 / any as f64
        );
    };
    println!("{} frames", frames.len());
    for p in &a[5..] {
        let v: Vec<f32> = p.split(',').map(|v| v.parse().unwrap()).collect();
        run(Edge {
            reach: v[0],
            smooth: v[1],
            band: v[2] as usize,
            firm: v[3],
            told: (v[4], v[5]),
            times: v[6] as usize,
        });
    }
}
