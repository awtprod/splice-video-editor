//! follow PACKS_DIR FRAMES.rgb WxH OUT START FRAMES x,y,keep[,frame[,object]]...
//! A shot from its clicks. Writes OUT.bin (for each frame: its number, 0, 256x256 numbers) and OUT.a8 (for
//! each frame from START on the share of each pixel). For measuring; SIDE, THREADS, PLAIN=1 (no edge).
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use splice_models::subject::edge::{Edge, lay};
use splice_models::subject::shot::*;
use splice_models::subject::*;
use splice_models::{Net, packs};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let env = |k: &str, d: f32| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let stop = AtomicBool::new(false);
    let pack = packs::named("subject").unwrap();
    let threads = env("THREADS", 4.0) as usize;
    let t = Instant::now();
    let nets =
        Subject::new(FILES.map(|f| Net::open(&pack.checked(a[1].as_ref(), f, &stop).unwrap(), threads).unwrap()));
    let nets = nets.unwrap();
    println!("open {:?}", t.elapsed());
    let (w, h) = a[3].split_once('x').map(|(w, h)| (w.parse::<usize>().unwrap(), h.parse::<usize>().unwrap())).unwrap();
    let (start, n): (i64, i64) = (a[5].parse().unwrap(), a[6].parse().unwrap());
    let clicks: Vec<Click> = a[7..]
        .iter()
        .map(|c| {
            let v: Vec<f32> = c.split(',').map(|v| v.parse().unwrap()).collect();
            let at = Point { x: v[0] / w as f32, y: v[1] / h as f32, keep: v[2] != 0.0 };
            Click { frame: v.get(3).map_or(start, |f| *f as i64), at, object: v.get(4).map_or(0, |o| *o as u8) }
        })
        .collect();
    let plan = Plan::new(&clicks, (0, n - 1)).unwrap();
    let mut film = std::fs::File::open(&a[2]).unwrap();
    let mut picture = |i: i64| {
        use std::io::{Read, Seek, SeekFrom};
        let mut rgb = vec![0; w * h * 3];
        film.seek(SeekFrom::Start(i as u64 * (w * h * 3) as u64))?;
        film.read_exact(&mut rgb)?;
        Ok(Picture { width: w, height: h, rgb })
    };
    let edge = Edge {
        reach: env("REACH", Edge::default().reach),
        smooth: env("SMOOTH", Edge::default().smooth),
        band: env("BAND", Edge::default().band as f32) as usize,
        firm: env("FIRM", Edge::default().firm),
        times: env("TIMES", Edge::default().times as f32) as usize,
        told: (env("T0", Edge::default().told.0), env("T1", Edge::default().told.1)),
    };
    let (mut cells, mut shares) = (vec![Vec::new(); n as usize], vec![Vec::new(); n as usize]);
    let mut laying = 0.0;
    let t = Instant::now();
    let whole = follow(&nets, &plan, env("SIDE", 3.0) as usize, &|_| true, &mut picture, &mut |f, p, c| {
        cells[f as usize] = [f as f32, 0.0].iter().chain(c).flat_map(|v| v.to_le_bytes()).collect();
        let t = Instant::now();
        shares[f as usize] = lay(p, c, edge);
        laying += t.elapsed().as_secs_f64();
        Ok(Go::On)
    });
    let took = t.elapsed().as_secs_f64();
    println!(
        "whole {} | {n} frames, {:.3} s a frame, of that the edge {:.3}",
        whole.unwrap(),
        took / n as f64,
        laying / n as f64
    );
    std::fs::write(format!("{}.bin", a[4]), cells.concat()).unwrap();
    std::fs::write(format!("{}.a8", a[4]), shares.concat()).unwrap();
}
