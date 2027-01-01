//! Recording a voice-over, in a room of its own: what the program's output plays is heard by the
//! microphone, each with a delay as real devices have. So a recording has to lie, to the
//! millisecond, on the very sound that was playing.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, shoot, step_until};
use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;
use splice_app::commands::{Command, SoundTarget};
use splice_app::keymap::Action;
use splice_app::sound::MixAudio;
use splice_app::together::Do as Together;
use splice_app::voice::Do;
use splice_audio::Error;
use splice_audio::realtime::{Callback, Device};
use splice_audio::record::{Capture, Input};
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::Clip;
use splice_model::{FrameRate, Time};

const R: f64 = 48e3;
const PERIOD: usize = 480;
/// How long after it is handed over the loudspeaker sounds, and the microphone's buffers come.
const OUT: Duration = Duration::from_millis(40);
const IN: Duration = Duration::from_millis(25);

/// What the loudspeaker plays: from when, and the samples.
#[derive(Default)]
struct Air(Mutex<(Option<Instant>, Vec<f32>)>);

impl Air {
    fn at(&self, from: Instant, frames: usize) -> Vec<f32> {
        let g = self.0.lock().unwrap();
        let Some(began) = g.0 else { return vec![0.0; frames] };
        let first = if from > began { (from - began).as_secs_f64() } else { -(began - from).as_secs_f64() };
        let first = (first * R).round() as i64;
        let at = |n: i64| usize::try_from(n).ok().and_then(|n| g.1.get(n)).copied().unwrap_or(0.0);
        (0..frames as i64).map(|i| at(first + i)).collect()
    }
}

fn long(frames: usize) -> Duration {
    Duration::from_secs_f64(frames as f64 / R)
}

fn wait(until: Instant) {
    std::thread::sleep(until.saturating_duration_since(Instant::now()));
}

struct Speaker(Arc<Air>, Arc<AtomicBool>, Option<JoinHandle<()>>);

impl Device for Speaker {
    fn name(&self) -> String {
        "Test loudspeaker".into()
    }
    fn rate(&self) -> u32 {
        48_000
    }
    fn channels(&self) -> usize {
        2
    }
    fn start(&mut self, mut callback: Callback) -> Result<(), Error> {
        let (air, stop) = (self.0.clone(), self.1.clone());
        self.2 = Some(std::thread::spawn(move || {
            let start = Instant::now();
            *air.0.lock().unwrap() = (Some(start + OUT), Vec::new());
            let mut buf = vec![0f32; PERIOD * 2];
            let mut n = 0;
            while !stop.load(Ordering::Relaxed) {
                let sounds = start + long(n * PERIOD) + OUT;
                callback.fill(&mut buf, sounds.saturating_duration_since(Instant::now()));
                air.0.lock().unwrap().1.extend(buf.iter().step_by(2));
                n += 1;
                wait(start + long(n * PERIOD));
            }
        }));
        Ok(())
    }
    fn stop(&mut self) {
        self.1.store(true, Ordering::Relaxed);
        if let Some(t) = self.2.take() {
            let _ = t.join();
        }
    }
}

