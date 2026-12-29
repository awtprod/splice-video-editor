//! Takes a sound apart with a real model, and says how long that took: `separate MODELS voice|stems IN
//! CHANNELS OUT`. IN is raw 32-bit float samples, interleaved, at the net's rate; OUT.0, OUT.1, … are the
//! parts in the same form.

use std::sync::atomic::AtomicBool;

use splice_models::packs::named;
use splice_models::sound::{Blocks, Planar, Separate};
use splice_models::stems::Stems;
use splice_models::voice::Voice;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [models, pack, from, channels, to] = &args[..] else { return Err("MODELS voice|stems IN CHANNELS OUT".into()) };
    let channels: usize = channels.parse()?;
    let data = std::fs::read(from)?;
    let sound: Vec<f32> = data.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    let frames = sound.len() / channels;
    let (threads, stop) = (splice_models::net::threads(), AtomicBool::new(false));
    let checked = |id: &str, file: &str| {
        let pack = named(id).ok_or(splice_models::Error::NoModel)?;
        pack.checked(models.as_ref(), file, &stop)
    };
    let mut net: Box<dyn Separate> = match &**pack {
        "voice" => Box::new(Voice::open(&checked("voice", Voice::FILE)?, threads)?),
        _ => Box::new(Stems::open(&checked("stems", Stems::FILE)?, threads)?),
    };
    let grid = net.grid();
    let mut read = |from: i64, out: &mut Planar| {
        for (c, x) in out.iter_mut().enumerate() {
            for (i, x) in x.iter_mut().enumerate() {
                let at = usize::try_from(from + i as i64).ok().filter(|at| *at < frames);
                *x = at.map_or(0.0, |at| sound[at * channels + c]);
            }
        }
        Ok(())
    };
    let began = std::time::Instant::now();
    let mut out = vec![Vec::<u8>::new(); grid.parts];
    let mut blocks = Blocks::new(&mut *net, channels);
    for n in 0..frames.div_ceil(grid.step) {
        let left = (frames - n * grid.step).min(grid.step);
        for (out, part) in out.iter_mut().zip(blocks.block(n as i64, &mut read, &stop)?) {
            for i in 0..left {
                part.iter().for_each(|c| out.extend(c[i].to_le_bytes()));
            }
        }
    }
    let (took, seconds) = (began.elapsed().as_secs_f64(), frames as f64 / f64::from(grid.rate));
    println!("{seconds:.1} s of sound in {took:.1} s, {:.1} times as fast, {threads} threads", seconds / took);
    for (p, data) in out.iter().enumerate() {
        std::fs::write(format!("{to}.{p}"), data)?;
    }
    Ok(())
}
