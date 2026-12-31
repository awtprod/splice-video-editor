//! Round trip: `import(export(p)) == p`, up to what each format states it does not carry.
//!
//! Random valid projects (picture and sound clips on frames at the standard rates, speed changes,
//! reversed clips, dissolves, linked picture and sound, sequence markers, a title) are exported
//! to each format and imported back; both projects are turned into cut lists and compared event
//! by event (kind, track, record frames, source file, source in, speed, direction, transition)
//! and marker by marker (frame, name). What is compared per format, and what is not:
//!
//! | Format | Compared | Not compared (the format or its importer does not carry it) |
//! |---|---|---|
//! | FCPXML | everything above, title text | a linked sound's transition (the pair is one A/V clip, so the picture's transition comes back on both); marker colours, transition style (all dissolves), title style; white space around a title's text (every import trims it) |
//! | FCP 7 XML | everything above, tracks by their order | empty tracks (the tracks clips use close up: A3 alone comes back as A1); white space around marker names; marker colours, title text and style (generators) |
//! | OTIO | everything above | title style |
//! | EDL (V1 list) | V1 picture: frames, source file, speed, direction | the source In of media not on this machine (the list holds source timecode, the file's start timecode is unknown); other tracks (other lists), titles, markers' colours |

mod common;

use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
use serde_json::{Value, json};
use splice_interchange::api::{self, Content};
use splice_interchange::cut::{self, CutOptions};
use splice_interchange::media::{MediaRoots, NoProbe};
use splice_interchange::ratio;

#[derive(Debug, Clone)]
struct Spec {
    rate: (i64, i64),
    clips: Vec<ClipSpec>,
    markers: Vec<(i64, String)>,
    title: Option<(i64, i64, String)>,
}

#[derive(Debug, Clone)]
struct ClipSpec {
    track: i64,
    gap: i64,
    frames: i64,
    source: usize,
    source_in: i64,
    speed: (i64, i64),
    reverse: bool,
    dissolve: Option<i64>,
    linked: bool,
}

fn spec() -> impl Strategy<Value = Spec> {
    let rates = prop::sample::select(vec![(24000, 1001), (25, 1), (30000, 1001), (24, 1), (50, 1), (60000, 1001)]);
    let clip = (
        prop::sample::select(vec![1i64, 1, 2, -1, -2]),
        0i64..30,
        12i64..90,
        0usize..3,
        0i64..200,
        prop::sample::select(vec![(1i64, 1i64), (1, 1), (1, 1), (1, 2), (2, 1)]),
        prop::bool::weighted(0.15),
        prop::option::weighted(0.2, 2i64..10),
        prop::bool::weighted(0.3),
    )
        .prop_map(|(track, gap, frames, source, source_in, speed, reverse, dissolve, linked)| ClipSpec {
            track,
            gap,
            frames,
            source,
            source_in,
            speed,
            reverse,
            dissolve,
            linked,
        });
    (
        rates,
        prop::collection::vec(clip, 1..12),
        prop::collection::vec((0i64..400, "[A-Za-z][A-Za-z ]{0,12}"), 0..4),
        prop::option::weighted(0.3, (0i64..100, 10i64..60, "[A-Z][A-Z ]{0,15}")),
    )
        .prop_map(|(rate, clips, markers, title)| Spec { rate, clips, markers, title })
}

fn seconds(frames: i64, rate: (i64, i64)) -> f64 {
    ratio::to_f64(&ratio::qr(frames * rate.1, rate.0))
}

