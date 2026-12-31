//! Clip markers in the exported timelines: each comes out on the frame the editor lists it at
//! (`ops::marker_frame`), whatever the clip's speed, direction, ramp or source rate. Every file is
//! read back and the markers in it compared, in all four formats.
//!
//! The table is every sequence rate with every source rate, twelve kinds of clip and five In
//! points, on and between source frames, near the head of the source and nearly two hours in.

mod common;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use splice_interchange::api::{self, Content};
use splice_interchange::media::MediaRoots;
use splice_model::edit::Ids;
use splice_model::edit::ops::{Ctx, add_clip_marker_probed, marker_frame};
use splice_model::migrate::{ImportOptions, export_reference, import_reference};
use splice_model::{FrameRate, Project, Time};

const KINDS: [&str; 12] =
    ["plain", "x1.5", "x0.4", "x8", "rev", "rev1.37", "rev0.5", "rev3", "ramp", "steep", "held", "holdall"];
const FORMATS: [&str; 4] = ["fcpxml", "xmeml", "otio", "edl"];
const RATES: [f64; 5] = [23.976, 24.0, 25.0, 29.97, 59.94];
/// The length of every clip, in frames, and the place of the first; the next is `STEP` on.
const LENGTH: i64 = 48;
const FIRST: i64 = 10;
const STEP: i64 = 60;

type Frames = BTreeMap<String, i64>;

/// The frame each clip marker is listed at: what the markers panel shows and jumps to.
fn listed(p: &Project) -> Frames {
    let mut out = Frames::new();
    for c in p.clips.iter() {
        for m in c.markers.iter().flatten() {
            if let Some(frame) = marker_frame(c, p.frame_rate, m.time) {
                out.insert(m.name.clone(), frame);
            }
        }
    }
    out
}

