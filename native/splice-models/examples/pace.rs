use splice_models::{In, Net, packs};
use std::sync::atomic::AtomicBool;
use std::time::Instant;
fn main() {
    let dir = std::env::var("SPLICE_MODELS").unwrap();
    let stop = AtomicBool::new(false);
    let open = |f: &str, t: usize| {
        Net::open(&packs::named("subject").unwrap().checked(dir.as_ref(), f, &stop).unwrap(), t).unwrap()
    };
    let pic = vec![0.3f32; 3 << 20];
    let enc = |n: &Net| {
        n.run(&[("pixel_values", In::f32(&pic, &[1, 3, 1024, 1024]))], &["feats0", "feats1", "feats2"]).unwrap();
    };
    for (side, t) in [(1, 8), (1, 4), (1, 2), (2, 4), (3, 4), (4, 2), (6, 1)] {
        let nets: Vec<Net> = (0..side).map(|_| open("vision_encoder.onnx", t)).collect();
        nets.iter().for_each(enc);
        let s = Instant::now();
        std::thread::scope(|sc| {
            for n in &nets {
                sc.spawn(|| (0..3).for_each(|_| enc(n)));
            }
        });
        println!(
            "encoder {side} side by side, {t} threads: {:.3} s a frame",
            s.elapsed().as_secs_f64() / (3 * side) as f64
        );
    }
    let (f, z) = (vec![0.1f32; 4096 * 256], |n: usize| vec![0.1f32; n * 64]);
    for t in [8, 4] {
        let att = open("memory_attention.onnx", t);
        for (m, p) in [(1, 1), (3, 16), (5, 16), (7, 16), (9, 18)] {
            let (a, b) = (z(m * 512), z(p * 4));
            let run = || {
                att.run(
                    &[
                        ("current_vision_features", In::f32(&f, &[4096, 1, 256])),
                        ("current_vision_position_embeddings", In::f32(&f, &[4096, 1, 256])),
                        ("spatial_memory", In::f32(&a, &[m * 512, 1, 64])),
                        ("spatial_memory_position_embeddings", In::f32(&a, &[m * 512, 1, 64])),
                        ("pointer_memory", In::f32(&b, &[p * 4, 1, 64])),
                        ("pointer_memory_position_embeddings", In::f32(&b, &[p * 4, 1, 64])),
                    ],
                    &["conditioned_features"],
                )
                .unwrap();
            };
            run();
            let s = Instant::now();
            (0..3).for_each(|_| run());
            println!("attention {t} threads, {m} memories: {:.3}", s.elapsed().as_secs_f64() / 3.0);
        }
        let mem = open("memory_encoder.onnx", t);
        let (c, k) = (vec![0.1f32; 256 * 4096], vec![0.1f32; 1 << 20]);
        let run = || {
            mem.run(
                &[
                    ("vision_features", In::f32(&c, &[1, 256, 64, 64])),
                    ("pred_masks_high_res", In::f32(&k, &[1, 1, 1024, 1024])),
                    ("is_mask_from_pts", In::bool(&[false], &[1])),
                ],
                &["memory_tokens"],
            )
            .unwrap();
        };
        run();
        let s = Instant::now();
        (0..3).for_each(|_| run());
        println!("memory encoder {t} threads: {:.3}", s.elapsed().as_secs_f64() / 3.0);
    }
}
