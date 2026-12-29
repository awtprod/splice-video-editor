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
use splice_model::schema::{ClipKind, TrackKind, TrackRef};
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
        let (a, b) = w.split_once('-')?;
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
