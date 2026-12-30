//! A project from before films stood upright ([`splice_engine::upright`]): which of its clips are said to
//! stand now, and which not.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::upright::{STANDS, click, lies, look_at_all, stands, told, unknown};
use splice_model::Project;
use splice_model::migrate::{open_any, save_native};
use splice_testmedia as tm;

/// `p` as 0.2.0-alpha.3 saved it.
fn before(p: Value) -> Project {
    let now = save_native(&open_any(&p.to_string()).unwrap().project);
    let mut old: Value = serde_json::from_str(&now).unwrap();
    old.as_object_mut().unwrap().retain(|k, _| k != "picturesUpright");
    open_any(&old.to_string()).unwrap().project
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn clips_whose_film_stands_now_are_named_and_no_others() {
    let dir = tm::scratch("before-upright");
    let (flat, phone) = (dir.join("flat.mov"), dir.join("phone.mov"));
    let of = ["-f", "lavfi", "-i", "testsrc2=s=64x36:r=25:d=2", "-c:v", "libx264", "-pix_fmt", "yuv420p"];
    tm::ffmpeg(&[&of[..], &[&s(&flat)]].concat());
    tm::ffmpeg(&["-display_rotation", "-90", "-i", &s(&flat), "-c", "copy", &s(&phone)]);
    // A photo says it with its picture (Exif: a quarter to the right).
    let photo = dir.join("photo.jpg");
    tm::ffmpeg(&["-i", &s(&flat), "-frames:v", "1", &s(&photo)]);
    let mut jpeg = std::fs::read(&photo).unwrap();
    let exif = b"\xff\xe1\x00\x22Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
    jpeg.splice(2..2, exif.iter().copied());
    std::fs::write(&photo, jpeg).unwrap();

    let media = |id: &str, of: &Path| {
        json!({"id": id, "name": id, "src": s(of), "path": s(of), "type": "video", "duration": 2,
            "still": of.extension().is_some_and(|e| e == "jpg")})
    };
    let clip = |id: &str, m: &str, at: i64| json!({"id": id, "mediaId": m, "type": "video", "track": 1, "start": at, "duration": 1, "in": 0});
    let gone = dir.join("gone.mov");
    let sub = json!({"id": "sub", "name": "sub", "src": "", "type": "video", "duration": 1, "parentMediaId": "phone",
        "subclipIn": 0, "subclipOut": 1});
    let angles = json!({"id": "cam", "name": "cam", "src": "", "type": "video", "duration": 2,
        "multicam": {"angles": [{"mediaId": "flat"}, {"mediaId": "phone"}]}});
    let files = vec![media("flat", &flat), media("phone", &phone), media("photo", &photo), media("gone", &gone)];
    let inner = json!({"name": "inner", "width": 64, "height": 36, "fps": 25, "media": files,
        "clips": [clip("within", "phone", 0)]});
    let nest = json!({"id": "nest", "name": "nest", "src": "", "type": "video", "duration": 1, "nestedProject": inner});
    let clips = ["flat", "phone", "photo", "gone", "sub", "cam", "nest"];
    let clips: Vec<Value> = clips.iter().zip(0..).map(|(m, at)| clip(&format!("of-{m}"), m, at)).collect();
    let all = [files, vec![sub, angles, nest]].concat();
    let project = json!({"name": "p", "width": 64, "height": 36, "fps": 25, "media": all, "clips": clips});

    let find = |m: &splice_model::schema::Media| m.path.as_ref().map(PathBuf::from).filter(|p| p.is_file());
    let named =
        |p: &Project| -> Vec<String> { p.clips.iter().filter(|c| stands(p, c)).map(|c| c.id.to_string()).collect() };
    let p = before(project.clone());
    assert_eq!((named(&p), unknown(&p).len()), (vec![], 4), "nobody has looked yet");
    look_at_all(&p, &find);
    assert_eq!(named(&p), ["of-phone", "of-photo", "of-sub", "of-cam"]);
    // (The file that is not there is still asked for.)
    assert_eq!(unknown(&p).len(), 1);
    let lines = told(&p, (0, 7 * 25));
    assert!(lines.iter().all(|l| l.contains(STANDS)));
    // The phone's film is in the nest as well. (The multicam clip shows its first angle, which lies.)
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(told(&p, (0, 25)), [""; 0]);
    // One that is made or saved now has nothing to be asked.
    let new = open_any(&save_native(&open_any(&project.to_string()).unwrap().project)).unwrap().project;
    assert_eq!((named(&new), unknown(&new).len()), (vec![], 0));

    // A click that was made on the picture as it lay: at its left edge, which is up now.
    let stored = lies(p.media_by_id("phone").unwrap()).unwrap();
    let mut c = splice_model::maps::Click { x: 0.0, y: 50.0, ..Default::default() };
    assert_eq!(click(&c, stored), (0.0, 50.0));
    c.extra.insert(splice_model::upright::LAY.into(), true.into());
    assert_eq!((click(&c, stored), click(&c, Default::default())), ((50.0, 0.0), (0.0, 50.0)));
    let _ = std::fs::remove_dir_all(&dir);
}
