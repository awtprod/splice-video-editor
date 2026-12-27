//! A value that is animated is changed by a keyframe at the playhead. With the playhead off the
//! clip there is no such place, so the change is refused and no key is written: the inspector's
//! rows, the effect controls' sliders, the colour page's basic controls (the grade's too) and the
//! secondary corrections. A value that is not animated is changed with the playhead anywhere.

mod common;

use splice_app::app::SpliceApp;
use splice_app::commands::{Command, KeyEdit, SelectMode};
use splice_app::effects::ClipFx;
use splice_app::grade;
use splice_model::edit::ops::PlaceMode;
use splice_model::{ClipId, FrameRate, Time};

/// Two clips side by side, the second selected, the playhead over the first.
fn two_clips(name: &str) -> (SpliceApp, ClipId, ClipId) {
    let dir = common::scratch(name);
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Keys".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::Import(vec![m.h264.clone()])).unwrap();
    common::wait_probes(&mut app);
    let media = common::media_id(&app, &m.h264);
    app.run(Command::OpenSource(media)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let mut clips: Vec<_> =
        app.doc.project().clips.iter().filter(|c| c.kind == splice_model::schema::ClipKind::Video).cloned().collect();
    clips.sort_by_key(|c| c.start);
    let (a, b) = (clips[0].id.clone(), clips[1].id.clone());
    app.run(Command::Select(vec![b.clone()], SelectMode::Replace)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    (app, a, b)
}

fn keys(app: &SpliceApp, id: &ClipId, name: &str) -> Vec<(f64, f64)> {
    let c = app.doc.project().clip(id).unwrap().clone();
    c.keyframes
        .iter()
        .flatten()
        .filter(|k| k.0 == name)
        .flat_map(|k| k.1.iter().map(|p| (p.time.as_secs_f64(), p.value)))
        .collect()
}

fn at(app: &mut SpliceApp, id: &ClipId, frames: i64) {
    let start = app.doc.project().clip(id).unwrap().start;
    let rate = app.doc.project().frame_rate;
    app.run(Command::Seek(start + rate.frames(frames))).unwrap();
}

fn key(app: &mut SpliceApp, id: &ClipId, prop: &'static str, edit: KeyEdit) -> Result<(), String> {
    app.run(Command::Key { clip: id.clone(), prop, edit })
}

const REFUSED: &str = "Move the playhead over the clip to set a keyframe there.";

#[test]
fn an_animated_value_is_not_changed_with_the_playhead_off_the_clip() {
    let (mut app, a, b) = two_clips("keys-off-clip");
    // Animated inside B: the grade's exposure, a crop edge, and a secondary correction's.
    at(&mut app, &b, 10);
    let sec = serde_json::json!({"secondaries": [{"id": 1, "correction": {"exposure": 0.5}}]});
    app.run(Command::SetColour(b.clone(), Some(Box::new(serde_json::from_value(sec).unwrap())))).unwrap();
    for prop in ["exposure", "crop.left", "secondary.1.exposure"] {
        if prop == "crop.left" {
            let fx = serde_json::from_value(serde_json::json!({"crop": {"left": 10.0}})).unwrap();
            let fx = ClipFx { effects: Some(fx), ..ClipFx::of(app.doc.project().clip(&b).unwrap()) };
            app.run(Command::SetFx(b.clone(), Box::new(fx))).unwrap();
        }
        key(&mut app, &b, prop, KeyEdit::Animate(true)).unwrap();
        at(&mut app, &b, 20);
        key(&mut app, &b, prop, KeyEdit::Add).unwrap();
        at(&mut app, &b, 10);
    }
    let before: Vec<_> = ["exposure", "crop.left", "secondary.1.exposure"].map(|p| keys(&app, &b, p)).to_vec();
    assert!(before.iter().all(|k| k.len() == 2), "{before:?}");
    let depth = app.doc.editor.undo_depth();
    // The playhead is over clip A now: the slider's own write (the key at clip-local time) is refused.
    app.run(Command::Seek(Time::ZERO)).unwrap();
    assert!(app.doc.project().clip(&a).is_some());
    let frame = app.doc.project().frame_rate.frame();
    let clip = app.doc.project().clip(&b).unwrap().clone();
    let mut c = (*clip).clone();
    grade::set_value(&mut c, grade::prop_named("crop.left").unwrap(), Time::ZERO, 90.0, frame);
    let e = app.run(Command::SetFx(b.clone(), Box::new(ClipFx::of(&c)))).unwrap_err();
    assert_eq!(e, REFUSED, "an effect row");
    let mut c = (*clip).clone();
    grade::set_value(&mut c, grade::prop_named("secondary.1.exposure").unwrap(), Time::ZERO, 2.0, frame);
    let e = app.run(Command::SetGrade(b.clone(), Box::new(grade::copy_grade(&c)))).unwrap_err();
    assert_eq!(e, REFUSED, "a secondary value");
    let e = key(&mut app, &b, "exposure", KeyEdit::Value(1.5)).unwrap_err();
    assert_eq!(e, REFUSED, "the colour page");
    for prop in ["exposure", "crop.left"] {
        assert_eq!(key(&mut app, &b, prop, KeyEdit::Add).unwrap_err(), REFUSED, "{prop}");
    }
    let after: Vec<_> = ["exposure", "crop.left", "secondary.1.exposure"].map(|p| keys(&app, &b, p)).to_vec();
    assert_eq!((after, app.doc.editor.undo_depth()), (before, depth), "nothing was written");
    // After the clip, as well.
    app.run(Command::Seek(app.doc.project().clip(&b).unwrap().start + Time::from_secs(30))).unwrap();
    assert_eq!(key(&mut app, &b, "exposure", KeyEdit::Value(1.5)).unwrap_err(), REFUSED);
    // A value that is not animated is changed with the playhead anywhere, and animating it is not.
    app.run(Command::Seek(Time::ZERO)).unwrap();
    key(&mut app, &b, "tint", KeyEdit::Value(12.0)).unwrap();
    assert!(keys(&app, &b, "tint").is_empty());
    assert_eq!(key(&mut app, &b, "tint", KeyEdit::Animate(true)).unwrap_err(), REFUSED, "the grade's stopwatch");
    // Over the clip it is as before.
    at(&mut app, &b, 10);
    key(&mut app, &b, "exposure", KeyEdit::Value(1.5)).unwrap();
}

/// "Reset position" puts scale, position and rotation back and takes their keyframes, in one step;
/// opacity and other keys stay.
#[test]
fn reset_position_takes_the_keys_of_the_position_and_leaves_opacity() {
    let (mut app, _a, b) = two_clips("reset-position");
    at(&mut app, &b, 5);
    app.run(Command::SetLook(
        b.clone(),
        splice_model::edit::project_ops::ClipLook {
            opacity: Some(40.0),
            scale: Some(150.0),
            rotation: Some(10.0),
            ..Default::default()
        },
    ))
    .unwrap();
    for prop in ["x", "scale"] {
        key(&mut app, &b, prop, KeyEdit::Animate(true)).unwrap();
        at(&mut app, &b, 15);
        key(&mut app, &b, prop, KeyEdit::Value(30.0)).unwrap();
        at(&mut app, &b, 5);
    }
    key(&mut app, &b, "exposure", KeyEdit::Animate(true)).unwrap();
    let depth = app.doc.editor.undo_depth();
    app.run(Command::ResetPosition(b.clone())).unwrap();
    let c = app.doc.project().clip(&b).unwrap().clone();
    assert_eq!((c.opacity, c.transform.is_none()), (Some(40.0), true));
    let left: Vec<&str> = c.keyframes.iter().flatten().map(|k| k.0.as_str()).collect();
    assert_eq!(left, ["exposure"]);
    assert_eq!(app.doc.editor.undo_depth(), depth + 1, "one step");
}
