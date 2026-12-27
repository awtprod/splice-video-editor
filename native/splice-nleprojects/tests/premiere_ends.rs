//! A transition at the end of one clip alone (a fade out) is not shown by Splice, as the reference
//! does not show it. It is announced, and on a save back it goes where the end of its clip goes:
//! never left behind where the clip was, never taken away unseen.

use std::io::{Read, Write};
use std::path::Path;

use serde_json::{Value, json};
use splice_model::migrate::{ImportOptions, export_reference, import_reference};
use splice_nleprojects::cli::Roots;
use splice_nleprojects::premiere::{OpenOptions, open_project, save_project, unseen_transitions};

/// Ticks of a frame at 29.97, which the fixture has, and of its transition (29 frames).
const FRAME: i64 = 8_475_667_200;
const LENGTH: i64 = 29 * FRAME;

fn seconds(frames: i64) -> f64 {
    frames as f64 * 1001.0 / 30000.0
}

fn open(bytes: &[u8]) -> Value {
    open_project(bytes, 0, &OpenOptions::default()).expect("opens")
}

fn xml(bytes: &[u8]) -> String {
    let mut xml = String::new();
    flate2::read::GzDecoder::new(bytes).read_to_string(&mut xml).expect("a gzip of XML");
    xml
}

/// A project whose picture ends with a transition: the fixture's, which leads into its picture, put
/// at the end of it as Premiere writes one there. And how many frames that picture has.
fn ends_with_a_transition() -> (Vec<u8>, i64) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/07_transitions.prproj");
    let bytes = std::fs::read(fixture).unwrap();
    let frames = (open(&bytes)["clips"][0]["duration"].as_f64().unwrap() / seconds(1)).round() as i64;
    let mut x = xml(&bytes);
    let end = frames * FRAME;
    for (from, to) in [
        (format!("<End>{LENGTH}</End>"), format!("<Start>{}</Start>\n\t\t\t\t<End>{end}</End>", end - LENGTH)),
        (
            "<Alignment>0</Alignment>\n\t\t\t<DisplayName>".into(),
            format!("<Alignment>{LENGTH}</Alignment>\n\t\t\t<DisplayName>"),
        ),
        ("<HasOutgoingClip>false<".into(), "<HasOutgoingClip>true<".into()),
        ("<HasIncomingClip>true<".into(), "<HasIncomingClip>false<".into()),
        ("<HeadTransition ObjectRef=\"99\"/>".into(), "<TailTransition ObjectRef=\"99\"/>".into()),
    ] {
        assert_eq!(x.matches(&from).count(), 1, "{from}");
        x = x.replace(&from, &to);
    }
    let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    out.write_all(x.as_bytes()).unwrap();
    (out.finish().unwrap(), frames)
}

fn save(p: &Value) -> Vec<u8> {
    save_project(p, &Roots::default()).expect("saves")
}

/// Where the transitions at the end of a clip are said to be, and the length of the one there is.
fn said(bytes: &[u8]) -> (Option<String>, i64) {
    let notes = unseen_transitions(&open(bytes));
    let at =
        notes.iter().find_map(|n| Some(n.split_once("does not show them: ")?.1.split_once(". Each")?.0.to_owned()));
    let x = xml(bytes);
    let Some(i) = x.find("<VideoTransitionTrackItem ObjectID=") else { return (at, 0) };
    let tick = |tag: &str| -> i64 {
        let from = &x[i..i + x[i..].find("</TransitionTrackItem>").unwrap()];
        from.split_once(&format!("<{tag}>")).map_or(0, |(_, r)| r.split_once('<').unwrap().0.parse().unwrap())
    };
    assert_eq!(tick("Start") + tick("Alignment"), tick("End"), "all of it lies before the cut");
    (at, tick("End") - tick("Start"))
}

fn at(track: i64, frames: i64) -> (Option<String>, i64) {
    (Some(format!("V{track} at {:.2} s", seconds(frames))), LENGTH)
}

