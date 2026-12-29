//! memories PACKS_DIR FRAMES.rgb TRUTH.a8 WxH FRAMES x,y,keep...
//! The same frames followed with 6, 4, 2, 1 and 0 of the frames before remembered whole: how right each
//! is against the truth (none, -: against the 6), and what it costs. A frame is encoded once for all of them.
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use splice_models::subject::edge::{Edge, lay};
use splice_models::subject::shot::Picture;
use splice_models::subject::*;
use splice_models::{Net, packs};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let stop = AtomicBool::new(false);
    let pack = packs::named("subject").unwrap();
    let nets = Subject::new(FILES.map(|f| Net::open(&pack.checked(a[1].as_ref(), f, &stop).unwrap(), 4).unwrap()));
    let nets = nets.unwrap();
    let (w, h) = a[4].split_once('x').map(|(w, h)| (w.parse::<usize>().unwrap(), h.parse::<usize>().unwrap())).unwrap();
    let n: i64 = a[5].parse().unwrap();
    let clicks: Vec<Point> = a[6..]
        .iter()
        .map(|c| {
            let v: Vec<f32> = c.split(',').map(|v| v.parse().unwrap()).collect();
            Point { x: v[0] / w as f32, y: v[1] / h as f32, keep: v[2] != 0.0 }
        })
        .collect();
    let (mut film, mut truth) = (std::fs::File::open(&a[2]).unwrap(), std::fs::File::open(&a[3]).ok());
    let mut trails: Vec<(i64, f64, Trail<Memory>)> = Vec::new();
    for f in 0..n {
        let (mut rgb, mut t) = (vec![0; w * h * 3], vec![0; w * h]);
        film.read_exact(&mut rgb).unwrap();
        if let Some(f) = &mut truth {
            f.read_exact(&mut t).unwrap();
        }
        let p = Picture { width: w, height: h, rgb };
        let s = Instant::now();
        let seen = nets.see(&p).unwrap();
        print!("{f}: encoded {:.2} s", s.elapsed().as_secs_f64());
        if f == 0 {
            let first = Trail::new(vec![], false).look(&nets, &seen, 0, &clicks).unwrap();
            let kept = Arc::new(nets.remember(&seen, &first, true).unwrap());
            trails =
                [6, 4, 2, 1, 0].map(|m| (m, 0.0, Trail::new(vec![(0, kept.clone())], false).remembering(m))).into();
        } else {
            for (m, all, trail) in &mut trails {
                let s = Instant::now();
                let cells = trail.step(&nets, &seen, f).unwrap().cells;
                let took = s.elapsed().as_secs_f64();
                *all += took;
                let mine = lay(&p, &cells, Edge::default());
                if truth.is_none() && *m == 6 {
                    t.clone_from(&mine);
                }
                let count = |f: &dyn Fn(bool, bool) -> bool| {
                    mine.iter().zip(&t).filter(|(a, b)| f(**a > 127, **b > 127)).count()
                };
                let (both, any) = (count(&|a, b| a && b), count(&|a, b| a || b));
                print!(" | {m}: {:.3} in {took:.2}", if any == 0 { 1.0 } else { both as f64 / any as f64 });
            }
        }
        println!();
        std::io::stdout().flush().unwrap();
    }
    trails.iter().for_each(|(m, all, _)| println!("{m} remembered: {:.3} s a frame", all / (n - 1) as f64));
}
