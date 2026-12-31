//! A long camera file is opened and heard without going through all of it, and what its own tables
//! say of its pictures is what reading every packet says. (One test: it counts what this process
//! reads.)

use std::path::Path;

use splice_media::{AudioDecoder, FrameIndex, IndexSource, VideoDecoder, VideoOptions};

/// Bytes this process has read so far (Linux; elsewhere nothing is counted).
fn read_so_far() -> u64 {
    let io = std::fs::read_to_string("/proc/self/io").unwrap_or_default();
    io.lines().find_map(|l| l.strip_prefix("rchar: ")?.parse().ok()).unwrap_or(0)
}

/// What `f` reads of `path`, of its size.
fn part_read<T>(path: &Path, f: impl FnOnce() -> T) -> (T, f64) {
    let (size, before) = (std::fs::metadata(path).unwrap().len(), read_so_far());
    let got = f();
    (got, (read_so_far() - before) as f64 / size as f64)
}

/// What an index says of the pictures.
fn says(i: &FrameIndex) -> impl PartialEq + std::fmt::Debug + use<> {
    let keys: Vec<_> = i.keyframes.iter().map(|k| (k.pts, k.dts, k.pos, k.decode_index)).collect();
    (i.pts.clone(), i.covered.clone(), keys, i.time_base, i.missing_timestamps, i.leading_dropped, i.numbering)
}

/// `mp4`, 25 pictures a second with its table at the end, with these edits: how many pictures are
/// shown, from which (none for `-1`: nothing is shown for so long).
fn with_edits(mp4: &[u8], edits: &[(u32, i32)]) -> Vec<u8> {
    let find = |d: &[u8], kind: &[u8; 4]| d.windows(4).rposition(|w| w == kind).unwrap();
    let get = |d: &[u8], at: usize| u32::from_be_bytes(d[at..at + 4].try_into().unwrap());
    let mut d = mp4.to_vec();
    let (movie, media) = (get(&d, find(&d, b"mvhd") + 16), get(&d, find(&d, b"mdhd") + 16));
    let at = find(&d, b"elst") + 8;
    assert_eq!(get(&d, at), 1, "one edit to begin with");
    // (The first picture is shown so much later than it is decoded.)
    let begin = get(&d, at + 8) as i32;
    let mut list = (edits.len() as u32).to_be_bytes().to_vec();
    for (pictures, from) in edits {
        let from = if *from < 0 { -1 } else { begin + from * (media / 25) as i32 };
        list.extend((pictures * movie / 25).to_be_bytes());
        list.extend(from.to_be_bytes());
        list.extend(0x10000u32.to_be_bytes());
    }
    d.splice(at..at + 16, list);
    for kind in [b"moov", b"trak", b"edts", b"elst"] {
        let size = find(&d, kind) - 4;
        let grown = get(&d, size) + (edits.len() as u32 - 1) * 12;
        d[size..size + 4].copy_from_slice(&grown.to_be_bytes());
    }
    let long: u32 = edits.iter().map(|e| e.0 * movie / 25).sum();
    for (kind, by) in [(b"mvhd", 20), (b"tkhd", 24)] {
        let at = find(&d, kind) + by;
        d[at..at + 4].copy_from_slice(&long.to_be_bytes());
    }
    d
}

