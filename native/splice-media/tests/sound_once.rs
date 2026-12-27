//! Sound that can be read only once (a pipe) is opened once.
#![cfg(unix)]

use std::time::Duration;

use splice_media::{AudioDecoder, InputOptions};

#[test]
fn sound_in_a_pipe_is_opened_once() {
    let dir = splice_testmedia::scratch("sound-once");
    let (file, pipe) = (dir.join("tone.wav"), dir.join("pipe"));
    let args = ["-f", "lavfi", "-i", "sine=f=300:r=48000:d=2", "-c:a", "pcm_s16le", file.to_str().unwrap()];
    splice_testmedia::ffmpeg(&args);
    assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
    let sound = std::fs::read(&file).unwrap();
    let to = pipe.clone();
    // It is written once: who opens it again waits for ever.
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
    let heard = heard.recv_timeout(Duration::from_secs(20)).expect("it is not waited for again");
    assert_eq!(heard, Ok(96_000));
    let _ = std::fs::remove_dir_all(&dir);
}
