//! A clip's secondary colour corrections in the exported timelines: no format has a place for
//! them, and every report names them. A clip without any is reported as before.

mod common;

use serde_json::{Value, json};
use splice_interchange::api;
use splice_interchange::media::MediaRoots;

fn report(color: Value, format: &str) -> Vec<String> {
    lines(json!({"color": color}), format)
}

/// The report of a clip with these settings.
fn lines(extra: Value, format: &str) -> Vec<String> {
    let mut project = json!({"name": "graded", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "a", "name": "a.mov", "src": "a.mov", "type": "video", "duration": 20}],
        "clips": [{"id": "c", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0,
            "title": "Take 1"}]});
    project["clips"][0].as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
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

/// Nor has any a place for tone, vibrance and the curves over hue, brightness and saturation.
#[test]
fn every_report_names_the_tone_and_the_curves() {
    for format in ["fcpxml", "xmeml", "edl", "otio"] {
        let plain = report(json!({"exposure": 1}), format);
        let color = json!({"exposure": 1, "shadows": 20, "vibrance": 0, "grade": {"satSat": [[0, 1.5]]},
            "toneKeyframes": {"highlights": [{"time": 0, "value": 5}]}});
        let with = report(color, format);
        let new: Vec<&String> = with.iter().filter(|l| !plain.contains(l)).collect();
        let note = "its highlights, shadows and saturation vs saturation curve (with keyframes; a .cube holds them at one moment) are not \
                    carried.";
        assert!(new.len() == 1 && new[0].ends_with(note), "{format}: {new:?}");
        let flat = json!({"exposure": 1, "shadows": 0, "grade": {"hueHue": [[0, 0]]}});
        assert_eq!(report(flat, format), plain);
    }
}

/// What Splice hides (a face, a number plate) lies open in the other program: that is said before
/// anything else, once, with the clip's name.
#[test]
fn a_hidden_part_that_comes_to_light_is_the_first_line_of_the_report() {
    let hidden = |field: &str| json!([{"id": 1, "name": "Face", "correction": {field: 8}}]);
    for format in ["fcpxml", "xmeml", "edl", "otio"] {
        for field in ["mosaic", "blur"] {
            let made = report(json!({"secondaries": hidden(field)}), format);
            assert!(
                made[0].starts_with("WARNING: hidden parts of the picture (a face, a number plate) will be visible"),
                "{format}: {made:#?}"
            );
            assert!(made[0].contains("a.mov (V1 at 00:00:00:00)"), "{}", made[0]);
            assert_eq!(made.iter().filter(|l| l.starts_with("WARNING")).count(), 1, "{format}: {made:#?}");
        }
    }
    for format in ["fcpxml", "xmeml", "edl", "otio"] {
        // A mosaic over all of the clip is one too; what else is lost is named, with no alarm.
        let made = lines(json!({"finish": {"mosaic": {"amount": 8}, "flip": {"horizontal": true}}}), format);
        assert!(made[0].starts_with("WARNING") && made[0].contains("a.mov (V1 at"), "{format}: {made:#?}");
        assert!(made.iter().any(|l| l.ends_with("its flip and mosaic are not carried.")), "{format}: {made:#?}");
        let made = lines(json!({"finish": {"glow": {"amount": 50}, "vignette": {"amount": -20}}}), format);
        assert!(!made.iter().any(|l| l.starts_with("WARNING")), "{format}: {made:#?}");
        assert!(made.iter().any(|l| l.ends_with("its glow and vignette are not carried.")), "{format}: {made:#?}");
    }
    let first = |extra: Value| lines(extra, "fcpxml")[0].clone();
    // Hidden for a part of the clip only.
    let keys = json!({"secondary.1.mosaic": [{"time": 0, "value": 0}, {"time": 1, "value": 8}]});
    let keyed = json!({"secondaries": [{"id": 1, "name": "Face"}], "secondaryKeyframes": keys});
    assert!(first(json!({"color": keyed})).starts_with("WARNING"));
    // On an adjustment clip, Splice's and Premiere's (which no format takes).
    let project = |generator: Value| {
        json!({"name": "a", "width": 1920, "height": 1080, "fps": 25,
            "media": [{"id": "a", "name": "a.mov", "src": "a.mov", "type": "video", "duration": 20},
                {"id": "b", "name": "Adjustment", "src": "", "type": "video", "duration": 20, "adjustment": true,
                    "nativeGenerator": generator}],
            "clips": [{"id": "c", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0},
                {"id": "d", "mediaId": "b", "type": "video", "track": 2, "start": 0, "duration": 4, "in": 0,
                    "color": {"secondaries": hidden("mosaic")}}]})
    };
    let roots = MediaRoots::default();
    let options = json!({"formats": ["fcpxml"], "unknownTimecode": "zero", "startTimecode": 0});
    for generator in [Value::Null, json!({"kind": "adjustment"})] {
        let made = api::export_timeline(&project(generator), &options, &common::env(&roots)).unwrap();
        let first = made.report.lines().next().unwrap();
        assert!(first.starts_with("WARNING") && first.contains("Adjustment (V2"), "{}", made.report);
    }
    // Its own tone is named as a clip's is.
    let mut toned = project(json!({"kind": "adjustment"}));
    toned["clips"][1]["color"] =
        json!({"toneKeyframes": {"highlights": [{"time": 0, "value": 0}, {"time": 1, "value": -90}]}});
    let made = api::export_timeline(&toned, &options, &common::env(&roots)).unwrap();
    assert!(made.report.contains("its highlights (with keyframes; a .cube holds"), "{}", made.report);
    // Nothing is hidden: by a clip that is off, a correction that is off, or one that only colours.
    let title = "Splice timeline turnover report";
    assert!(first(json!({"color": {"secondaries": hidden("mosaic")}, "enabled": false})).starts_with(title));
    let off = json!([{"id": 1, "enabled": false, "correction": {"mosaic": 8}}]);
    assert!(first(json!({"color": {"secondaries": off}})).starts_with(title));
    assert!(first(json!({"color": {"secondaries": hidden("exposure")}})).starts_with(title));
}

#[test]
fn blur_sharpening_and_grain_are_named_as_not_carried() {
    for format in ["fcpxml", "xmeml", "edl", "otio"] {
        let plain = lines(json!({}), format);
        let made = lines(json!({"finish": {"blur": {"amount": 1}, "grain": {"amount": 20, "seed": 3}}}), format);
        let new: Vec<&String> = made.iter().filter(|l| !plain.contains(l)).collect();
        assert!(new.len() == 1 && new[0].ends_with("its blur and grain are not carried."), "{format}: {new:?}");
        assert_eq!(lines(json!({"finish": {"blur": {"amount": 0}}}), format), plain);
        let made = lines(json!({"denoise": {"luma": 80}}), format);
        let new: Vec<&String> = made.iter().filter(|l| !plain.contains(l)).collect();
        assert!(new.len() == 1 && new[0].ends_with("its noise reduction is not carried."), "{format}: {new:?}");
        assert_eq!(lines(json!({"denoise": {"enabled": false}}), format), plain);
        // (That it has masks at all is said as of any other.)
        let masks = |shape: &str| lines(json!({"effects": {"masks": [{"shape": shape}]}}), format);
        let (oval, made) = (masks("ellipse"), masks("depth"));
        let new: Vec<&String> = made.iter().filter(|l| !oval.contains(l)).collect();
        assert!(new.len() == 1 && new[0].contains("its depth masks are worked out by Splice"), "{format}: {new:?}");
    }
}
