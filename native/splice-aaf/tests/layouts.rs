//! Every way two sounds can meet at a cut, turned over, read back and compared with the mix: in the
//! sequence itself, and in one nested in it. A sound that differs is named in the report.

#[path = "../../splice-audio/tests/layouts/mod.rs"]
mod layouts;

use layouts::{Case, LENGTH, Table, cases, cases_at, differ, heard};
use serde_json::{Value, json};
use splice_aaf::turnover::{self, Export};

const FPS: f64 = 25.0;

fn media() -> Value {
    let one = |id: &str| {
        json!({"id": id, "name": format!("{id}.mov"), "src": "", "type": "video", "duration": 20,
            "path": format!("{id}.mov"), "sourcePath": format!("/card/{id}.mov"), "audioSampleRate": 48000,
            "audioStreamDetails": [{"index": 0, "channels": 1}], "audioChannels": 1, "timecode": null})
    };
    json!([one("lead"), one("next")])
}

/// The AAF of `project` as a project, and the lines of its report.
fn turned_over(project: &Value) -> (Value, Vec<String>) {
    let (data, plan) = turnover::linked(project, &Export::default()).unwrap_or_else(|e| panic!("{e:?}"));
    let back = splice_aaf::import::project_json(&data, None).expect("reads back");
    (back, turnover::report_text(&plan, &[]).lines().map(str::to_owned).collect())
}

fn nested(id: &str, start: i64) -> Value {
    json!({"id": id, "mediaId": "nest", "type": "video", "track": 1, "start": start as f64 / FPS,
        "duration": 70, "in": 0, "title": "", "volume": 100, "transition": "none"})
}

/// `import` reads the points of a clip's gain as if they ran over the clip up to the cut, where they
/// run over what the file holds of it, crossfade and all: put right, so that the file is compared.
fn stretched(mut back: Value, case: &Case) -> Value {
    let clips = back["clips"].as_array_mut().unwrap();
    let crossed = clips.iter().any(|c| c["transition"] == "dissolve");
    let first = clips.first_mut().filter(|_| crossed);
    if let Some(points) = first.and_then(|c| c.get_mut("keyframes")?.get_mut("volume")?.as_array_mut()) {
        for p in points {
            p["time"] = json!(p["time"].as_f64().unwrap() * (LENGTH + 12 - case.before) as f64 / LENGTH as f64);
        }
    }
    back
}

/// What is wrong with the turnover of `case`, in its own sequence or nested in another.
fn check(case: &Case, table: &std::sync::Mutex<Table>, inside: bool) -> Option<String> {
    // (The report names a track's mute, which an AAF does not carry.)
    let mut played = case.project.clone();
    played.as_object_mut().unwrap().remove("trackMix");
    let played = heard(&played, FPS, case.cut);
    let mut outer = case.project.clone();
    outer["media"] =
        json!([{"id": "nest", "name": "Scene", "type": "video", "duration": 70, "nestedProject": case.project}]);
    outer["clips"] = json!([nested("n", 0)]);
    let (back, report) = turned_over(if inside { &outer } else { &case.project });
    let said = |media: &str, about: &str| {
        let media = format!("{media}.mov (");
        report.iter().any(|l| l.contains(&media) && l.contains(about))
    };
    let (dips, out) = (said("next", "its sound dips"), said("lead", "its sound fades out"));
    assert!(case.style != "none" || !(dips || out), "{case}: {report:#?}");
    // (With nothing beside it to cross with, a clip fades in from the cut.)
    let silence = said("next", "its sound transition follows silence");
    let differ = differ(&played, &heard(&stretched(back, case), FPS, case.cut), true);
    let unsaid: Vec<_> = differ.iter().filter(|m| !(dips || if **m == "lead" { out } else { silence })).collect();
    table.lock().unwrap().add(
        case,
        if differ.is_empty() {
            "same"
        } else if unsaid.is_empty() {
            "reported"
        } else {
            "WRONG"
        },
    );
    (!unsaid.is_empty()).then(|| format!("{case}: {unsaid:?}"))
}

fn every_layout(inside: bool) {
    let cases = cases(FPS, &media());
    let table = std::sync::Mutex::new(Table::default());
    let part = |cases: &[Case]| cases.iter().filter_map(|c| check(c, &table, inside)).collect::<Vec<_>>();
    let wrong = std::thread::scope(|s| {
        let running: Vec<_> = cases.chunks(cases.len() / 3 + 1).map(|c| s.spawn(|| part(c))).collect();
        running.into_iter().flat_map(|r| r.join().unwrap()).collect::<Vec<_>>()
    });
    let table = table.into_inner().unwrap();
    table.print(if inside { "AAF, in a nested sequence" } else { "AAF" });
    assert!(wrong.is_empty(), "{} turned over another sound without a word:\n{}", wrong.len(), wrong.join("\n"));
    assert_eq!(table.totals(), [("reported", 325), ("same", 848)]);
}

