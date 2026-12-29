//! Speech to text by the panel and the windows a person uses, with tones for words
//! ([`common::speech`]): what is said in a sequence, and what is cut out of it, captioned, corrected
//! and put together from it.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use common::speech::{film, hears_tones};
use egui::accesskit::Role;
use egui::{Key, Modifiers, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use serde_json::{Value, json};
use splice_app::agent::tools::{self, Did};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::keymap::Action;
use splice_app::speech::{Do, Quote, Window};
use splice_model::edit::ops::PlaceMode;
use splice_model::edit::subclips::{Subclip, SubclipPatch, add_subclip, change_subclip};
use splice_model::schema::{TrackKind, TrackRef};
use splice_model::{FrameRate, MediaId, Time, ValidProject};
use splice_speech::captions::Shape;

type H = Harness<'static, SpliceApp>;

fn secs(t: f64) -> Time {
    Time::from_secs_f64(t).unwrap()
}

/// An application whose sequence has these films one after another on V1 and A1.
fn with_films(app: &mut SpliceApp, dir: &Path, films: &[(&str, &str)]) -> Vec<MediaId> {
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Talk".into(), width: 640, height: 360, rate }).unwrap();
    hears_tones(app);
    let mut ids = Vec::new();
    for (name, text) in films {
        let f = film(dir, name, text);
        app.run(Command::Import(vec![f.clone()])).unwrap();
        common::wait_probes(app);
        ids.push(common::media_id(app, &f));
        app.run(Command::OpenSource(ids.last().unwrap().clone())).unwrap();
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    app.run(Command::Select(vec![], SelectMode::Replace)).unwrap();
    ids
}

/// Without a window: transcribes what is in the sequence.
fn transcribe(app: &mut SpliceApp) {
    app.run(Command::Speech(Do::Transcribe { media: vec![], again: false })).unwrap();
    until_heard(app);
}

fn until_heard(app: &mut SpliceApp) {
    app.wait_speech(Duration::from_secs(60));
    assert!(!app.speech.busy(), "{:?}", app.speech.progress());
}

fn text(app: &mut SpliceApp) -> String {
    splice_speech::find::text(&app.said_when_found().words)
}

/// Each word's text and the hundredths of a second it is at.
fn timed(app: &mut SpliceApp) -> Vec<(String, u32)> {
    app.said_when_found().words.iter().map(|w| (w.text.clone(), (w.from + 5) / 10)).collect()
}

fn same_times(got: &[(String, u32)], want: &[(String, u32)]) {
    let near = got.len() == want.len() && got.iter().zip(want).all(|(a, b)| a.0 == b.0 && a.1.abs_diff(b.1) <= 1);
    assert!(near, "{got:?}, not {want:?}");
}

fn gui(name: &str, films: &[(&str, &str)]) -> Option<(H, PathBuf, Vec<MediaId>)> {
    let dir = common::scratch(name);
    let (mut app, rs) = gpu_app(&dir)?;
    let ids = with_films(&mut app, &dir, films);
    app.run(Command::Seek(Time::ZERO)).unwrap();
    app.show_tab(Tab::Text);
    let mut h = harness(app, Some(rs), [1700.0, 950.0]);
    for _ in 0..5 {
        h.step();
    }
    Some((h, dir, ids))
}

fn click(h: &mut H, role: Role, label: &str) {
    for _ in 0..20 {
        if h.query_by_role_and_label(role, label).is_some() {
            break;
        }
        h.step();
    }
    h.get_by_role_and_label(role, label).click();
    h.step();
    h.step();
}

fn point(h: &mut H, at: Pos2, down: bool, modifiers: Modifiers) {
    h.event(egui::Event::PointerMoved(at));
    h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: down, modifiers });
    h.step();
}

fn click_word(h: &mut H, word: usize, modifiers: Modifiers) {
    let at = h.state().text_word_at(word).expect("in view");
    h.event_modifiers(egui::Event::PointerMoved(at), modifiers);
    h.step();
    for pressed in [true, false] {
        let e = egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers };
        h.event_modifiers(e, modifiers);
        h.step();
    }
    h.step();
}

fn length(app: &SpliceApp) -> f64 {
    app.doc.project().timeline_end().as_secs_f64()
}

fn undo(app: &mut SpliceApp) {
    app.run(Command::Action(Action::Undo)).unwrap();
}

/// Sound and picture of the first film go together everywhere.
fn in_sync(p: &ValidProject) {
    let on = |t: i32| -> Vec<_> {
        let mut c: Vec<_> = p.clips.iter().filter(|c| c.track.signed() == t).collect();
        c.sort_by_key(|c| c.start);
        c.iter().map(|c| (c.start, c.duration, c.source_in)).collect()
    };
    assert_eq!(on(1), on(-1));
}