/// The project a spec describes: clips laid out per track without overlaps, on frames.
fn project(spec: &Spec) -> Value {
    let rate = spec.rate;
    let fps = rate.0 as f64 / rate.1 as f64;
    let drop = rate == (30000, 1001) || rate == (60000, 1001);
    let label = |hours: i64| if drop { format!("{hours:02}:00:00;00") } else { format!("{hours:02}:00:00:00") };
    let media: Vec<Value> = (0..3)
        .map(|i| {
            json!({"id": format!("m{i}"), "name": format!("C{i:03}.mov"), "src": "", "type": "video", "duration": 600,
                   "sourcePath": format!("/media/card/C{i:03}.mov"), "rate": format!("{}/{}", rate.0, rate.1),
                   "timecode": label(i as i64 + 1), "dropFrame": drop, "audioStreams": 1, "audioChannels": 2,
                   "width": 1920, "height": 1080, "sampleRate": 48000})
        })
        .collect();
    let mut cursor: std::collections::BTreeMap<i64, i64> = Default::default();
    let mut clips = Vec::new();
    for (index, c) in spec.clips.iter().enumerate() {
        let kind = if c.track < 0 { "audio" } else { "video" };
        let start = cursor.get(&c.track).copied().unwrap_or(0) + c.gap;
        cursor.insert(c.track, start + c.frames);
        let speed = c.speed.0 as f64 / c.speed.1 as f64;
        let mut clip = json!({"id": format!("c{index}"), "mediaId": format!("m{}", c.source), "type": kind, "track": c.track,
                              "start": seconds(start, rate), "duration": seconds(start + c.frames, rate) - seconds(start, rate),
                              "in": seconds(c.source_in, rate), "title": "", "color": {"brightness": 100, "contrast": 100, "saturation": 100},
                              "volume": 100, "transition": "none", "embeddedAudio": false});
        if speed != 1.0 {
            clip["speed"] = json!(speed);
        }
        if c.reverse {
            clip["reverse"] = json!(true);
        }
        if let Some(d) = c.dissolve.filter(|d| c.gap == 0 && start > 0 && *d < c.frames) {
            clip["transition"] = json!("dissolve");
            clip["transitionDuration"] = json!(seconds(d, rate));
        }
        clips.push(clip);
        if c.linked && kind == "video" && !c.reverse {
            // its own sound, on the first free sound track, linked
            let track = -3 - (index as i64 % 2);
            let free = cursor.get(&track).copied().unwrap_or(0);
            if free <= start {
                cursor.insert(track, start + c.frames);
                let group = format!("link{index}");
                clips.last_mut().unwrap()["linkGroup"] = json!(group);
                let mut sound = clips.last().unwrap().clone();
                sound["id"] = json!(format!("c{index}-sound"));
                sound["type"] = json!("audio");
                sound["track"] = json!(track);
                sound["transition"] = json!("none");
                if let Some(map) = sound.as_object_mut() {
                    map.remove("embeddedAudio");
                    map.remove("transitionDuration");
                }
                clips.push(sound);
            }
        }
    }
    if let Some((start, frames, text)) = &spec.title {
        clips.push(json!({"id": "title", "mediaId": null, "type": "title", "track": 4, "start": seconds(*start, rate),
                          "duration": seconds(start + frames, rate) - seconds(*start, rate), "in": 0, "title": text,
                          "color": {}, "volume": 100, "transition": "none"}));
    }
    let end = clips.iter().map(|c| c["start"].as_f64().unwrap() + c["duration"].as_f64().unwrap()).fold(0.0, f64::max);
    let markers: Vec<Value> = spec
        .markers
        .iter()
        .enumerate()
        .filter(|(_, (frame, _))| seconds(*frame, rate) < end)
        .map(|(i, (frame, name))| json!({"id": format!("mk{i}"), "name": name, "time": seconds(*frame, rate)}))
        .collect();
    json!({"name": "Round trip", "width": 1920, "height": 1080, "fps": fps, "dropFrame": drop, "media": media, "clips": clips,
           "markers": markers})
}

#[derive(Debug, Clone, PartialEq, PartialOrd)]
struct Shape {
    kind: String,
    track: i64,
    record_in: i64,
    frames: i64,
    path: Option<String>,
    source_in: String,
    speed: String,
    reverse: bool,
    transition: Option<(i64, i64)>,
    text: String,
}