#[test]
fn every_layout_is_turned_over_as_it_is_heard_or_named_in_the_report() {
    every_layout(false);
}

#[test]
fn every_layout_in_a_nested_sequence_is_too() {
    every_layout(true);
}

#[test]
fn nested_sequences_end_to_end_do_not_cross_with_each_other() {
    // One that opens with a fade in, placed twice in a row: the second starts by itself, though the
    // sound of the first ends there.
    let case = |lead: &str, style: &str| {
        let all = cases_at(&[LENGTH], FPS, &media());
        let found = all.into_iter().find(|c| (c.lead, c.next, c.style, c.told) == (lead, "sound clip", style, "auto"));
        found.unwrap().project
    };
    for (style, before) in [("fade", 0), ("dissolve", 0)] {
        let mut inner = case("nothing", style);
        for c in inner["clips"].as_array_mut().unwrap() {
            c["start"] = json!(0);
            c["transitionBefore"] = json!(before);
        }
        let mut outer = inner.clone();
        outer["media"] =
            json!([{"id": "nest", "name": "Scene", "type": "video", "duration": 2.4, "nestedProject": inner}]);
        outer["clips"] = json!([nested("one", 0), nested("two", LENGTH)]);
        for c in outer["clips"].as_array_mut().unwrap() {
            c["duration"] = json!(LENGTH as f64 / FPS);
        }
        let (back, _) = turned_over(&outer);
        let clips = back["clips"].as_array().unwrap();
        let ins: Vec<_> = clips.iter().map(|c| (&c["transition"], c["fadeIn"].as_f64().unwrap_or(0.0))).collect();
        assert_eq!(ins, [(&json!("none"), 0.48), (&json!("none"), 0.48)], "{style}");
        // A transition on the nested clip itself is not carried, and the report says so.
        outer["clips"][1]["transition"] = json!(style);
        outer["clips"][1]["transitionDuration"] = json!(0.48);
        let (_, report) = turned_over(&outer);
        let said = report.iter().filter(|l| l.contains("Scene: nested") && l.contains("sound transitions")).count();
        assert_eq!(said, 1, "{report:#?}");
        // Nor one it goes out under.
        outer["clips"][1] = inner["clips"].as_array().unwrap().last().unwrap().clone();
        let picture = json!({"type": "video", "track": 1, "start": LENGTH as f64 / FPS, "transition": style,
            "transitionDuration": 0.48, "transitionBefore": 0.24, "linkGroup": null, "embeddedAudio": false});
        outer["clips"][1].as_object_mut().unwrap().extend(picture.as_object().unwrap().clone());
        outer["media"].as_array_mut().unwrap().extend(inner["media"].as_array().unwrap().clone());
        let (_, report) = turned_over(&outer);
        let said = report.iter().filter(|l| l.contains("Scene: nested") && l.contains("sound transitions")).count();
        assert_eq!(said, 1, "{report:#?}");
    }
    // A clip of the nested sequence that is cut short there does not reach the transition after it.
    let inner = {
        let mut all = cases_at(&[LENGTH], FPS, &media()).into_iter();
        let found = all.find(|c| c.lead == "camera sound" && c.next == "silent picture" && c.style == "dissolve");
        found.unwrap().project
    };
    for (frames, goes_out) in [(2 * LENGTH, true), (LENGTH - 10, false)] {
        let mut outer = inner.clone();
        outer["media"] =
            json!([{"id": "nest", "name": "Scene", "type": "video", "duration": 70, "nestedProject": inner}]);
        outer["clips"] = json!([nested("one", 0)]);
        outer["clips"][0]["duration"] = json!(frames as f64 / FPS);
        let (_, report) = turned_over(&outer);
        assert_eq!(report.iter().any(|l| l.contains("its sound fades out")), goes_out, "{report:#?}");
    }
}

#[test]
fn the_look_of_the_captions_is_named_only_where_there_is_one() {
    let mut p = cases(FPS, &media()).remove(0).project;
    let said = |p: &Value| turned_over(p).1.iter().filter(|l| l.contains("How the captions look")).count();
    p["captionStyle"] = json!({"fontSize": 6});
    assert_eq!(said(&p), 0, "there are no captions");
    p["captions"] = json!([{"id": "a", "text": "One", "start": 0, "duration": 1}]);
    assert_eq!(said(&p), 1);
    p.as_object_mut().unwrap().remove("captionStyle");
    assert_eq!(said(&p), 0);
}
