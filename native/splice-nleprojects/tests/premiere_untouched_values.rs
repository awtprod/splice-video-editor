//! A value Splice shows cut short (a long marker note, a long sequence name) is cut only when it
//! is given; an untouched save leaves what Premiere holds as it is.

use std::io::{Read, Write};
use std::path::Path;

use serde_json::{Value, json};
use splice_model::migrate::{ImportOptions, export_reference, import_reference};
use splice_nleprojects::cli::Roots;
use splice_nleprojects::premiere::{OpenOptions, open_project, save_project};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(name)).expect("fixture")
}

fn unzipped(bytes: &[u8]) -> String {
    let mut xml = String::new();
    flate2::read::GzDecoder::new(bytes).read_to_string(&mut xml).expect("a gzip of XML");
    xml
}

fn zipped(xml: &str) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(xml.as_bytes()).unwrap();
    e.finish().unwrap()
}

fn open(bytes: &[u8]) -> Value {
    open_project(bytes, 0, &OpenOptions::default()).expect("opens")
}

/// As the editor holds and saves it.
fn through_the_editor(p: &Value) -> Value {
    let project = import_reference(p, ImportOptions::default()).and_then(|i| i.valid()).expect("valid");
    export_reference(&project)
}

/// The project with one marker whose note is `END_OF_NOTES` after 4000 characters.
fn long_note() -> Vec<u8> {
    let mut p = open(&fixture("10_audio_volume.prproj"));
    p["markers"] = json!([{"id": "k", "name": "long", "time": 0.25, "note": "PLACEHOLDER_NOTE", "color": "green"}]);
    let saved = save_project(&p, &Roots::default()).expect("saves");
    let xml = unzipped(&saved);
    assert_eq!(xml.matches("PLACEHOLDER_NOTE").count(), 1);
    zipped(&xml.replace("PLACEHOLDER_NOTE", &format!("{}END_OF_NOTES", "a".repeat(4000))))
}

#[test]
fn a_marker_note_over_the_limit_is_kept_by_an_untouched_save() {
    let made = long_note();
    let opened = open(&made);
    assert_eq!(opened["markers"][0]["note"].as_str().unwrap().len(), 4000, "shown cut at the limit");
    assert!(unzipped(&made).contains("END_OF_NOTES"));
    for p in [opened.clone(), through_the_editor(&opened)] {
        let saved = save_project(&p, &Roots::default()).expect("saves");
        assert!(unzipped(&saved).contains("END_OF_NOTES"), "the whole comment is still there");
    }
    // Changed, the note is written as it now is.
    let mut changed = open(&made);
    changed["markers"][0]["note"] = json!("short");
    let xml = unzipped(&save_project(&changed, &Roots::default()).expect("saves"));
    assert!(!xml.contains("END_OF_NOTES") && xml.contains("short"));
    let mut edited = open(&made);
    let more = format!("Z{}", &edited["markers"][0]["note"].as_str().unwrap()[1..]);
    edited["markers"][0]["note"] = json!(more);
    let xml = unzipped(&save_project(&edited, &Roots::default()).expect("saves"));
    assert!(!xml.contains("END_OF_NOTES") && xml.contains("Zaaa"), "an edited note is written as it is");
}

#[test]
fn a_sequence_name_over_the_limit_is_kept_by_an_untouched_save() {
    let name = "N".repeat(150);
    let xml = unzipped(&fixture("13_track_mute.prproj")).replace(">Seq A<", &format!(">{name}<"));
    let made = zipped(&xml);
    let opened = open(&made);
    assert_eq!(opened["name"], json!(name));
    let saved = save_project(&opened, &Roots::default()).expect("saves");
    assert_eq!(open(&saved)["name"], json!(name), "not cut to 120");
    // Renamed to another long name, it is cut as it always was.
    let mut renamed = open(&made);
    renamed["name"] = json!("R".repeat(150));
    let saved = save_project(&renamed, &Roots::default()).expect("saves");
    assert_eq!(open(&saved)["name"], json!("R".repeat(120)));
}

/// A link in Premiere that holds no clips (their references removed) opens as no link, and a save
/// leaves it in the project instead of failing.
#[test]
fn a_link_without_members_is_left_alone() {
    let xml = unzipped(&fixture("13_track_mute.prproj"));
    // The members' references go, the (now empty) list and the link stay.
    let members =
        "\n\t\t\t\t<TrackItem Index=\"0\" ObjectRef=\"94\"/>\n\t\t\t\t<TrackItem Index=\"1\" ObjectRef=\"95\"/>";
    assert_eq!(xml.matches(members).count(), 1, "the one link of the project");
    let emptied = xml.replace(members, "");
    let made = zipped(&emptied);
    assert_eq!(emptied.matches("<TrackItemGroup").count(), xml.matches("<TrackItemGroup").count());
    let opened = open_project(&made, 1, &OpenOptions::default()).expect("opens");
    let saved = save_project(&opened, &Roots::default()).expect("an empty link does not stop the save");
    assert_eq!(
        unzipped(&saved).matches("<TrackItemGroup").count(),
        emptied.matches("<TrackItemGroup").count(),
        "the link is still in the project"
    );
    // The same save with a clip taken off still works.
    let mut fewer = opened.clone();
    fewer["clips"].as_array_mut().unwrap().pop();
    assert!(save_project(&fewer, &Roots::default()).is_ok());
}

/// A project with no sequence opens as a name for the one a save back will make (the reference
/// does the same): the first save adds that sequence with its master clip, once. A second save
/// from the same original adds nothing more, and the saved project, opened and saved again, is
/// as it was.
#[test]
fn a_project_without_a_sequence_gets_one_on_its_first_save_and_no_more_after() {
    let made = fixture("18_proxy.prproj");
    let count = |bytes: &[u8], what: &str| unzipped(bytes).matches(what).count();
    let sequences = |b: &[u8]| count(b, "<Sequence ObjectUID=");
    let masters = |b: &[u8]| count(b, "<MasterClip ObjectUID=");
    assert_eq!(sequences(&made), 0);
    let opened = open(&made);
    assert!(opened["clips"].as_array().unwrap().is_empty());
    let first = save_project(&opened, &Roots::default()).expect("saves");
    assert_eq!(sequences(&first), 1, "the sequence the project was shown with");
    assert_eq!(masters(&first), masters(&made) + 1, "the sequence's own master clip");
    // Saved again from the same original: the same, not another sequence.
    let again = save_project(&opened, &Roots::default()).expect("saves");
    assert_eq!((sequences(&again), masters(&again)), (sequences(&first), masters(&first)));
    // And the saved project, opened and saved, adds nothing.
    let reopened = open(&first);
    let third = save_project(&reopened, &Roots::default()).expect("saves");
    assert_eq!((sequences(&third), masters(&third)), (sequences(&first), masters(&first)));
    assert_eq!(count(&third, "ObjectID="), count(&first, "ObjectID="), "no object is added");
}
