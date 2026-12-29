//! The picture a wipe goes by is media its clip needs: it goes along into nests and copies, gets
//! the name it has there, and is not deleted while a wipe goes by it (`edit::uses`).

use serde_json::json;
use splice_model::edit::Ids;
use splice_model::edit::clipboard::{PasteMode, Pasted, Target, copy_clips, paste_clips};
use splice_model::edit::nest::nest_selection;
use splice_model::edit::ops::Ctx;
use splice_model::edit::project_ops::remove_media;
use splice_model::edit::uses::{needed_in_all, picture_of};
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::{Project, Time, ValidProject};

const CTX: Ctx<'static> = Ctx { time: Time::ZERO, selected: None, linking: true, block: None };
const ELSEWHERE: Target<'static> = Target { same_document: false, open: &[] };

fn open(v: serde_json::Value) -> ValidProject {
    import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

/// Two films with a wipe by a picture between them.
fn wiped() -> ValidProject {
    let film = |id: &str| json!({"id": id, "name": id, "src": format!("/{id}.mov"), "type": "video", "duration": 60, "fps": 25});
    open(json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "bins": [],
        "media": [film("m"), film("n"),
            {"id": "ramp", "name": "ramp.png", "src": "/ramp.png", "type": "video", "duration": 5, "still": true}],
        "clips": [
            {"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 5},
            {"id": "d", "mediaId": "n", "type": "video", "track": 1, "start": 4, "duration": 4, "in": 5,
             "transition": "wipe", "transitionDuration": 1, "transitionBefore": 0.5,
             "transitionStyle": {"motion": "luma", "picture": "ramp"}}]}))
}

/// Another project, where that id is someone else's film.
fn other() -> ValidProject {
    open(json!({"name": "Q", "width": 1920, "height": 1080, "fps": 25, "bins": [],
        "media": [{"id": "ramp", "name": "someone else's.mov", "src": "/z.mov", "type": "video", "duration": 60}],
        "clips": [{"id": "c", "mediaId": "ramp", "type": "video", "track": 1, "start": 20, "duration": 4, "in": 5}]}))
}

/// The file the wipe of `p` goes by.
fn goes_by(p: &Project) -> Option<&str> {
    let id = p.clips.iter().find_map(|c| picture_of(c))?;
    p.media_by_id(id).map(|m| m.src.as_str())
}

fn nested(p: &ValidProject) -> ValidProject {
    let ids = ["c".into(), "d".into()];
    let mut fresh = Ids::counter("n-");
    nest_selection(p, &ids, true, "N", 0, &Default::default(), &mut fresh, &mut None, CTX).unwrap().unwrap()
}

fn inside(p: &Project) -> &Project {
    p.media.iter().find_map(|m| m.nested_project.as_deref()).expect("a nest")
}

#[test]
fn a_nest_holds_the_picture_its_wipe_goes_by() {
    let q = nested(&wiped());
    assert_eq!(goes_by(inside(&q)), Some("/ramp.png"));
    assert!(needed_in_all(&q).contains("ramp"), "used, though only in the nest");
    // The nest's own copy stays when the one in the bins goes.
    let r = remove_media(&q, &["ramp".into()], CTX).unwrap().unwrap();
    assert_eq!(goes_by(inside(&r)), Some("/ramp.png"));
}

#[test]
fn a_picture_a_wipe_goes_by_is_not_deleted() {
    let e = remove_media(&wiped(), &["ramp".into()], CTX).unwrap_err();
    assert!(e.message.contains("the picture of the wipe"), "{}", e.message);
}

#[test]
fn a_wipe_pasted_elsewhere_brings_its_picture_and_takes_no_other() {
    let p = wiped();
    let mut set = copy_clips(&p, &["c".into(), "d".into()], true).unwrap();
    let paste = |set: &_| {
        let mut made = Pasted::default();
        let mut ids = Ids::counter("q-");
        (paste_clips(&other(), set, PasteMode::Overwrite, ELSEWHERE, CTX, &mut ids, &mut made).unwrap().unwrap(), made)
    };
    let (q, made) = paste(&set);
    assert_eq!(goes_by(&q), Some("/ramp.png"));
    assert!(made.media.contains(&"ramp.png".to_string()), "{made:?}");
    // One whose picture is gone goes by none, not by whatever has its id there.
    set.media.retain(|m| m.id != *"ramp");
    let (q, _) = paste(&set);
    assert_eq!(goes_by(&q), None);
    assert!(q.clips.iter().any(|c| c.transition_style.is_some()), "it is still a wipe by a picture");
}

#[test]
fn a_nest_pasted_elsewhere_keeps_its_pictures_at_every_depth() {
    let q = nested(&wiped());
    let nest = |q: &ValidProject, name: &str| {
        let all: Vec<_> = q.clips.iter().map(|c| c.id.clone()).collect();
        let mut fresh = Ids::counter("deep-");
        nest_selection(q, &all, true, name, 0, &Default::default(), &mut fresh, &mut None, CTX).unwrap().unwrap()
    };
    let deep = nest(&q, "Outer");
    let id = deep.clips.iter().next().unwrap().id.clone();
    let set = copy_clips(&deep, &[id], true).unwrap();
    let mut made = Pasted::default();
    let mut ids = Ids::counter("q-");
    let r = paste_clips(&other(), &set, PasteMode::Overwrite, ELSEWHERE, CTX, &mut ids, &mut made).unwrap().unwrap();
    let inner = inside(inside(&r));
    assert_eq!(goes_by(inner), Some("/ramp.png"));
    let id = inner.clips.iter().find_map(|c| picture_of(c)).unwrap();
    assert_ne!(id.as_str(), "ramp", "a name of its own: that one is another film's here");
}
