//! IDs created after loading a saved project cannot collide with its persisted objects.

use serde_json::json;
use splice_model::edit::ops;
use splice_model::edit::session::Editor;
use splice_model::migrate::{ImportOptions, import_reference, open_native, save_native};
use splice_model::{ClipId, MarkerId, Time};

#[test]
fn reopened_editor_makes_ids_after_saved_clips_media_groups_and_markers() {
    let original = json!({
        "name": "Reopen", "width": 640, "height": 360, "fps": 25,
        "media": [{"id": "id-2", "name": "Source", "src": "source.mp4", "type": "video",
                   "duration": 60, "audioChannels": 2}],
        "clips": [
            {"id": "id-1", "mediaId": "id-2", "type": "video", "track": 1,
             "start": 0, "duration": 2, "in": 0, "linkGroup": "id-4",
             "markers": [{"id": "id-5", "name": "Clip mark", "time": 0.5}]},
            {"id": "id-6", "mediaId": "id-2", "type": "audio", "track": -1,
             "start": 0, "duration": 2, "in": 0, "linkGroup": "id-4"}
        ],
        "markers": [{"id": "id-3", "name": "Sequence mark", "time": 0}]
    });
    let imported = import_reference(&original, ImportOptions::default()).unwrap().valid().unwrap();
    let saved = save_native(&imported);
    let mut editor = Editor::new(splice_model::ValidProject::check(open_native(&saved).unwrap()).unwrap());
    editor.selected = Some(ClipId::from("id-1"));
    editor.time = Time::from_secs(1);
    assert!(editor.apply(ops::split).unwrap());
    assert!(editor.apply(ops::add_marker).unwrap());
    let after = editor.project();
    assert_eq!(after.clips.len(), 4);
    assert_eq!(after.markers.as_ref().unwrap().len(), 2);
    assert!(after.clips.iter().any(|clip| clip.id == "id-8"));
    assert!(after.clips.iter().any(|clip| clip.id == "id-9"));
    assert_eq!(after.markers.as_ref().unwrap()[1].id, Some(MarkerId::from("id-10")));
    open_native(&save_native(after)).unwrap();

    let mut replacement = after.to_project();
    replacement.media.push(std::sync::Arc::new({
        let mut media = (*replacement.media[0]).clone();
        media.id = "id-200".into();
        media
    }));
    editor.replace_current(splice_model::ValidProject::check(replacement).unwrap());
    assert_eq!(editor.ids.fresh::<ClipId>(), ClipId::from("id-201"));
}

#[test]
fn maximum_numeric_suffix_moves_to_an_unused_prefix() {
    let original = json!({
        "name": "Overflow", "width": 640, "height": 360, "fps": 25,
        "media": [
            {"id": "id-18446744073709551615", "name": "Max", "src": "max.mp4", "type": "video", "duration": 60},
            {"id": "id--1", "name": "Taken", "src": "taken.mp4", "type": "video", "duration": 60}
        ],
        "clips": []
    });
    let project = import_reference(&original, ImportOptions::default()).unwrap().valid().unwrap();
    let mut editor = Editor::new(project);
    assert_eq!(editor.ids.fresh::<ClipId>(), ClipId::from("id--2"));
}
