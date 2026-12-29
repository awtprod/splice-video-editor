//! A picture clip's secondary colour corrections are named in the turnover's report.

use serde_json::{Value, json};
use splice_aaf::turnover::{self, Export};

fn report(color: Value) -> Vec<String> {
    lines(json!({"color": color}))
}

/// The report of a clip with these settings.
fn lines(extra: Value) -> Vec<String> {
    let mut project = json!({"name": "graded", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "a", "name": "a.mov", "src": "", "type": "video", "duration": 20, "path": "a.mov",
            "sourcePath": "/card/a.mov", "audioSampleRate": 48000, "audioChannels": 1, "timecode": null,
            "audioStreamDetails": [{"index": 0, "channels": 1}]}],
        "clips": [{"id": "c", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0,
            "title": "Take 1"}]});
    project["clips"][0].as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let (_, plan) = turnover::linked(&project, &Export::default()).unwrap_or_else(|e| panic!("{e:?}"));
    let text = turnover::report_text(&plan, &[]);
    // (Not when it was written: the minute may change between two that are compared.)
    let lines: Vec<String> = text.lines().filter(|l| !l.starts_with("Written ")).map(str::to_owned).collect();
    assert_eq!(lines.len() + 1, text.lines().count());
    lines
}

#[test]
fn the_report_names_the_corrections_an_aaf_cannot_carry() {
    let plain = report(json!({"exposure": 1}));
    let with = report(json!({"exposure": 1, "secondaries": [{"id": 1, "name": "Skin"}]}));
    let new: Vec<&String> = with.iter().filter(|l| !plain.contains(l)).collect();
    assert!(new.len() == 1 && new[0].contains("its secondary corrections (Skin) are not carried"), "{with:#?}");
    assert_eq!(plain.len() + 1, with.len());
}

#[test]
fn the_report_names_the_tone_an_aaf_cannot_carry() {
    let plain = report(json!({"exposure": 1}));
    let with = report(json!({"exposure": 1, "whites": 10, "vibrance": -5}));
    let new: Vec<&String> = with.iter().filter(|l| !plain.contains(l)).collect();
    assert!(new.len() == 1 && new[0].contains("its whites and vibrance are not carried."), "{with:#?}");
}

/// Named too: blur, sharpening and grain. A hidden part is no alarm here: an AAF has no picture.
#[test]
fn the_report_names_a_clips_blur_and_does_not_warn_of_a_picture_it_does_not_hold() {
    let plain = lines(json!({}));
    let made = lines(json!({"finish": {"sharpen": {"amount": 80}}}));
    let new: Vec<&String> = made.iter().filter(|l| !plain.contains(l)).collect();
    assert!(new.len() == 1 && new[0].contains("its sharpening is not carried"), "{made:#?}");
    let made = lines(json!({"denoise": {}}));
    let new: Vec<&String> = made.iter().filter(|l| !plain.contains(l)).collect();
    assert!(new.len() == 1 && new[0].contains("its noise reduction is not carried"), "{made:#?}");
    let made = lines(json!({"color": {"secondaries": [{"id": 1, "window": {"shape": "subject"}}]}}));
    assert!(made.iter().any(|l| l.contains("its subject masks are worked out by Splice")), "{made:#?}");
    let hidden = report(json!({"secondaries": [{"id": 1, "name": "Face", "correction": {"mosaic": 8}}]}));
    assert!(hidden.iter().any(|l| l.contains("(Face) are not carried")) && !hidden.concat().contains("WARNING"));
}
