//! A project from before films stood upright ([`splice_engine::upright`]): which of its clips are said to
//! stand now, and which not.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::upright::{
    STANDS, agreed, before as files_of, click, lies, look, look_at_all, stands, told, told_now,
};
use splice_model::Project;
use splice_model::migrate::{open_any, save_native};
use splice_testmedia as tm;

/// `p` as 0.2.0-alpha.3 saved it.
fn before(p: Value) -> Project {
    let now = save_native(&open_any(&p.to_string()).unwrap().project);
    let mut old: Value = serde_json::from_str(&now).unwrap();
    old["writtenBy"] = "0.2.0-alpha.3".into();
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
            // (Not every program's project says that it is a photo.)
            "still": if id == "photo" { Value::Null } else { false.into() }})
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
    let named = |p: &Project| -> Vec<String> {
        p.clips.iter().filter(|c| stands(p, None, c)).map(|c| c.id.to_string()).collect()
    };
    let unknown = |p: &Project| files_of(p).iter().filter(|m| lies(m, None).is_none()).count();
    let mut p = before(project.clone());
    assert_eq!((named(&p), unknown(&p)), (vec![], 4), "nobody has looked yet");
    look_at_all(&p, None, &find);
    // (The multicam clip shows its first angle, which lies.)
    assert_eq!(named(&p), ["of-phone", "of-photo", "of-sub"]);
    // (The file that is not there is still asked for.)
    assert_eq!(unknown(&p), 1);
    let lines = told(&p, None, (0, 7 * 25));
    assert!(lines.iter().all(|l| l.contains(STANDS)));
    // The phone's film is in the nest as well.
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(told(&p, None, (0, 25)), [""; 0]);
    // Its other angle: that is the one that stands, on the timeline and for an export.
    let cam = p.clips.iter().position(|c| *c.id == *"of-cam").unwrap();
    p.clips.make_mut(cam).multicam_angle = Some(1);
    assert_eq!((named(&p).last().unwrap().as_str(), told(&p, None, (5 * 25, 6 * 25)).len()), ("of-cam", 1));
    // One that is made or saved now has nothing to be asked.
    let new = open_any(&save_native(&open_any(&project.to_string()).unwrap().project)).unwrap().project;
    assert_eq!((named(&new), files_of(&new).len()), (vec![], 0));

    // A click that was made on the picture as it lay: at its left edge, which is up now.
    let stored = lies(p.media_by_id("phone").unwrap(), None).unwrap();
    let mut c = splice_model::maps::Click { x: 0.0, y: 50.0, ..Default::default() };
    assert_eq!(click(&c, stored), (0.0, 50.0));
    c.extra.insert(splice_model::upright::LAY.into(), true.into());
    assert_eq!((click(&c, stored), click(&c, Default::default())), ((50.0, 0.0), (0.0, 50.0)));

    // Agreed to is what was asked, in the nest too: not the one whose file is away. When that is there again it is
    // asked about.
    agreed(&mut p, &|seq, c| stands(seq, None, c));
    assert_eq!((named(&p), told(&p, None, (0, 7 * 25))), (vec![], vec![]));
    std::fs::copy(&phone, &gone).unwrap();
    assert_eq!((told_now(&p, None, (0, 3 * 25), &find).unwrap().len(), unknown(&p)), (0, 1), "it is not shown there");
    assert_eq!((told_now(&p, None, (0, 7 * 25), &find).unwrap().len(), named(&p)), (1, vec!["of-gone".to_string()]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// What is known is of the file, not of its name: another project's of the same name is another film, and one
/// that was still being copied is looked at again.
#[test]
fn a_file_is_known_by_where_it_is_and_looked_at_again_when_it_has_changed() {
    let dir = tm::scratch("before-upright-files");
    let (flat, phone) = (dir.join("a/film.mov"), dir.join("b/film.mov"));
    for d in ["a", "b"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    let of = ["-f", "lavfi", "-i", "testsrc2=s=64x36:r=25:d=1", "-c:v", "libx264", "-pix_fmt", "yuv420p"];
    tm::ffmpeg(&[&of[..], &[&s(&flat)]].concat());
    tm::ffmpeg(&["-display_rotation", "-90", "-i", &s(&flat), "-c", "copy", &s(&phone)]);
    let project = |src: &str| {
        before(json!({"name": "p", "width": 64, "height": 36, "fps": 25,
            "media": [{"id": "m", "name": "m", "src": src, "type": "video", "duration": 1}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}))
    };
    let p = project("film.mov");
    let asks = |d: &str| {
        let base = dir.join(d);
        look_at_all(&p, Some(&base), &|m| Some(base.join(&m.src)));
        told(&p, Some(&base), (0, 25)).len()
    };
    assert_eq!((asks("a"), asks("b")), (0, 1));
    // (Without another look: both are known now.)
    let said = |d: &str| told(&p, Some(&dir.join(d)), (0, 25)).len();
    assert_eq!((said("a"), said("b")), (0, 1));

    let copied = dir.join("copied.mov");
    std::fs::write(&copied, vec![0; 5000]).unwrap();
    let p = project(&s(&copied));
    let find = |m: &splice_model::schema::Media| Some(PathBuf::from(&m.src));
    // Nobody can say yet: that is told, and is no "nothing".
    let unread = told_now(&p, None, (0, 25), &find).unwrap_err();
    assert!(unread.contains("cannot read its file"), "{unread}");
    std::fs::copy(&phone, &copied).unwrap();
    assert_eq!(told_now(&p, None, (0, 25), &find).unwrap().len(), 1);
    // One that could not be read is read again, though it is as long and as old as it was: a drive was slow, or
    // another program had it.
    let held = project(&s(&dir.join("held.mov")));
    let whole = std::fs::read(&phone).unwrap();
    let at = std::time::SystemTime::now();
    let write = |bytes: &[u8]| {
        std::fs::write(dir.join("held.mov"), bytes).unwrap();
        let file = std::fs::File::options().write(true).open(dir.join("held.mov")).unwrap();
        file.set_modified(at).unwrap();
    };
    write(&vec![0; whole.len()]);
    assert!(told_now(&held, None, (0, 25), &find).is_err());
    write(&whole);
    assert_eq!(told_now(&held, None, (0, 25), &find).unwrap().len(), 1);
    // Another look, of the interface, fails on the first film while the export looks at the second.
    let media = |id: &str, f: &Path| json!({"id": id, "name": id, "src": s(f), "type": "video", "duration": 1});
    let clip = |id: &str, m: &str, at: i64| json!({"id": id, "mediaId": m, "type": "video", "track": 1, "start": at, "duration": 1, "in": 0});
    let two = before(json!({"name": "p", "width": 64, "height": 36, "fps": 25,
        "media": [media("a", &phone), media("b", &flat)], "clips": [clip("1", "a", 0), clip("2", "b", 1)]}));
    let beside = |m: &splice_model::schema::Media| {
        if *m.id == *"b" {
            look(two.media_by_id("a").unwrap(), None, &dir.join("nothing.mov"));
        }
        find(m)
    };
    assert_eq!(told_now(&two, None, (0, 50), &beside).unwrap().len(), 1);
    // Away again, though it was known; and of no matter where it is not shown, or nobody drew on it lying.
    let away = |_: &splice_model::schema::Media| None;
    assert!(told_now(&p, None, (0, 25), &away).is_err());
    assert_eq!(told_now(&p, None, (25, 50), &away), Ok(vec![]));
    let new = open_any(&save_native(
        &open_any(
            &json!({"name": "p", "width": 64, "height": 36, "fps": 25,
        "media": [{"id": "m", "name": "m", "src": "/gone.mov", "type": "video", "duration": 1}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]})
            .to_string(),
        )
        .unwrap()
        .project,
    ))
    .unwrap()
    .project;
    assert_eq!(told_now(&new, None, (0, 25), &away), Ok(vec![]));
    std::fs::copy(&flat, &copied).unwrap();
    // (As long as the one before, and written in the same moment.)
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options().write(true).open(&copied).unwrap().set_modified(later).unwrap();
    look_at_all(&p, None, &find);
    assert_eq!(told(&p, None, (0, 25)).len(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}