fn shapes(project: &Value, format: &str) -> (Vec<Shape>, Vec<(i64, String)>) {
    let roots = MediaRoots::default();
    let options = json!({"unknownTimecode": "zero"});
    let cut =
        cut::build_cut(project, &CutOptions { options: &options, roots: &roots, prober: &NoProbe }).expect("cut list");
    let mut events: Vec<Shape> = cut
        .events
        .iter()
        .filter(|e| format != "edl" || (e.kind == "video" && e.track == 1))
        .map(|e| Shape {
            kind: e.kind.clone(),
            track: if format == "edl" { 1 } else { e.track },
            record_in: e.record_in,
            frames: e.frames,
            path: cut.source(e).and_then(|s| s.path.clone()),
            // an EDL holds source timecode; with the file not on this machine the importer cannot
            // learn where the file's own timecode starts, so the In is not compared
            source_in: if format == "edl" { String::new() } else { ratio::text(&e.source_in) },
            speed: ratio::text(&e.speed),
            reverse: e.reverse,
            // FCPXML writes a linked pair as one A/V clip; on import the picture's transition
            // applies to its sound too
            transition: if format == "fcpxml" && e.kind == "audio" && e.link_group.is_some() {
                None
            } else {
                e.transition.as_ref().map(|t| (t.frames, t.before))
            },
            text: if format == "fcpxml" || format == "otio" { e.text.trim().to_string() } else { String::new() },
        })
        .collect();
    if compacts_tracks(format) {
        // tracks compared by their order on each side (picture, sound), not their numbers
        let mut used: Vec<i64> = events.iter().map(|e| e.track).collect();
        used.sort();
        used.dedup();
        for event in events.iter_mut() {
            let side: Vec<i64> = used.iter().copied().filter(|t| (*t < 0) == (event.track < 0)).collect();
            let rank = side
                .iter()
                .map(|t| t.abs())
                .collect::<std::collections::BTreeSet<_>>()
                .iter()
                .position(|t| *t == event.track.abs())
                .unwrap_or(0) as i64
                + 1;
            event.track = if event.track < 0 { -rank } else { rank };
        }
    }
    events.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut markers: Vec<(i64, String)> = cut.markers.iter().map(|m| (m.frame, m.name.clone())).collect();
    markers.extend(cut.events.iter().flat_map(|e| e.markers.iter().map(|m| (m.frame, m.name.clone()))));
    if format == "xmeml" {
        // element text: white space around a marker's name is not kept
        markers = markers.into_iter().map(|(f, n)| (f, n.trim().to_string())).collect();
    }
    markers.sort();
    (events, if format == "edl" { Vec::new() } else { markers })
}

/// Formats that write only the tracks clips use, so empty tracks between them close up.
fn compacts_tracks(format: &str) -> bool {
    format == "xmeml"
}

fn formats() -> Vec<String> {
    std::env::var("SPLICE_ROUNDTRIP_FORMATS")
        .map(|v| v.split(',').map(str::to_string).collect())
        .unwrap_or_else(|_| vec!["fcpxml".into(), "xmeml".into(), "otio".into(), "edl".into()])
}

#[test]
fn export_then_import_gives_the_same_cut() {
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    let cases = std::env::var("SPLICE_ROUNDTRIP_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(150);
    let mut seed = [0u8; 32];
    seed[0] = 7;
    for format in formats() {
        let config = Config { cases, failure_persistence: None, ..Config::default() };
        let mut runner = TestRunner::new_with_rng(config, TestRng::from_seed(RngAlgorithm::ChaCha, &seed));
        runner
            .run(&spec(), |spec| {
                // an EDL lists picture tracks; V1 is the list compared
                prop_assume!(format != "edl" || spec.clips.iter().any(|c| c.track == 1));
                let original = project(&spec);
                let mut options = json!({"formats": [format], "unknownTimecode": "zero"});
                if format == "edl" {
                    options["startTimecode"] = json!(0);
                }
                let exported =
                    api::export_timeline(&original, &options, &env).map_err(|e| TestCaseError::fail(e.message))?;
                let (name, text) = exported
                    .files
                    .iter()
                    .find(|(name, _)| format != "edl" || name.ends_with("-V1.edl"))
                    .map(|(name, content)| {
                        (
                            name.clone(),
                            match content {
                                Content::Text(t) => t.clone(),
                                Content::Binary(_) => String::new(),
                            },
                        )
                    })
                    .ok_or_else(|| TestCaseError::reject("no file for the format (no V1 picture)"))?;
                let rate = &original["fps"];
                let import_options = json!({"fps": rate, "width": 1920, "height": 1080});
                let imported = api::import_timeline(&name, &text, &import_options, &env)
                    .map_err(|e| TestCaseError::fail(format!("{format}: {}\n{text}", e.message)))?;
                let (want, want_markers) = shapes(&original, &format);
                let (got, got_markers) = shapes(&imported, &format);
                prop_assert_eq!(&got, &want, "{} events differ\n{}", format, text);
                prop_assert_eq!(&got_markers, &want_markers, "{} markers differ", format);
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{format}: {e}"));
    }
}
