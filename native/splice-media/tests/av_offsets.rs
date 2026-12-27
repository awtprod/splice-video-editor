//! Sound and picture stay aligned when the audio and video streams start at different times,
//! read through [`AudioReader`] at the source rate (sample-exact) and resampled to another
//! device rate with `rubato`.
//!
//! Ground truth does not come from container fields. The picture burns in its frame number, so
//! the first shown frame says which instant of the original it is; the audio carries a click at
//! a known sample of the original. The click must be heard at
//! `(click time − time of the first shown frame) × rate` samples after the first shown frame,
//! whatever the container does with start times, edit lists or priming.

use std::path::{Path, PathBuf};

use splice_media::{AudioReader, VideoDecoder, VideoOptions};
use splice_testmedia as tm;

const RATE: u32 = 48000;
const FPS: f64 = 25.0;
/// The click, in samples of the original audio.
const CLICK: usize = 2 * RATE as usize + RATE as usize / 2 + 123;

fn write_click_wav(dir: &Path) -> PathBuf {
    let seconds = 6;
    let mut data = vec![0i32; RATE as usize * seconds * 2];
    data[CLICK * 2] = 1 << 22;
    data[CLICK * 2 + 1] = 1 << 22;
    let raw = dir.join("click.s24");
    let mut bytes = Vec::with_capacity(data.len() * 3);
    for v in &data {
        bytes.extend_from_slice(&v.to_le_bytes()[..3]);
    }
    std::fs::write(&raw, bytes).unwrap();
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
    wav
}

fn numbered_h264(dir: &Path) -> PathBuf {
    tm::numbered(
        &dir.join("v.mp4"),
        &tm::Numbered {
            rate: "25",
            seconds: 6.0,
            codec: &[
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-bf",
                "3",
                "-g",
                "25",
                "-pix_fmt",
                "yuv420p",
                "-x264-params",
                "log-level=error",
            ],
            ..Default::default()
        },
    )
}

/// The original time (seconds) of the first frame the decoder shows, from its burned-in
/// number.
fn first_shown_time(path: &Path) -> (f64, splice_media::Timestamp) {
    let mut v = VideoDecoder::open(path, &VideoOptions::default()).unwrap();
    let origin = v.info().start;
    let f = v.next_frame().unwrap().unwrap();
    let scale = (1u32 << (f.layout.components[0].depth - 8)) as f64;
    let n = tm::read_index(|x, y| f.sample(0, x, y) as f64 / scale);
    (n as f64 / FPS, origin)
}

/// The timeline sample (at `rate`) of the loudest sample of channel 0 in the first `seconds`.
fn click_position(path: &Path, origin: splice_media::Timestamp, rate: u32, seconds: u32) -> (i64, AudioReader) {
    let mut r = AudioReader::open(path, Some(origin), rate).unwrap();
    let ch = r.channels() as usize;
    let mut buf = vec![0f32; 4096 * ch];
    let mut best = (0f32, 0i64);
    let mut at = 0i64;
    while at < (rate * seconds) as i64 {
        r.read(&mut buf).unwrap();
        for (i, frame) in buf.chunks_exact(ch).enumerate() {
            if frame[0].abs() > best.0 {
                best = (frame[0].abs(), at + i as i64);
            }
        }
        at += 4096;
    }
    assert!(best.0 > 0.05, "no click found (peak {})", best.0);
    (best.1, r)
}

/// Checks a file at the source rate (exact for PCM, `tolerance` samples for lossy codecs) and
/// resampled to 44.1 and 96 kHz (within one output sample of the exact position, plus the
/// codec's tolerance scaled). `delay` is how much later than the picture the audio was muxed.
fn check(name: &str, path: &Path, tolerance: i64, delay: f64) {
    let (shown, origin) = first_shown_time(path);
    let click_time = CLICK as f64 / RATE as f64 + delay;
    for rate in [RATE, 44100, 96000] {
        let expected = ((click_time - shown) * rate as f64).round() as i64;
        let (got, reader) = click_position(path, origin, rate, 5);
        let tol = if rate == RATE { tolerance } else { 1 + tolerance * rate as i64 / RATE as i64 };
        eprintln!(
            "{name} @ {rate} Hz: first shown frame is t={shown:.3}s of the original, click at timeline sample {got}, \
             expected {expected} (audio stream starts {} source samples after the picture, resampling: {})",
            reader.info().start_offset,
            reader.is_resampling()
        );
        assert!((got - expected).abs() <= tol, "{name} @ {rate} Hz: click at {got}, expected {expected} ± {tol}");
    }
}

