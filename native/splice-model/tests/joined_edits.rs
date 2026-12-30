//! Edits that are one undo step (`Editor::join`): what one request of the assistant's changes.

use serde_json::json;
use splice_model::edit::ops;
use splice_model::edit::session::Editor;
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::schema::Media;
use splice_model::{Time, ValidProject};

fn editor() -> Editor {
    let v = json!({"name": "P", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "m", "name": "A", "src": "/a.mov", "type": "video", "duration": 60}],
        "clips": [{"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 9, "in": 1}]});
    Editor::new(import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid"))
}

fn mark(e: &mut Editor, t: i64) {
    e.time = Time::from_secs(t);
    assert!(e.apply(ops::add_marker).expect("a marker"));
}

fn markers(e: &Editor) -> usize {
    e.project().markers.iter().flatten().count()
}

#[test]
fn joined_edits_are_one_step_until_something_else_comes_between() {
    let mut e = editor();
    let start = e.project().clone();
    mark(&mut e, 1);
    assert!(!e.at_joined(), "nothing is joined unasked");
    e.join(true);
    mark(&mut e, 2);
    mark(&mut e, 3);
    e.join(false);
    assert_eq!((markers(&e), e.undo_depth()), (3, 2));
    assert!(e.at_joined());
    // What a file says of itself is no edit, and does not end the step.
    assert!(e.revise_media(&|m| Some(Media { name: "B".into(), ..m.clone() })));
    assert!(e.at_joined());
    e.join(true);
    mark(&mut e, 4);
    e.join(false);
    assert_eq!(e.undo_depth(), 2);

    // The user's own edit is a step of its own, and so is what is joined after it.
    mark(&mut e, 5);
    e.join(true);
    mark(&mut e, 6);
    e.join(false);
    assert_eq!(e.undo_depth(), 4);
    e.end_joined();
    e.join(true);
    mark(&mut e, 7);
    e.join(false);
    assert_eq!(e.undo_depth(), 5);
    let depths: Vec<usize> = std::iter::from_fn(|| e.undo().then(|| markers(&e))).collect();
    assert_eq!(depths, [6, 5, 4, 1, 0]);
    assert_eq!(e.project().clips, start.clips);
    while e.redo() {}
    assert_eq!(markers(&e), 7);
}

#[test]
fn half_a_change_is_taken_back_without_a_trace() {
    let mut e = editor();
    let start = e.project().clone();
    e.join(true);
    mark(&mut e, 1);
    mark(&mut e, 2);
    e.take_back(&start);
    assert_eq!((e.undo_depth(), e.redo_depth()), (0, 0));
    assert!(ValidProject::ptr_eq(e.project(), &start) && !e.at_joined());
    // With a change of the same step before it: that one stays, and its step goes on.
    mark(&mut e, 3);
    let before = e.project().clone();
    mark(&mut e, 4);
    e.take_back(&before);
    assert!(ValidProject::ptr_eq(e.project(), &before) && e.at_joined());
    mark(&mut e, 5);
    assert_eq!((markers(&e), e.undo_depth()), (2, 1));
    e.undo();
    assert!(ValidProject::ptr_eq(e.project(), &start));
    // What could be redone still can.
    assert_eq!(e.redo_depth(), 1);
    e.end_joined();
    mark(&mut e, 6);
    mark(&mut e, 7);
    e.take_back(&start);
    assert_eq!((e.undo_depth(), e.redo_depth()), (0, 1));
    assert!(e.redo());
    assert_eq!(markers(&e), 2);
}

/// A refused change costs no step at the end of what is remembered, and what is an edit and what
/// is not can be told apart.
#[test]
fn a_change_taken_back_costs_no_step_when_the_history_is_full() {
    let mut e = editor();
    for t in 0..60 {
        mark(&mut e, t);
    }
    let full = e.undo_depth();
    let (before, state) = (e.project().clone(), e.state().clone());
    e.join(true);
    mark(&mut e, 70);
    assert!(!std::sync::Arc::ptr_eq(&state, e.state()));
    e.take_back(&before);
    e.join(false);
    let state = e.state().clone();
    assert!(e.revise_media(&|m| Some(Media { name: "B".into(), ..m.clone() })));
    assert!(std::sync::Arc::ptr_eq(&state, e.state()), "that is no edit");
    let mut steps = 0;
    while e.undo() {
        steps += 1;
    }
    assert!(!std::sync::Arc::ptr_eq(&state, e.state()));
    assert_eq!((steps, markers(&e)), (full, 60 - full));
}

/// What is typed in a field, key by key, is one step; the next field's, and anything between, is
/// another; and it is nobody's joined edit.
#[test]
fn what_is_typed_in_one_field_is_one_step() {
    let mut e = editor();
    let typed = |e: &mut Editor, field: &str, t: i64| {
        e.typing(Some(field.into()));
        mark(e, t);
        e.typing(None);
    };
    typed(&mut e, "1 scale", 1);
    typed(&mut e, "1 scale", 2);
    // (What a file says of itself does not end it.)
    assert!(e.revise_media(&|m| Some(Media { name: "B".into(), ..m.clone() })));
    typed(&mut e, "1 scale", 3);
    assert_eq!((markers(&e), e.undo_depth()), (3, 1));
    assert!(!e.at_joined());
    typed(&mut e, "2 scale", 4);
    assert_eq!(e.undo_depth(), 2);
    mark(&mut e, 5);
    typed(&mut e, "2 scale", 6);
    assert_eq!(e.undo_depth(), 4);
    let depths: Vec<usize> = std::iter::from_fn(|| e.undo().then(|| markers(&e))).collect();
    assert_eq!(depths, [5, 4, 3, 0]);
    // After an undo it begins again, and what was undone is gone.
    e.redo();
    assert!(e.undo());
    typed(&mut e, "2 scale", 7);
    assert_eq!((markers(&e), e.undo_depth(), e.redo_depth()), (1, 1, 0));
    // The assistant's edits, joined, go on with none that is typed, nor it with theirs.
    e.join(true);
    mark(&mut e, 8);
    e.join(false);
    typed(&mut e, "2 scale", 9);
    assert_eq!(e.undo_depth(), 3);
}
