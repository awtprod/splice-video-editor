//! Interchange for `splice-model` projects: a native project exports the same files as the
//! reference project it came from, and an imported timeline opens as a valid native project.

mod common;

use serde_json::json;
use splice_interchange::api::{self, Content};
use splice_interchange::media::MediaRoots;
use splice_interchange::model;
use splice_model::migrate::{self, ImportOptions};

fn texts(exported: &api::Exported) -> Vec<(String, String)> {
    exported
        .files
        .iter()
        .map(|(name, content)| match content {
            Content::Text(t) => (name.clone(), t.clone()),
            Content::Binary(b) => (name.clone(), format!("{} bytes", b.len())),
        })
        .collect()
}

#[test]
fn a_native_project_exports_what_its_reference_project_exports() {
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    let reference = common::synthetic();
    let options = json!({"formats": ["fcpxml", "edl", "otio", "xmeml"], "unknownTimecode": "zero"});
    let from_reference = api::export_timeline(&reference, &options, &env).expect("reference project exports");
    let native =
        migrate::import_reference(&reference, ImportOptions::default()).expect("splice-model opens it").project;
    let from_native = model::export_project(&native, &options, &env).expect("native project exports");
    assert_eq!(texts(&from_reference), texts(&from_native));
    assert_eq!(from_reference.report, from_native.report);
}

#[test]
fn imported_timelines_open_as_valid_native_projects() {
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    for (kind, filename, text) in common::seed_files(&env) {
        let imported = model::import_project(&filename, text.as_bytes(), &json!({"fps": "24000/1001"}), &env)
            .unwrap_or_else(|e| panic!("{kind}: {}", e.message));
        let reference_clips = imported.reference["clips"].as_array().map(Vec::len).unwrap_or(0);
        assert_eq!(imported.project.clips.len(), reference_clips, "{kind}");
        assert!(imported.warnings.iter().any(|w| w.starts_with("Imported from")), "{kind}: {:?}", imported.warnings);
        // the imported project is a valid one to edit, and saves and opens in the native format
        let valid =
            splice_model::ValidProject::check(imported.project.clone()).unwrap_or_else(|e| panic!("{kind}: {e}"));
        let saved = migrate::save_native(valid.project());
        migrate::open_native(&saved).unwrap_or_else(|e| panic!("{kind}: {e}"));
    }
}