#[test]
fn a_long_file_is_opened_and_heard_without_reading_it() {
    let dir = std::env::temp_dir().join(format!("splice-reads-little-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let make = |name: &str, args: &[&str]| {
        let to = dir.join(name);
        let mut all: Vec<&str> = args.to_vec();
        all.push(to.to_str().unwrap());
        splice_testmedia::ffmpeg(&all);
        to
    };
    let options = VideoOptions::default();

    // Pictures of a camera's rate, with sound beside them.
    let noise = "testsrc2=s=640x360:r=30000/1001:d=12,noise=alls=80:allf=t";
    let sound = ["-f", "lavfi", "-i", "sine=f=300:r=48000:d=12"];
    let big = |name: &str, video: &[&str]| {
        let mut args = vec!["-f", "lavfi", "-i", noise];
        args.extend(sound);
        args.extend(video);
        args.extend(["-pix_fmt", "yuv420p", "-c:a", "pcm_s16le", "-shortest"]);
        make(name, &args)
    };
    let x264 = ["-c:v", "libx264", "-preset", "ultrafast", "-qp", "8", "-g", "30", "-bf", "2"];
    let film = big("camera.mov", &x264);
    assert!(std::fs::metadata(&film).unwrap().len() > 30 << 20, "large enough to tell");
    let ((pictures, source), part) = part_read(&film, || {
        let d = VideoDecoder::open(&film, &options).unwrap();
        (d.info().frame_count, d.index().source)
    });
    println!("opened by reading {part:.3} of it");
    assert_eq!((pictures, source), (359, IndexSource::Container));
    assert!(part < 0.45, "{part}");
    let (samples, part) = part_read(&film, || {
        let mut a = AudioDecoder::open(&film, None).unwrap();
        let mut n = 0;
        while let Some(b) = a.next_block().unwrap() {
            n += b.frames();
        }
        n
    });
    println!("heard by reading {part:.3} of it");
    assert!(samples >= 48000 * 119 / 10, "{samples}");
    assert!(part < 0.25, "{part}");

    // A format no decoder here knows is not gone through to find that out.
    // (In fragments, so that no table would spare it that.)
    let whole = big("fragments.mov", &[&x264[..], &["-movflags", "frag_keyframe+empty_moov"]].concat());
    let unknown = dir.join("unknown.mov");
    let mut bytes = std::fs::read(whole).unwrap();
    let kinds: Vec<usize> = (0..bytes.len() - 4).filter(|i| &bytes[*i..*i + 4] == b"avc1").collect();
    kinds.into_iter().for_each(|i| bytes[i..i + 4].copy_from_slice(b"brzz"));
    std::fs::write(&unknown, bytes).unwrap();
    let (r, part) = part_read(&unknown, || VideoDecoder::open(&unknown, &options).map(|_| ()));
    println!("refused by reading {part:.3} of it: {r:?}");
    assert!(r.is_err() && part < 0.45, "{part}");

    // Whatever is listed is what the packets say, and what cannot be trusted is read.
    let small = |name: &str, more: &[&str]| {
        let mut args = vec!["-f", "lavfi", "-i", "testsrc2=s=160x90:r=25:d=6"];
        args.extend(["-pix_fmt", "yuv420p"]);
        args.extend(more);
        make(name, &args)
    };
    let h264 = ["-c:v", "libx264", "-preset", "veryfast", "-g", "12"];
    let with = |more: &[&'static str]| [&h264[..], more].concat();
    let plain = small("plain.mp4", &with(&["-bf", "3"]));
    let plain = plain.to_str().unwrap();
    let mut files = vec![
        (film, true),
        (plain.into(), true),
        (small("open.mp4", &with(&["-bf", "3", "-x264-params", "open-gop=1:b-pyramid=normal"])), true),
        (small("below.mp4", &with(&["-bf", "3", "-movflags", "negative_cts_offsets"])), true),
        (small("none.mov", &with(&["-bf", "0"])), true),
        // (Of one key frame there is nowhere to look further on whether the table is right.)
        (small("one-key.mp4", &["-c:v", "libx264", "-g", "9999", "-bf", "2"]), false),
        (small("two-keys.mp4", &["-c:v", "libx264", "-g", "90", "-keyint_min", "90", "-bf", "2"]), true),
        (small("later.mov", &with(&["-bf", "2", "-output_ts_offset", "3.21"])), true),
        (small("front.mp4", &with(&["-bf", "2", "-movflags", "+faststart"])), true),
        (small("front-one-key.mp4", &["-c:v", "libx264", "-g", "9999", "-bf", "2", "-movflags", "+faststart"]), false),
        (small("mpeg4.mov", &["-c:v", "mpeg4", "-bf", "2", "-g", "12"]), true),
        (small("mpeg2.mov", &["-c:v", "mpeg2video", "-bf", "2", "-g", "12"]), true),
        (small("hevc.mp4", &["-c:v", "libx265", "-g", "24", "-x265-params", "log-level=none"]), true),
        (small("uneven.mp4", &with(&["-bf", "2", "-vf", "select='not(eq(mod(n,7),3))'", "-fps_mode", "vfr"])), true),
        // In fragments there is no one table.
        (small("fragments.mp4", &with(&["-bf", "2", "-movflags", "frag_keyframe+empty_moov"])), false),
    ];
    // Cut without encoding again: the first pictures only serve the ones after them.
    files.push((make("cut.mov", &["-ss", "1.3", "-i", plain, "-t", "3.1", "-c", "copy"]), true));
    files.push((make("cut.mp4", &["-ss", "2.7", "-i", plain, "-c", "copy"]), true));
    // Cut off: its table, at the front, still lists all of them.
    for name in ["front.mp4", "front-one-key.mp4"] {
        let whole = std::fs::read(&files.iter().find(|f| f.0.ends_with(name)).unwrap().0).unwrap();
        for percent in [60, 90, 95, 98] {
            let file = dir.join(format!("{percent} percent of {name}"));
            std::fs::write(&file, &whole[..whole.len() * percent / 100]).unwrap();
            files.push((file, false));
        }
    }
    // Edited: what is left out at either end is not in FFmpeg's table, and of several edits it can lose a
    // picture where they meet.
    let whole = std::fs::read(plain).unwrap();
    for (name, edits, listed) in [
        ("trimmed end.mp4", &[(100, 0)][..], false),
        ("trimmed both.mp4", &[(70, 31)], false),
        ("trimmed beginning.mp4", &[(119, 31)], false),
        ("begins later.mp4", &[(20, -1), (150, 0)], true),
        ("a piece left out.mp4", &[(50, 0), (60, 80)], false),
        ("in three.mp4", &[(25, 0), (25, 25), (94, 56)], false),
        ("one piece twice.mp4", &[(50, 20), (50, 20)], false),
    ] {
        let file = dir.join(name);
        std::fs::write(&file, with_edits(&whole, edits)).unwrap();
        files.push((file, listed));
    }
    // No key frame is listed at the beginning: whether the pictures there can be decoded is in them.
    let file = dir.join("no first key.mp4");
    let mut bytes = whole;
    let at = bytes.windows(4).rposition(|w| w == b"stss").unwrap() + 8;
    let keys = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    bytes[at..at + 4].copy_from_slice(&(keys - 1).to_be_bytes());
    bytes.copy_within(at + 8..at + 4 + keys as usize * 4, at + 4);
    std::fs::write(&file, bytes).unwrap();
    files.push((file, false));
    // Sony's cameras list only every second of the key frames their packets say they are.
    let open = files.iter().find(|f| f.0.ends_with("open.mp4")).unwrap().0.clone();
    let mut bytes = std::fs::read(&open).unwrap();
    let at = bytes.windows(4).rposition(|w| w == b"stss").unwrap() + 8;
    let number = |bytes: &[u8], at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let half = number(&bytes, at).div_ceil(2);
    for i in 0..half {
        let key = number(&bytes, at + 4 + i * 8) as u32;
        bytes[at + 4 + i * 4..at + 8 + i * 4].copy_from_slice(&key.to_be_bytes());
    }
    bytes[at..at + 4].copy_from_slice(&(half as u32).to_be_bytes());
    let sony = dir.join("half of its keys.mp4");
    std::fs::write(&sony, bytes).unwrap();
    let mut d = VideoDecoder::open(&sony, &options).unwrap();
    let all = FrameIndex::scan(&sony, d.info().stream_index, false).unwrap();
    println!("{} of {} key frames are listed", d.index().keyframes.len(), all.keyframes.len());
    assert_eq!(d.index().source, IndexSource::Container);
    assert_eq!((&d.index().pts, d.index().keyframes.len()), (&all.pts, half));
    assert!(
        all.keyframes.len() > half && d.index().keyframes.iter().all(|k| all.keyframes.iter().any(|a| a.pos == k.pos))
    );
    let mut pictures = Vec::new();
    while let Some(f) = d.next_frame().unwrap() {
        pictures.push(f.plane(0).unwrap().to_vec());
    }
    assert_eq!(pictures.len(), all.pts.len());
    for n in [149, 13, 71, 12, 100, 47, 0, 23, 24, 25] {
        let f = d.seek_frame(n).unwrap();
        assert!(f.frame_number == n && f.plane(0).unwrap().to_vec() == pictures[n as usize], "picture {n}");
    }

    for (file, listed) in &files {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        let d = VideoDecoder::open(file, &options).unwrap();
        let (index, all) = (d.index(), FrameIndex::scan(file, d.info().stream_index, false).unwrap());
        assert_eq!(all.source, IndexSource::PacketScan);
        println!("{name}: {} pictures, {} keyframes, {:?}", index.pts.len(), index.keyframes.len(), index.source);
        // (The decoder then drops what cannot be decoded at the beginning, in the one as in the other.)
        let mut all = all;
        if let Some(first) = index.pts.first().filter(|p| all.pts.first() != Some(p)) {
            all.drop_before(*first);
        }
        assert_eq!(says(index), says(&all), "{name}");
        assert_eq!(index.source == IndexSource::Container, *listed, "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