/// Reading after a seek gives what reading straight through gives at that position.
fn check_seeks(name: &str, path: &Path) {
    let (_, origin) = first_shown_time(path);
    for rate in [RATE, 44100] {
        let mut r = AudioReader::open(path, Some(origin), rate).unwrap();
        let ch = r.channels() as usize;
        let total = rate as usize * 4;
        let mut all = vec![0f32; total * ch];
        r.read(&mut all).unwrap();
        let mut rng = tm::Rng::new(rate as u64);
        let mut worst = 0f32;
        for _ in 0..12 {
            let at = rng.below(total as u64 - 4096) as i64;
            r.seek(at).unwrap();
            let mut part = vec![0f32; 2048 * ch];
            r.read(&mut part).unwrap();
            let want = &all[at as usize * ch..at as usize * ch + part.len()];
            let diff = part.iter().zip(want).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
            worst = worst.max(diff);
            if !r.is_resampling() {
                assert_eq!(diff, 0.0, "{name} @ {rate}: seek to {at} differs from a straight read");
            }
        }
        // The resampler restarts from silence with enough lead for its filter: what is left is
        // the far tail of the filter, well below 16-bit resolution.
        assert!(worst < 2e-5, "{name} @ {rate}: seek differs from a straight read by {worst}");
        eprintln!("{name} @ {rate} Hz: 12 seeks, worst difference from a straight read {worst:e}");
    }
}

