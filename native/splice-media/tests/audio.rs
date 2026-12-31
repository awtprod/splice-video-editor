//! Audio comes out sample-exact and in the right place relative to the picture.

use splice_media::{AudioDecoder, VideoDecoder, VideoOptions};
use splice_testmedia as tm;

const RATE: u32 = 48000;

/// Deterministic 24-bit stereo samples.
fn samples(frames: usize, seed: u64) -> Vec<i32> {
    let mut rng = tm::Rng::new(seed);
    (0..frames * 2).map(|_| (rng.below(1 << 24) as i32) - (1 << 23)).collect()
}

fn write_s24(path: &std::path::Path, data: &[i32]) {
    let mut bytes = Vec::with_capacity(data.len() * 3);
    for v in data {
        bytes.extend_from_slice(&v.to_le_bytes()[..3]);
    }
    std::fs::write(path, bytes).unwrap();
}

fn decode_all(dec: &mut AudioDecoder) -> (i64, Vec<f32>) {
    let mut first = None;
    let mut out = Vec::new();
    while let Some(b) = dec.next_block().unwrap() {
        let expected_at = first.map(|f: i64| f + (out.len() / b.channels as usize) as i64);
        if let Some(at) = expected_at {
            assert_eq!(b.first_sample, at, "blocks are contiguous");
        }
        first.get_or_insert(b.first_sample);
        out.extend_from_slice(&b.samples);
    }
    (first.unwrap_or(0), out)
}

