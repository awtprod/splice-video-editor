//! Every way two sounds can meet at a cut, exported in each format, opened again and compared with
//! the mix: a sound that differs is named in the report.

mod common;
#[path = "../../splice-audio/tests/layouts/mod.rs"]
mod layouts;

use layouts::{Table, cases, differ, heard};
use serde_json::{Value, json};
use splice_interchange::api::{self, Content};
use splice_interchange::media::MediaRoots;

const FPS: f64 = 24000.0 / 1001.0;

/// The clips of all sound EDLs on tracks of their own, as one project.
fn joined(parts: Vec<Value>) -> Value {
    let mut all = json!({"name": "", "fps": FPS, "width": 16, "height": 16, "media": [], "clips": []});
    for (n, mut p) in parts.into_iter().enumerate() {
        for c in p["clips"].as_array_mut().unwrap() {
            for key in ["id", "mediaId"] {
                c[key] = json!(format!("{n}-{}", c[key].as_str().unwrap()));
            }
            let track = c["track"].as_i64().unwrap();
            c["track"] = json!(track + track.signum() * 8 * n as i64);
            all["clips"].as_array_mut().unwrap().push(c.clone());
        }
        for m in p["media"].as_array_mut().unwrap() {
            m["id"] = json!(format!("{n}-{}", m["id"].as_str().unwrap()));
            all["media"].as_array_mut().unwrap().push(m.clone());
        }
    }
    all
}

#[test]
fn every_layout_is_exported_as_it_is_heard_or_named_in_the_report() {
    let media = ["lead", "next"].map(|id| {
        json!({"id": id, "name": format!("{id}.mov"), "src": "", "type": "video", "duration": 20,
            "path": format!("{id}.mov"), "sourcePath": format!("/card/{id}.mov"), "rate": "24000/1001",
            "timecode": "01:00:00:00", "audioStreams": 1, "audioChannels": 2, "width": 64, "height": 36,
            "sampleRate": 48000, "timeReference": null})
    });
    let roots = MediaRoots::default();
    let options = json!({"formats": ["fcpxml", "xmeml", "otio", "edl"], "unknownTimecode": "zero", "audioEdl": true});
    let formats = ["FCPXML", "FCP 7 XML", "OTIO", "sound EDL"];
    let mut tables = formats.map(|_| Table::default());
    let mut wrong = Vec::new();
    for case in cases(FPS, &json!(media)) {
        // (No format has a mixer; the report says so. The transitions are compared without the mute.)
        let mut played = case.project.clone();
        played.as_object_mut().unwrap().remove("trackMix");
        let played = heard(&played, FPS, case.cut);
        let exported = api::export_timeline(&case.project, &options, &common::env(&roots)).expect("exports");
        let files = |end: &str| -> Vec<Value> {
            let named = exported.files.iter().filter(|(n, _)| n.ends_with(end));
            let named = named.filter(|(n, _)| end != ".edl" || n.contains("-A") || n.contains("-sound"));
            // (A list of disabled clips is empty.)
            let named = named.filter(|(_, c)| end != ".edl" || matches!(c, Content::Text(t) if t.contains("  C  ")));
            named
                .map(|(name, content)| {
                    let Content::Text(text) = content else { panic!("{name}") };
                    let options = json!({"fps": "24000/1001"});
                    api::import_timeline(name, text, &options, &common::env(&roots)).unwrap_or_else(|e| panic!("{e}"))
                })
                .collect()
        };
        // The report's lines on the cut. One that names the sound after it is about both sides: a
        // dip, or a camera sound that goes with its picture whatever it was told.
        let said = |media: &str, about: &[&str]| {
            let mut lines = exported.report.lines().filter(|l| l.contains(&format!("{media}.mov")));
            lines.any(|l| about.iter().any(|a| l.contains(a)))
        };
        let after = said("next", &["its sound dips", "its sound transition override"]);
        // (Splice plays a camera sound on under a dissolve of the next picture, which a dip becomes.)
        let before = said("lead", &["its sound fades out"]) || said("next", &["dip to black written as"]);
        assert!(case.style != "none" || !(after || before), "{case}: {}", exported.report);
        let levels = said("lead", &["volume", "fade"]);
        for ((format, end), table) in formats.iter().zip([".fcpxml", ".xml", ".otio", ".edl"]).zip(&mut tables) {
            let opened = joined(files(end));
            // (An EDL has no start timecode of a file, so the place in it is lost.)
            let differ = differ(&played, &heard(&opened, FPS, case.cut), *format != "sound EDL");
            let unsaid: Vec<_> = differ
                .iter()
                .filter(|m| !(after || **m == "lead" && (before || *format == "sound EDL" && levels)))
                .collect();
            table.add(
                &case,
                if differ.is_empty() {
                    "same"
                } else if unsaid.is_empty() {
                    "reported"
                } else {
                    "WRONG"
                },
            );
            if !unsaid.is_empty() {
                wrong.push(format!("{format}: {case}: {unsaid:?}"));
            }
        }
    }
    for (format, table) in formats.iter().zip(&tables) {
        table.print(format);
    }
    assert!(wrong.is_empty(), "{} exported another sound without a word:\n{}", wrong.len(), wrong.join("\n"));
    let totals: Vec<_> = tables.iter().map(Table::totals).collect();
    let reported = [297, 297, 215, 440];
    assert_eq!(totals, reported.map(|n| vec![("reported", n), ("same", 1173 - n)]));
}
