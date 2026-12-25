//! A clip's secondary colour corrections in the exported timelines: no format has a place for
//! them, and every report names them. A clip without any is reported as before.

mod common;

use serde_json::{Value, json};
use splice_interchange::api;
use splice_interchange::media::MediaRoots;

fn report(color: Value, format: &str) -> Vec<String> {
    let project = json!({"name": "graded", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "a", "name": "a.mov", "src": "a.mov", "type": "video", "duration": 20}],
        "clips": [{"id": "c", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0,
            "title": "Take 1", "color": color}]});
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    let options = json!({"formats": [format], "unknownTimecode": "zero", "startTimecode": 0});
    let made = api::export_timeline(&project, &options, &env).unwrap_or_else(|e| panic!("{format}: {}", e.message));
    made.to_json()["report"].as_str().expect("a report").lines().map(str::to_owned).collect()
}

#[test]
fn every_report_names_the_corrections_a_timeline_cannot_carry() {
    for format in ["fcpxml", "xmeml", "edl", "otio"] {
        let plain = report(json!({"exposure": 1}), format);
        let list = json!([{"id": 1, "name": "Skin"}, {"id": 2}]);
        let with = report(json!({"exposure": 1, "secondaries": list}), format);
        let mut new: Vec<&String> = with.iter().filter(|l| !plain.contains(l)).collect();
        let note = "its secondary corrections (Skin, Correction 2) are not carried, and a .cube of its grade does not \
                    hold them.";
        assert_eq!(new.len(), 1, "{format}: {new:?}");
        assert!(new.pop().unwrap().ends_with(note), "{format}: {with:#?}");
        assert_eq!(plain.len() + 1, with.len(), "{format}: nothing else changed");
        // Keyframes of theirs go with them.
        let keys = json!({"secondary.1.exposure": [{"time": 0, "value": 1}]});
        let keyed = report(json!({"secondaries": list, "secondaryKeyframes": keys}), format);
        assert!(keyed.iter().any(|l| l.contains("Correction 2) and their keyframes are not carried")), "{keyed:#?}");
        // An empty list is none.
        assert_eq!(report(json!({"exposure": 1, "secondaries": []}), format), plain);
    }
}
