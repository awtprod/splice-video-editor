//! A picture clip's secondary colour corrections are named in the turnover's report.

use serde_json::{Value, json};
use splice_aaf::turnover::{self, Export};

fn report(color: Value) -> Vec<String> {
    let project = json!({"name": "graded", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "a", "name": "a.mov", "src": "", "type": "video", "duration": 20, "path": "a.mov",
            "sourcePath": "/card/a.mov", "audioSampleRate": 48000, "audioChannels": 1, "timecode": null,
            "audioStreamDetails": [{"index": 0, "channels": 1}]}],
        "clips": [{"id": "c", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0,
            "title": "Take 1", "color": color}]});
    let (_, plan) = turnover::linked(&project, &Export::default()).unwrap_or_else(|e| panic!("{e:?}"));
    turnover::report_text(&plan, &[]).lines().map(str::to_owned).collect()
}

#[test]
fn the_report_names_the_corrections_an_aaf_cannot_carry() {
    let plain = report(json!({"exposure": 1}));
    let with = report(json!({"exposure": 1, "secondaries": [{"id": 1, "name": "Skin"}]}));
    let new: Vec<&String> = with.iter().filter(|l| !plain.contains(l)).collect();
    assert!(new.len() == 1 && new[0].contains("its secondary corrections (Skin) are not carried"), "{with:#?}");
    assert_eq!(plain.len() + 1, with.len());
}