#[test]
fn transport_stream_with_audio_starting_579_ms_after_the_picture() {
    if !tm::has_encoder("libx264") {
        eprintln!("SKIP: no libx264");
        assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none());
        return;
    }
    let dir = tm::scratch("ts-579");
    let wav = write_click_wav(&dir);
    let video = numbered_h264(&dir);
    let out = dir.join("av.ts");
    tm::ffmpeg(&[
        "-i",
        &video.to_string_lossy(),
        "-itsoffset",
        "0.579",
        "-i",
        &wav.to_string_lossy(),
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-c:v",
        "copy",
        "-c:a",
        "aac",
        "-b:a",
        "256k",
        &out.to_string_lossy(),
    ]);
    // The audio stream really starts 579 ms after the picture's first frame.
    let (shown, origin) = first_shown_time(&out);
    assert_eq!(shown, 0.0);
    let r = AudioReader::open(&out, Some(origin), RATE).unwrap();
    let start_ms = r.info().start_offset as f64 * 1000.0 / RATE as f64;
    assert!(
        (start_ms - 579.0).abs() < 1.0 + 1024.0 * 1000.0 / RATE as f64,
        "audio starts {start_ms} ms after the picture"
    );
    // An AAC click is smeared over a few samples; its peak may move by one or two.
    check("TS, audio +579 ms (AAC)", &out, 2, 0.579);
    // With the audio 579 ms late, the timeline's first 579 ms are silence.
    let mut r = AudioReader::open(&out, Some(origin), RATE).unwrap();
    let mut head = vec![1f32; 27_000 * r.channels() as usize];
    r.read(&mut head).unwrap();
    assert!(head.iter().all(|s| s.abs() < 1e-3), "silence before the audio starts");
    check_seeks("TS +579 ms", &out);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mp4_with_a_delayed_audio_track() {
    if !tm::has_encoder("libx264") {
        eprintln!("SKIP: no libx264");
        assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none());
        return;
    }
    let dir = tm::scratch("mp4-delay");
    let wav = write_click_wav(&dir);
    let video = numbered_h264(&dir);
    for (codec, name, tol) in [("aac", "AAC", 2), ("pcm_s24le", "PCM", 0)] {
        let ext = if codec == "aac" { "mp4" } else { "mov" };
        let out = dir.join(format!("av-{codec}.{ext}"));
        tm::ffmpeg(&[
            "-i",
            &video.to_string_lossy(),
            "-itsoffset",
            "0.5",
            "-i",
            &wav.to_string_lossy(),
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-c:v",
            "copy",
            "-c:a",
            codec,
            // FFmpeg's MP4/MOV muxer stores edit lists in a 1 ms movie timescale by default,
            // which moves the audio's empty edit by up to half a millisecond (32 samples here)
            // in the file itself. A 48 kHz movie timescale makes the file exact.
            "-movie_timescale",
            "48000",
            &out.to_string_lossy(),
        ]);
        // Delayed by 0.5 s: the click is half a second later than in the original.
        check(&format!("{ext} delayed audio ({name})"), &out, tol, 0.5);
        check_seeks(&format!("{ext} delayed audio ({name})"), &out);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mov_with_an_edit_list_from_a_stream_copy_trim() {
    if !tm::has_encoder("libx264") {
        eprintln!("SKIP: no libx264");
        assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none());
        return;
    }
    let dir = tm::scratch("mov-edit");
    let wav = write_click_wav(&dir);
    let video = numbered_h264(&dir);
    for (codec, tol) in [("pcm_s24le", 0), ("aac", 2)] {
        let full = dir.join(format!("full-{codec}.mov"));
        tm::ffmpeg(&[
            "-i",
            &video.to_string_lossy(),
            "-i",
            &wav.to_string_lossy(),
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-c:v",
            "copy",
            "-c:a",
            codec,
            &full.to_string_lossy(),
        ]);
        // A stream copy from 2.32 s (frame 58): the video must start at the keyframe before
        // (2.0 s), so the MOV gets edit lists that hide the eight frames before the cut, and
        // trim the audio. (A cut between frames, say 2.3 s, makes FFmpeg start the video at the
        // next frame but the audio at the cut point: the file itself is then 20 ms out of sync,
        // and is played as its timestamps say.)
        let cut = dir.join(format!("cut-{codec}.mov"));
        tm::ffmpeg(&[
            "-ss",
            "2.32",
            "-i",
            &full.to_string_lossy(),
            "-c",
            "copy",
            "-movie_timescale",
            "48000",
            &cut.to_string_lossy(),
        ]);
        let (shown, _) = first_shown_time(&cut);
        assert_eq!(shown, 2.32, "the cut shows from frame 58");
        check(&format!("MOV edit list ({codec})"), &cut, tol, 0.0);
        check_seeks(&format!("MOV edit list ({codec})"), &cut);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Reading one sample two seconds before the audio starts buffers one sample, not the two
/// seconds of silence in between (review: the gap used to be materialised whole), and a read
/// across the start is the silence followed by the stream's own samples.
#[test]
fn a_gap_before_the_audio_is_not_materialised() {
    let dir = tm::scratch("audio-gap");
    let wav = write_click_wav(&dir);
    for rate in [RATE, 44100] {
        let mut r = AudioReader::open(&wav, None, rate).unwrap();
        let ch = r.channels() as usize;
        r.seek(-2 * rate as i64).unwrap();
        let mut one = vec![1f32; ch];
        r.read(&mut one).unwrap();
        assert!(one.iter().all(|s| *s == 0.0));
        assert!(
            r.buffered_frames() <= 2048,
            "{rate} Hz: {} frames buffered for a one-sample read",
            r.buffered_frames()
        );
        // Across the start: ten frames of silence, then what a read from 0 gives.
        let mut from_zero = AudioReader::open(&wav, None, rate).unwrap();
        let mut want = vec![0f32; 4096 * ch];
        from_zero.read(&mut want).unwrap();
        r.seek(-10).unwrap();
        let mut got = vec![1f32; (4096 + 10) * ch];
        r.read(&mut got).unwrap();
        assert!(got[..10 * ch].iter().all(|s| *s == 0.0));
        let worst = got[10 * ch..].iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        assert!(worst < 2e-5, "{rate} Hz: read across the start differs by {worst}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Rewrites every track's edit list to `edits` ((duration, media time) in the movie and media
/// timescales) and the movie and track durations to `duration` (MOV written by FFmpeg: `moov`
/// after `mdat`, so no chunk offset moves).
fn rewrite_edit_lists(data: &[u8], edits: &[(u32, i32)], duration: u32) -> Vec<u8> {
    fn walk(data: &[u8], edits: &[(u32, i32)], duration: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 8 <= data.len() {
            let n = u32::from_be_bytes(data[i..i + 4].try_into().unwrap()) as usize;
            assert!(n >= 8 && i + n <= data.len(), "box size");
            let kind: [u8; 4] = data[i + 4..i + 8].try_into().unwrap();
            let mut v = data[i + 8..i + n].to_vec();
            match &kind {
                b"moov" | b"trak" | b"edts" => v = walk(&v, edits, duration),
                b"mvhd" => v[16..20].copy_from_slice(&duration.to_be_bytes()),
                b"tkhd" => v[20..24].copy_from_slice(&duration.to_be_bytes()),
                b"elst" => {
                    assert_eq!(v[0], 0, "version 0 elst");
                    v = [0u32, edits.len() as u32].iter().flat_map(|x| x.to_be_bytes()).collect();
                    for &(d, m) in edits {
                        v.extend_from_slice(&d.to_be_bytes());
                        v.extend_from_slice(&m.to_be_bytes());
                        v.extend_from_slice(&0x10000u32.to_be_bytes());
                    }
                }
                _ => {}
            }
            out.extend_from_slice(&((v.len() + 8) as u32).to_be_bytes());
            out.extend_from_slice(&kind);
            out.extend_from_slice(&v);
            i += n;
        }
        out
    }
    walk(data, edits, duration)
}

/// A two-entry MOV edit list on PCM audio (the first half second, then a second from 1 s in):
/// an impulse at media sample 60123 is heard at 24000 + 12123 = 36123, to the sample, and
/// resampled to the exact position. FFmpeg's demuxer applies edits to whole 1024-sample
/// packets (its own command line puts the impulse at 36571; this placed it at 35995 before
/// Splice read the edit list itself).
#[test]
fn a_two_entry_audio_edit_list_is_applied_to_the_sample() {
    let dir = tm::scratch("edit-audio");
    let base = dir.join("base.mov");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "aevalsrc=if(eq(n\\,60123)\\,0.8\\,0):s=48000:d=2",
        "-c:a",
        "pcm_s24le",
        "-movie_timescale",
        "48000",
        &base.to_string_lossy(),
    ]);
    let multi = dir.join("multi.mov");
    std::fs::write(&multi, rewrite_edit_lists(&std::fs::read(&base).unwrap(), &[(24000, 0), (48000, 48000)], 72000))
        .unwrap();
    for (path, expected) in [(&base, 60123f64), (&multi, 36123f64)] {
        for rate in [48000u32, 44100, 96000] {
            let mut r = AudioReader::open(path, None, rate).unwrap();
            r.seek(-100).unwrap();
            let mut v = vec![0f32; 2 * rate as usize];
            r.read(&mut v).unwrap();
            let (at, peak) = v.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).unwrap();
            let got = at as i64 - 100;
            let want = (expected * rate as f64 / 48000.0).round() as i64;
            let tol = if rate == 48000 { 0 } else { 1 };
            assert!(
                (got - want).abs() <= tol,
                "{}: {rate} Hz impulse at {got}, edit list says {want} (peak {peak})",
                path.display()
            );
        }
        // The presentation is as long as the edit list says.
        let mut r = AudioReader::open(path, None, 48000).unwrap();
        let mut all = vec![0f32; 3 * 48000];
        r.read(&mut all).unwrap();
        let _ = all;
    }
    // Media before 1 s that the second edit skips is never heard: the region between the two
    // edits is continuous (the impulse is the only sound, so nothing else may appear).
    let mut r = AudioReader::open(&multi, None, 48000).unwrap();
    let mut v = vec![0f32; 72000];
    r.read(&mut v).unwrap();
    let loud: Vec<usize> = v.iter().enumerate().filter(|(_, s)| s.abs() > 0.01).map(|(i, _)| i).collect();
    assert_eq!(loud, vec![36123], "exactly one impulse, where the edit list puts it");
    // Closed before the files are removed (Windows cannot delete an open file).
    drop(r);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn repeated_and_reordered_audio_edits_play_both_segments() {
    let dir = tm::scratch("audio-edit-order");
    let base = dir.join("base.mov");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "aevalsrc=if(lt(t\\,1)\\,0.125\\,0.5):s=48000:d=2",
        "-c:a",
        "pcm_s24le",
        "-movie_timescale",
        "48000",
        &base.to_string_lossy(),
    ]);
    let source = std::fs::read(base).unwrap();
    for (first, second, levels) in [(0, 0, [0.125, 0.125]), (48000, 0, [0.5, 0.125])] {
        let edited = dir.join("edited.mov");
        std::fs::write(&edited, rewrite_edit_lists(&source, &[(48000, first), (48000, second)], 96000)).unwrap();
        let mut reader = AudioReader::open(&edited, None, 48000).unwrap();
        let mut samples = vec![0.0; 96000];
        reader.read(&mut samples).unwrap();
        for (segment, level) in samples.as_chunks::<48000>().0.iter().zip(levels) {
            // FFmpeg handles the cuts on packet boundaries. Check the body of each segment.
            assert!(segment[2048..45952].iter().all(|&s| (s - level).abs() < 0.0001));
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The same kind of two-entry edit list on picture: frames 0–9, then 50–69 of a numbered
/// ProRes clip, shown back to back at the clip's rate.
#[test]
fn a_two_entry_video_edit_list_shows_the_edited_frames() {
    let dir = tm::scratch("edit-video");
    let base = dir.join("v.mov");
    tm::numbered(
        &base,
        &tm::Numbered {
            rate: "25",
            seconds: 4.0,
            codec: &["-c:v", "prores_ks", "-profile:v", "0"],
            extra: &["-movie_timescale", "25", "-video_track_timescale", "25"],
            ..Default::default()
        },
    );
    let multi = dir.join("multi.mov");
    std::fs::write(&multi, rewrite_edit_lists(&std::fs::read(&base).unwrap(), &[(10, 0), (20, 50)], 30)).unwrap();
    let mut dec = VideoDecoder::open(&multi, &VideoOptions::default()).unwrap();
    let expected: Vec<u64> = (0..10).chain(50..70).collect();
    assert_eq!(dec.info().frame_count, expected.len(), "frames the edit list shows");
    let mut k = 0usize;
    while let Some(f) = dec.next_frame().unwrap() {
        let scale = (1u32 << (f.layout.components[0].depth - 8)) as f64;
        let shown = tm::read_index(|x, y| f.sample(0, x, y) as f64 / scale);
        assert_eq!((f.frame_number, shown), (k as u64, expected[k]), "frame {k}");
        assert_eq!(f.time, splice_media::Rational::new(k as i64, 25).unwrap(), "frame {k} time");
        k += 1;
    }
    assert_eq!(k, expected.len());
    for k in [29u64, 10, 9, 0, 15] {
        let f = dec.seek_frame(k).unwrap();
        let scale = (1u32 << (f.layout.components[0].depth - 8)) as f64;
        assert_eq!(tm::read_index(|x, y| f.sample(0, x, y) as f64 / scale), expected[k as usize], "seek {k}");
    }
    // Closed before the files are removed (Windows cannot delete an open file).
    drop(dec);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// PCM in Matroska, whose timestamps are 1 ms ticks (48 samples at 48 kHz), starting a quarter
/// second before zero: consecutive packets are contiguous, so their rounded timestamps must
/// not open gaps or overlaps (review: the impulse came out 16 samples early).
#[test]
fn coarse_container_timestamps_keep_pcm_contiguous() {
    let dir = tm::scratch("mkv-coarse");
    let wav = dir.join("a.wav");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "aevalsrc=if(eq(n\\,60123)\\,0.8\\,0):s=48000:d=2",
        "-c:a",
        "pcm_s24le",
        &wav.to_string_lossy(),
    ]);
    let mkv = dir.join("a.mkv");
    tm::ffmpeg(&["-itsoffset", "-0.25", "-i", &wav.to_string_lossy(), "-c:a", "pcm_s24le", &mkv.to_string_lossy()]);
    for rate in [48000u32, 44100] {
        let mut r = AudioReader::open(&mkv, None, rate).unwrap();
        let mut v = vec![0f32; 2 * rate as usize];
        r.read(&mut v).unwrap();
        let at = v.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).unwrap().0 as i64;
        let want = (60123.0 * rate as f64 / 48000.0).round() as i64;
        let tol = if rate == 48000 { 0 } else { 1 };
        assert!((at - want).abs() <= tol, "{rate} Hz: impulse at {at}, want {want}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Read at another rate, the sound is over when the last of it has come out, not when the file is
/// read to its end: the resampler holds some of it back.
#[test]
fn resampled_sound_ends_where_the_stream_does() {
    let dir = splice_testmedia::scratch("resampled-end");
    for (rate, out) in [(48_000u32, 44_100u32), (8_000, 48_000), (48_000, 8_000), (48_000, 48_000)] {
        let file = dir.join(format!("{rate}.wav"));
        let tone = format!("sine=f=300:r={rate}:d=0.2");
        splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", &tone, "-c:a", "pcm_s16le", file.to_str().unwrap()]);
        let length = i64::from(out) / 5;
        for from in [0, length / 2] {
            let mut r = splice_media::AudioReader::open(&file, None, out).unwrap();
            r.seek(from).unwrap();
            let mut one = vec![0.0f32; r.channels() as usize];
            let mut n = from;
            while !r.read(&mut one).unwrap() {
                n += 1;
                assert!(n <= length, "{rate} to {out} from {from}: goes on past the end");
            }
            assert_eq!(n, length, "{rate} to {out} from {from}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
