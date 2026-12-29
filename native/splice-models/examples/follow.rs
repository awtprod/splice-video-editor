//! follow PACKS_DIR FRAMES.rgb WxH OUT.bin START FRAMES [x,y,keep[,frame]]... (one object)
//! Writes per frame: index, there, 256x256 numbers; times on standard output.
use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use splice_models::{Net, packs};
use splice_models::subject::*;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let threads = std::env::var("THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    let mem: i64 = std::env::var("MEM").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let t = Instant::now();
    let nets = Subject::new(FILES.map(|f| Net::open(&packs::named("subject").unwrap().checked(a[1].as_ref(), f, &stop).unwrap(), threads).unwrap())).unwrap();
    println!("open {:?}", t.elapsed());
    let (w, h) = a[3].split_once('x').map(|(w, h)| (w.parse::<usize>().unwrap(), h.parse::<usize>().unwrap())).unwrap();
    let rgb = std::fs::read(&a[2]).unwrap();
    let (start, n): (i64, i64) = (a[5].parse().unwrap(), a[6].parse().unwrap());
    let clicks: Vec<Point> = a[7..]
        .iter()
        .map(|c| {
            let v: Vec<f32> = c.split(',').map(|v| v.parse().unwrap()).collect();
            Point { x: v[0] / w as f32, y: v[1] / h as f32, keep: v[2] != 0.0 }
        })
        .collect();
    let frame = |i: i64| &rgb[i as usize * w * h * 3..(i as usize + 1) * w * h * 3];
    let mut out = std::fs::File::create(&a[4]).unwrap();
    let mut put = |i: i64, o: &Outline| {
        let head = [i as f32, o.there];
        let bytes: Vec<u8> = head.iter().chain(&o.cells).flat_map(|v| v.to_le_bytes()).collect();
        out.write_all(&bytes).unwrap();
    };
    let first = nets.encode(frame(start), w, h).unwrap();
    let t = Instant::now();
    let o = nets.outline(&first, &clicks).unwrap();
    println!("outline {:?}", t.elapsed());
    let m = Arc::new(nets.remember(&first, &o, true).unwrap());
    put(start, &o);
    for backwards in [false, true] {
        let mut trail = Trail::new(vec![(start, m.clone())], backwards).remembering(mem);
        let way: Vec<i64> = if backwards { (0..start).rev().collect() } else { (start + 1..n).collect() };
        let (mut enc, mut rest) = (0.0, 0.0);
        for i in &way {
            let t = Instant::now();
            let e = nets.encode(frame(*i), w, h).unwrap();
            enc += t.elapsed().as_secs_f64();
            let t = Instant::now();
            put(*i, &trail.step(&nets, &e, *i).unwrap());
            rest += t.elapsed().as_secs_f64();
        }
        println!("{} frames: encode {:.3} follow {:.3} s a frame", way.len(), enc / way.len() as f64, rest / way.len() as f64);
    }
}