#[test]
fn pcm_24_bit_is_sample_exact_in_mov_wav_and_mxf() {
    let dir = tm::scratch("pcm");
    let data = samples(RATE as usize * 3 / 2 + 17, 7);
    let raw = dir.join("a.s24");
    write_s24(&raw, &data);
    // MXF needs a picture: a ProRes one, first, as OP1a requires.
    let with_video: &[&str] =
        &["-f", "lavfi", "-i", "color=gray:s=256x128:r=25:d=2", "-c:v", "prores_ks", "-map", "1:v", "-map", "0:a"];
    for (name, extra) in [("a.mov", &[][..]), ("a.wav", &[][..]), ("a.mxf", with_video)] {
        let out = dir.join(name);
        let mut args = vec!["-f", "s24le", "-ar", "48000", "-ac", "2", "-i"];
        let raw_s = raw.to_string_lossy().into_owned();
        let out_s = out.to_string_lossy().into_owned();
        args.push(&raw_s);
        args.extend(extra.iter().copied());
        args.extend(["-c:a", "pcm_s24le"]);
        args.push(&out_s);
        tm::ffmpeg(&args);
        let mut dec = AudioDecoder::open(&out, None).unwrap();
        assert_eq!(dec.info().rate, RATE);
        let (first, got) = decode_all(&mut dec);
        assert_eq!(first, 0, "{name}");
        // MXF pads the audio to a whole number of video frames (1920 samples at 25 fps).
        let padded = if name.ends_with(".mxf") { (data.len() / 2).div_ceil(1920) * 1920 * 2 } else { data.len() };
        assert_eq!(got.len(), padded, "{name}: sample count");
        assert!(got[data.len()..].iter().all(|s| *s == 0.0), "{name}: padding is silence");
        for (i, (g, d)) in got.iter().zip(&data).enumerate() {
            assert_eq!(*g, *d as f32 / 8388608.0, "{name}: sample {i}");
        }
        // Seeking lands on the exact sample.
        let mut rng = tm::Rng::new(3);
        for _ in 0..20 {
            let at = rng.below(data.len() as u64 / 2 - 10) as i64;
            dec.seek_sample(at).unwrap();
            let b = dec.next_block().unwrap().unwrap();
            assert_eq!(b.first_sample, at, "{name}: seek {at}");
            for (i, g) in b.samples.iter().take(64).enumerate() {
                assert_eq!(*g, data[at as usize * 2 + i] as f32 / 8388608.0, "{name}: seek {at} sample {i}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A click at a known sample, in an audio track that starts 0.5 s after the picture, is found
/// at the timeline sample where the picture says it should be.
#[test]
fn audio_is_placed_against_the_picture() {
    if !tm::has_encoder("prores_ks") {
        return;
    }
    let dir = tm::scratch("avoffset");
    let video = tm::numbered(
        &dir.join("v.mov"),
        &tm::Numbered {
            rate: "25",
            seconds: 4.0,
            codec: &["-c:v", "prores_ks", "-profile:v", "0"],
            ..Default::default()
        },
    );
    let click_at = 12_345usize;
    let mut data = vec![0i32; RATE as usize * 2 * 2];
    data[click_at * 2] = 1 << 22;
    data[click_at * 2 + 1] = -(1 << 22);
    let raw = dir.join("click.s24");
    write_s24(&raw, &data);
    // Wrapped in WAV first: FFmpeg 8.1's command line ignores -itsoffset on raw PCM input.
    let wav = dir.join("click.wav");
    tm::ffmpeg(&[
        "-f",
        "s24le",
        "-ar",
        "48000",
        "-ac",
        "2",
        "-i",
        &raw.to_string_lossy(),
        "-c:a",
        "pcm_s24le",
        &wav.to_string_lossy(),
    ]);
    for (video_offset, audio_offset) in [("0", "0.5"), ("0.25", "0.011995"), ("1.0", "0")] {
        let out = dir.join(format!("av-{video_offset}-{audio_offset}.mov"));
        tm::ffmpeg(&[
            "-itsoffset",
            video_offset,
            "-i",
            &video.to_string_lossy(),
            "-itsoffset",
            audio_offset,
            "-i",
            &wav.to_string_lossy(),
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-c:v",
            "copy",
            "-c:a",
            "pcm_s24le",
            "-video_track_timescale",
            "600",
            &out.to_string_lossy(),
        ]);
        let v = VideoDecoder::open(&out, &VideoOptions::default()).unwrap();
        let origin = v.info().start;
        let mut a = AudioDecoder::open(&out, Some(origin)).unwrap();
        let (first, got) = decode_all(&mut a);
        let peak = got.chunks(2).position(|s| s[0] != 0.0).expect("click") as i64 + first;
        // Where the click must be: audio offset minus video offset, in samples, plus its index.
        // The 1/600 video time base rounds the picture start to the nearest tick.
        let vo: f64 = video_offset.parse().unwrap();
        let ao: f64 = audio_offset.parse().unwrap();
        let picture_start = (vo * 600.0).round() / 600.0;
        let expected = ((ao - picture_start) * RATE as f64).round() as i64 + click_at as i64;
        assert!(
            (peak - expected).abs() <= 1,
            "video +{video_offset}s audio +{audio_offset}s: click at timeline sample {peak}, expected {expected} \
             (first sample {first}, audio start offset {})",
            a.info().start_offset
        );
        eprintln!("video +{video_offset} audio +{audio_offset}: click at {peak}, expected {expected}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// AAC decodes to the same samples FFmpeg's own decoder gives, with the encoder priming
/// removed (the first sample is the first sample of the source) and nothing past the end the
/// edit list gives.
#[test]
fn aac_matches_the_reference_decoder_and_drops_priming() {
    let dir = tm::scratch("aac");
    let out = dir.join("a.m4a");
    tm::ffmpeg(&["-f", "lavfi", "-i", "sine=f=997:r=48000:d=2", "-c:a", "aac", "-b:a", "192k", &out.to_string_lossy()]);
    let mut dec = AudioDecoder::open(&out, None).unwrap();
    let (first, got) = decode_all(&mut dec);
    let reference = tm::ffmpeg_output(&["-i", &out.to_string_lossy(), "-f", "f32le", "-ac", "1", "-"]);
    let reference: Vec<f32> = reference.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    assert_eq!(first, 0);
    // Exactly the 2 s the edit list presents: Splice applies MOV/MP4 edit lists to the sample
    // (FFmpeg's demuxer trims to whole packets and keeps a few hundred samples past the end).
    assert_eq!(got.len(), 96000, "sample count");
    assert!(reference.len() >= got.len());
    let worst = got.iter().zip(&reference).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(worst < 1e-6, "differs from ffmpeg's decode by {worst}");
    let _ = std::fs::remove_dir_all(&dir);
}
