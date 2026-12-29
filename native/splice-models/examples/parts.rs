//! parts PACKS_DIR: what each part of a step takes, wall and processor time, with several numbers of threads.
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use splice_models::subject::edge::{Edge, lay};
use splice_models::subject::shot::Picture;
use splice_models::subject::*;
use splice_models::{Net, packs};

fn cpu() -> f64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap();
    let v: Vec<&str> = s.rsplit(") ").next().unwrap().split(' ').collect();
    (v[11].parse::<f64>().unwrap() + v[12].parse::<f64>().unwrap()) / 100.0
}

fn time<R>(what: &str, n: usize, mut f: impl FnMut() -> R) -> R {
    f();
    let (c, mut all) = (cpu(), Vec::new());
    let mut out = None;
    for _ in 0..n {
        let s = Instant::now();
        out = Some(f());
        all.push(s.elapsed().as_secs_f64());
    }
    all.sort_by(f64::total_cmp);
    print!("{what} {:.3} (cpu {:.2})  ", all[0], (cpu() - c) / n as f64);
    out.unwrap()
}

fn main() {
    let dir = std::env::args().nth(1).unwrap();
    let stop = AtomicBool::new(false);
    let pack = packs::named("subject").unwrap();
    let (w, h) = (1920, 1080);
    let rgb = (0..w * h * 3).map(|i| ((i / 3 % w) / 9 + (i % 3) * 20 + (i * 7919 % 7)) as u8).collect();
    let p = Picture { width: w, height: h, rgb };
    for threads in [2, 4, 8] {
        let nets =
            Subject::new(FILES.map(|f| Net::open(&pack.checked(dir.as_ref(), f, &stop).unwrap(), threads).unwrap()))
                .unwrap();
        print!("{threads} threads: ");
        let seen = time("see", 3, || nets.see(&p).unwrap());
        let at = [Point { x: 0.5, y: 0.5, keep: true }];
        let o = time("draw", 3, || nets.outline(&seen, &[], &[], &at).unwrap());
        let m = time("remember", 3, || nets.remember(&seen, &o, true).unwrap());
        for n in [1, 3, 7] {
            let whole: Vec<_> = (0..n).map(|i| (i, &m)).collect();
            time(&format!("outline with {n}"), 3, || nets.outline(&seen, &whole, &vec![&m; 16], &[]).unwrap());
        }
        time("edge", 3, || lay(&p, &o.cells, Edge::default()));
        println!();
    }
}
