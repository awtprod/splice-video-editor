//! Sound that can be read only once (a pipe) is opened once.
#![cfg(unix)]

use std::time::Duration;

use splice_media::{AudioDecoder, InputOptions};

/// The frames heard from what is written once into a pipe: who opens it again waits for ever.
fn heard_through_a_pipe(pipe: std::path::PathBuf, sound: Vec<u8>) -> Result<usize, String> {
    assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
    let to = pipe.clone();
    std::thread::spawn(move || std::fs::write(to, sound));
    let (done, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // (Naming a protocol allows what is no file on a disk.)
        let options = InputOptions { extra_protocols: vec!["pipe".into()], ..Default::default() };
        let mut frames = 0;
        let r = AudioDecoder::open_with(&pipe, None, &options).and_then(|mut d| {
            while let Some(b) = d.next_block()? {
                frames += b.frames();
            }
            Ok(())
        });
        let _ = done.send(r.map(|()| frames).map_err(|e| e.to_string()));
    });
    heard.recv_timeout(Duration::from_secs(20)).expect("it is not waited for again")
}

#[test]
fn sound_in_a_pipe_is_opened_once() {
    let dir = splice_testmedia::scratch("sound-once");
    let tone = ["-f", "lavfi", "-i", "sine=f=300:r=48000:d=2"];
    let file = dir.join("tone.wav");
    splice_testmedia::ffmpeg(&[&tone[..], &["-c:a", "pcm_s16le", file.to_str().unwrap()]].concat());
    assert_eq!(heard_through_a_pipe(dir.join("pipe"), std::fs::read(&file).unwrap()), Ok(96_000));
    // An MP4 file in fragments can be read so too. (Its edit list is looked for in a file only.)
    let file = dir.join("tone.mp4");
    let how = ["-c:a", "aac", "-movflags", "frag_keyframe+empty_moov", file.to_str().unwrap()];
    splice_testmedia::ffmpeg(&[&tone[..], &how].concat());
    let heard = heard_through_a_pipe(dir.join("pipe2"), std::fs::read(&file).unwrap()).unwrap();
    assert!((96_000..98_100).contains(&heard), "{heard}");
    let _ = std::fs::remove_dir_all(&dir);
}
