//! A media file that a decoder has open can be replaced in place and renamed by another
//! program: on Windows FFmpeg's own file protocol opens without `FILE_SHARE_DELETE`, so a file
//! on a monitor could not be replaced ("Access is denied"). The decoder keeps reading the file it
//! opened.

use splice_media::{AudioReader, VideoDecoder, VideoOptions};
use splice_testmedia as tm;

fn clip(dir: &std::path::Path, name: &str, colour: &str) -> std::path::PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        tm::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &format!("color=c={colour}:s=320x180:r=25:d=2"),
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:d=2",
            "-c:v",
            "mpeg4",
            "-c:a",
            "pcm_s16le",
            "-shortest",
            p.to_str().unwrap(),
        ]);
    }
    p
}

#[test]
fn a_file_being_decoded_can_be_replaced_and_renamed_while_it_is_open() {
    let dir = tm::scratch("replace-open");
    let path = clip(&dir, "open.mov", "red");
    let mut video = VideoDecoder::open(&path, &VideoOptions::default()).expect("opens");
    let mut audio = AudioReader::open(&path, None, 48_000).expect("opens");
    assert!(video.next_frame().expect("decodes").is_some());
    // Another program saves a new version over it (a copy renamed onto the name).
    let new = clip(&dir, "new.mov", "blue");
    let copy = dir.join("new-copy.mov");
    std::fs::copy(&new, &copy).unwrap();
    std::fs::rename(&copy, &path).expect("replaced while a decoder has it open");
    // The open decoder reads on from the file it opened.
    assert!(video.next_frame().expect("decodes after the replacement").is_some());
    let mut buf = vec![0f32; 2048];
    audio.read(&mut buf).expect("reads after the replacement");
    // And the new file can be renamed away while decoders hold it.
    let mut again = VideoDecoder::open(&path, &VideoOptions::default()).expect("opens the new file");
    assert!(again.next_frame().unwrap().is_some());
    let moved = dir.join("moved.mov");
    std::fs::rename(&path, &moved).expect("renamed while a decoder has it open");
    std::fs::rename(&moved, &path).unwrap();
    drop(again);
    drop(video);
    drop(audio);
    let _ = std::fs::remove_file(&path);
}