struct Mic {
    air: Arc<Air>,
    /// Goes away when this is set.
    pulled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Input for Mic {
    fn name(&self) -> String {
        "Test microphone".into()
    }
    fn rate(&self) -> u32 {
        48_000
    }
    fn channels(&self) -> usize {
        1
    }
    fn start(&mut self, mut capture: Capture) -> Result<(), Error> {
        let (air, stop, pulled) = (self.air.clone(), self.stop.clone(), self.pulled.clone());
        self.thread = Some(std::thread::spawn(move || {
            // (It takes a moment to begin, as devices do.)
            let start = Instant::now() + Duration::from_millis(120);
            for n in 0.. {
                let first = start + long(n * PERIOD);
                wait(first + long(PERIOD) + IN);
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                if pulled.load(Ordering::Relaxed) {
                    return capture.reporter().gone();
                }
                let heard = air.at(first, PERIOD);
                capture.push(PERIOD, |i| heard[i], first.elapsed());
            }
        }));
        Ok(())
    }
    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

type H = Harness<'static, SpliceApp>;

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn secs(t: f64) -> Time {
    Time::from_secs_f64(t).unwrap()
}

/// A saved project of `seconds` of noise on A1, played in a room with a microphone; the noise,
/// and what pulls the microphone's plug.
fn room(name: &str, seconds: u32) -> Option<(H, PathBuf, Vec<f32>, Arc<AtomicBool>)> {
    let dir = common::scratch(name);
    let (mut app, rs) = gpu_app(&dir)?;
    let air = Arc::new(Air::default());
    let out = air.clone();
    app.program.audio = Box::new(MixAudio::new(
        Default::default(),
        Box::new(move |_| Ok(Box::new(Speaker(out.clone(), Default::default(), None)) as Box<dyn Device>)),
    ));
    let pulled = Arc::new(AtomicBool::new(false));
    let plug = pulled.clone();
    app.voice.open = Box::new(move |_| {
        let (air, pulled) = (air.clone(), plug.clone());
        Ok(Box::new(Mic { air, pulled, stop: Default::default(), thread: None }) as Box<dyn Input>)
    });
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Voice".into(), width: 640, height: 360, rate }).unwrap();
    let file = dir.join("noise.wav");
    let src = format!("anoisesrc=r=48000:a=0.4:seed=7:d={seconds}");
    splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", &src, "-ac", "1", "-c:a", "pcm_f32le", file.to_str().unwrap()]);
    app.run(Command::Import(vec![file.clone()])).unwrap();
    common::wait_probes(&mut app);
    app.run(Command::OpenSource(common::media_id(&app, &file))).unwrap();
    app.run(Command::SetTargets { picture: None, sound: SoundTarget::Track(1) }).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::SaveAs(dir.join("project.splice"))).unwrap();
    common::settle(&mut app);
    let noise = wav(&file);
    let mut h = harness(app, Some(rs), [1600.0, 900.0]);
    h.step();
    Some((h, dir, noise, pulled))
}

fn wav(file: &Path) -> Vec<f32> {
    let raw =
        splice_testmedia::ffmpeg_output(&["-v", "error", "-i", file.to_str().unwrap(), "-ac", "1", "-f", "f32le", "-"]);
    raw.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

/// How many samples later than `noise` (on the timeline from 0) the clip sounds, by the best match
/// of a second of it from `at` seconds on.
fn later(clip: &Clip, file: &[f32], noise: &[f32], at: f64) -> i64 {
    let n = |t: f64| (t * R).round() as i64;
    let first = n(clip.source_in.as_secs_f64() + at - clip.start.as_secs_f64());
    let mut best = (0.0, i64::MAX);
    for lag in -4800..=4800i64 {
        let sum: f64 = (0..24_000)
            .step_by(3)
            .map(|i| f64::from(file[(first + i + lag) as usize]) * f64::from(noise[(n(at) + i) as usize]))
            .sum();
        if sum > best.0 {
            best = (sum, lag);
        }
    }
    best.1
}

fn status(h: &H) -> String {
    h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
}

fn run_for(h: &mut H, seconds: f64) {
    let t = Instant::now();
    while t.elapsed().as_secs_f64() < seconds {
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn click(h: &mut H, label: &str) {
    for _ in 0..10 {
        if h.query_by_role_and_label(Role::Button, label).is_some() {
            break;
        }
        h.step();
    }
    h.get_by_role_and_label(Role::Button, label).click();
    h.step();
    h.step();
}

#[test]
fn what_is_said_with_the_sequence_lies_on_it_to_the_millisecond() {
    let _serial = serial();
    let Some((mut h, dir, noise, _)) = room("voice-place", 12) else { return };
    std::fs::write(dir.join("Voice-over 1.wav"), b"somebody's").unwrap();
    let before = h.state().doc.project().clone();
    h.state_mut().run(Command::Seek(secs(1.0))).unwrap();
    h.state_mut().run(Command::Voice(Do::Show(true))).unwrap();
    (0..4).for_each(|_| h.step());
    shoot(&mut h, "voice-01-window");
    // By the button; the count-in is the window's 3 s.
    let t = Instant::now();
    click(&mut h, "Record");
    run_for(&mut h, 0.6);
    assert!(!h.state().voice.rolling() && h.state().transport.rate == 0.0, "still counting");
    shoot(&mut h, "voice-02-count-in");
    step_until(&mut h, "the count-in", |a| a.voice.rolling());
    assert!((3.0..4.5).contains(&t.elapsed().as_secs_f64()), "{:?}", t.elapsed());
    let rolled = Instant::now();
    run_for(&mut h, 3.0);
    shoot(&mut h, "voice-03-recording");
    click(&mut h, "Stop");
    let said = rolled.elapsed().as_secs_f64();
    step_until(&mut h, "the clip", |a| !a.voice.recording());
    println!("{}", status(&h));
    assert_eq!(status(&h), "Voice-over 2.wav is on A4.");
    let p = h.state().doc.project().clone();
    let clip = p.clips.iter().find(|c| c.track.signed() == -4).expect("on a new track").as_ref().clone();
    let item = p.media_of(&clip).unwrap();
    assert_eq!(item.src, dir.join("Voice-over 2.wav").to_string_lossy());
    assert_eq!(clip.start, secs(1.0), "it begins where the playhead was");
    let (from, long) = (clip.source_in.as_secs_f64(), clip.duration.as_secs_f64());
    println!("{from:.3} s into the file, {long:.2} s long");
    assert!((2.9..3.6).contains(&from), "the count-in is before it");
    assert!((said..said + 0.8).contains(&long), "{said} s were said");
    let file = wav(&dir.join("Voice-over 2.wav"));
    let lag = later(&clip, &file, &noise, 2.0);
    println!("{:.2} ms from the sound it was said with", lag as f64 / 48.0);
    assert!(lag.abs() <= 96, "{lag} samples: over 2 ms");
    assert_eq!(std::fs::read(dir.join("Voice-over 1.wav")).unwrap(), b"somebody's");
    // One step.
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert_eq!(**h.state().doc.project(), *before);
}

#[test]
fn it_goes_on_past_the_end_and_ends_when_playback_is_stopped_or_the_device_goes() {
    let _serial = serial();
    let Some((mut h, dir, noise, pulled)) = room("voice-ends", 3) else { return };
    // On A1, which has a clip there: a new track. Past the end of the sequence.
    h.state_mut().run(Command::Seek(secs(1.0))).unwrap();
    h.state_mut().run(Command::Voice(Do::Record { count_in: 0.0, track: Some(1) })).unwrap();
    let e = h.state_mut().run(Command::Voice(Do::Record { count_in: 0.0, track: None })).unwrap_err();
    assert_eq!(e, "A voice-over is being recorded already.");
    step_until(&mut h, "the start", |a| a.voice.rolling());
    step_until(&mut h, "the end of the sequence", |a| a.voice.rolling() && a.transport.rate == 0.0);
    run_for(&mut h, 1.0);
    h.state_mut().run(Command::Voice(Do::Stop)).unwrap();
    step_until(&mut h, "the clip", |a| !a.voice.recording());
    assert_eq!(status(&h), "Voice-over 1.wav is on A4, a new track: A1 is locked or has clips there.");
    let clip_on =
        |h: &H, n: i32| h.state().doc.project().clips.iter().find(|c| c.track.signed() == n).unwrap().as_ref().clone();
    let clip = clip_on(&h, -4);
    println!("{} s from {} s", clip.duration.as_secs_f64(), clip.start.as_secs_f64());
    assert!(clip.end() > secs(3.9), "goes on past the 3 s there are");
    let lag = later(&clip, &wav(&dir.join("Voice-over 1.wav")), &noise, 1.5);
    assert!(lag.abs() <= 96, "{lag} samples");
    // Playback stopped, as with the space bar. (A project that others work in goes on being shared
    // until then: what they did last could not come in.)
    h.state_mut().run(Command::Together(Together::Share)).unwrap();
    h.state_mut().run(Command::Seek(secs(0.0))).unwrap();
    h.state_mut().run(Command::Voice(Do::Record { count_in: 0.0, track: Some(2) })).unwrap();
    step_until(&mut h, "the start", |a| a.voice.rolling());
    run_for(&mut h, 1.0);
    let e = h.state_mut().run(Command::Together(Together::Leave)).unwrap_err();
    assert_eq!(e, "A voice-over is being recorded. Stop it first.");
    assert!(h.state().together.at.is_some());
    h.state_mut().stop_program();
    step_until(&mut h, "the clip", |a| !a.voice.recording());
    assert_eq!(status(&h), "Voice-over 2.wav is on A2.");
    h.state_mut().run(Command::Together(Together::Leave)).unwrap();
    assert_eq!(clip_on(&h, -2).start, Time::ZERO);
    // The plug pulled: what was said until then is there, and it is said.
    h.state_mut().run(Command::Seek(secs(0.0))).unwrap();
    h.state_mut().run(Command::Voice(Do::Record { count_in: 0.2, track: Some(3) })).unwrap();
    step_until(&mut h, "the start", |a| a.voice.rolling());
    run_for(&mut h, 1.2);
    pulled.store(true, Ordering::Relaxed);
    step_until(&mut h, "the clip", |a| !a.voice.recording());
    assert_eq!(status(&h), "Voice-over 3.wav is on A3. It ended early: the input device went away.");
    let clip = clip_on(&h, -3);
    assert!(clip.duration > secs(0.8), "{:?}", clip.duration);
    assert_eq!(h.state().transport.rate, 0.0);
}

#[test]
fn a_recording_that_cannot_be_made_is_refused_and_leaves_no_file() {
    let _serial = serial();
    let Some((mut h, dir, _, _)) = room("voice-refused", 3) else { return };
    let voice = |h: &mut H, d: Do| h.state_mut().run(Command::Voice(d));
    let record = |count_in, track| Do::Record { count_in, track };
    assert_eq!(voice(&mut h, record(11.0, None)).unwrap_err(), "The count-in is 0 to 10 s.");
    assert_eq!(voice(&mut h, record(0.0, Some(9))).unwrap_err(), "The sound tracks are A1 to A3.");
    voice(&mut h, Do::Folder(Some(dir.join("nowhere")))).unwrap();
    assert!(voice(&mut h, record(0.0, None)).unwrap_err().starts_with("No recording can be written in the folder"));
    let chosen = dir.join("takes");
    std::fs::create_dir(&chosen).unwrap();
    voice(&mut h, Do::Folder(Some(chosen.clone()))).unwrap();
    // Stopped in the count-in: nothing is left.
    voice(&mut h, record(10.0, None)).unwrap();
    run_for(&mut h, 0.4);
    assert_eq!(std::fs::read_dir(&chosen).unwrap().count(), 1);
    voice(&mut h, Do::Stop).unwrap();
    assert_eq!(status(&h), "Nothing was recorded.");
    assert_eq!(std::fs::read_dir(&chosen).unwrap().count(), 0);
    h.state_mut().voice.open = Box::new(|_| Err("There is no sound input device.".into()));
    assert_eq!(voice(&mut h, record(0.0, None)).unwrap_err(), "There is no sound input device.");
    // Never saved, and no folder chosen.
    voice(&mut h, Do::Folder(None)).unwrap();
    let rate = FrameRate::new(25, 1).unwrap();
    h.state_mut().run(Command::NewProject { name: "New".into(), width: 640, height: 360, rate }).unwrap();
    assert!(voice(&mut h, record(0.0, None)).unwrap_err().starts_with("Save the project first"));
}

/// Whatever leaves the project while a voice-over is recorded has it on the timeline first, or is
/// refused; Save as is no such thing.
#[test]
fn a_recording_is_in_its_place_before_the_project_is_left() {
    use splice_app::dialogs::{Dialog, Then};
    let _serial = serial();
    let Some((mut h, dir, _, _)) = room("voice-leave", 12) else { return };
    let start = h.state().doc.project().clone();
    let id = start.clips[0].id.clone();
    let record = |h: &mut H| {
        h.state_mut().run(Command::Seek(secs(1.0))).unwrap();
        h.state_mut().run(Command::Voice(Do::Record { count_in: 0.0, track: None })).unwrap();
        step_until(h, "the start", |a| a.voice.rolling());
        run_for(h, 0.6);
    };
    // Quit, with nothing else to save: the take is there, and is asked about.
    assert!(!h.state().doc.dirty());
    record(&mut h);
    h.state_mut().run(Command::Quit).unwrap();
    assert!(!h.state().close_now && h.state().voice.recording());
    assert!(h.state().hands_full().is_some(), "the assistant leaves it alone");
    step_until(&mut h, "the clip", |a| !a.voice.recording());
    assert_eq!(status(&h), "Voice-over 1.wav is on A4.");
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(Then::Quit))) && !h.state().close_now);
    h.state_mut().dialog = None;
    // Opening another project, the same; and by a command that does not ask, not at all.
    record(&mut h);
    let rate = FrameRate::new(25, 1).unwrap();
    let new = Command::NewProject { name: "Other".into(), width: 640, height: 360, rate };
    let others = [new, Command::Open(dir.join("project.splice")), Command::ImportTimeline(dir.join("a.edl"))];
    for c in others {
        assert_eq!(h.state_mut().run(c).unwrap_err(), "A voice-over is being recorded. Stop it first.");
    }
    h.state_mut().request_open(Some(dir.join("project.splice")));
    step_until(&mut h, "the clip", |a| !a.voice.recording());
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(Then::Open(_)))));
    h.state_mut().dialog = None;
    assert_eq!(h.state().doc.project().clips.len(), start.clips.len() + 2);
    // Into a nest, not while it runs.
    h.state_mut().run(Command::Select(vec![id], splice_app::commands::SelectMode::Replace)).unwrap();
    h.state_mut().nest_selection("Nest").unwrap();
    let nest = h.state().doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    record(&mut h);
    let e = h.state_mut().run(Command::EnterNest(nest.clone())).unwrap_err();
    assert_eq!(e, "A voice-over is being recorded. Stop it first.");
    // Saved under another name meanwhile: it is the same project.
    h.state_mut().run(Command::SaveAs(dir.join("renamed.splice"))).unwrap();
    h.state_mut().run(Command::Voice(Do::Stop)).unwrap();
    step_until(&mut h, "the clip", |a| !a.voice.recording());
    assert!(status(&h).starts_with("Voice-over 3.wav is on A"), "{}", status(&h));
    // In the nest it is recorded in the nest, which is not left meanwhile.
    h.state_mut().run(Command::EnterNest(nest)).unwrap();
    record(&mut h);
    let e = h.state_mut().run(Command::ExitNest(0)).unwrap_err();
    assert_eq!(e, "A voice-over is being recorded. Stop it first.");
    h.state_mut().run(Command::Voice(Do::Stop)).unwrap();
    step_until(&mut h, "the clip", |a| !a.voice.recording());
    assert!(status(&h).starts_with("Voice-over 4.wav is on A"), "{}", status(&h));
    h.state_mut().run(Command::ExitNest(0)).unwrap();
    // In the count-in nothing was said: it goes on at once, and leaves no file.
    common::settle(h.state_mut());
    h.state_mut().run(Command::SaveAs(dir.join("renamed.splice"))).unwrap();
    common::settle(h.state_mut());
    h.state_mut().run(Command::Voice(Do::Record { count_in: 9.0, track: None })).unwrap();
    run_for(&mut h, 0.3);
    assert!(dir.join("Voice-over 5.wav").exists());
    h.state_mut().run(Command::Quit).unwrap();
    assert!(h.state().close_now && !dir.join("Voice-over 5.wav").exists());
}

