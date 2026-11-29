//! Prints the first decoded audio blocks of a file (a debugging aid).
fn main() {
    let path = std::env::args().nth(1).expect("path");
    let mut dec = splice_media::AudioDecoder::open(&path, Some(0.0)).expect("open");
    println!("{:?}", dec.info());
    for _ in 0..3 {
        let Some(b) = dec.next_block().expect("decode") else { break };
        println!("first {} frames {} head {:?}", b.first_sample, b.frames(), &b.samples[..6.min(b.samples.len())]);
    }
}