#[test]
fn words_are_transcribed_marked_as_they_play_and_cut_out_by_hand() {
    let talk = "Water the plants every morning. Um, Zara likes good soil.";
    let Some((mut h, dir, _)) = gui("speech-panel", &[("talk.mov", talk)]) else { return };
    assert!(h.query_by_label_contains("no transcript yet").is_some());
    click(&mut h, Role::Button, "Transcribe");
    step_until(&mut h, "the transcript", |a| !a.speech.busy());
    h.run_steps(4);
    assert_eq!(text(h.state_mut()), talk);
    assert!(h.query_by_label_contains("Water the plants every morning.").is_some(), "it is there to be read");
    shoot(&mut h, "speech-1-text");
    // A click goes to the word, which is the one that is marked.
    click_word(&mut h, 2, Modifiers::NONE);
    assert_eq!(h.state().doc.editor.time, secs(1.32));
    assert_eq!(h.state().text_selection(), Some(2..3));
    // From "Um," to "Zara": Delete takes them out of the picture too, and one undo brings them back.
    click_word(&mut h, 5, Modifiers::NONE);
    click_word(&mut h, 6, Modifiers::SHIFT);
    assert_eq!(h.state().text_selection(), Some(5..7));
    shoot(&mut h, "speech-2-selected");
    let (before, long) = (h.state().doc.project().clone(), length(h.state()));
    press(&mut h, Modifiers::NONE, Key::Delete);
    assert_eq!(text(h.state_mut()), "Water the plants every morning. likes good soil.");
    let gone = long - length(h.state());
    assert!((gone - 0.8).abs() < 0.05, "two words and a pause: {gone}");
    in_sync(h.state().doc.project());
    let still =
        |app: &mut SpliceApp| app.said_when_found().words.iter().all(|w| (270..=310).contains(&(w.to - w.from)));
    assert!(still(h.state_mut()), "no word is clipped: {:?}", timed(h.state_mut()));
    shoot(&mut h, "speech-3-cut");
    // (Nothing is selected now: Delete is the timeline's again.)
    let now = h.state().doc.project().clone();
    press(&mut h, Modifiers::NONE, Key::Delete);
    assert!(ValidProject::ptr_eq(&now, h.state().doc.project()));
    undo(h.state_mut());
    assert!(ValidProject::ptr_eq(&before, h.state().doc.project()));
    // A drag selects as well; the button does what the key does.
    h.run_steps(3);
    let (a, b) = (h.state().text_word_at(0).unwrap(), h.state().text_word_at(1).unwrap());
    point(&mut h, a, true, Modifiers::NONE);
    h.event(egui::Event::PointerMoved(b));
    h.step();
    point(&mut h, b, false, Modifiers::NONE);
    assert_eq!(h.state().text_selection(), Some(0..2));
    click(&mut h, Role::Button, "Cut out");
    assert_eq!(text(h.state_mut()), "plants every morning. Um, Zara likes good soil.");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_word_is_found_and_written_differently_and_stays_so() {
    let talk = "Zara likes the plants 1 Zara likes good soil.";
    let Some((mut h, dir, ids)) = gui("speech-correct", &[("talk.mov", talk)]) else { return };
    transcribe(h.state_mut());
    h.run_steps(4);
    h.get_by_role_and_label(Role::TextInput, "Find").focus();
    h.step();
    type_text(&mut h, "zara LIKES");
    h.run_steps(3);
    assert!(h.query_by_label("1 of 2").is_some());
    click(&mut h, Role::Button, "Next");
    assert!(h.query_by_label("2 of 2").is_some());
    assert_eq!((h.state().doc.editor.time, h.state().text_selection()), (secs(3.12), Some(4..6)));
    shoot(&mut h, "speech-4-found");
    // A double click writes it anew. (The harness's frames are a quarter of a second apart.)
    h.ctx.options_mut(|o| o.input_options.max_double_click_delay = 1.5);
    let at = h.state().text_word_at(4).unwrap();
    h.run_steps(5);
    for down in [true, false, true, false] {
        point(&mut h, at, down, Modifiers::NONE);
    }
    h.run_steps(2);
    press(&mut h, Modifiers::COMMAND, Key::A);
    type_text(&mut h, "Sarah");
    shoot(&mut h, "speech-5-correct");
    press(&mut h, Modifiers::NONE, Key::Enter);
    h.run_steps(2);
    assert_eq!(text(h.state_mut()), "Zara likes the plants Sarah likes good soil.");
    // Heard again, it is still what the user wrote; and so in another project, and where the file is
    // called something else.
    h.state_mut().run(Command::Speech(Do::Transcribe { media: ids, again: true })).unwrap();
    until_heard(h.state_mut());
    assert_eq!(text(h.state_mut()), "Zara likes the plants Sarah likes good soil.");
    std::thread::sleep(Duration::from_millis(300));
    let moved = dir.join("moved.mov");
    std::fs::rename(dir.join("talk.mov"), &moved).unwrap();
    let mut other = common::app(&dir);
    other.run(Command::Import(vec![moved.clone()])).unwrap();
    common::wait_probes(&mut other);
    other.run(Command::OpenSource(common::media_id(&other, &moved))).unwrap();
    other.run(Command::Place(PlaceMode::Append)).unwrap();
    assert_eq!(text(&mut other), "Zara likes the plants Sarah likes good soil.");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_that_was_changed_has_no_transcript_any_more() {
    let dir = common::scratch("speech-changed");
    let mut app = common::app(&dir);
    let ids = with_films(&mut app, &dir, &[("talk.wav", "Water the plants")]);
    transcribe(&mut app);
    assert_eq!(text(&mut app), "Water the plants");
    std::thread::sleep(Duration::from_millis(300));
    common::speech::says(&dir.join("talk.wav"), "Zara likes good soil.");
    app.forget_media(&dir.join("talk.wav"));
    let until = Instant::now() + Duration::from_secs(20);
    let args = json!({ "media": ids[0].as_str() });
    while try_call(&mut app, "read_transcript", &args).is_ok() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    let e = try_call(&mut app, "read_transcript", &args).unwrap_err();
    assert!(e.contains("has changed since it was transcribed"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_text_follows_cuts_speed_mutes_and_nests() {
    let dir = common::scratch("speech-follows");
    let mut app = common::app(&dir);
    with_films(&mut app, &dir, &[("a.mov", "Water the plants"), ("b.mov", "Zara likes good soil.")]);
    transcribe(&mut app);
    // (a: 0.5, 0.9 and 1.3 of 2.6 s; b begins there.)
    let at = |w: &str, t: u32| (w.to_string(), t);
    let all = timed(&mut app);
    let b = |t: u32| 260 + t;
    let want = [
        at("Water", 50),
        at("the", 90),
        at("plants", 130),
        at("Zara", b(50)),
        at("likes", b(90)),
        at("good", b(130)),
        at("soil.", b(170)),
    ];
    same_times(&all, &want);
    let clip = |app: &SpliceApp, track: i32, n: usize| {
        let mut c: Vec<_> = app.doc.project().clips.iter().filter(|c| c.track.signed() == track).collect();
        c.sort_by_key(|c| c.start);
        c[n].id.clone()
    };
    // Twice as fast, the first film's words are where they are heard then.
    let first = clip(&app, 1, 0);
    app.run(Command::SetSpeed(first, 2.0)).unwrap();
    same_times(&timed(&mut app)[..3], &[at("Water", 25), at("the", 45), at("plants", 65)]);
    undo(&mut app);
    // Its middle word cut out by the razor is gone, whatever the panel did.
    let sound = clip(&app, -1, 0);
    for t in [1.24, 0.84] {
        app.run(Command::Razor { id: clip(&app, 1, 0), at: secs(t), linked: true }).unwrap();
    }
    let _ = sound;
    app.run(Command::Delete { ids: vec![clip(&app, 1, 1)], ripple: false }).unwrap();
    assert_eq!(text(&mut app), "Water plants Zara likes good soil.");
    // A nest says what is in it, from where it is.
    let nested: Vec<_> =
        app.doc.project().clips.iter().filter(|c| c.start >= secs(2.5)).map(|c| c.id.clone()).collect();
    app.run(Command::Select(nested, SelectMode::Replace)).unwrap();
    app.run(Command::Nest("B".into())).unwrap();
    assert!(app.doc.project().media.iter().any(|m| m.nested_project.is_some()));
    same_times(&timed(&mut app)[2..4], &[at("Zara", b(50)), at("likes", b(90))]);
    // A picture without sound is no file that is still to be transcribed.
    let silent = dir.join("silent.mov");
    let picture = ["-f", "lavfi", "-i", "testsrc2=s=320x180:r=25:d=2", "-pix_fmt", "yuv420p"];
    splice_testmedia::ffmpeg(&[&picture[..], &[silent.to_str().unwrap()]].concat());
    app.run(Command::Import(vec![silent.clone()])).unwrap();
    common::wait_probes(&mut app);
    app.run(Command::OpenSource(common::media_id(&app, &silent))).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    assert!(app.said_when_found().missing.is_empty());
    // What is muted says nothing.
    app.run(Command::TrackMute(1, true)).unwrap();
    assert_eq!(text(&mut app), "");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_text_follows_a_speed_ramp_and_the_sound_of_a_multicam() {
    let dir = common::scratch("speech-ramp");
    let mut app = common::app(&dir);
    let ids = with_films(&mut app, &dir, &[("a.mov", "Water the plants 1 every morning. Zara")]);
    transcribe(&mut app);
    let plain = app.said_when_found().words.clone();
    let picture = app.doc.project().clips.iter().find(|c| c.track.signed() == 1).unwrap().clone();
    let keys = splice_model::edit::ramp::preset_ramp("speedUp", picture.duration.as_secs_f64()).unwrap();
    app.run(Command::SetRamp(picture.id.clone(), Some(keys))).unwrap();
    let ramped = app.said_when_found().words.clone();
    assert_eq!(ramped.len(), 6);
    assert!(ramped[5].from.abs_diff(plain[5].from) > 200, "{ramped:?}");
    // Each is where the clip plays that moment of the file.
    let clip = app.doc.project().clip(&picture.id).unwrap().clone();
    for (r, p) in ramped.iter().zip(&plain) {
        let at = secs(f64::from(r.from) / 1000.0) - clip.start;
        let plays = splice_model::edit::curves::source_delta(&clip, Time::ZERO, at) + clip.source_in;
        assert!((plays.as_secs_f64() - f64::from(p.from) / 1000.0).abs() < 0.045, "{r:?} {p:?} {plays:?}");
    }
    undo(&mut app);
    // Two cameras in one clip: what is said is the sound that is heard.
    let b = film(&dir, "b.mov", "Zara likes good soil.");
    app.run(Command::Import(vec![b.clone()])).unwrap();
    common::wait_probes(&mut app);
    let both = vec![ids[0].clone(), common::media_id(&app, &b)];
    let (sync, audio) = (splice_app::multicam::SyncBy::InPoints, splice_model::schema::AudioMode::Follow);
    app.run(Command::CreateMulticam { media: both, sync, audio, name: None }).unwrap();
    let multicam = app.doc.project().media.iter().find(|m| m.multicam.is_some()).unwrap().id.clone();
    let start = length(&app);
    app.run(Command::OpenSource(multicam)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Speech(Do::Transcribe { media: vec![], again: false })).unwrap();
    until_heard(&mut app);
    let after: Vec<_> = app.said_when_found().words.iter().skip(6).map(|w| (w.text.clone(), w.from)).collect();
    assert_eq!(after.len(), 6, "{after:?}");
    assert!((f64::from(after[0].1) / 1000.0 - start - 0.5).abs() < 0.02 && after[0].0 == "Water", "{after:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn one_voice_in_two_recordings_is_written_once() {
    let dir = common::scratch("speech-twice");
    let mut app = common::app(&dir);
    let ids = with_films(&mut app, &dir, &[("camera.mov", "Water the plants every morning.")]);
    // The recorder ran beside the camera and heard one word more.
    let f = film(&dir, "recorder.wav", "Water the plants every morning. Um,");
    app.run(Command::Import(vec![f.clone()])).unwrap();
    common::wait_probes(&mut app);
    let recorder = common::media_id(&app, &f);
    let args = json!({ "media": recorder.as_str(), "mode": "overwrite", "at": 0.0, "track": "A2" });
    call(&mut app, "add_clip", args);
    assert_eq!(app.doc.project().clips.len(), 3);
    transcribe(&mut app);
    assert_eq!(text(&mut app), "Water the plants every morning. Um,");
    let _ = ids;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fillers_repeats_and_pauses_go_after_a_look_at_the_list() {
    let talk = "Water the plants every morning. Water the plants every morning. Um, you_know, Zara likes 1.5 good soil. Um, ? 1 Zara";
    let Some((mut h, dir, _)) = gui("speech-lists", &[("talk.mov", talk)]) else { return };
    transcribe(h.state_mut());
    h.run_steps(4);
    let long = length(h.state());
    click(&mut h, Role::Button, "Clean up");
    click(&mut h, Role::Button, "Remove fillers…");
    h.run_steps(3);
    shoot(&mut h, "speech-6-fillers");
    // "you know" may be meant: it is listed and not ticked. The second "Um," is unticked by hand.
    assert!(h.query_by_label_contains("2 of 3 ticked").is_some());
    let second = h
        .get_all_by_role(Role::CheckBox)
        .rfind(|n| n.accesskit_node().label().is_some_and(|l| l.starts_with("Um, at")));
    second.expect("two of them").click();
    h.run_steps(2);
    assert!(h.query_by_label_contains("1 of 3 ticked").is_some());
    let depth = h.state().doc.editor.undo_depth();
    click(&mut h, Role::Button, "Remove");
    h.run_steps(2);
    let now = text(h.state_mut());
    assert_eq!(
        now,
        "Water the plants every morning. Water the plants every morning. you know, Zara likes good soil. Um, Zara"
    );
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1);
    click(&mut h, Role::Button, "Clean up");
    click(&mut h, Role::Button, "Remove repeats…");
    h.run_steps(3);
    shoot(&mut h, "speech-7-repeats");
    click(&mut h, Role::Button, "Remove");
    h.run_steps(2);
    assert_eq!(text(h.state_mut()), "Water the plants every morning. you know, Zara likes good soil. Um, Zara");
    in_sync(h.state().doc.project());
    // The pause of 1.6 s becomes half a second; the one with a noise in it stays.
    click(&mut h, Role::Button, "Clean up");
    click(&mut h, Role::Button, "Shorten pauses…");
    h.run_steps(3);
    shoot(&mut h, "speech-8-pauses");
    assert!(h.query_by_label_contains("1 of 2 ticked").is_some());
    let before = timed(h.state_mut());
    click(&mut h, Role::Button, "Shorten");
    h.run_steps(2);
    let after = timed(h.state_mut());
    let gap = |t: &[(String, u32)], w: &str| {
        let i = t.iter().position(|x| x.0 == w).unwrap();
        t[i].1 - t[i - 1].1
    };
    assert!(gap(&before, "good").abs_diff(190) <= 2 && gap(&after, "good").abs_diff(80) <= 4, "{after:?}");
    assert!(length(h.state()) < long - 3.2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_tick_that_makes_another_item_doubtful_says_so_and_unticks_nothing() {
    let Some((mut h, dir, _)) = gui("speech-ticks", &[("a.wav", "Water Um, the plants 2.4 Zara likes good soil.")])
    else {
        return;
    };
    // "Um," on A2 while "Zara" is said on A1, whose sync lock is off.
    let b = film(&dir, "b.wav", "4 Um, every morning.");
    h.state_mut().run(Command::Import(vec![b.clone()])).unwrap();
    common::wait_probes(h.state_mut());
    let id = common::media_id(h.state(), &b);
    call(h.state_mut(), "add_clip", json!({ "media": id.as_str(), "track": "A2", "mode": "overwrite", "at": 0.0 }));
    h.state_mut().run(Command::TrackSync(TrackRef::new(TrackKind::Audio, 1).unwrap(), false)).unwrap();
    transcribe(h.state_mut());
    click(&mut h, Role::Button, "Clean up");
    click(&mut h, Role::Button, "Remove fillers…");
    h.run_steps(3);
    let ticks = |h: &H| -> Vec<bool> {
        let rows = h.query_all_by_role(Role::CheckBox).map(|n| n.accesskit_node());
        let rows = rows.filter(|n| n.label().is_some_and(|l| l.starts_with("Um, at")));
        rows.map(|n| n.toggled() == Some(egui::accesskit::Toggled::True)).collect()
    };
    let tick = |h: &mut H, i: usize| {
        let named = |n: &egui_kittest::Node| n.accesskit_node().label().is_some_and(|l| l.starts_with("Um, at"));
        h.get_all_by_role(Role::CheckBox).filter(named).nth(i).expect("a row").click();
        h.run_steps(2);
    };
    let warned = |h: &H| h.query_by_label_contains("Look at what is ticked: Um,: “Zara” is said on A1").is_some();
    // Both together take "Zara": the one that would is left.
    assert_eq!(ticks(&h), [true, false]);
    tick(&mut h, 0);
    tick(&mut h, 1);
    assert_eq!((ticks(&h), warned(&h)), (vec![false, true], false), "by itself it harms nobody");
    tick(&mut h, 0);
    assert_eq!((ticks(&h), warned(&h)), (vec![true, true], true), "it stays ticked, and says why to look");
    shoot(&mut h, "speech-15-doubtful");
    tick(&mut h, 0);
    assert_eq!((ticks(&h), warned(&h)), (vec![false, true], false));
    click(&mut h, Role::Button, "Remove");
    h.run_steps(2);
    assert_eq!(text(h.state_mut()).matches("Um,").count(), 1);
    assert!(text(h.state_mut()).contains("Zara"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_selection_across_a_pause_takes_the_pause() {
    let talk = "Water the plants 1 ? ? ? 1 every morning.";
    let Some((mut h, dir, _)) = gui("speech-across", &[("talk.mov", talk)]) else { return };
    transcribe(h.state_mut());
    h.run_steps(4);
    let long = length(h.state());
    click_word(&mut h, 2, Modifiers::NONE);
    click_word(&mut h, 3, Modifiers::SHIFT);
    press(&mut h, Modifiers::NONE, Key::Delete);
    assert_eq!(text(h.state_mut()), "Water the morning.");
    assert!(long - length(h.state()) > 3.8, "{}", long - length(h.state()));
    in_sync(h.state().doc.project());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn captions_are_written_of_what_is_said_and_go_along_with_a_cut() {
    let talk = "Water the plants every morning. 1 Um, Zara likes good soil.";
    let Some((mut h, dir, _)) = gui("speech-captions", &[("talk.mov", talk)]) else { return };
    transcribe(h.state_mut());
    h.run_steps(3);
    let captions = |h: &H| -> Vec<(String, f64, f64)> {
        let mut c: Vec<_> = h.state().doc.project().captions.iter().flatten().cloned().collect();
        c.sort_by_key(|c| c.start);
        c.iter().map(|c| (c.text.clone(), c.start.as_secs_f64(), (c.start + c.duration).as_secs_f64())).collect()
    };
    h.state_mut().run(Command::AddCaption).unwrap();
    click(&mut h, Role::Button, "Captions…");
    h.run_steps(3);
    shoot(&mut h, "speech-9-captions");
    click(&mut h, Role::Button, "Write captions");
    h.run_steps(2);
    let c = captions(&h);
    let texts: Vec<&str> = c.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(
        texts,
        ["Water the plants every morning.", "Zara likes good soil."],
        "the one that was there is replaced"
    );
    assert!((c[0].1 - 0.5).abs() < 0.05 && c[0].2 >= 2.35, "{c:?}");
    // The pause between them is cut out: the second still begins with its words.
    let said = h.state_mut().said_when_found();
    let i = said.words.iter().position(|w| w.text == "Zara").unwrap();
    let cuts = said.cuts(std::slice::from_ref(&(4..i)), h.state().doc.project().frame_rate);
    let (ranges, about) = (cuts.iter().map(|g| (g.from, g.to)).collect(), said.lanes(std::iter::once(4..i)));
    h.state_mut().run(Command::Speech(Do::Cut { ranges, about })).unwrap();
    let zara = h.state_mut().said_when_found().words.iter().find(|w| w.text == "Zara").unwrap().from;
    let second = captions(&h)[1].1;
    assert!((second - f64::from(zara) / 1000.0).abs() < 0.05, "{second} {zara}");
    let bad = Shape { letters: 3, ..Default::default() };
    assert!(h.state_mut().run(Command::Speech(Do::Captions { shape: bad, replace: true, between: None })).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn words_of_the_source_are_put_into_the_sequence() {
    let talk = "Water the plants every morning. Zara likes good soil.";
    let Some((mut h, dir, ids)) = gui("speech-source", &[("talk.mov", talk)]) else { return };
    transcribe(h.state_mut());
    h.state_mut().run(Command::OpenSource(ids[0].clone())).unwrap();
    click(&mut h, Role::Button, "Source");
    h.run_steps(4);
    click_word(&mut h, 5, Modifiers::NONE);
    click_word(&mut h, 6, Modifiers::SHIFT);
    shoot(&mut h, "speech-10-source");
    click(&mut h, Role::Button, "Insert words");
    h.run_steps(2);
    assert_eq!(text(h.state_mut()), format!("Zara likes {talk}"));
    in_sync(h.state().doc.project());
    // In another order, as one step.
    let words = |from: f64, to: f64| Quote { media: ids[0].clone(), from: secs(from), to: secs(to) };
    let depth = h.state().doc.editor.undo_depth();
    let quotes = vec![words(3.25, 4.05), words(0.45, 0.85)];
    h.state_mut().run(Command::Speech(Do::Quotes { quotes, at: None })).unwrap();
    assert_eq!(text(h.state_mut()), format!("Zara likes {talk} good soil. Water"));
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Of a subclip the panel has its part, and the monitor, which runs in the file's time, goes to the word.
#[test]
fn a_subclip_in_the_source_monitor_goes_to_its_own_words() {
    let talk = "Water the plants every morning. Zara likes good soil.";
    let Some((mut h, dir, ids)) = gui("speech-subclip", &[("talk.mov", talk)]) else { return };
    transcribe(h.state_mut());
    let part = |from: f64, to: f64| (secs(from), secs(to));
    let a = h.state_mut();
    a.edit(|p, c, _| {
        let s = Subclip {
            of: ids[0].clone(),
            range: part(1.2, 3.3),
            name: Some("Part".into()),
            restricted: true,
            bin: None,
        };
        add_subclip(p, "part".into(), &s, c)
    })
    .unwrap();
    a.run(Command::OpenSource("part".into())).unwrap();
    click(&mut h, Role::Button, "Source");
    h.run_steps(4);
    // "plants every morning. Zara likes": the fourth is Zara, 2.5 s into the file.
    click_word(&mut h, 3, Modifiers::NONE);
    h.run_steps(2);
    assert!((h.state().source.position().as_secs_f64() - 2.5).abs() < 0.03, "{:?}", h.state().source.position());
    shoot(&mut h, "speech-11-subclip");
    // The word that is under the playhead now is the one that goes in.
    click(&mut h, Role::Button, "Append words");
    h.run_steps(2);
    assert_eq!(text(h.state_mut()), format!("{talk} Zara"));
    // Other edges, other words, at once.
    h.state_mut()
        .edit(|p, c, _| {
            change_subclip(p, "part", &SubclipPatch { range: Some(part(0.4, 3.3)), ..Default::default() }, c)
        })
        .unwrap();
    h.run_steps(4);
    click_word(&mut h, 0, Modifiers::NONE);
    h.run_steps(2);
    assert!((h.state().source.position().as_secs_f64() - 0.5).abs() < 0.03, "{:?}", h.state().source.position());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_locked_track_keeps_its_words_and_a_model_is_asked_for_once() {
    let Some((mut h, dir, _)) = gui("speech-model", &[("talk.mov", "Water the plants")]) else { return };
    // Without a model there is a question, and nothing is fetched.
    let (listener, asked) = nobody_answers();
    h.state_mut().speech.hears = None;
    h.state_mut().speech.fetches_from = Some(listener);
    click(&mut h, Role::Button, "Transcribe");
    h.run_steps(5);
    shoot(&mut h, "speech-11-model");
    assert!(h.query_by_label_contains("huggingface.co/ggerganov/whisper.cpp: 190 MB").is_some());
    assert!(!h.state().speech.busy() && asked.load(Ordering::Relaxed) == 0, "only once the user says so");
    let e = h.state_mut().run(Command::Speech(Do::UseFile(dir.join("talk.mov")))).unwrap_err();
    assert!(e.contains("not one of the speech models Splice accepts"), "{e}");
    assert!(h.state().prefs.speech.file.is_none());
    click(&mut h, Role::Button, "Fetch “English”");
    step_until(&mut h, "the refusal", |a| !a.speech.busy());
    h.run_steps(2);
    assert_eq!(asked.load(Ordering::Relaxed), 1);
    let said = h.state().status.clone().expect("it is said").text;
    assert!(said.contains("did not give the model (404)"), "{said}");
    hears_tones(h.state_mut());
    click(&mut h, Role::Button, "Close");
    transcribe(h.state_mut());
    h.state_mut().run(Command::TrackLock(TrackRef::new(TrackKind::Audio, 1).unwrap(), true)).unwrap();
    h.run_steps(3);
    click_word(&mut h, 1, Modifiers::NONE);
    press(&mut h, Modifiers::NONE, Key::Delete);
    assert_eq!(text(h.state_mut()), "Water the plants");
    assert!(h.state().status.clone().unwrap().text.contains("A1 is locked"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Something that hears nothing, and takes its time over it: until it is told to stop, or longer.
struct Slow {
    at_work: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// How long it goes on after it was told to stop.
    after: Duration,
}

impl splice_speech::Recogniser for Slow {
    fn hear(
        &mut self,
        _: &[f32],
        _: Option<&str>,
        stop: &std::sync::atomic::AtomicBool,
    ) -> Result<splice_speech::Heard, splice_speech::Error> {
        self.at_work.store(true, Ordering::Relaxed);
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(self.after);
        self.at_work.store(false, Ordering::Relaxed);
        Err(splice_speech::Error::Stopped)
    }
}

/// Quits while it listens; whether that was over by then, and how long quitting took.
fn quits(name: &str, after: Duration) -> (bool, Duration) {
    let dir = common::scratch(name);
    let mut app = common::app(&dir);
    with_films(&mut app, &dir, &[("talk.wav", "Water the plants")]);
    let at_work = std::sync::Arc::<std::sync::atomic::AtomicBool>::default();
    let flag = at_work.clone();
    app.speech.hears = Some(std::sync::Arc::new(move |_: &Path, _: &std::sync::atomic::AtomicBool| {
        Ok(Box::new(Slow { at_work: flag.clone(), after }) as Box<dyn splice_speech::Recogniser>)
    }));
    app.run(Command::Speech(Do::Transcribe { media: vec![], again: false })).unwrap();
    while !at_work.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(1));
    }
    let began = Instant::now();
    app.on_exit();
    let over = (!at_work.load(Ordering::Relaxed), began.elapsed());
    let _ = std::fs::remove_dir_all(&dir);
    over
}

#[test]
fn quitting_waits_until_nothing_listens_any_more_but_not_for_ever() {
    // Whisper is C++, which must not be at work while the program takes down what it uses.
    let (over, took) = quits("speech-quit", Duration::from_millis(300));
    assert!(over && took >= Duration::from_millis(300), "{over} {took:?}");
    let (over, took) = quits("speech-quit-long", Duration::from_secs(9));
    assert!(!over && took < Duration::from_secs(7), "{over} {took:?}");
}

/// Hears the first file, and listens to the next one until it is told to stop.
struct FirstOnly {
    first: Option<common::speech::Tones>,
    next: Slow,
}

impl splice_speech::Recogniser for FirstOnly {
    fn hear(
        &mut self,
        sound: &[f32],
        language: Option<&str>,
        stop: &std::sync::atomic::AtomicBool,
    ) -> Result<splice_speech::Heard, splice_speech::Error> {
        match self.first.take() {
            Some(mut tones) => tones.hear(sound, language, stop),
            None => self.next.hear(sound, language, stop),
        }
    }
}

#[test]
fn what_is_finished_and_not_yet_shown_is_kept_when_it_is_cancelled_or_closed() {
    for close in [false, true] {
        let dir = common::scratch(&format!("speech-finished-{close}"));
        let mut app = common::app(&dir);
        with_films(&mut app, &dir, &[("a.wav", "Water the plants"), ("b.wav", "Zara likes")]);
        let at_work = std::sync::Arc::<std::sync::atomic::AtomicBool>::default();
        let flag = at_work.clone();
        app.speech.hears = Some(std::sync::Arc::new(move |_: &Path, _: &std::sync::atomic::AtomicBool| {
            let next = Slow { at_work: flag.clone(), after: Duration::ZERO };
            let first = Some(common::speech::Tones(Default::default()));
            Ok(Box::new(FirstOnly { first, next }) as Box<dyn splice_speech::Recogniser>)
        }));
        app.run(Command::Speech(Do::Transcribe { media: vec![], again: false })).unwrap();
        // (No frame is drawn meanwhile, so nothing is taken in.)
        while !at_work.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
        if !close {
            app.run(Command::Speech(Do::Cancel)).unwrap();
            assert!(app.status.clone().unwrap().text.contains("is kept") && !app.speech.busy());
            assert_eq!(text(&mut app), "Water the plants");
        }
        app.on_exit();
        let mut app = common::app(&dir);
        app.run(Command::Import(vec![dir.join("a.wav")])).unwrap();
        common::wait_probes(&mut app);
        app.run(Command::OpenSource(common::media_id(&app, &dir.join("a.wav")))).unwrap();
        app.run(Command::Place(PlaceMode::Append)).unwrap();
        assert_eq!(text(&mut app), "Water the plants", "closed: {close}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Hears "Water", and somebody writes the file anew meanwhile.
struct Meanwhile(PathBuf);

impl splice_speech::Recogniser for Meanwhile {
    fn hear(
        &mut self,
        _: &[f32],
        _: Option<&str>,
        _: &std::sync::atomic::AtomicBool,
    ) -> Result<splice_speech::Heard, splice_speech::Error> {
        let mut sound = std::fs::read(&self.0).unwrap();
        let middle = sound.len() / 2;
        sound[middle] ^= 1;
        std::fs::write(&self.0, sound).unwrap();
        let word = splice_speech::HeardWord { from: 0.5, to: 0.8, text: "Water".into(), confidence: 0.9, glued: false };
        Ok(splice_speech::Heard { language: None, words: vec![word] })
    }
}

#[test]
fn a_file_that_is_written_anew_while_it_is_listened_to_gets_no_transcript() {
    let dir = common::scratch("speech-meanwhile");
    let mut app = common::app(&dir);
    with_films(&mut app, &dir, &[("a.wav", "Water the plants")]);
    let file = dir.join("a.wav");
    app.speech.hears = Some(std::sync::Arc::new(move |_: &Path, _: &std::sync::atomic::AtomicBool| {
        Ok(Box::new(Meanwhile(file.clone())) as Box<dyn splice_speech::Recogniser>)
    }));
    transcribe(&mut app);
    let said = app.status.clone().unwrap().text;
    assert!(said.contains("changed while it was listened to. Transcribe it again"), "{said}");
    assert_eq!(text(&mut app), "");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_windows_correct_a_word_each_and_both_show_and_keep_them() {
    let dir = common::scratch("speech-windows");
    let mut a = common::app(&dir);
    let ids = with_films(&mut a, &dir, &[("a.wav", "Water the plants every morning.")]);
    transcribe(&mut a);
    a.on_exit();
    let open = |_: ()| {
        let mut app = common::app(&dir);
        app.run(Command::Import(vec![dir.join("a.wav")])).unwrap();
        common::wait_probes(&mut app);
        app.run(Command::OpenSource(common::media_id(&app, &dir.join("a.wav")))).unwrap();
        app.run(Command::Place(PlaceMode::Append)).unwrap();
        app
    };
    let mut b = open(());
    assert_eq!(text(&mut b), "Water the plants every morning.");
    call(&mut a, "correct_word", json!({ "word": "Water", "write": "Walter" }));
    a.on_exit();
    call(&mut b, "correct_word", json!({ "word": "plants", "write": "planks" }));
    b.on_exit();
    assert_eq!(text(&mut open(())), "Walter the planks every morning.");
    // The second window shows the first one's too, once its own is kept.
    let until = Instant::now() + Duration::from_secs(20);
    while text(&mut b) != "Walter the planks every morning." {
        assert!(Instant::now() < until, "{}", text(&mut b));
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = (ids, std::fs::remove_dir_all(&dir));
}

#[test]
fn transcripts_are_deleted_by_the_user_after_a_question() {
    let films = [("a.mov", "Water the plants"), ("b.mov", "Zara likes good soil.")];
    let Some((mut h, dir, ids)) = gui("speech-delete", &films) else { return };
    transcribe(h.state_mut());
    let kept = |dir: &Path| -> Vec<String> {
        let all = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
        let mut found: Vec<String> = Vec::new();
        for p in all {
            found.extend(if p.is_dir() { kept_in(&p) } else { Vec::new() });
        }
        found
    };
    fn kept_in(dir: &Path) -> Vec<String> {
        let own = dir.file_name().is_some_and(|n| n == "transcripts");
        let all: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
        let files = all.iter().filter(|p| own && p.extension().is_some_and(|e| e == "json"));
        let mut out: Vec<String> = files.map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        all.iter().filter(|p| p.is_dir()).for_each(|p| out.extend(kept_in(p)));
        out
    }
    let until = Instant::now() + Duration::from_secs(20);
    while kept(&dir).len() != 3 {
        assert!(Instant::now() < until, "two and the list of places: {:?}", kept(&dir));
        std::thread::sleep(Duration::from_millis(5));
    }
    h.state_mut().run(Command::OpenSource(ids[0].clone())).unwrap();
    click(&mut h, Role::Button, "Source");
    h.run_steps(3);
    click(&mut h, Role::Button, "More");
    click(&mut h, Role::Button, "Delete this transcript…");
    h.run_steps(3);
    assert!(h.query_by_label("Delete the transcript of a.mov?").is_some());
    shoot(&mut h, "speech-12-delete");
    assert_eq!(kept(&dir).len(), 3, "not before the answer");
    click(&mut h, Role::Button, "Delete");
    let shows = |h: &mut Harness<'_, SpliceApp>, want: &str| {
        let until = Instant::now() + Duration::from_secs(20);
        while text(h.state_mut()) != want {
            assert!(Instant::now() < until, "not yet {want:?}: {:?}", text(h.state_mut()));
            h.step();
        }
    };
    shows(&mut h, "Zara likes good soil.");
    assert_eq!(kept(&dir).len(), 2);
    h.run_steps(3);
    assert!(h.query_by_label("This clip has no transcript yet.").is_some());
    click(&mut h, Role::Button, "More");
    click(&mut h, Role::Button, "Delete all transcripts…");
    h.run_steps(3);
    assert!(h.query_by_label_contains("Delete the one transcript on this computer").is_some());
    click(&mut h, Role::Button, "Delete");
    shows(&mut h, "");
    assert!(kept(&dir).is_empty());
    // The window for the model begins with the one in use.
    h.state_mut().prefs.speech.model = "quick".into();
    click(&mut h, Role::Button, "More");
    click(&mut h, Role::Button, "Speech model and language…");
    h.run_steps(3);
    assert!(h.query_by_label("Fetch “Quick”").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_fetch_leaves_the_model_that_was_chosen() {
    let dir = common::scratch("speech-own-model");
    let mut app = common::app(&dir);
    with_films(&mut app, &dir, &[("a.wav", "Water the plants")]);
    let (listener, asked) = nobody_answers();
    app.speech.fetches_from = Some(listener);
    let mine = dir.join("ggml-mine.bin");
    app.prefs.speech.file = Some(mine.clone());
    let fetch = tools::named("get_speech_model").unwrap();
    assert!(matches!(tools::run(&mut app, fetch, &json!({ "model": "quick" })), Ok(Did::Measuring(_))));
    until_heard(&mut app);
    assert_eq!((asked.load(Ordering::Relaxed), app.prefs.speech.file.clone()), (1, Some(mine)));
    assert!(app.run(Command::Speech(Do::Use("quick"))).unwrap_err().contains("not there yet"));
    // A file as long as one of the list is looked at whole before it is taken.
    let bad = dir.join("ggml-tiny-q5_1.bin");
    std::fs::File::create(&bad).unwrap().set_len(32_152_673).unwrap();
    app.run(Command::Speech(Do::UseFile(bad.clone()))).unwrap();
    until_heard(&mut app);
    assert!(app.status.clone().unwrap().text.contains("damaged or was changed"), "{:?}", app.status);
    assert_ne!(app.prefs.speech.file, Some(bad));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A server that has nothing; how often it was asked.
fn nobody_answers() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read as _, Write as _};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (at, n) = (
        format!("http://{}/model", l.local_addr().unwrap()),
        std::sync::Arc::<std::sync::atomic::AtomicUsize>::default(),
    );
    let asked = n.clone();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let mut b = [0u8; 4096];
            let got = s.read(&mut b).unwrap_or(0);
            asked.fetch_add(usize::from(b[..got].starts_with(b"GET /model")), Ordering::Relaxed);
            let _ = s.write_all(b"HTTP/1.1 404 No\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        }
    });
    (at, n)
}

fn try_call(app: &mut SpliceApp, name: &str, args: &Value) -> Result<Value, String> {
    let tool = tools::named(name).unwrap_or_else(|| panic!("no tool {name}"));
    let args = tools::checked(tool, args)?;
    assert!(!(tool.says)(app.doc.project(), &args).is_empty());
    match tools::run(app, tool, &args)? {
        Did::Said(t) => Ok(serde_json::from_str(&t).unwrap_or(Value::String(t))),
        Did::Measuring(_) => {
            until_heard(app);
            Ok(Value::Null)
        }
        _ => panic!("{name}"),
    }
}

fn call(app: &mut SpliceApp, name: &str, args: Value) -> Value {
    try_call(app, name, &args).unwrap_or_else(|e| panic!("{name} {args}: {e}"))
}

#[test]
fn the_assistant_reads_finds_cuts_and_builds_with_words() {
    let dir = common::scratch("speech-tools");
    let mut app = common::app(&dir);
    let talk = "Water the plants every morning. Water the plants every morning. Um, you_know, Zara likes 1.5 good soil. 1.5 ? 0.5 Zara";
    let ids = with_films(&mut app, &dir, &[("talk.mov", talk)]);
    let e = try_call(&mut app, "read_transcript", &json!({})).unwrap_err();
    assert!(e.contains("Transcribe it first"), "{e}");
    // Without a model it is told to ask for one, and no window is left for the user to wonder at.
    app.speech.hears = None;
    let e = try_call(&mut app, "transcribe", &json!({})).unwrap_err();
    assert!(e.contains("get_speech_model"), "{e}");
    assert_eq!(app.speech.open_window(), None::<Window>);
    let fetch = tools::named("get_speech_model").unwrap();
    assert_eq!(fetch.kind, tools::Kind::Files, "the user is asked every time");
    let asks = tools::question(app.doc.project(), fetch, &json!({ "model": "english" })).unwrap();
    assert!(asks.contains("190 MB from huggingface.co"), "{asks}");
    hears_tones(&mut app);
    call(&mut app, "transcribe", json!({}));

    let t = call(&mut app, "read_transcript", json!({}))["transcript"].as_str().unwrap().to_string();
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(lines[0], "0.50-2.40 Water the plants every morning.");
    assert_eq!(lines.len(), 5, "{t}");
    let t = call(&mut app, "read_transcript", json!({ "from": 0.6, "to": 1.0, "word_times": true }));
    assert!(t["transcript"].as_str().unwrap().contains("the(0.90-1.20)"), "{t}");
    let f = call(&mut app, "find_words", json!({ "words": "plants every" }));
    assert_eq!((f["times"].as_u64(), f["found"][1]["from"].as_f64()), (Some(2), Some(3.3)), "{f}");
    // Said twice, a phrase needs its time.
    let cut = |app: &mut SpliceApp, c: Value| try_call(app, "cut_words", &json!({ "cuts": [c] }));
    let e = cut(&mut app, json!({ "words": "plants every" })).unwrap_err();
    assert!(e.contains("2 times, at 1.3, 3.3 s"), "{e}");
    assert!(cut(&mut app, json!({ "words": "good plants" })).unwrap_err().contains("not said"));
    assert!(cut(&mut app, json!({ "from": 40.0, "to": 50.0 })).is_err() && cut(&mut app, json!({})).is_err());

    let before = app.doc.project().clone();
    let list = call(&mut app, "remove_fillers", json!({ "repeats": true, "only_list": true }));
    assert!(
        list["about"].as_str().unwrap().starts_with("These would go: 0.48-2.48 “Water the plants every morning.”; "),
        "{list}"
    );
    assert!(ValidProject::ptr_eq(&before, app.doc.project()));
    let went = call(&mut app, "remove_fillers", json!({ "repeats": true }));
    let about = went["about"].as_str().unwrap();
    assert!(
        about.contains("Um,") && about.contains("Left for you to judge") && about.contains("*you know,*"),
        "{went}"
    );
    assert_eq!(text(&mut app), "Water the plants every morning. you know, Zara likes good soil. Zara");
    cut(&mut app, json!({ "words": "you know" })).unwrap();
    assert_eq!(text(&mut app), "Water the plants every morning. Zara likes good soil. Zara");
    let p = call(&mut app, "shorten_pauses", json!({ "longer_than": 1.0, "to": 0.4 }));
    let about = p["about"].as_str().unwrap();
    assert!(about.contains("Shortened 1 pause.") && about.contains("1 stay"), "{p}");
    assert!(about.contains("something is heard in it"), "{p}");
    in_sync(app.doc.project());

    call(&mut app, "correct_word", json!({ "word": "Zara", "write": "Sarah", "near": 2.5 }));
    assert_eq!(text(&mut app), "Water the plants every morning. Sarah likes good soil. Zara");
    call(&mut app, "correct_word", json!({ "word": "soil", "write": "earth" }));
    call(&mut app, "captions_from_speech", json!({ "letters": 20 }));
    let first = app.doc.project().captions.iter().flatten().min_by_key(|c| c.start).unwrap().text.clone();
    assert_eq!(first, "Water the plants\nevery morning.");
    let quotes = json!({ "quotes": [
        { "media": ids[0].as_str(), "words": "good earth" },
        { "media": ids[0].as_str(), "words": "water the plants", "near": 3.0 },
    ] });
    let long = length(&app);
    call(&mut app, "add_quotes", quotes);
    assert_eq!(
        text(&mut app),
        "Water the plants every morning. Sarah likes good earth. Zara good earth. Water the plants"
    );
    assert!((length(&app) - long - 2.2).abs() < 0.3, "{}", length(&app) - long);
    let _ = std::fs::remove_dir_all(&dir);
}