#[test]
fn it_is_announced_and_an_untouched_save_leaves_it() {
    let (bytes, frames) = ends_with_a_transition();
    let p = open(&bytes);
    assert_eq!(p["clips"][0]["transition"], "none", "Splice does not show it");
    assert_eq!(said(&bytes), at(1, frames));
    assert_eq!(said(&save(&p)), at(1, frames));
    // A project without any says nothing.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/07_transitions.prproj");
    assert!(unseen_transitions(&open(&std::fs::read(fixture).unwrap())).is_empty());
}

#[test]
fn it_goes_with_the_end_of_its_clip() {
    let (bytes, frames) = ends_with_a_transition();
    let edited = |change: &dyn Fn(&mut Value)| {
        let mut p = open(&bytes);
        change(&mut p["clips"][0]);
        said(&save(&p))
    };
    assert_eq!(edited(&|c| c["duration"] = json!(seconds(frames - 40))), at(1, frames - 40), "trimmed");
    assert_eq!(edited(&|c| c["start"] = json!(seconds(300))), at(1, 300 + frames), "moved");
    assert_eq!(edited(&|c| c["track"] = json!(2)), at(2, frames), "on another track");
    let both = |c: &mut Value| (c["track"], c["start"]) = (json!(3), json!(seconds(10)));
    assert_eq!(edited(&both), at(3, 10 + frames), "both");
    // Shorter than its fade: faded all of it.
    let (place, length) = edited(&|c| c["duration"] = json!(seconds(12)));
    assert_eq!((place, length), (at(1, 12).0, 12 * FRAME));
}

#[test]
fn a_clip_cut_in_two_ends_with_its_last_piece() {
    let (bytes, frames) = ends_with_a_transition();
    let cut = |gap: i64, keep_first: bool| {
        let mut p = open(&bytes);
        let mut second = p["clips"][0].clone();
        for k in ["premiereTrack", "premiereIndex", "linkGroup"] {
            second.as_object_mut().unwrap().remove(k);
        }
        second["id"] = json!("second");
        second["in"] = json!(second["in"].as_f64().unwrap() + seconds(60));
        second["start"] = json!(seconds(60 + gap));
        second["duration"] = json!(seconds(frames - 60));
        p["clips"][0]["duration"] = json!(seconds(60));
        let clips = p["clips"].as_array_mut().unwrap();
        clips.push(second);
        if !keep_first {
            clips.remove(0);
        }
        // As it is, and as the editor hands it over.
        let project = import_reference(&p, ImportOptions::default()).and_then(|i| i.valid()).expect("valid");
        let [plain, edited] = [&p, &export_reference(&project)].map(|p| said(&save(p)));
        assert_eq!(plain, edited);
        plain
    };
    for (gap, keep_first) in [(0, true), (90, true), (0, false)] {
        assert_eq!(cut(gap, keep_first), at(1, frames + gap), "{gap} {keep_first}");
    }
}

#[test]
fn it_goes_with_a_deleted_clip_and_makes_way_for_a_transition_put_there() {
    let (bytes, frames) = ends_with_a_transition();
    let mut p = open(&bytes);
    p["clips"].as_array_mut().unwrap().remove(0);
    let saved = save(&p);
    assert_eq!(said(&saved), (None, 0));
    assert!(!xml(&saved).contains("TailTransition"));
    // A title put against the end, with a dissolve into it: that one, not both.
    let mut p = open(&bytes);
    p["clips"].as_array_mut().unwrap().push(json!({"id": "t", "type": "title", "mediaId": null, "title": "End",
        "start": seconds(frames), "duration": seconds(60), "track": 1, "transition": "dissolve",
        "transitionDuration": seconds(10), "transitionBefore": 0}));
    let x = xml(&save(&p));
    assert_eq!(x.matches("<VideoTransitionTrackItem ObjectID=").count(), 1);
    assert!(x.contains("Cross Dissolve"), "the one that was asked for");
}
