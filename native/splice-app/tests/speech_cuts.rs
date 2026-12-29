//! What a cut of words leaves alone: other clips, gaps, sounds, other people's words, and the time
//! nobody has transcribed. By the tools the assistant uses and the lists of the Text panel, which
//! work out their cuts in one place.

mod common;

use std::path::Path;
use std::time::Duration;

use common::speech::{film, hears_tones};
use serde_json::{Value, json};
use splice_app::agent::tools::{self, Did};
use splice_app::app::SpliceApp;
use splice_app::commands::{Command, SelectMode};
use splice_app::keymap::Action;
use splice_app::speech::Do;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::{ClipKind, TrackKind, TrackRef, Transition};
use splice_model::track::{Sample, Samples};
use splice_model::{FrameRate, MediaId, Time, ValidProject};

/// The most of the quiet beside words that goes with them, seconds.
const BEYOND: f64 = splice_speech::find::BEYOND as f64 / 1000.0;

fn secs(t: f64) -> Time {
    Time::from_secs_f64(t).unwrap()
}

fn talk(dir: &Path, films: &[(&str, &str)]) -> SpliceApp {
    let mut app = common::app(dir);
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Talk".into(), width: 640, height: 360, rate }).unwrap();
    hears_tones(&mut app);
    for (name, text) in films {
        append(&mut app, &film(dir, name, text));
    }
    app
}

fn import(app: &mut SpliceApp, f: &Path) -> MediaId {
    app.run(Command::Import(vec![f.to_path_buf()])).unwrap();
    common::wait_probes(app);
    common::media_id(app, f)
}

fn append(app: &mut SpliceApp, f: &Path) -> MediaId {
    let id = import(app, f);
    app.run(Command::OpenSource(id.clone())).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Select(vec![], SelectMode::Replace)).unwrap();
    id
}

/// Puts a media item on a track of its own.
fn beside(app: &mut SpliceApp, id: &MediaId, track: &str, at: f64) {
    call(app, "add_clip", json!({ "media": id.as_str(), "track": track, "mode": "overwrite", "at": at }));
}

fn transcribe(app: &mut SpliceApp) {
    app.run(Command::Speech(Do::Transcribe { media: vec![], again: false })).unwrap();
    app.wait_speech(Duration::from_secs(60));
    assert!(!app.speech.busy());
}

fn try_call(app: &mut SpliceApp, name: &str, args: &Value) -> Result<String, String> {
    let tool = tools::named(name).unwrap_or_else(|| panic!("no tool {name}"));
    let args = tools::checked(tool, args)?;
    // (Each call is a step of its own.)
    app.doc.editor.end_joined();
    match tools::run(app, tool, &args)? {
        Did::Said(t) => {
            let v: Value = serde_json::from_str(&t).unwrap_or(Value::Null);
            Ok(v["about"].as_str().map_or(t, str::to_string))
        }
        _ => panic!("{name}"),
    }
}

fn call(app: &mut SpliceApp, name: &str, args: Value) -> String {
    try_call(app, name, &args).unwrap_or_else(|e| panic!("{name} {args}: {e}"))
}

fn text(app: &mut SpliceApp) -> String {
    splice_speech::find::text(&app.said_when_found().words)
}

fn length(app: &SpliceApp) -> f64 {
    app.doc.project().timeline_end().as_secs_f64()
}

fn undo(app: &mut SpliceApp) {
    app.run(Command::Action(Action::Undo)).unwrap();
}

/// How much of a media item is in the sequence on one of its kinds of track, seconds.
fn holds(app: &SpliceApp, id: &MediaId, kind: ClipKind) -> f64 {
    let clips = app.doc.project().clips.iter().filter(|c| c.media_id.as_ref() == Some(id) && c.kind == kind);
    clips.map(|c| c.duration.as_secs_f64()).sum()
}

fn picture(dir: &Path, name: &str, long: u32) -> std::path::PathBuf {
    let f = dir.join(name);
    let from = format!("testsrc2=s=320x180:r=25:d={long}");
    splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", &from, "-pix_fmt", "yuv420p", f.to_str().unwrap()]);
    f
}

fn music(dir: &Path, name: &str, long: u32) -> std::path::PathBuf {
    let f = dir.join(name);
    let from = format!("sine=f=100:d={long}");
    splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", &from, "-c:a", "pcm_s16le", f.to_str().unwrap()]);
    f
}

/// Every word that is there still lasts as long as it was said.
fn whole(app: &mut SpliceApp) {
    let said = app.said_when_found();
    assert!(said.words.iter().all(|w| (270..=320).contains(&(w.to - w.from))), "{:?}", said.words);
}

/// Sound and picture go together.
fn in_sync(p: &ValidProject) {
    let on = |t: i32| -> Vec<_> {
        let mut c: Vec<_> = p.clips.iter().filter(|c| c.track.signed() == t).collect();
        c.sort_by_key(|c| c.start);
        c.iter().map(|c| (c.start, c.duration, c.source_in)).collect()
    };
    assert_eq!(on(1), on(-1));
}

