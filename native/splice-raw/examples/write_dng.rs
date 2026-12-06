//! Writes a synthetic DNG (or a numbered sequence) for tests and benchmarks:
//! `write_dng OUT [--width W] [--height H] [--bits B] [--ljpeg TW TL] [--frames N]`.
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut spec = splice_raw::fixtures::DngSpec::default();
    let mut frames = 0u32;
    let mut i = 2;
    while i < args.len() {
        let v = |k: usize| args[i + k].parse::<u32>().expect("number");
        match args[i].as_str() {
            "--width" => spec.width = v(1),
            "--height" => spec.height = v(1),
            "--bits" => spec.bit_depth = v(1),
            "--frames" => frames = v(1),
            "--ljpeg" => {
                spec.ljpeg_tile = Some((v(1), v(2)));
                i += 1;
            }
            other => panic!("unknown option {other}"),
        }
        i += 2;
    }
    if spec.bit_depth == 16 {
        spec.white = Some(65535);
    }
    let out = std::path::Path::new(&args[1]);
    if frames > 0 {
        std::fs::create_dir_all(out).unwrap();
        splice_raw::fixtures::write_sequence(out, "A001_", frames, &spec).unwrap();
    } else {
        splice_raw::fixtures::write_dng(out, &spec).unwrap();
    }
}