/// The chat prepares a voice-over; it begins and ends with the user's yes, whatever is made at
/// once, and the chat goes on while it runs.
#[test]
fn the_chat_starts_and_stops_a_recording_with_the_users_yes() {
    use common::stand::{Form, Says, Stand, asks, did, talk_to, told};
    use serde_json::json;
    let _serial = serial();
    let Some((mut h, dir, _, _)) = room("voice-chat", 8) else { return };
    let voice = |what: serde_json::Value| Says::Answer("", vec![("voice_over", what)]);
    let stand = Stand::start(
        Form::Claude,
        vec![
            voice(json!({ "action": "prepare", "at": 1.0, "count_in": 0.5, "track": "A2" })),
            voice(json!({ "action": "start" })),
            Says::Answer("It is recording. Say stop when you are done.", vec![]),
            voice(json!({ "action": "stop" })),
            Says::Answer("", vec![("list_clips", json!({ "track": "A2" }))]),
            Says::Answer("There it is.", vec![]),
        ],
    );
    talk_to(h.state_mut(), &stand, Form::Claude);
    h.state_mut().prefs.assistant.at_once = true;
    let asked = asks(&mut h, "record me from one second on");
    assert!(asked.iter().any(|a| a.starts_with("Record your voice from")), "{asked:?}");
    assert!(did(&stand, 0, 0).contains("\"track\":\"A2\""), "{}", did(&stand, 0, 0));
    assert!(h.state().voice.recording(), "{:?}", told(&stand, 1, 0));
    step_until(&mut h, "the start", |a| a.voice.rolling());
    run_for(&mut h, 0.6);
    let asked = asks(&mut h, "stop");
    assert_eq!(asked, ["Stop recording your voice"]);
    let rows = did(&stand, 4, 0);
    assert!(rows.contains("Voice-over 1.wav") && rows.contains("\"start\":1.0"), "{rows}");
    let _ = std::fs::remove_dir_all(&dir);
}