#[test]
fn a_clip_nobody_has_transcribed_is_a_wall() {
    let dir = common::scratch("cuts-untranscribed");
    let mut app = talk(&dir, &[("a.mov", "Water the plants Um,")]);
    transcribe(&mut app);
    let b = append(&mut app, &film(&dir, "b.mov", "Zara likes good soil. Zara likes good soil."));
    let c = append(&mut app, &film(&dir, "c.mov", "every morning."));
    app.run(Command::Speech(Do::Transcribe { media: vec![c], again: false })).unwrap();
    app.wait_speech(Duration::from_secs(60));
    assert_eq!(text(&mut app), "Water the plants Um, every morning.");
    let (was, long) = (holds(&app, &b, ClipKind::Video), length(&app));
    let said = call(&mut app, "remove_fillers", json!({}));
    assert!(said.contains("“Um,”"), "{said}");
    assert_eq!(text(&mut app), "Water the plants every morning.");
    assert_eq!((holds(&app, &b, ClipKind::Video), holds(&app, &b, ClipKind::Audio)), (was, was));
    let gone = long - length(&app);
    assert!(gone > 0.25 && gone <= 0.3 + BEYOND + 0.04, "{gone}");
    in_sync(app.doc.project());
    undo(&mut app);
    // What lies between two words that were heard is no pause.
    let said = call(&mut app, "shorten_pauses", json!({ "longer_than": 1.0, "to": 0.5, "with_sounds": true }));
    assert!(said.contains("There is no such pause"), "{said}");
    assert_eq!(length(&app), long);
    // Words chosen from before it to after it go, and it stays.
    call(&mut app, "cut_words", json!({ "cuts": [{ "words": "plants um every" }] }));
    assert_eq!(text(&mut app), "Water the morning.");
    assert_eq!((holds(&app, &b, ClipKind::Video), holds(&app, &b, ClipKind::Audio)), (was, was));
    in_sync(app.doc.project());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_silent_picture_and_a_gap_are_walls() {
    let dir = common::scratch("cuts-picture");
    let mut app = talk(&dir, &[("a.mov", "Water the plants Um,")]);
    let card = append(&mut app, &picture(&dir, "card.mov", 5));
    append(&mut app, &film(&dir, "c.mov", "every morning."));
    transcribe(&mut app);
    let long = length(&app);
    call(&mut app, "remove_fillers", json!({}));
    assert_eq!(holds(&app, &card, ClipKind::Video), 5.0);
    undo(&mut app);
    // The same where the picture was: nobody can say that nothing is meant to be there.
    let id = app.doc.project().clips.iter().find(|c| c.media_id.as_ref() == Some(&card)).unwrap().id.clone();
    app.run(Command::Delete { ids: vec![id], ripple: false }).unwrap();
    call(&mut app, "remove_fillers", json!({}));
    assert!(long - length(&app) <= 0.3 + BEYOND + 0.04, "{}", long - length(&app));
    let p = call(&mut app, "shorten_pauses", json!({ "longer_than": 1.0, "to": 0.5, "with_sounds": true }));
    assert!(p.contains("There is no such pause"), "{p}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_noise_after_a_word_stays_and_a_long_silence_is_no_part_of_it() {
    let dir = common::scratch("cuts-noise");
    let mut app = talk(&dir, &[("a.mov", "Water Um, 1 ? ? ? ? 1 the plants Um, 4 every morning.")]);
    transcribe(&mut app);
    let long = length(&app);
    let said = call(&mut app, "remove_fillers", json!({}));
    let gone = long - length(&app);
    assert!(gone > 0.6 && gone <= 2.0 * (0.3 + BEYOND + 0.04), "{gone}");
    // It is told from when to when, for each.
    let cuts: Vec<(f64, f64)> = said
        .split("; ")
        .filter_map(|c| {
            let times = c.split_whitespace().rev().nth(1)?;
            let (a, b) = times.split_once('-')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        })
        .collect();
    assert_eq!(cuts.len(), 2, "{said}");
    let told: f64 = cuts.iter().map(|c| c.1 - c.0).sum();
    assert!((told - gone).abs() < 0.02, "{said}: {gone}");
    whole(&mut app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_title_over_a_pause_is_not_shortened_unasked_and_is_named_when_it_goes() {
    let dir = common::scratch("cuts-title");
    let mut app = talk(&dir, &[("a.mov", "Water the plants Um, 3 every morning.")]);
    transcribe(&mut app);
    // (The pause is from 2.0 to 5.1 s.)
    let card = import(&mut app, &picture(&dir, "card.mov", 1));
    beside(&mut app, &card, "V2", 2.6);
    let long = length(&app);
    let p = call(&mut app, "shorten_pauses", json!({ "longer_than": 1.0, "to": 0.4 }));
    assert!(p.contains("1 stay") && p.contains("something else is shown in it"), "{p}");
    assert_eq!(length(&app), long);
    // What goes with the hesitation ends where it begins.
    let said = call(&mut app, "remove_fillers", json!({}));
    assert!(said.contains("“Um,”"), "{said}");
    assert_eq!(holds(&app, &card, ClipKind::Video), 1.0);
    undo(&mut app);
    let p = call(&mut app, "shorten_pauses", json!({ "longer_than": 1.0, "to": 0.4, "with_sounds": true }));
    assert!(p.contains("removes the clip “card.mov” on V2 entirely"), "{p}");
    assert_eq!(holds(&app, &card, ClipKind::Video), 0.0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_clip_under_a_word_is_not_removed_unasked() {
    let dir = common::scratch("cuts-swallow");
    let mut app = talk(&dir, &[("a.mov", "Water the plants Um, every morning.")]);
    transcribe(&mut app);
    // A flash of 0.2 s on V2 while "Um," is said (1.7 to 2.0 s).
    let card = import(&mut app, &picture(&dir, "card.mov", 1));
    beside(&mut app, &card, "V2", 1.76);
    let id = app.doc.project().clips.iter().find(|c| c.track.signed() == 2).unwrap().id.clone();
    app.run(Command::Razor { id, at: secs(1.96), linked: true }).unwrap();
    let rest =
        app.doc.project().clips.iter().find(|c| c.track.signed() == 2 && c.start > secs(1.9)).unwrap().id.clone();
    app.run(Command::Delete { ids: vec![rest], ripple: false }).unwrap();
    let said = call(&mut app, "remove_fillers", json!({}));
    assert!(said.contains("None is said that surely is one"), "{said}");
    assert!(said.contains("the clip “card.mov” on V2 lies in it and would be removed"), "{said}");
    let said = call(&mut app, "cut_words", json!({ "cuts": [{ "words": "um" }] }));
    assert!(said.contains("(removes the clip “card.mov” on V2 entirely)"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn words_of_somebody_else_are_not_cut_unasked() {
    let dir = common::scratch("cuts-over");
    let mut app = talk(&dir, &[("a.wav", "Water the plants Um, every morning.")]);
    // "Zara" from 1.85 s on, over "Um," (1.7 to 2.0) and "every" (2.1 to 2.4).
    let b = import(&mut app, &film(&dir, "b.wav", "1.35 Zara likes good soil."));
    beside(&mut app, &b, "A2", 0.0);
    transcribe(&mut app);
    let before = app.doc.project().clone();
    let said = call(&mut app, "remove_fillers", json!({}));
    assert!(said.contains("“Zara” is said on A2 meanwhile and would be cut"), "{said}");
    let e = try_call(&mut app, "cut_words", &json!({ "cuts": [{ "words": "um" }] })).unwrap_err();
    // (A refusal is kept with the chat: when, and not what.)
    assert!(e.contains("Not cut: what begins at 1.7 s: a word at 1.85 s on A2 is said"), "{e}");
    assert!(!e.contains("Um") && !e.contains("Zara"), "{e}");
    assert!(ValidProject::ptr_eq(&before, app.doc.project()));
    // Of several the others go.
    let said = call(&mut app, "cut_words", json!({ "cuts": [{ "words": "um" }, { "words": "Water" }] }));
    assert!(said.contains("“Water”") && said.contains("Not cut: “Um,”"), "{said}");
    undo(&mut app);
    let said = call(&mut app, "cut_words", json!({ "cuts": [{ "words": "um" }], "with_others": true }));
    assert!(said.contains("“Um,”"), "{said}");
    undo(&mut app);
    // On a track that does not go along, nothing happens to them.
    app.run(Command::TrackSync(TrackRef::new(TrackKind::Audio, 2).unwrap(), false)).unwrap();
    let said = call(&mut app, "remove_fillers", json!({}));
    assert!(said.contains("“Um,”") && !said.contains("Zara"), "{said}");
    assert_eq!(app.doc.project().clips.iter().filter(|c| c.track.signed() == -2).count(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_track_without_sync_lock_stays_put_unless_the_words_are_on_it() {
    let dir = common::scratch("cuts-sync");
    let mut app = talk(&dir, &[("a.mov", "Water the plants Um, every morning.")]);
    let m = import(&mut app, &music(&dir, "music.wav", 3));
    beside(&mut app, &m, "A2", 0.0);
    transcribe(&mut app);
    let off = |app: &mut SpliceApp, k, n| app.run(Command::TrackSync(TrackRef::new(k, n).unwrap(), false)).unwrap();
    off(&mut app, TrackKind::Audio, 2);
    call(&mut app, "remove_fillers", json!({}));
    assert_eq!((holds(&app, &m, ClipKind::Audio), text(&mut app).contains("Um")), (3.0, false));
    in_sync(app.doc.project());
    undo(&mut app);
    // The words' own tracks are what the edit is about.
    off(&mut app, TrackKind::Audio, 1);
    off(&mut app, TrackKind::Video, 1);
    call(&mut app, "remove_fillers", json!({}));
    assert_eq!((holds(&app, &m, ClipKind::Audio), text(&mut app).contains("Um")), (3.0, false));
    in_sync(app.doc.project());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_two_people_say_is_no_repeat() {
    let dir = common::scratch("cuts-two");
    let mut app = talk(&dir, &[("a.wav", "Zara likes good soil."), ("b.wav", "Zara likes good soil.")]);
    transcribe(&mut app);
    let before = app.doc.project().clone();
    let said = call(&mut app, "remove_fillers", json!({ "repeats": true }));
    assert!(said.contains("None is said") && !said.contains("Left for you"), "{said}");
    // The same moment of one file, played twice, is listed and left.
    app.run(Command::NewProject { name: "T".into(), width: 640, height: 360, rate: before.frame_rate }).unwrap();
    append(&mut app, &dir.join("a.wav"));
    append(&mut app, &dir.join("a.wav"));
    let said = call(&mut app, "remove_fillers", json!({ "repeats": true }));
    assert!(said.contains("None is said") && said.contains("Left for you to judge"), "{said}");
    assert_eq!(text(&mut app), "Zara likes good soil. Zara likes good soil.");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_words_said_twice_are_listed_and_longer_ones_go() {
    let dir = common::scratch("cuts-few");
    let mut app =
        talk(&dir, &[("a.mov", "Zara likes Zara likes good soil. Water the plants Water the plants every morning.")]);
    transcribe(&mut app);
    let said = call(&mut app, "remove_fillers", json!({ "repeats": true }));
    assert_eq!(text(&mut app), "Zara likes Zara likes good soil. Water the plants every morning.");
    assert!(said.contains("Left for you to judge (at the times now): 0.5 *Zara likes*"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_clip_whose_only_word_goes_is_named_and_leaves_no_flash() {
    let dir = common::scratch("cuts-whole");
    let mut app = talk(&dir, &[("a.mov", "Water Um, the plants")]);
    transcribe(&mut app);
    // "Um," (0.9 to 1.2) by itself from 0.84 to 1.28 s.
    for at in [1.28, 0.84] {
        let id =
            app.doc.project().clips.iter().find(|c| c.track.signed() == 1 && c.start == Time::ZERO).unwrap().id.clone();
        app.run(Command::Razor { id, at: secs(at), linked: true }).unwrap();
    }
    let n = app.doc.project().clips.len();
    let list = call(&mut app, "remove_fillers", json!({ "only_list": true }));
    assert!(
        list.contains("0.84-1.28 “Um,” (removes the clip “a.mov” on V1, the clip “a.mov” on A1 entirely)"),
        "{list}"
    );
    let said = call(&mut app, "remove_fillers", json!({}));
    assert!(said.contains("0.84-1.28 “Um,” (removes"), "{said}");
    assert_eq!(app.doc.project().clips.len(), n - 2);
    let shortest = app.doc.project().clips.iter().map(|c| c.duration).min().unwrap();
    assert!(shortest > secs(0.5), "{shortest:?}");
    assert_eq!(text(&mut app), "Water the plants");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cut_follows_a_ramp_and_takes_no_more_than_the_word() {
    let dir = common::scratch("cuts-ramp");
    let mut app = talk(&dir, &[("a.mov", "Water the plants Um, 2 every morning. Um, Zara likes good soil.")]);
    transcribe(&mut app);
    let c = app.doc.project().clips.iter().find(|c| c.track.signed() == 1).unwrap().clone();
    let keys = splice_model::edit::ramp::preset_ramp("speedUp", c.duration.as_secs_f64()).unwrap();
    app.run(Command::SetRamp(c.id.clone(), Some(keys))).unwrap();
    let before = app.said_when_found();
    let words: Vec<_> = before.words.iter().filter(|w| w.text != "Um,").map(|w| w.to - w.from).collect();
    let ums: u32 = before.words.iter().filter(|w| w.text == "Um,").map(|w| w.to - w.from).sum();
    let long = length(&app);
    call(&mut app, "remove_fillers", json!({}));
    let gone = long - length(&app);
    let most = f64::from(ums) / 1000.0 + 2.0 * (BEYOND + 0.04);
    assert!(gone > f64::from(ums) / 1000.0 - 0.08 && gone <= most, "{gone}, {most}");
    assert_eq!(text(&mut app), "Water the plants every morning. Zara likes good soil.");
    let after: Vec<_> = app.said_when_found().words.iter().map(|w| w.to - w.from).collect();
    assert!(words.iter().zip(&after).all(|(a, b)| a.abs_diff(*b) <= 25), "{words:?} {after:?}");
    in_sync(app.doc.project());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn inside_a_nest_its_own_clips_and_gaps_are_walls() {
    let dir = common::scratch("cuts-nest");
    let mut app = talk(&dir, &[("a.mov", "Water the plants Um,")]);
    let card = append(&mut app, &picture(&dir, "card.mov", 4));
    append(&mut app, &film(&dir, "c.mov", "every 2 morning."));
    transcribe(&mut app);
    let all: Vec<_> = app.doc.project().clips.iter().map(|c| c.id.clone()).collect();
    app.run(Command::Select(all, SelectMode::Replace)).unwrap();
    app.run(Command::Nest("All".into())).unwrap();
    assert!(app.doc.project().media.iter().any(|m| m.nested_project.is_some()) && card.as_str() != "");
    assert_eq!(text(&mut app), "Water the plants Um, every morning.");
    let long = length(&app);
    call(&mut app, "remove_fillers", json!({}));
    let gone = long - length(&app);
    assert!(gone > 0.25 && gone <= 0.3 + BEYOND + 0.04, "{gone}");
    assert_eq!(text(&mut app), "Water the plants every morning.");
    // Within one clip in it a pause is one; the card between two is none.
    let long = length(&app);
    let said = call(&mut app, "shorten_pauses", json!({ "longer_than": 1.0, "to": 0.4 }));
    assert!(said.contains("Shortened 1 pause") && (long - length(&app) - 1.7).abs() < 0.1, "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_multicam_clip_is_cut_as_one() {
    let dir = common::scratch("cuts-multicam");
    let mut app = talk(&dir, &[]);
    let a = import(&mut app, &film(&dir, "a.mov", "Water the plants Um, 2 every morning."));
    let b = import(&mut app, &film(&dir, "b.mov", "Zara 3 likes good soil."));
    let (sync, audio) = (splice_app::multicam::SyncBy::InPoints, splice_model::schema::AudioMode::Camera1);
    app.run(Command::CreateMulticam { media: vec![b, a], sync, audio, name: None }).unwrap();
    let mc = app.doc.project().media.iter().find(|m| m.multicam.is_some()).unwrap().id.clone();
    // The second camera's sound over the first one's picture.
    let mode = splice_model::schema::AudioMode::Fixed;
    app.run(Command::MulticamAudio { media: mc.clone(), mode, angle: Some(1) }).unwrap();
    app.run(Command::OpenSource(mc)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    transcribe(&mut app);
    assert_eq!(text(&mut app), "Water the plants Um, every morning.");
    let long = length(&app);
    let said = call(&mut app, "remove_fillers", json!({}));
    let gone = long - length(&app);
    assert!((0.3..=0.3 + BEYOND + 0.04).contains(&gone), "{said}: {gone}");
    whole(&mut app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_disabled_or_muted_clip_s_ends_are_kept_and_its_silence_is_not_taken_for_known() {
    let dir = common::scratch("cuts-disabled");
    let mut app = talk(&dir, &[("a.mov", "Water the plants Um, 3 every morning.")]);
    let b = import(&mut app, &film(&dir, "b.mov", "Zara likes"));
    // From 2.2 to 4.4 s, in the pause; it is switched off, and its sound's track is muted.
    beside(&mut app, &b, "V2", 2.2);
    let ids: Vec<_> =
        app.doc.project().clips.iter().filter(|c| c.media_id.as_ref() == Some(&b)).map(|c| c.id.clone()).collect();
    assert!(!ids.is_empty());
    app.run(Command::Select(ids, SelectMode::Replace)).unwrap();
    app.run(Command::Action(Action::ToggleEnabled)).unwrap();
    transcribe(&mut app);
    assert_eq!(text(&mut app), "Water the plants Um, every morning.");
    let was = holds(&app, &b, ClipKind::Video);
    call(&mut app, "remove_fillers", json!({}));
    assert_eq!(holds(&app, &b, ClipKind::Video), was);
    let said = call(&mut app, "shorten_pauses", json!({ "longer_than": 1.0, "to": 0.4 }));
    assert!(said.contains("a clip begins or ends in it"), "{said}");
    assert_eq!(holds(&app, &b, ClipKind::Video), was);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_clips_of_one_source_are_two_clips() {
    let dir = common::scratch("cuts-pieces");
    let mut app = talk(&dir, &[("a.mov", "Water the plants Um, 2 every morning.")]);
    transcribe(&mut app);
    // Cut in the pause after "Um,", at 2.4 s: the rest is another clip.
    let id = app.doc.project().clips.iter().find(|c| c.track.signed() == 1).unwrap().id.clone();
    app.run(Command::Razor { id, at: secs(2.4), linked: true }).unwrap();
    let list = call(&mut app, "remove_fillers", json!({ "only_list": true }));
    let (_, times) = list.split_once("These would go: ").unwrap();
    let to: f64 = times.split([' ', '-']).nth(1).unwrap().parse().unwrap();
    assert!(to <= 2.4 + 1e-9, "{list}");
    let said = call(&mut app, "shorten_pauses", json!({ "longer_than": 1.0, "to": 0.4 }));
    assert!(said.contains("1 stay") && said.contains("a clip begins or ends in it"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pause_of_more_than_ten_seconds_is_not_shortened_unasked() {
    let dir = common::scratch("cuts-long");
    let mut app = talk(&dir, &[("a.wav", "Water 11 the 3 plants")]);
    transcribe(&mut app);
    let long = length(&app);
    let said = call(&mut app, "shorten_pauses", json!({ "longer_than": 1.0, "to": 0.4 }));
    assert!(said.contains("Shortened 1 pause") && said.contains("long: something may happen"), "{said}");
    assert!((long - length(&app) - 2.7).abs() < 0.1);
    call(&mut app, "shorten_pauses", json!({ "longer_than": 1.0, "to": 0.4, "with_sounds": true }));
    assert!((long - length(&app) - 2.7 - 10.7).abs() < 0.15);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_film_at_24_in_a_sequence_at_23_976_stays_in_sync() {
    let dir = common::scratch("cuts-rates");
    let f = film(&dir, "a.mov", "Water the plants Um, every morning. Um, Zara likes Um, good soil.");
    let g = dir.join("b.mov");
    #[rustfmt::skip]
    splice_testmedia::ffmpeg(&["-i", f.to_str().unwrap(), "-r", "24", "-c:v", "libx264", "-pix_fmt", "yuv420p",
        "-c:a", "pcm_s16le", g.to_str().unwrap()]);
    let mut app = common::app(&dir);
    let rate = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Talk".into(), width: 640, height: 360, rate }).unwrap();
    hears_tones(&mut app);
    append(&mut app, &g);
    transcribe(&mut app);
    let before = app.doc.project().clone();
    call(&mut app, "remove_fillers", json!({}));
    in_sync(app.doc.project());
    assert_eq!(text(&mut app), "Water the plants every morning. Zara likes good soil.");
    assert!(
        app.doc.project().clips.iter().all(|c| rate.snap(c.start) == c.start && rate.snap(c.duration) == c.duration)
    );
    undo(&mut app);
    assert!(ValidProject::ptr_eq(&before, app.doc.project()), "one step");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_what_a_solo_leaves_is_said_and_the_deepest_nest_is_gone_into() {
    let dir = common::scratch("cuts-solo");
    let mut app = talk(&dir, &[("a.wav", "Water the plants")]);
    let b = import(&mut app, &film(&dir, "b.wav", "Zara likes good soil."));
    beside(&mut app, &b, "A2", 0.0);
    transcribe(&mut app);
    app.run(Command::TrackSolo(2, true)).unwrap();
    assert_eq!(text(&mut app), "Zara likes good soil.");
    app.run(Command::TrackSolo(2, false)).unwrap();
    assert!(text(&mut app).contains("Water") && text(&mut app).contains("Zara"));
    // (More sequences in one another a project cannot hold.)
    for depth in 1..=splice_model::validate::MAX_NEST_DEPTH {
        let all: Vec<_> = app.doc.project().clips.iter().map(|c| c.id.clone()).collect();
        app.run(Command::Select(all, SelectMode::Replace)).unwrap();
        app.run(Command::Nest(format!("N{depth}"))).unwrap();
        assert!(text(&mut app).contains("Water") && text(&mut app).contains("Zara"), "{depth}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The cuts an answer tells of, in seconds of the time before.
fn told(answer: &str) -> Vec<(f64, f64)> {
    let head = answer.split(" Left for you").next().unwrap().split(" Not cut").next().unwrap();
    let times = |w: &str| {
        let (a, b) = w.trim_end_matches(['.', ',', ';']).split_once('-')?;
        a.contains('.').then_some((a.parse().ok()?, b.parse().ok()?))
    };
    head.split_whitespace().filter_map(times).collect()
}

#[test]
fn two_hesitations_with_a_pause_between_them_are_cut_one_by_one() {
    let dir = common::scratch("cuts-between");
    // (Half a second at most lies in one cut.)
    for (n, (between, one)) in
        [("", true), ("0.3 ", true), ("0.6 ", false), ("6 ", false), ("12 ", false), ("1 ? ? ? ? 1 ", false)]
            .into_iter()
            .enumerate()
    {
        let mut app = talk(&dir, &[(&format!("{n}.mov"), &format!("Water Um, {between}Um, the plants"))]);
        transcribe(&mut app);
        let long = length(&app);
        let list = call(&mut app, "remove_fillers", json!({ "only_list": true }));
        let said = call(&mut app, "remove_fillers", json!({}));
        let cuts = told(&said);
        assert_eq!((cuts.len(), &cuts), (if one { 1 } else { 2 }, &told(&list)), "{between}: {said}");
        let gone = long - length(&app);
        assert!((cuts.iter().map(|c| c.1 - c.0).sum::<f64>() - gone).abs() < 0.02, "{between}: {said}");
        assert!(gone <= 2.0 * (0.3 + BEYOND + 0.04), "{between}: {gone}");
        assert_eq!(text(&mut app), "Water the plants");
        in_sync(app.doc.project());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_hesitations_are_not_one_cut_where_another_picture_begins() {
    let dir = common::scratch("cuts-turns");
    // A card begins between "Um," (to 1.2 s) and "Um,", a frame before it or well before it.
    for (n, (between, card_at)) in [("", 1.24), ("0.35 ", 1.4)].into_iter().enumerate() {
        let mut app = talk(&dir, &[(&format!("{n}.mov"), &format!("Water Um, {between}Um, the plants"))]);
        transcribe(&mut app);
        let card = import(&mut app, &picture(&dir, "card.mov", 1));
        beside(&mut app, &card, "V2", card_at);
        let said = call(&mut app, "remove_fillers", json!({}));
        let cuts = told(&said);
        assert!(cuts.len() == 2 && cuts[0].1 <= card_at && cuts[1].0 > card_at, "{said}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_passage_takes_the_pauses_in_it_and_the_answer_names_them() {
    let dir = common::scratch("cuts-passage");
    let mut app = talk(&dir, &[("a.mov", "Water Um, 1 ? ? ? ? 3 the plants every 0.4 morning.")]);
    transcribe(&mut app);
    let long = length(&app);
    let said = call(&mut app, "cut_words", json!({ "cuts": [{ "words": "um the" }] }));
    assert!(said.contains("(with the pauses in it: 5.7 s after 1.20: something is heard in it)"), "{said}");
    assert_eq!((told(&said).len(), text(&mut app).as_str()), (1, "Water plants every morning."));
    assert!(long - length(&app) > 6.2, "{said}");
    in_sync(app.doc.project());
    undo(&mut app);
    // The same two words, each by itself, leave it.
    let said = call(&mut app, "cut_words", json!({ "cuts": [{ "words": "um" }, { "words": "the" }] }));
    assert!(told(&said).len() == 2 && !said.contains("with the pauses"), "{said}");
    assert!(long - length(&app) <= 2.0 * (0.3 + BEYOND + 0.04), "{said}");
    undo(&mut app);
    // What is not longer than a cut may take anyway is no pause to be told of.
    let said = call(&mut app, "cut_words", json!({ "cuts": [{ "words": "plants every morning" }] }));
    assert!(!said.contains("with the pauses"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn each_hesitation_is_judged_with_the_tracks_of_all_that_go() {
    let dir = common::scratch("cuts-lanes");
    // On A1, without sync lock, "Um," at 0.9 s and "Zara" at 4.5 s; on A2 "Um," at 4.5 s.
    let mut app = talk(&dir, &[("a.wav", "Water Um, the plants 2.4 Zara likes good soil.")]);
    let b = import(&mut app, &film(&dir, "b.wav", "4 Um, every morning."));
    beside(&mut app, &b, "A2", 0.0);
    transcribe(&mut app);
    app.run(Command::TrackSync(TrackRef::new(TrackKind::Audio, 1).unwrap(), false)).unwrap();
    let list = call(&mut app, "remove_fillers", json!({ "only_list": true }));
    let said = call(&mut app, "remove_fillers", json!({}));
    for told_of in [&list, &said] {
        assert_eq!(told(told_of).len(), 1, "{told_of}");
        assert!(told_of.contains("“Zara” is said on A1 meanwhile and would be cut"), "{told_of}");
    }
    assert!(text(&mut app).contains("Zara"));
    // Without the one on A1, nothing of A1 goes with the other.
    let said = call(&mut app, "remove_fillers", json!({}));
    assert!(told(&said).len() == 1 && text(&mut app).contains("Zara"), "{said}");
    assert!(!text(&mut app).contains("Um,"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_voice_nobody_has_transcribed_is_not_cut_unasked_under_a_word() {
    let dir = common::scratch("cuts-unheard");
    let mut app = talk(&dir, &[("a.wav", "Water the plants Um, every morning.")]);
    transcribe(&mut app);
    // "Zara" from 1.85 s on, while "Um," is said (1.7 to 2.0 s).
    let b = import(&mut app, &film(&dir, "b.wav", "1.35 Zara likes good soil."));
    beside(&mut app, &b, "A2", 0.0);
    let (before, was) = (app.doc.project().clone(), holds(&app, &b, ClipKind::Audio));
    let said = call(&mut app, "remove_fillers", json!({}));
    let why = "“b.wav” on A2 is heard meanwhile, has no transcript, and would be cut";
    assert!(said.contains("None is said that surely is one") && said.contains(why), "{said}");
    let e = try_call(&mut app, "cut_words", &json!({ "cuts": [{ "words": "um" }] })).unwrap_err();
    assert!(e.contains("Not cut: what begins at 1.7 s: ") && e.contains(why), "{e}");
    assert!(ValidProject::ptr_eq(&before, app.doc.project()));
    let said = call(&mut app, "cut_words", json!({ "cuts": [{ "words": "um" }], "with_others": true }));
    assert!(said.contains("“Um,” (cuts “b.wav” on A2 too, which has no transcript)"), "{said}");
    undo(&mut app);
    // It stays where it is on a track that does not go along.
    app.run(Command::TrackSync(TrackRef::new(TrackKind::Audio, 2).unwrap(), false)).unwrap();
    let said = call(&mut app, "remove_fillers", json!({}));
    assert!(told(&said).len() == 1 && !said.contains("b.wav"), "{said}");
    assert_eq!(holds(&app, &b, ClipKind::Audio), was);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_very_short_word_of_somebody_else_is_not_lost_unnamed() {
    let dir = common::scratch("cuts-short");
    let mut app = talk(&dir, &[("a.wav", "Water the plants Um, every morning.")]);
    // At four times the speed "Zara" lasts 75 ms: from 1.95 to 2.025 s, of which "Um," (to 2.0 s) takes 50.
    let b = import(&mut app, &film(&dir, "b.wav", "7.3 Zara likes"));
    beside(&mut app, &b, "A2", 0.0);
    let id = app.doc.project().clips.iter().find(|c| c.track.signed() == -2).unwrap().id.clone();
    call(&mut app, "set_speed", json!({ "clip": id.as_str(), "speed": 4.0 }));
    transcribe(&mut app);
    let zara = app.said_when_found().words.iter().find(|w| w.text == "Zara").cloned().unwrap();
    assert!((60..=90).contains(&(zara.to - zara.from)) && (1930..=1970).contains(&zara.from), "{zara:?}");
    let said = call(&mut app, "remove_fillers", json!({}));
    assert!(said.contains("“Zara” is said on A2 meanwhile and would be cut"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What is left for a voice under it is not cut through by the word before it, which was judged as if
/// both went.
#[test]
fn a_word_that_is_left_is_whole() {
    let dir = common::scratch("cuts-left-whole");
    let mut app = talk(&dir, &[("a.mov", "Um, 2 the plants")]);
    let b = import(&mut app, &film(&dir, "b.wav", "Zara 2 likes"));
    beside(&mut app, &b, "A2", 0.12);
    transcribe(&mut app);
    // Somebody nobody has transcribed, under the end of the second word.
    let c = import(&mut app, &film(&dir, "c.wav", "every"));
    beside(&mut app, &c, "A3", 0.84);
    let before = app.doc.project().clone();
    let both = json!({ "cuts": [{ "words": "Um" }, { "words": "Zara" }] });
    let why = try_call(&mut app, "cut_words", &both).unwrap_err();
    assert!(why.starts_with("Not cut: ") && why.matches("what begins at").count() == 2, "{why}");
    assert!(ValidProject::ptr_eq(&before, app.doc.project()), "nothing is cut");
    // (With them all, if that is wanted.)
    call(&mut app, "cut_words", json!({ "cuts": [{ "words": "Um" }, { "words": "Zara" }], "with_others": true }));
    assert!(!text(&mut app).contains("Zara"));
}

fn status(app: &SpliceApp) -> String {
    app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
}

/// The clip on a track that begins first after a time.
fn next(app: &SpliceApp, track: i32, after: f64) -> splice_model::ClipId {
    let on = app.doc.project().clips.iter().filter(|c| c.track.signed() == track && c.start.as_secs_f64() >= after);
    on.min_by_key(|c| c.start).expect("one").id.clone()
}

/// The quiet beside a word ends where a transition begins; a word under one is not taken out unasked,
/// as the transition would go; and one that goes is named, also by the tools that know no words.
#[test]
fn a_transition_is_not_lost_unasked_nor_unnamed() {
    let dir = common::scratch("speech-transitions");
    // (With footage past the cut on both sides of it.)
    let films =
        [("a.mov", "Water the plants every morning. 1.6 soil."), ("b.mov", "2.8 Um, Zara likes 1.2 good soil.")];
    let mut app = talk(&dir, &films);
    let still = dir.join("clouds.png");
    let one = ["-f", "lavfi", "-i", "gradients=s=320x180:d=1", "-frames:v", "1", still.to_str().unwrap()];
    splice_testmedia::ffmpeg(&one);
    let still = import(&mut app, &still);
    transcribe(&mut app);
    let (a, b, cut) = (next(&app, 1, 0.0), next(&app, 1, 0.5), 2.92);
    let from = app.doc.project().clip(&b).unwrap().start.as_secs_f64();
    let args = json!({ "clip": b.as_str(), "edge": "start", "to": from + 2.52, "ripple": true });
    call(&mut app, "trim_clip", args);
    call(&mut app, "trim_clip", json!({ "clip": a.as_str(), "edge": "end", "to": cut, "ripple": true }));
    assert!((app.doc.project().clip(&b).unwrap().start.as_secs_f64() - cut).abs() < 0.001);
    let has = |app: &SpliceApp| app.doc.project().clip(&b).unwrap().transition_kind() != Transition::None;
    let plain = app.doc.project().clone();
    let set = |app: &mut SpliceApp, kind: &str, long: f64| {
        let mut a = json!({ "clip": b.as_str(), "type": kind, "length": long });
        if kind == "luma" {
            a["picture"] = json!(still.as_str());
        }
        call(app, "set_transition", a);
        assert!(has(app));
    };
    for kind in ["dissolve", "iris", "clock", "box", "luma", "push", "whip", "zoom", "leak", "blur", "film", "fade"] {
        // It ends before the word: that goes, with no quiet from under the transition.
        set(&mut app, kind, 1.0);
        let (p, depth) = (app.doc.project().clone(), app.doc.editor.undo_depth());
        let went = call(&mut app, "remove_fillers", json!({}));
        let (from, to) = told(&went)[0];
        assert!(has(&app) && !went.contains("transition"), "{kind}: {went}");
        assert!(from >= cut + 0.5 - 0.001 && to > cut + 1.1 && to < cut + 1.2, "{kind}, cut at {cut}: {went}");
        in_sync(app.doc.project());
        whole(&mut app);
        assert_eq!(app.doc.editor.undo_depth(), depth + 1);
        undo(&mut app);
        assert_eq!(app.doc.project().to_project(), p.to_project());

        // The word is under it.
        set(&mut app, kind, 2.4);
        let p = app.doc.project().clone();
        let left = call(&mut app, "remove_fillers", json!({}));
        let why = "into “b.mov” on V1 lies in it and would be removed";
        assert!(left.starts_with("None is said") && left.contains(why), "{kind}: {left}");
        assert!(ValidProject::ptr_eq(&p, app.doc.project()));
        for args in [json!({ "words": "Um" }), json!({ "words": "morning. Um, Zara" })] {
            let went = call(&mut app, "cut_words", json!({ "cuts": [args] }));
            assert!(!has(&app) && went.contains("(removes the transition “") && went.contains(" entirely)"), "{went}");
            assert_eq!(told(&went).len(), 1, "a chosen passage goes over it in one cut: {went}");
            assert!(status(&app).contains("the transition “"), "{}", status(&app));
            in_sync(app.doc.project());
            undo(&mut app);
            assert_eq!(app.doc.project().to_project(), p.to_project());
        }
        app.replace_document(splice_app::document::Document::from_valid(plain.clone()));
        app.said_when_found();
    }

    // A pause with the end of one in it stays unless asked for, one without goes.
    set(&mut app, "iris", 4.6);
    let went = call(&mut app, "shorten_pauses", json!({ "longer_than": 1.0, "to": 0.3 }));
    assert!(went.contains("There is no such pause") && went.contains("something else is shown in it"), "{went}");
    let went = call(&mut app, "shorten_pauses", json!({ "longer_than": 1.0, "to": 0.3, "with_sounds": true }));
    assert!(!has(&app) && went.contains("the transition “"), "{went}");
    undo(&mut app);
    // By times alone.
    let tool = tools::named("remove_ranges").unwrap();
    let args = json!({ "ranges": [{ "from": cut - 0.2, "to": cut + 0.2 }], "ripple": true });
    let Did::Said(went) = tools::run(&mut app, tool, &args).unwrap() else { panic!("it answers at once") };
    let went: Value = serde_json::from_str(&went).unwrap();
    let gone = went["transitionsGone"].to_string();
    assert!(!has(&app) && gone.contains("into “b.mov” on V1"), "{went}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Something in the picture that goes from left to right, 0.05 of the frame a second.
fn thing(file: &Path) -> splice_model::track::Track {
    let one = |t: f64| Sample { time: (t * 1e6) as i64, at: [0.1 + 0.05 * t, 0.5], scale: 1.0, rotation: 0.0 };
    let all: Vec<Sample> = (0..=300).map(|i| one(f64::from(i) * 0.04)).collect();
    let run = json!({ "anchor": [0.5, 0.5], "path": Samples::new(&all).unwrap() });
    let print = splice_engine::track::print(file).unwrap();
    serde_json::from_value(json!({ "file": print, "runs": [run] })).unwrap()
}

/// Where the thing is that a clip on `track` goes along with, at each frame of the sequence.
fn places(p: &ValidProject, file: &Path, track: i32) -> Vec<Option<f64>> {
    let find = |_: &splice_model::schema::Media| Some(file.to_path_buf());
    let mut files = splice_engine::follow::Files::new(&find, None);
    let rate = p.frame_rate;
    let end = rate.frame_round(p.timeline_end());
    let mut at = |n: i64| {
        let t = rate.frames(n);
        let c = p.clips.iter().find(|c| c.track.signed() == track && c.start <= t && t < c.end())?;
        let with = c.follow.as_ref()?;
        let still = splice_engine::follow::still(p, c, with).iter().any(|s| s.0 <= t && t < s.1);
        (!still).then(|| splice_engine::follow::thing_at(p, with, n, &mut files).unwrap().at[0])
    };
    (0..end).map(&mut at).collect()
}

/// Words cut out of a clip that a title goes along with: over what is left the title is where it was,
/// on whatever piece. Where the title stays behind (no sync lock, locked), the answer says when it
/// stands still. Extract does the same, and is refused where linked clips would part.
#[test]
fn a_title_goes_on_with_the_thing_over_cuts_or_it_is_said() {
    let dir = common::scratch("speech-follows");
    let mut app = talk(&dir, &[("a.mov", "Um, Water the plants Um, every morning. 1.4 Um, Zara likes good soil.")]);
    // (Somebody else, in the quiet, in a picture that goes along with the same thing.)
    let c = import(&mut app, &self::film(&dir, "c.mov", "3.3 Um,"));
    beside(&mut app, &c, "V2", 0.0);
    transcribe(&mut app);
    let file = dir.join("a.mov");
    let film = next(&app, 1, 0.0);
    let mask = splice_model::schema::Mask { track: Some(thing(&file)), ..splice_app::effects::new_mask("ellipse") };
    let fx = splice_model::schema::Effects { masks: Some(vec![mask]), ..Default::default() };
    let fx = splice_app::effects::ClipFx { effects: Some(fx), ..Default::default() };
    app.run(Command::SetFx(film.clone(), Box::new(fx))).unwrap();
    let long = length(&app);
    call(&mut app, "add_title", json!({ "text": "Here", "at": 0, "length": long }));
    let on = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Title).unwrap();
    let (title, track, name) = (on.id.clone(), on.track.signed(), format!("V{}", on.track.index()));
    call(&mut app, "follow_track", json!({ "clip": title.as_str(), "to": film.as_str() }));
    let other = next(&app, 2, 0.0);
    call(&mut app, "follow_track", json!({ "clip": other.as_str(), "to": film.as_str() }));
    let before = app.doc.project().clone();
    let was = places(&before, &file, track);
    assert!(was.iter().flatten().count() == was.len() && was[50] > was[0], "{was:?}");
    let with = places(&before, &file, 2);
    assert!(with.iter().flatten().count() == 5 * 25 + 2, "{with:?}");
    let left = |was: &[Option<f64>], cuts: &[(f64, f64)]| -> Vec<Option<f64>> {
        let kept = was.iter().enumerate().filter(|(i, _)| {
            let t = (*i as f64 + 0.5) / 25.0;
            !cuts.iter().any(|c| c.0 - 0.011 < t && t < c.1 + 0.011)
        });
        kept.map(|(_, p)| *p).collect()
    };
    let same = |a: &[Option<f64>], b: &[Option<f64>], what: &str| {
        let near = |(a, b): (&Option<f64>, &Option<f64>)| a.zip(*b).map_or(a == b, |(a, b)| (a - b).abs() < 1e-6);
        assert!(a.len() == b.len() && a.iter().zip(b).all(near), "{what}: {} {}", a.len(), b.len());
    };
    let row = |app: &mut SpliceApp, name: &str, args: Value| -> Value {
        app.doc.editor.end_joined();
        let Did::Said(t) = tools::run(app, tools::named(name).unwrap(), &args).unwrap() else { panic!("{name}") };
        serde_json::from_str(&t).unwrap()
    };
    for (name, args) in [
        ("remove_fillers", json!({})),
        ("cut_words", json!({ "cuts": [{ "words": "plants" }, { "words": "Zara likes" }] })),
        ("shorten_pauses", json!({ "longer_than": 0.5, "to": 0.2, "with_sounds": true })),
    ] {
        let went = row(&mut app, name, args.clone());
        let cuts = told(went["about"].as_str().unwrap());
        assert!(!cuts.is_empty() && went["leftBehind"].is_null(), "{name}: {went}");
        same(&places(app.doc.project(), &file, track), &left(&was, &cuts), name);
        same(&places(app.doc.project(), &file, 2), &left(&with, &cuts), name);
        in_sync(app.doc.project());
        undo(&mut app);
        assert_eq!(app.doc.project().to_project(), before.to_project(), "{name}");
    }

    // A title that stays put: past the film's new end it stands still, and that is said.
    for patch in [json!({ "track": name, "ripples": false }), json!({ "track": name, "locked": true })] {
        call(&mut app, "set_track", patch.clone());
        let p = app.doc.project().clone();
        let went = row(&mut app, "remove_fillers", json!({}));
        let gone: f64 = told(went["about"].as_str().unwrap()).iter().map(|c| c.1 - c.0).sum();
        let still = went["leftBehind"].to_string();
        assert!(still.contains(&format!("“Here” on {name}: It stands still from")), "{patch}: {went}");
        assert!(status(&app).contains("It stands still from"), "{}", status(&app));
        let q = app.doc.project();
        assert_eq!(q.clip(&title).unwrap().duration, p.clip(&title).unwrap().duration);
        let moves = places(q, &file, track).iter().flatten().count() as f64 / 25.0;
        assert!((moves - (long - gone)).abs() < 0.05, "{moves} of {long}, {gone} gone");
        undo(&mut app);
        // Extract by hand.
        call(&mut app, "set_marks", json!({ "in": 1.0, "out": 2.0 }));
        app.run(Command::Action(Action::Extract)).unwrap();
        let q = app.doc.project().clone();
        assert_eq!(q.clip(&title).unwrap().duration, p.clip(&title).unwrap().duration);
        assert!((length(&app) - long).abs() < 0.01, "the title is where it was");
        let lost = splice_app::following::lost(&q, q.clip(&title).unwrap()).expect("the timeline says so");
        assert!(lost.contains("It stands still from"), "{lost}");
        // (Before the cut it is where it was, after it with the film as it is now.)
        same(&places(&q, &file, track)[..25], &was[..25], "before");
        same(&places(&q, &file, track)[25..50], &was[50..75], "after");
        while !ValidProject::ptr_eq(app.doc.project(), &before) && app.doc.project().to_project() != before.to_project()
        {
            undo(&mut app);
        }
    }

    // With the sound's sync lock off, film and sound would part: nothing is done.
    call(&mut app, "set_track", json!({ "track": "A1", "ripples": false }));
    call(&mut app, "set_marks", json!({ "in": 1.0, "out": 2.0 }));
    let p = app.doc.project().clone();
    let e = app.run(Command::Action(Action::Extract)).unwrap_err();
    assert!(e.contains("A1") && e.contains("out of sync") && ValidProject::ptr_eq(&p, app.doc.project()), "{e}");
    // (Words are on both of their tracks: those go, and the title with them.)
    let went = row(&mut app, "remove_fillers", json!({}));
    same(&places(app.doc.project(), &file, track), &left(&was, &told(went["about"].as_str().unwrap())), "about A1");
    in_sync(app.doc.project());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A subclip needs no transcript of its own: it has its part of the file's, by its own times, as its
/// edges are now; and quotes of it are what it was said to be.
#[test]
fn a_subclip_is_read_quoted_and_cut_by_its_words() {
    let dir = common::scratch("speech-subclips");
    let mut app = talk(&dir, &[]);
    let f = film(&dir, "a.mov", "Water the plants every morning. Um, 0.2 Zara likes good soil.");
    let file = import(&mut app, &f);
    app.run(Command::Speech(Do::Transcribe { media: vec![file.clone()], again: false })).unwrap();
    app.wait_speech(Duration::from_secs(60));
    // "plants every morning. Um, Zara", and one whose clips are of the file itself.
    let sub = |app: &mut SpliceApp, name: &str, restricted: bool| -> MediaId {
        let args = json!({ "of": file.as_str(), "from": 1.2, "to": 3.5, "name": name, "restrict": restricted });
        call(app, "set_subclip", args);
        app.doc.project().media.iter().find(|m| m.name == name).unwrap().id.clone()
    };
    let read = |app: &mut SpliceApp, id: &MediaId| {
        let args = tools::checked(tools::named("read_transcript").unwrap(), &json!({ "media": id.as_str() })).unwrap();
        let Did::Said(t) = tools::run(app, tools::named("read_transcript").unwrap(), &args).unwrap() else { panic!() };
        serde_json::from_str::<Value>(&t).unwrap()["transcript"].as_str().unwrap().to_string()
    };
    for restricted in [true, false] {
        let name = if restricted { "Kept in" } else { "Free" };
        let id = sub(&mut app, name, restricted);
        assert_eq!(read(&mut app, &id), "0.10-2.20 plants every morning. Um, Zara\n");
        let e = try_call(&mut app, "add_quotes", &json!({ "quotes": [{ "media": id.as_str(), "words": "likes" }] }));
        assert!(e.unwrap_err().contains("not said there"), "past its end");
        let (from, depth) = (length(&app), app.doc.editor.undo_depth());
        let quotes =
            json!([{ "media": id.as_str(), "words": "Um, Zara" }, { "media": id.as_str(), "words": "plants" }]);
        let went = call(&mut app, "add_quotes", json!({ "quotes": quotes }));
        assert!(went.contains("“Um, Zara”, “plants”"), "{went}");
        assert_eq!(app.doc.editor.undo_depth(), depth + 1);
        assert_eq!(text(&mut app), "Um, Zara plants", "{name}");
        whole(&mut app);
        in_sync(app.doc.project());
        assert!((length(&app) - from - 1.6).abs() < 0.3, "{}", length(&app) - from);
        let of = if restricted { &id } else { &file };
        assert!(app.doc.project().clips.iter().all(|c| c.media_id.as_ref() == Some(of)), "{name}");
        // Cut by its words as any clip is.
        let went = call(&mut app, "remove_fillers", json!({}));
        assert!(went.contains("“Um,”"), "{went}");
        assert_eq!(text(&mut app), "Zara plants");
        in_sync(app.doc.project());
        undo(&mut app);
        // Its edges changed: its words are others, those on the timeline are not.
        call(&mut app, "set_subclip", json!({ "subclip": id.as_str(), "from": 0.4, "to": 3.9 }));
        assert_eq!(read(&mut app, &id), "0.10-2.00 Water the plants every morning.\n2.10-3.40 Um, Zara likes\n");
        assert_eq!(text(&mut app), "Um, Zara plants", "{name}");
        undo(&mut app);
        undo(&mut app);
        assert!(app.doc.project().clips.is_empty());
    }

    // The file's own picture over the sound of a subclip is one recording, and no stranger's picture: the
    // quiet beside a word goes with it as ever.
    let id = app.doc.project().media.iter().find(|m| m.name == "Kept in").unwrap().id.clone();
    call(&mut app, "add_clip", json!({ "media": id.as_str(), "track": "V1", "mode": "overwrite", "at": 0 }));
    let alone = told(&call(&mut app, "remove_fillers", json!({ "only_list": true })));
    let of = json!({ "media": file.as_str(), "track": "V1", "mode": "overwrite", "at": 0, "source_in": 1.2,
        "source_out": 3.5, "without_sound": true });
    call(&mut app, "add_clip", of);
    assert_eq!(app.doc.project().clips.len(), 2);
    assert_eq!(told(&call(&mut app, "remove_fillers", json!({ "only_list": true }))), alone);
    assert!(alone[0].1 - alone[0].0 > 0.4, "{alone:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