/// The markers in `format`'s file of `project`, read back, and the report.
fn read_back(project: &Value, format: &str, range: Value) -> (Frames, String) {
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    let mut options = json!({"formats": [format], "unknownTimecode": "zero", "startTimecode": 0});
    if !range.is_null() {
        options["range"] = range;
    }
    let exported = api::export_timeline(project, &options, &env).unwrap_or_else(|e| panic!("{format}: {}", e.message));
    let report = exported.to_json()["report"].as_str().unwrap_or_default().to_string();
    let suffix = match format {
        "edl" => "-V1.edl",
        "xmeml" => ".xml",
        other => other,
    };
    let (name, text) = exported
        .files
        .iter()
        .find_map(|(name, content)| match content {
            Content::Text(text) if name.ends_with(suffix) => Some((name, text)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {format} file"));
    let options = json!({"fps": project["fps"], "width": 640, "height": 360});
    let back =
        api::import_timeline(name, text, &options, &env).unwrap_or_else(|e| panic!("{format}: {}\n{text}", e.message));
    let back = import_reference(&back, ImportOptions::default()).expect("the file opens").project;
    // Clip markers stay on their clips in OTIO and FCP 7 XML; the other two give sequence markers.
    let mut found = listed(&back);
    let markers = back.markers.iter().flatten();
    found.extend(markers.map(|m| (m.name.clone(), back.frame_rate.frame_round(m.time))));
    (found, report)
}

/// One clip of each kind from `start` in a source of rate `source`, in a sequence of rate `rate`.
fn timeline(rate: FrameRate, source: FrameRate, start: f64, stored: bool) -> Value {
    let mut media = json!({"id": "m", "name": "I.mov", "src": "", "sourcePath": "/card/I.mov", "type": "video",
        "duration": 7200, "width": 640, "height": 360});
    if stored {
        media["fps"] = json!(source.as_f64());
        media["rate"] = json!(format!("{}/{}", source.num(), source.den()));
    }
    let d = LENGTH as f64 / rate.as_f64();
    let clips = KINDS.iter().enumerate().map(|(i, kind)| {
        let speed: f64 = kind.trim_start_matches("rev").trim_start_matches('x').parse().unwrap_or(1.0);
        let mut c = json!({"id": kind, "mediaId": "m", "type": "video", "track": 1,
            "start": (FIRST + STEP * i as i64) as f64 / rate.as_f64(), "duration": d, "in": start, "speed": speed,
            "reverse": kind.starts_with("rev"), "embeddedAudio": false});
        let key = |at: f64, value: i64| json!({"time": d * at, "value": value});
        let keys = match *kind {
            "ramp" => json!([key(0.0, 100), key(0.5, 250), key(1.0, 30)]),
            "steep" => json!([key(0.0, 10), key(1.0 / 3.0, 1000), key(1.0, 10)]),
            "held" => json!([key(0.0, 100), {"time": d / 2.0, "value": 100, "easing": "hold"},
                {"time": d / 2.0 + 1.0 / rate.as_f64(), "value": 0}, key(1.0, 0)]),
            "holdall" => json!([key(0.0, 0), key(1.0, 0)]),
            _ => return c,
        };
        c["keyframes"] = json!({ "speed": keys });
        c
    });
    json!({"name": "Markers", "width": 640, "height": 360, "fps": rate.as_f64(), "media": [media],
        "clips": clips.collect::<Vec<_>>()})
}

/// What of a clip the counts are kept for.
fn case(kind: &str, source: FrameRate, rate: FrameRate, start: f64) -> String {
    let way = match kind {
        "plain" => "forward 100 %",
        "rev" => "reversed 100 %",
        k if k.starts_with("rev") => "reversed other speed",
        k if k.starts_with('x') => "forward other speed",
        _ => "ramped",
    };
    let rates = if source == rate { "same rate" } else { "other rate" };
    let on = if start == 2.013 || start == 6900.017 { "In between frames" } else { "In on a frame" };
    format!("{way}, {rates}, {on}")
}

fn table(fps: f64) {
    let rate = FrameRate::from_fps(fps).unwrap();
    let mut wrong: Vec<String> = Vec::new();
    let mut counts: BTreeMap<(String, &str), (u32, u32)> = BTreeMap::new();
    for source in RATES.map(|r| FrameRate::from_fps(r).unwrap()) {
        for start in [0.0f64, 1.0, 2.013, 6900.0, 6900.017] {
            for stored in [true, false] {
                // A whole second means the source frame nearest it.
                let whole = start == start.trunc();
                let near = source.frames(source.frame_round(Time::from_secs_f64(start).unwrap())).as_secs_f64();
                let from = if whole { near } else { start };
                let reference = timeline(rate, source, from, stored);
                let mut p = import_reference(&reference, ImportOptions::default()).unwrap().valid().unwrap();
                let mut made: BTreeMap<String, (usize, i64)> = BTreeMap::new();
                let mut ids = Ids::counter("n");
                for (i, kind) in KINDS.iter().enumerate() {
                    for at in [0, 1, LENGTH / 2 - 1, LENGTH / 2 + 7, LENGTH - 2, LENGTH - 1] {
                        let frame = FIRST + STEP * i as i64 + at;
                        let ctx = Ctx { time: rate.frames(frame), selected: None, linking: true, block: None };
                        // (Held frames show one source time: a second marker there is refused.)
                        if let Some(next) = add_clip_marker_probed(&p, ctx, &mut ids, |_| Some(source)).unwrap() {
                            p = next;
                            let markers = p.clip(kind).unwrap().markers.as_ref().unwrap();
                            made.insert(markers.last().unwrap().name.clone(), (i, frame));
                        }
                    }
                }
                let want = listed(&p);
                assert_eq!(want.len(), made.len(), "every marker is listed");
                let json = export_reference(&p);
                for format in FORMATS {
                    let (got, _) = read_back(&json, format, Value::Null);
                    for (name, (i, frame)) in &made {
                        let count = counts.entry((case(KINDS[*i], source, rate, start), format)).or_default();
                        count.1 += 1;
                        if got.get(name) != want.get(name) {
                            count.0 += 1;
                            wrong.push(format!(
                                "{format}: {} from {start} of a {source} source (rate stored: {stored}), made at {frame}, \
                                 listed at {:?}: {:?}",
                                KINDS[*i],
                                want[name],
                                got.get(name)
                            ));
                        }
                    }
                }
            }
        }
    }
    for ((case, format), (bad, all)) in &counts {
        println!("{fps}|{case}|{format}|{bad}|{all}");
    }
    let some: Vec<&String> = wrong.iter().step_by((wrong.len() / 12).max(1)).collect();
    assert!(wrong.is_empty(), "{} markers on another frame or missing, among them {some:#?}", wrong.len());
}

#[test]
fn every_clip_marker_comes_out_where_it_is_listed_at_23_976() {
    table(23.976);
}
#[test]
fn every_clip_marker_comes_out_where_it_is_listed_at_24() {
    table(24.0);
}
#[test]
fn every_clip_marker_comes_out_where_it_is_listed_at_25() {
    table(25.0);
}
#[test]
fn every_clip_marker_comes_out_where_it_is_listed_at_29_97() {
    table(29.97);
}
#[test]
fn every_clip_marker_comes_out_where_it_is_listed_at_59_94() {
    table(59.94);
}

/// Markers all through a source, not only on the frames the sequence shows: on picture, on a
/// subclip and on sound that starts between two frames. A range is exported too. Those the clip
/// does not show, the one exactly at its Out among them, and those outside the range are named in
/// the report.
#[test]
fn markers_between_frames_on_subclips_and_sound_come_out_or_are_named() {
    for (fps, source) in [(23.976, 29.97), (25.0, 25.0), (59.94, 24.0)] {
        let rate = FrameRate::from_fps(fps).unwrap();
        let seconds = |frames: f64| frames / rate.as_f64();
        let mut project = timeline(rate, FrameRate::from_fps(source).unwrap(), 60.0, true);
        let file = project["media"][0].clone();
        let mut sub = file.clone();
        sub["id"] = json!("sub");
        sub["name"] = json!("Part");
        sub["parentMediaId"] = json!("m");
        sub["subclipIn"] = json!(3.017);
        sub["subclipOut"] = json!(200);
        project["media"].as_array_mut().unwrap().push(sub);
        let clips = project["clips"].as_array_mut().unwrap();
        for (i, (media, reverse)) in [("sub", false), ("sub", true), ("m", false)].into_iter().enumerate() {
            let mut c = clips[0].clone();
            c["id"] = json!(format!("more{i}"));
            c["mediaId"] = json!(media);
            c["reverse"] = json!(reverse);
            c["start"] = json!(seconds((FIRST + STEP * (KINDS.len() + i) as i64) as f64));
            if i == 2 {
                c["type"] = json!("audio");
                c["track"] = json!(-1);
                c["start"] = json!(seconds(FIRST as f64 + 0.4));
                c.as_object_mut().unwrap().shift_remove("embeddedAudio");
            }
            clips.push(c);
        }
        for c in clips.iter_mut() {
            let kind = c["id"].as_str().unwrap().to_string();
            let speed = c["speed"].as_f64().unwrap();
            let span = seconds(LENGTH as f64) * speed;
            let mut markers: Vec<Value> = (-3..28)
                .map(|j| json!({"id": format!("{kind}{j}"), "name": format!("{kind} {j}"), "time": 60.0 + span * j as f64 / 25.7}))
                .collect();
            markers.push(json!({"id": format!("{kind}out"), "name": format!("{kind} out"), "time": 60.0 + span}));
            // Between its last frame and its Out: nearer to the frame after it.
            markers
                .push(json!({"id": format!("{kind}end"), "name": format!("{kind} end"), "time": 60.0 + span * 0.994}));
            for (n, m) in markers.iter_mut().enumerate() {
                m["duration"] = json!(n as f64 * 0.1);
            }
            c["markers"] = json!(markers);
        }
        let p = import_reference(&project, ImportOptions::default()).unwrap().valid().unwrap();
        let listed = listed(&p);
        for range in [Value::Null, json!({"start": seconds(30.0), "end": seconds((FIRST + STEP * 4 + 20) as f64)})] {
            let (first, last) = if range.is_null() { (0, i64::MAX) } else { (30, FIRST + STEP * 4 + 20) };
            let mut want = Frames::new();
            let mut lost = Vec::new();
            for c in p.clips.iter() {
                let end = rate.frame_round(c.end());
                for m in c.markers.iter().flatten() {
                    match listed.get(&m.name).copied().filter(|f| (first..last).contains(f)) {
                        Some(f) => _ = want.insert(m.name.clone(), f - first),
                        // (A clip wholly outside the range is not exported at all.)
                        None if rate.frame_round(c.start) < last && end > first => lost.push(m.name.clone()),
                        None => {}
                    }
                }
            }
            assert!(want.len() > 100 && lost.len() > 20, "{} exported, {} not", want.len(), lost.len());
            for format in FORMATS {
                let (got, report) = read_back(&export_reference(&p), format, range.clone());
                let off: Vec<_> =
                    want.iter().filter(|(n, f)| got.get(*n) != Some(f)).map(|(n, f)| (n, f, got.get(n))).collect();
                assert!(off.is_empty(), "{fps} {format} {range}: {off:?}");
                for name in &lost {
                    assert!(!got.contains_key(name), "{fps} {format}: {name} came out at {:?}", got[name]);
                    assert!(
                        report.contains(&format!("clip marker \"{name}\" lies outside")),
                        "{format}: {name} is not named"
                    );
                }
            }
        }
    }
}

/// A marker's length starts at its own frame, backwards too, and is its own at 100 %.
#[test]
fn a_clip_marker_keeps_its_length() {
    let rate = FrameRate::from_fps(25.0).unwrap();
    let mut project = timeline(rate, rate, 1.0, true);
    project["clips"].as_array_mut().unwrap().retain(|c| ["plain", "rev", "x8"].contains(&c["id"].as_str().unwrap()));
    for c in project["clips"].as_array_mut().unwrap() {
        c["markers"] = json!([{"id": c["id"], "name": c["id"], "time": 1.8, "duration": 0.32}]);
    }
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    let options = json!({"formats": ["fcpxml", "xmeml"], "unknownTimecode": "zero"});
    let exported = api::export_timeline(&project, &options, &env).unwrap();
    for (name, content) in &exported.files {
        let Content::Text(text) = content else { continue };
        let back = api::import_timeline(name, text, &json!({}), &env).unwrap();
        let clips = back["clips"].as_array().unwrap().iter();
        let list = clips
            .flat_map(|c| c["markers"].as_array().into_iter().flatten())
            .chain(back["markers"].as_array().unwrap());
        let lengths: BTreeMap<&str, i64> = list
            .map(|m| (m["name"].as_str().unwrap(), (m["duration"].as_f64().unwrap_or(0.0) * 25.0).round() as i64))
            .collect();
        // At eight times the speed eight frames of the source are one of the sequence.
        let eight = if name.ends_with(".fcpxml") { 0 } else { 8 };
        assert_eq!(lengths, BTreeMap::from([("plain", 8), ("rev", 8), ("x8", eight)]), "{name}");
    }
}

/// No format is given the markers of a title: they are named.
#[test]
fn markers_on_a_title_are_named_in_the_report() {
    let rate = FrameRate::from_fps(25.0).unwrap();
    let mut project = timeline(rate, rate, 1.0, true);
    project["clips"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "t", "mediaId": null, "type": "title", "track": 2, "start": 1,
        "duration": 2, "in": 0, "title": "HELLO", "markers": [{"id": "a", "name": "On the title", "time": 0.4}]}));
    for format in FORMATS {
        let (got, report) = read_back(&project, format, Value::Null);
        assert!(
            got.is_empty() && report.contains("marker \"On the title\" on this title was not exported."),
            "{format}"
        );
    }
}

/// A marker of more emoji than the project holds is shortened: the timeline is not refused for it.
#[test]
fn a_timeline_with_a_marker_of_too_many_emoji_opens() {
    let rate = FrameRate::from_fps(25.0).unwrap();
    let mut project = timeline(rate, rate, 1.0, true);
    let marker = json!([{"id": "a", "name": "😀".repeat(300), "note": "😀".repeat(2500), "time": 0.4}]);
    project["markers"] = marker;
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    let options = json!({"formats": ["fcpxml", "otio", "xmeml"], "unknownTimecode": "zero"});
    for (name, content) in &api::export_timeline(&project, &options, &env).unwrap().files {
        let Content::Text(text) = content else { continue };
        let back = api::import_timeline(name, text, &json!({}), &env).unwrap();
        let back =
            import_reference(&back, ImportOptions::default()).unwrap_or_else(|e| panic!("{name}: {}", e.message));
        let m = &back.project.markers.as_ref().unwrap()[0];
        assert_eq!((m.name.chars().count(), m.note.as_ref().map(|n| n.chars().count())), (250, Some(2000)), "{name}");
    }
}

/// The markers in the FCP 7 XML file `text` that are named "`kind` at `frame`" and not listed on
/// that frame, all those listed, and the import's warnings.
fn misplaced(text: &str) -> (Vec<String>, Frames, String) {
    let roots = MediaRoots::default();
    let back = api::import_timeline("old.xml", text, &json!({}), &common::env(&roots)).unwrap();
    let warnings = back["compatibilityWarnings"].to_string();
    let got = listed(&import_reference(&back, ImportOptions::default()).expect("the file opens").project);
    let there = |name: &str| name.rsplit(' ').next().and_then(|frame| frame.parse().ok());
    let off = got.iter().filter(|(name, frame)| there(name) != Some(**frame));
    (off.map(|(name, frame)| format!("{name}: {frame}")).collect(), got, warnings)
}

/// The files of the reference and of Splice before it counted clip markers from the clip's In.
/// Each marker is named after the frame that application listed it on: made at the playhead on
/// forward and reversed clips at 100, 150, 40, 137 and 50 %, in a source of the sequence's rate
/// with the In on a frame, and in another rate's with the In between two.
///
/// The writer rounded to a frame of the source and down to one of the sequence, so not every
/// file tells one frame from the next. A reversed clip's marker is taken to be the reference's,
/// at the start of what the frame plays; that Splice put one at its end where another source frame begins
/// within the frame, which gives the same number as the reference's next frame.
#[test]
fn clip_markers_of_older_files_are_on_the_frame_they_had() {
    // How many cannot be told, and by how many frames at the most.
    let files = [
        ("reference, 25 fps", include_str!("older_xmeml/reference-25.xml"), (3, 1)),
        ("reference, 23.976 fps of 29.97", include_str!("older_xmeml/reference-23976.xml"), (9, 1)),
        ("Splice, 25 fps", include_str!("older_xmeml/splice-25.xml"), (8, 1)),
        ("Splice, 23.976 fps of 29.97", include_str!("older_xmeml/splice-23976.xml"), (16, 2)),
    ];
    for (name, text, known) in files {
        let (off, got, warnings) = misplaced(text);
        assert_eq!(got.len(), text.matches("<marker>").count(), "{name}: every marker is listed");
        assert!(!warnings.contains("does not show"), "{name}: {warnings}");
        let far = off.iter().map(|o| {
            let (made, frame) = o.rsplit_once(": ").unwrap();
            (made.rsplit(' ').next().unwrap().parse::<i64>().unwrap() - frame.parse::<i64>().unwrap()).abs()
        });
        assert_eq!((off.len(), far.max().unwrap_or(0)), known, "{name}: {off:?}");
        // At 100 % and the source's own rate nothing is lost.
        let plain = |o: &String| o.starts_with("plain") || o.starts_with("rev at");
        assert!(!name.contains("25 fps") || !off.iter().any(plain), "{name}: {off:?}");
    }
}

/// Another application's file does not say how it counts: a clip marker is counted from the
/// clip's In where that is within the clip, and else from the start of the media. One that is
/// outside both ways, or before the start, is named.
#[test]
fn clip_markers_of_another_application_are_found_or_named() {
    let clip = |id: &str, start: i64, (from, to): (i64, i64), reverse: &str, markers: &[(&str, i64)]| {
        let markers: String = markers
            .iter()
            .map(|(n, at)| format!("<marker><name>{n}</name><in>{at}</in><out>-1</out></marker>"))
            .collect();
        let rate = "<rate><timebase>25</timebase><ntsc>FALSE</ntsc></rate>";
        format!(
            "<clipitem id=\"{id}\"><name>{id}</name><duration>1000</duration>{rate}<start>{start}</start>\
             <end>{}</end><in>{from}</in><out>{to}</out><file id=\"f{id}\"><name>{id}.mov</name>{rate}\
             <duration>1000</duration><media><video/></media></file><filter><effect><effectid>timeremap</effectid>\
             <parameter><parameterid>speed</parameterid><value>100</value></parameter><parameter>\
             <parameterid>reverse</parameterid><value>{reverse}</value></parameter></effect></filter>{markers}</clipitem>",
            start + to - from
        )
    };
    let document = |clips: &str, sound: &str| {
        format!(
            "<?xml version=\"1.0\"?><!DOCTYPE xmeml><xmeml version=\"4\"><sequence id=\"sequence-1\"><uuid>u</uuid>\
             <name>S</name><rate><timebase>25</timebase><ntsc>FALSE</ntsc></rate><media><video>\
             <track MZ.TrackName=\"V1\">{clips}</track></video><audio><track>{sound}</track><track>{sound}</track></audio>\
             </media></sequence></xmeml>"
        )
    };
    // The reversed clip plays media frames 749 down to 700, the second 549 down to 500: there both
    // ways of counting are within the clip.
    let text = document(
        &[
            clip("ahead", 0, (100, 150), "FALSE", &[("a at 20", 120), ("lost 1", 150), ("lost 2", 99), ("lost 3", -5)]),
            clip("back", 100, (250, 300), "TRUE", &[("b at 120", 270), ("c at 129", 720), ("lost 4", 400)]),
            clip("both", 200, (450, 500), "TRUE", &[("d at 210", 460), ("lost 5", 1300)]),
            clip("mid", 300, (475, 525), "TRUE", &[("e at 305", 480)]),
        ]
        .concat(),
        // Two channels, the marker on both.
        &clip("sound", 0, (100, 150), "FALSE", &[("lost 6", 50)]),
    );
    let (off, got, warnings) = misplaced(&text);
    assert_eq!((off, got.len()), (Vec::new(), 5));
    for (clip, names) in [
        ("ahead", "markers \\\"lost 1\\\", \\\"lost 2\\\", \\\"lost 3\\\"."),
        ("back", "marker \\\"lost 4\\\"."),
        ("both", "marker \\\"lost 5\\\"."),
        ("sound", "marker \\\"lost 6\\\"."),
    ] {
        assert!(warnings.contains(&format!("{clip}: the clip does not show its {names}")), "{warnings}");
    }
    assert_eq!(warnings.matches("does not show").count(), 4, "{warnings}");

    // An older Splice's file, of a source at 50 fps from 100.6 frames in: 150 is a time of the
    // clip's last frame, though a whole clip after the frame its In is in.
    let late = clip("late", 0, (101, 151), "FALSE", &[("f at 49", 150)])
        .replace(
            "<out>151</out>",
            "<out>151</out><pproTicksIn>1022160384000</pproTicksIn><pproTicksOut>1530192384000</pproTicksOut>",
        )
        .replace(".mov</name><rate><timebase>25<", ".mov</name><rate><timebase>50<");
    let (off, got, warnings) = misplaced(&document(&late, "").replace("<uuid>u</uuid>", ""));
    assert_eq!((off, got.len()), (Vec::new(), 1), "{warnings}");
}

/// No speed in a file or a project is a reason to end: next to nothing, enormous or negative, with
/// markers in and out of the clip. An import's speed that rounds to nothing is 100 %, as 0 is.
#[test]
fn clip_markers_at_absurd_speeds_do_not_end_the_work() {
    let speeds = [0.0f64, 5e-324, 1e-310, 1e-30, 1e-7, 4e-6, 6e-6, 1e-3, 1e5, 1e30, 1e300];
    let old = include_str!("older_xmeml/reference-25.xml");
    assert!(old.contains("<value>150</value>"));
    // As the reference and as another application write it.
    let other = old.replace("<sequence id=\"sequence-1\">", "<sequence id=\"sequence-1\"><uuid>u</uuid>");
    let roots = MediaRoots::default();
    for text in [old, &other] {
        for percent in speeds.iter().flat_map(|s| [s * 100.0, -s * 100.0]) {
            let text = ["150", "40", "137", "50"].iter().fold(text.to_string(), |t, was| {
                t.replace(&format!("<value>{was}</value>"), &format!("<value>{percent:e}</value>"))
            });
            let back = api::import_timeline("old.xml", &text, &json!({}), &common::env(&roots))
                .unwrap_or_else(|e| panic!("{percent}: {}", e.message));
            // (Its markers are then days into the source, which no project takes.)
            if percent.abs() > 1e5 {
                continue;
            }
            let p = import_reference(&back, ImportOptions::default()).unwrap().project;
            assert_eq!(p.clips.len(), 6, "{percent}");
            listed(&p);
            if percent.abs() <= 4e-4 {
                assert!(p.clips.iter().all(|c| c.speed() == 1.0), "{percent}");
            }
        }
    }
    let rate = FrameRate::from_fps(25.0).unwrap();
    for speed in speeds {
        let mut project = timeline(rate, rate, 1.0, true);
        project["clips"].as_array_mut().unwrap().truncate(5);
        for c in project["clips"].as_array_mut().unwrap() {
            c["speed"] = json!(speed);
            let marker = |(i, t): (usize, f64)| json!({"id": i.to_string(), "name": i.to_string(), "time": t});
            c["markers"] = [0.0, 0.9999995, 1.0, 1.0000005, 1.5, 7000.0].into_iter().enumerate().map(marker).collect();
        }
        listed(&import_reference(&project, ImportOptions::default()).unwrap().project);
        for format in FORMATS {
            read_back(&project, format, Value::Null);
        }
    }
}
