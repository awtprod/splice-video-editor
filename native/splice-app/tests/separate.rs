//! Clips' sound taken apart by the controls a person uses, and what the exported file then sounds like. In
//! place of a net there is one whose parts are known shares of the sound; with the real files in the
//! folder `SPLICE_MODELS` names, the real ones work as well.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::gui::{gpu_app, gpu_app_started, harness, press, shoot, step_until, type_text};
use common::stand::{Form, Says, Stand, call, did, talk_to, told, try_call, until_idle};
use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use serde_json::json;
use splice_app::app::SpliceApp;
use splice_app::commands::{Command, SelectMode, SoundTarget};
use splice_app::export::{ExportSettings, Mixdown, Span};
use splice_app::queue::State;
use splice_app::separate::Do;
use splice_model::edit::ops::PlaceMode;
use splice_model::edit::subclips::Subclip;
use splice_model::separate::{Separate, SeparateInto};
use splice_model::{ClipId, FrameRate, Time};
use splice_models::packs::named;
use splice_models::sound::{Grid, Planar, Read, Separate as Net};

type H = Harness<'static, SpliceApp>;

/// Part `p` is a half, a quarter, an eighth of the sound.
struct Shares(SeparateInto);

impl Net for Shares {
    fn grid(&self) -> Grid {
        splice_audio::parts::grid(self.0)
    }
    fn window(&mut self, n: i64, channels: usize, read: &mut Read) -> Result<Vec<Planar>, splice_models::Error> {
        let Grid { step, overlap, parts, .. } = self.grid();
        let mut sound = vec![vec![0f32; step + overlap]; channels];
        read(n * step as i64, &mut sound)?;
        let of = |p: usize| sound.iter().map(|c| c.iter().map(|s| s * 0.5f32.powi(p as i32 + 1)).collect()).collect();
        Ok((0..parts).map(of).collect())
    }
}

fn shares(into: SeparateInto, _: &Path, _: &AtomicBool) -> Result<Box<dyn Net>, String> {
    Ok(Box::new(Shares(into)))
}

/// Files of the sizes of a pack's, with nothing in them: there, as far as the interface looks.
fn put(dir: &Path, pack: &str) {
    let p = named(pack).unwrap();
    let folder = p.folder(&dir.join("config/models"));
    std::fs::create_dir_all(&folder).unwrap();
    for f in p.files {
        std::fs::File::create(f.path(&folder)).unwrap().set_len(f.size).unwrap();
    }
}

/// An application with a sound of 25 s (an `aevalsrc` expression) in a clip.
fn with_sound(name: &str, expr: &str) -> Option<(H, PathBuf, ClipId)> {
    let dir = common::scratch(name);
    let (mut app, rs) = gpu_app(&dir)?;
    app.separate.net = shares;
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Sound".into(), width: 320, height: 180, rate }).unwrap();
    let file = dir.join("sound.wav");
    let src = format!("aevalsrc='{expr}|{expr}':s=48000:d=25");
    splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", &src, "-c:a", "pcm_f32le", file.to_str().unwrap()]);
    app.run(Command::Import(vec![file.clone()])).unwrap();
    common::wait_probes(&mut app);
    app.run(Command::OpenSource(common::media_id(&app, &file))).unwrap();
    app.run(Command::SetTargets { picture: None, sound: SoundTarget::Track(1) }).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let id = app.doc.project().clips.iter().next().unwrap().id.clone();
    app.run(Command::Select(vec![id.clone()], SelectMode::Replace)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 1900.0]);
    h.run_steps(3);
    Some((h, dir, id))
}

const TONE: &str = "0.4*sin(2*PI*440*t)";

fn click(h: &mut H, label: &str) {
    for _ in 0..50 {
        if h.query_by_role_and_label(Role::Button, label).is_some() {
            break;
        }
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    h.get_by_role_and_label(Role::Button, label).click();
    h.run_steps(2);
}

fn separate(h: &H, id: &ClipId) -> Option<Separate> {
    h.state().doc.project().clip(id).unwrap().separate.clone()
}

/// The folders of parts, and how many blocks each has.
fn parts_in(dir: &Path) -> Vec<(PathBuf, usize)> {
    let all = std::fs::read_dir(dir.join("config/separated")).into_iter().flatten().flatten().map(|f| f.path());
    let blocks = |f: &Path| {
        std::fs::read_dir(f).unwrap().flatten().filter(|b| b.path().extension().is_some_and(|e| e == "part")).count()
    };
    all.filter(|f| f.is_dir()).map(|f| (f.clone(), blocks(&f))).collect()
}

/// Steps until a label that holds `words` is there, or is gone.
fn until_label(h: &mut H, words: &str, there: bool) {
    for _ in 0..1000 {
        if (h.query_all_by_label_contains(words).count() > 0) == there {
            return;
        }
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("“{words}” is {}", if there { "not there" } else { "still there" });
}

/// How loud the exported sound is against the clip's own tone from `from` to `to` s, dB, and what the export says.
fn exported(h: &mut H, dir: &Path, name: &str, (from, to): (f64, f64)) -> (f64, Vec<String>) {
    let mut s = ExportSettings::new(name, dir);
    (s.preset, s.mixdown, s.ceiling) = ("prores_proxy".into(), Mixdown::Stereo, None);
    let out = s.path.clone();
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(h, "the export", |a| a.export.is_none());
    h.state_mut().dialog = None;
    h.step();
    let said = match &h.state().queue.jobs.last().unwrap().state {
        splice_app::queue::State::Done(_, warnings) => warnings.clone(),
        _ => panic!("the export did not end well: {:?}", h.state().status.as_ref().map(|s| s.text.clone())),
    };
    let level = |f: &Path| {
        let (from, to) = (from.to_string(), to.to_string());
        let args = ["-v", "error", "-ss", &from, "-to", &to, "-i", f.to_str().unwrap(), "-vn", "-f", "f32le", "-"];
        let raw = splice_testmedia::ffmpeg_output(&args);
        let v = raw.as_chunks::<4>().0.iter().map(|b| f64::from(f32::from_le_bytes(*b)));
        v.map(|x| x * x).sum::<f64>()
    };
    (10.0 * (level(&out) / level(&dir.join("sound.wav"))).max(1e-12).log10(), said)
}

fn near(got: f64, want: f64) {
    assert!((got - want).abs() < 0.05, "{got} dB, not {want}");
}

/// Waits for as long as the work goes on: the real nets take minutes beside other programs.
fn parts_worked_out(h: &mut Harness<'_, SpliceApp>) {
    while h.state().separate.busy() {
        let was = h.state().separate.progress();
        step_until(h, "the parts to go on", |a| !a.separate.busy() || a.separate.progress() != was);
    }
}

#[test]
fn a_voice_is_isolated_and_its_levels_set_in_the_inspector() {
    let Some((mut h, dir, id)) = with_sound("separate-inspector", TONE) else { return };
    // Without the model nothing is changed: it is asked for.
    click(&mut h, "Isolate voice");
    h.run_steps(3);
    shoot(&mut h, "separate-00-model");
    assert!(h.query_by_label("Fetch “Voice”").is_some() && separate(&h, &id).is_none());
    click(&mut h, "Close");
    put(&dir, "voice");
    let depth = h.state().doc.editor.undo_depth();
    click(&mut h, "Isolate voice");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one step");
    let s = separate(&h, &id).unwrap();
    assert_eq!((s.into, s.level("voice"), s.level("rest")), (SeparateInto::Voice, 0.0, -60.0));
    parts_worked_out(&mut h);
    until_label(&mut h, "on the disk", true);
    shoot(&mut h, "separate-01-inspector");
    // (All blocks of the file: 10 s each, two channels that are the same.)
    let (level, said) = exported(&mut h, &dir, "voice", (0.0, 24.0));
    near(level, -6.02);
    assert!(said.iter().all(|w| !w.contains("separated")), "{said:?}");

    // A level typed is one step, and `silent` is a level.
    let depth = h.state().doc.editor.undo_depth();
    let mut enter = |label: &str, text: &str| {
        h.get_by_role_and_label(Role::SpinButton, label).click();
        h.run_steps(2);
        press(&mut h, Modifiers::COMMAND, Key::A);
        type_text(&mut h, text);
        press(&mut h, Modifiers::NONE, Key::Enter);
        h.run_steps(2);
        separate(&h, &id).unwrap()
    };
    assert_eq!(enter("Everything else", "-6").level("rest"), -6.0);
    let s = enter("Voice", "silent");
    assert_eq!((s.level("voice"), s.level("rest")), (-60.0, -6.0));
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 2);
    near(exported(&mut h, &dir, "rest", (0.0, 24.0)).0, -12.04);

    // Deleted parts: it is heard as it is, and says so.
    h.state_mut().run(Command::Separate(Do::ClearAll)).unwrap();
    until_label(&mut h, "Not worked out yet: the clip is heard as it was recorded.", true);
    let (level, said) = exported(&mut h, &dir, "as-it-is", (0.0, 24.0));
    near(level, 0.0);
    assert!(
        said.iter().any(|w| w.contains("The separated sound of “sound.wav” is not all worked out yet")),
        "{said:?}"
    );
    // The Export dialog says it before it starts, and can have it worked out.
    let s = ExportSettings::new("asked", &dir);
    h.state_mut().dialog = Some(splice_app::dialogs::Dialog::Export(Box::new(s), None));
    until_label(&mut h, "The separated sound of “sound.wav”", true);
    shoot(&mut h, "separate-02-export");
    h.state_mut().run(Command::Separate(Do::WorkHeard(None))).unwrap();
    parts_worked_out(&mut h);
    until_label(&mut h, "The separated sound of", false);
    h.state_mut().dialog = None;
    // What is worked out needs no model.
    std::fs::remove_dir_all(dir.join("config/models")).unwrap();
    h.state_mut().run(Command::Separate(Do::Set(vec![(id.clone(), None)]))).unwrap();
    h.state_mut().run(Command::Separate(Do::Into(vec![id.clone()], SeparateInto::Voice))).unwrap();
    h.run_steps(2);
    assert!(separate(&h, &id).is_some() && h.query_by_label("Fetch “Voice”").is_none() && !h.state().separate.busy());
    (0..2).for_each(|_| h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap());
    // Undone to the start, it is a clip like any other.
    (0..3).for_each(|_| h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap());
    assert!(separate(&h, &id).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

static HOLD: AtomicBool = AtomicBool::new(false);

/// The same, at the second block for as long as the test says.
struct Slow(Shares);

impl Net for Slow {
    fn grid(&self) -> Grid {
        self.0.grid()
    }
    fn window(&mut self, n: i64, channels: usize, read: &mut Read) -> Result<Vec<Planar>, splice_models::Error> {
        while n > 0 && HOLD.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.0.window(n, channels, read)
    }
}

fn slow(into: SeparateInto, _: &Path, _: &AtomicBool) -> Result<Box<dyn Net>, String> {
    Ok(Box::new(Slow(Shares(into))))
}

fn broken(_: SeparateInto, _: &Path, _: &AtomicBool) -> Result<Box<dyn Net>, String> {
    panic!("a net that does not open")
}

/// Work that is stopped keeps what is done; while something plays it waits; it ends with its project; and one
/// that fails says so and is not the last.
#[test]
fn the_work_is_stopped_waits_and_ends_with_its_project() {
    let Some((mut h, dir, id)) = with_sound("separate-work", TONE) else { return };
    put(&dir, "voice");
    h.state_mut().separate.net = slow;
    HOLD.store(true, Ordering::Relaxed);
    let parts = || parts_in(&dir).first().map_or(0, |f| f.1);
    h.state_mut().run(Command::Separate(Do::Into(vec![id.clone()], SeparateInto::Voice))).unwrap();
    step_until(&mut h, "the first block", |a| a.separate.progress().is_some_and(|p| p.1 > 0.3));
    assert!(h.state().separate.progress().unwrap().0.contains("“sound.wav”"));
    h.state_mut().run(Command::Separate(Do::Stop)).unwrap();
    HOLD.store(false, Ordering::Relaxed);
    step_until(&mut h, "the stop", |a| !a.separate.busy());
    h.step();
    let said = h.state().status.as_ref().unwrap().text.clone();
    // (The block it was at may have been finished.)
    let done = parts();
    assert!(said.contains("is kept. “Work it out” goes on") && (1..3).contains(&done), "{said} {done}");
    // It waits while something plays, and goes on from there.
    h.state_mut().transport.rate = 1.0;
    h.step();
    h.state_mut().run(Command::Separate(Do::Work(vec![id.clone()]))).unwrap();
    let waits = |a: &SpliceApp| a.separate.progress().is_some_and(|p| p.0.contains("waits while something plays"));
    step_until(&mut h, "the wait", waits);
    std::thread::sleep(Duration::from_millis(300));
    assert!(h.state().separate.busy() && parts() == done);
    h.state_mut().transport.rate = 0.0;
    step_until(&mut h, "the rest", |a| !a.separate.busy());
    assert_eq!(parts(), 3);
    // One that fails.
    h.state_mut().run(Command::Separate(Do::Clear(id.clone()))).unwrap();
    assert_eq!(parts(), 0);
    h.state_mut().separate.net = broken;
    h.state_mut().run(Command::Separate(Do::Work(vec![id.clone()]))).unwrap();
    step_until(&mut h, "its end", |a| !a.separate.busy());
    h.run_steps(2);
    let said = h.state().status.as_ref().unwrap().text.clone();
    assert!(said.contains("“sound.wav” was not separated: Separating it failed unexpectedly"), "{said}");
    // Another project is opened meanwhile.
    h.state_mut().separate.net = slow;
    HOLD.store(true, Ordering::Relaxed);
    h.state_mut().run(Command::Separate(Do::Work(vec![id]))).unwrap();
    step_until(&mut h, "the first block", |a| a.separate.progress().is_some_and(|p| p.1 > 0.3));
    let rate = FrameRate::new(25, 1).unwrap();
    h.state_mut().run(Command::NewProject { name: "Next".into(), width: 320, height: 180, rate }).unwrap();
    HOLD.store(false, Ordering::Relaxed);
    step_until(&mut h, "its end", |a| !a.separate.busy());
    assert!(parts() < 3);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The assistant's tool: it says what is missing, separates, waits for the parts, and sets levels.
#[test]
fn the_assistant_separates_sound_and_sets_the_levels() {
    let Some((mut h, dir, id)) = with_sound("separate-chat", TONE) else { return };
    let id = id.to_string();
    let go = |mut args: serde_json::Value| {
        args["clips"] = json!([id]);
        Says::Answer("", vec![("separate_sound", args)])
    };
    let of = |h: &H| h.state().doc.project().clips.iter().next().unwrap().separate.clone();
    // Refused before anything is changed.
    let e = try_call(h.state_mut(), "separate_sound", &json!({ "clips": [id], "into": "music" })).unwrap_err();
    assert!(e.contains("Call get_model with stems") && of(&h).is_none(), "{e}");
    put(&dir, "stems");
    for (args, says) in [
        (json!({ "clips": [id], "rest": -6 }), "say into what"),
        (json!({ "clips": [id], "into": "voice", "drums": 0 }), "only there with music"),
        (json!({ "clips": [id], "into": "music", "drums": 13 }), "drums"),
        (json!({ "clips": ["no"], "into": "music" }), "no"),
    ] {
        let e = try_call(h.state_mut(), "separate_sound", &args).unwrap_err();
        assert!(e.contains(says) && of(&h).is_none(), "{args}: {e}");
    }
    let stand = Stand::start(
        Form::Claude,
        vec![
            go(json!({ "into": "music", "voice": -60 })),
            go(json!({ "drums": 3, "voice": -60, "rest": -1 })),
            go(json!({ "into": "off" })),
            Says::Answer("Done.", vec![]),
        ],
    );
    talk_to(h.state_mut(), &stand, Form::Claude);
    let depth = h.state().doc.editor.undo_depth();
    h.state_mut().tell_assistant("take the singer out", false).unwrap();
    let asked = until_idle(&mut h);
    assert!(
        asked[0].contains(
            "Separate a clip's sound into voice, drums, bass and the rest: Voice -60 dB. 29 seconds of sound are worked through first, which takes a while; the parts take up to 15 MB on the disk"
        ),
        "{asked:?}"
    );
    let first: serde_json::Value = serde_json::from_str(&did(&stand, 0, 0)).unwrap();
    // (Its two channels are the same: 25 s of three parts, 16 bits, and the rest of the last block.)
    assert!(first["separated"] == true && first["megabytesOnDisk"].as_u64().unwrap() >= 6, "{first}");
    assert!(did(&stand, 1, 0).contains("true") && did(&stand, 2, 0).contains("false"));
    assert!(!told(&stand, 2, 0).1 && of(&h).is_none());
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "all of it is one step");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What has no file of its own is refused with what to do.
#[test]
fn a_nested_sequence_is_opened_to_separate_what_is_in_it() {
    let dir = common::scratch("separate-nest");
    let mut app = common::stand::with_clips(&dir);
    put(&dir, "voice");
    app.separate.net = shares;
    let clips = common::stand::clips(&app, "A1");
    let ids: Vec<ClipId> = clips.iter().map(|c| c.as_str().into()).collect();
    let mut voice = Separate::new(SeparateInto::Voice);
    voice.set_level("rest", -60.0);
    app.run(Command::Separate(Do::Set(vec![(ids[0].clone(), Some(voice))]))).unwrap();
    app.run(Command::Select(ids.clone(), SelectMode::Replace)).unwrap();
    app.run(Command::Nest("Scene".into())).unwrap();
    let p = app.doc.project().clone();
    let nested =
        |c: &&std::sync::Arc<splice_model::schema::Clip>| p.media_of(c).is_some_and(|m| m.nested_project.is_some());
    let nest = p.clips.iter().find(nested).unwrap().id.clone();
    let e = app.run(Command::Separate(Do::Into(vec![nest], SeparateInto::Voice))).unwrap_err();
    assert!(e.contains("nested sequence: open it"), "{e}");
    // The clip in it is one that an export hears.
    let heard = splice_audio::parts::heard(app.doc.project(), None).unwrap();
    assert!(heard.len() == 1 && heard[0].levels, "{heard:?}");
    // The assistant cannot export it so by mistake.
    let mut args = json!({ "format": "prores", "path": dir.join("out.mov") });
    let e = try_call(&mut app, "export_video", &args).unwrap_err();
    assert!(e.contains("Nothing was exported") && e.contains("“camera-a.mov”"), "{e}");
    assert!(e.contains("in a nested sequence lack theirs: open that") && !e.contains("these clips"), "{e}");
    assert!(app.queue.jobs.is_empty());
    app.run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    let e = try_call(&mut app, "export_video", &args).unwrap_err();
    assert!(e.contains(&format!("First call separate_sound with these clips: {}.", ids[0])), "{e}");
    assert!(app.queue.jobs.is_empty() && !e.contains("nested"), "{e}");
    // Pictures have no sound to lack.
    try_call(&mut app, "export_video", &json!({ "format": "png", "path": dir.join("pictures") })).unwrap();
    args["as_recorded"] = json!(true);
    try_call(&mut app, "export_video", &args).unwrap();
    assert_eq!(app.queue.jobs.len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Exports left from last time are of another project than the open one: what they would hear as it was
/// recorded, of a subclip here, is said before they start, and can be worked out for them.
#[test]
fn an_export_left_from_last_time_is_looked_at_by_its_own_project() {
    let Some((mut h, dir, _)) = with_sound("separate-kept", TONE) else { return };
    put(&dir, "voice");
    let app = h.state_mut();
    let of = common::media_id(app, &dir.join("sound.wav"));
    let range = (Time::from_secs(10), Time::from_secs(13));
    let make = Subclip { of, range, name: Some("Answer".into()), bin: None, restricted: true };
    app.run(Command::Subclip(splice_app::subclips::Do::Make(make))).unwrap();
    let answer = app.doc.project().media.iter().find(|m| m.name == "Answer").unwrap().id.clone();
    app.run(Command::OpenSource(answer.clone())).unwrap();
    app.run(Command::Seek(Time::from_secs(25))).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    let id = app.doc.project().clips.iter().find(|c| c.media_id.as_ref() == Some(&answer)).unwrap().id.clone();
    let mut voice = Separate::new(SeparateInto::Voice);
    voice.set_level("rest", -60.0);
    app.run(Command::Separate(Do::Set(vec![(id, Some(voice))]))).unwrap();
    call(app, "set_marks", json!({ "in": 26, "out": 27 }));
    let mut film = ExportSettings::new("film", &dir);
    film.preset = "prores_proxy".into();
    let pictures = ExportSettings {
        preset: "png".into(),
        span: Span::InOut,
        path: dir.join("pictures.png"),
        ..ExportSettings::new("pictures", &dir)
    };
    app.queue_export(film).unwrap();
    app.queue_export(pictures).unwrap();
    let kept = |dir: &Path| std::fs::read_dir(dir.join("config/queue")).map_or(0, |f| f.count());
    step_until(&mut h, "both are written down", |_| kept(&dir) >= 2);
    // (A crash: nothing of what closing does is done.)
    if let Some(e) = &h.state().export {
        e.cancel();
    }
    std::mem::forget(h.state_mut().export.take());
    drop(h);

    let next = |h: Option<H>| {
        drop(h);
        let (mut app, rs) = gpu_app_started(&dir, false).unwrap();
        app.separate.net = shares;
        let mut h = harness(app, Some(rs), [1600.0, 960.0]);
        step_until(&mut h, "they are read", |a| a.queue.jobs.len() == 2);
        h
    };
    let mut h = next(None);
    assert!(h.state().doc.project().media.is_empty(), "another project is open");
    until_label(&mut h, "The separated sound of “sound.wav” is not all worked out", true);
    until_label(&mut h, "Looking whether", false);
    assert_eq!(h.query_all_by_label_contains("The separated sound of").count(), 1, "the pictures have none");
    shoot(&mut h, "separate-03-left-from-last-time");
    // The assistant does not start it so by mistake either.
    let film = h.state().queue.jobs[0].id;
    let start = json!({ "action": "start", "export": film });
    let e = try_call(h.state_mut(), "render_queue", &start).unwrap_err();
    assert!(e.contains("Not started") && e.contains("render_queue with separate"), "{e}");
    click(&mut h, "Work it out");
    parts_worked_out(&mut h);
    until_label(&mut h, "The separated sound of", false);
    // 10 s to 13 s of the file, with five more on each side: the first two blocks.
    let made = parts_in(&dir);
    assert!(made.len() == 1 && made[0].1 == 2, "{made:?}");

    // It can have it worked out too, and starts it then.
    h.state_mut().run(Command::Separate(Do::ClearAll)).unwrap();
    until_label(&mut h, "The separated sound of “sound.wav” is not all worked out", true);
    let queue = |a| Says::Answer("", vec![("render_queue", a)]);
    let separate = queue(json!({ "action": "separate", "export": film }));
    let stand = Stand::start(Form::Claude, vec![separate, queue(start), Says::Answer("Done.", vec![])]);
    talk_to(h.state_mut(), &stand, Form::Claude);
    h.state_mut().tell_assistant("make the film from last time", false).unwrap();
    let asked = until_idle(&mut h);
    assert!(asked[0].contains("Work out the separated sound of the export of"), "{asked:?}");
    assert!(did(&stand, 0, 0).contains("true") && did(&stand, 1, 0).contains("\"done\":1"));
    step_until(&mut h, "the film", |a| matches!(a.queue.jobs[0].state, State::Done(..)));
    let State::Done(_, warnings) = &h.state().queue.jobs[0].state else { unreachable!() };
    assert!(!warnings.iter().any(|w| w.contains("separated")), "{warnings:?}");
    let level = |from: &str, to: &str| {
        let film = dir.join("film.mov");
        let args = ["-v", "error", "-ss", from, "-to", to, "-i", film.to_str().unwrap(), "-vn", "-f", "f32le", "-"];
        let raw = splice_testmedia::ffmpeg_output(&args);
        raw.as_chunks::<4>().0.iter().map(|b| f64::from(f32::from_le_bytes(*b)).powi(2)).sum::<f64>()
    };
    // (The voice is half of the sound, and the rest is silent.)
    near(10.0 * (level("25.5", "27.5") / level("5", "7")).log10(), 20.0 * 0.501f64.log10());
    // Pictures have no sound to say something of, when they are made either.
    h.state_mut().run(Command::Separate(Do::ClearAll)).unwrap();
    click(&mut h, "Start");
    step_until(&mut h, "the pictures", |a| matches!(a.queue.jobs[1].state, State::Done(..)));
    let State::Done(_, warnings) = &h.state().queue.jobs[1].state else { unreachable!() };
    assert!(!warnings.iter().any(|w| w.contains("separated")), "{warnings:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A block that turns out to be damaged when it is read: the export, the assistant's `listen` and Normalise
/// say afterwards that the clip was heard as it was recorded. (Before, nobody knows.)
#[test]
fn a_damaged_block_is_said_by_what_heard_it() {
    let Some((mut h, dir, id)) = with_sound("separate-damaged", TONE) else { return };
    put(&dir, "voice");
    let damage = |h: &mut H| {
        h.state_mut().run(Command::Separate(Do::Into(vec![id.clone()], SeparateInto::Voice))).unwrap();
        parts_worked_out(h);
        let block = parts_in(&dir)[0].0.join("1.part");
        let mut data = std::fs::read(&block).unwrap();
        let middle = data.len() / 2;
        data[middle] ^= 1;
        std::fs::write(&block, data).unwrap();
    };
    let words = "The separated sound of “sound.wav” is not all worked out yet";
    damage(&mut h);
    let (level, said) = exported(&mut h, &dir, "damaged", (12.0, 18.0));
    // (10 s to 20 s of the file are the damaged block.)
    assert!(level > -5.0 && said.iter().filter(|w| w.contains(words)).count() == 1, "{level} {said:?}");
    damage(&mut h);
    let listen = Says::Answer("", vec![("listen", json!({}))]);
    let stand = Stand::start(Form::Claude, vec![listen, Says::Answer("Done.", vec![])]);
    talk_to(h.state_mut(), &stand, Form::Claude);
    h.state_mut().tell_assistant("how loud is it?", false).unwrap();
    until_idle(&mut h);
    assert!(did(&stand, 0, 0).contains(words), "{}", did(&stand, 0, 0));
    damage(&mut h);
    let to = splice_audio::level::Target::Loudness(-16.0);
    h.state_mut().run(Command::Sound(splice_app::sound_jobs::Do::Normalise { clips: vec![id.clone()], to })).unwrap();
    let said = |a: &SpliceApp| a.status.as_ref().is_some_and(|s| s.text.contains("The clip is at -16"));
    step_until(&mut h, "the level", said);
    let said = h.state().status.as_ref().unwrap().text.clone();
    assert!(said.contains(words) && said.contains("do this again"), "{said}");
    // Another window works something out: what is there is not deleted from under it.
    let store = splice_audio::parts::Store::new(dir.join("config/separated"));
    let working = store.working().unwrap();
    let e = h.state_mut().run(Command::Separate(Do::Clear(id.clone()))).unwrap_err();
    assert!(e.contains("Another window") && parts_in(&dir)[0].1 == 2, "{e}");
    drop(working);
    h.state_mut().run(Command::Separate(Do::Clear(id.clone()))).unwrap();
    assert!(parts_in(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Work that fails is told as what it is: the levels are set, and heard once the parts are there.
#[test]
fn the_assistant_hears_that_the_levels_stay_when_the_work_fails() {
    let Some((mut h, dir, id)) = with_sound("separate-fails", TONE) else { return };
    put(&dir, "voice");
    h.state_mut().separate.net = broken;
    let call = json!({ "clips": [id.to_string()], "into": "voice" });
    let stand = Stand::start(
        Form::Claude,
        vec![Says::Answer("", vec![("separate_sound", call)]), Says::Answer("Done.", vec![])],
    );
    talk_to(h.state_mut(), &stand, Form::Claude);
    h.state_mut().tell_assistant("only the voice", false).unwrap();
    until_idle(&mut h);
    let (said, failed) = told(&stand, 0, 0);
    assert!(failed && said.contains("The levels are set, but the sound is not all separated"), "{said}");
    assert!(separate(&h, &id).is_some());
    // What is measured meanwhile is said to be measured without them.
    let to = splice_audio::level::Target::Loudness(-16.0);
    h.state_mut().run(Command::Sound(splice_app::sound_jobs::Do::Normalise { clips: vec![id], to })).unwrap();
    let said = |a: &SpliceApp| a.status.as_ref().is_some_and(|s| s.text.contains("The clip is at -16"));
    step_until(&mut h, "the level", said);
    let said = h.state().status.as_ref().unwrap().text.clone();
    assert!(said.contains("“sound.wav” is not all worked out yet") && said.contains("do this again"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An interview in hundreds of cuts, with a file that is not here and one that is heard as it is: the Export
/// dialog comes to an answer and stays with it, waits until it has one, and works out what the export lacks.
#[test]
fn the_export_dialog_answers_for_hundreds_of_clips_and_leaves_out_what_is_not_here() {
    let Some((mut h, dir, _)) = with_sound("separate-many", TONE) else { return };
    put(&dir, "voice");
    std::fs::copy(dir.join("sound.wav"), dir.join("other.wav")).unwrap();
    let at = |name: &str| dir.join(name).display().to_string();
    let item = |id: &str, src: String| json!({"id": id, "name": format!("{id}.wav"), "type": "audio", "duration": 25, "audioChannels": 2, "src": src, "path": src});
    let clip = |id: String, media: &str, start: usize, separate: serde_json::Value| json!({"id": id, "type": "audio", "mediaId": media, "track": -1, "start": start, "duration": 1, "in": start % 20, "separate": separate});
    let voice = || json!({"into": "voice", "rest": -60});
    let mut clips: Vec<_> = (0..600).map(|i| clip(format!("c{i}"), "sound", i, voice())).collect();
    clips.push(clip("away".into(), "gone", 600, voice()));
    clips.push(clip("plain".into(), "other", 601, json!({"into": "voice"})));
    let p = json!({"name": "Cuts", "width": 320, "height": 180, "fps": 25, "clips": clips,
        "media": [item("sound", at("sound.wav")), item("gone", at("gone.wav")), item("other", at("other.wav"))]});
    let file = dir.join("cuts.splice.json");
    std::fs::write(&file, p.to_string()).unwrap();
    h.state_mut().dialog = None;
    h.state_mut().run(Command::Open(file)).unwrap();
    step_until(&mut h, "the project", |a| a.doc.project().clips.len() == 602);
    let gate = h.state().separate.gate.clone();
    let held = gate.lock().unwrap();
    let mut s = ExportSettings::new("many", &dir);
    // (There is a file of that name, and the dialog has asked about it, and about what a mask has lost.)
    std::fs::write(&s.path, "x").unwrap();
    s.asked = Some(splice_app::guard::Leave::of(&s.path));
    let asks = Some(splice_engine::subject::LIKE_THIS.to_string());
    h.state_mut().dialog = Some(splice_app::dialogs::Dialog::Export(Box::new(s), asks));
    h.step();
    // Until there is an answer it cannot be started.
    let off = |h: &H, name: &str| {
        let button = h.query_by_role_and_label(Role::Button, name)?;
        Some(button.accesskit_node().is_disabled())
    };
    let looks = |h: &H| h.query_by_label_contains("Looking whether").is_some();
    step_until(&mut h, "the dialog", |a| a.dialog.is_some());
    (0..20).for_each(|_| h.step());
    assert_eq!((looks(&h), off(&h, "Export"), off(&h, "Add to queue")), (true, Some(true), Some(true)));
    assert_eq!(["Replace", "Export like this"].map(|b| off(&h, b)), [Some(true); 2]);
    drop(held);
    until_label(&mut h, "Looking whether", false);
    until_label(&mut h, "The separated sound of “sound.wav” is not all worked out", true);
    for _ in 0..30 {
        h.step();
        assert!(!looks(&h) && off(&h, "Export") == Some(false) && off(&h, "Replace") == Some(false));
        assert_eq!(off(&h, "Export like this"), Some(false));
        std::thread::sleep(Duration::from_millis(50));
    }
    click(&mut h, "Work it out");
    let said = h.state().status.as_ref().unwrap().text.clone();
    assert!(said.contains("Not here, and so left out: “gone.wav”") && said.contains("MB on the disk"), "{said}");
    parts_worked_out(&mut h);
    until_label(&mut h, "The separated sound of", false);
    let made = parts_in(&dir);
    assert!(made.len() == 1 && made[0].1 == 3, "{made:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The real nets, through all of it: noise is no voice, and a low tone is a bass.
#[test]
fn the_real_nets_take_sound_apart() {
    let Some(real) = std::env::var_os("SPLICE_MODELS") else {
        eprintln!("SPLICE_MODELS is not set, skipped");
        return;
    };
    let real = PathBuf::from(real);
    let copy = |dir: &Path, pack: &str| {
        let p = named(pack).unwrap();
        let to = p.folder(&dir.join("config/models"));
        std::fs::create_dir_all(&to).unwrap();
        p.files.iter().for_each(|f| assert_eq!(std::fs::copy(f.path(&p.folder(&real)), f.path(&to)).unwrap(), f.size));
    };
    let Some((mut h, dir, id)) = with_sound("separate-real", "0.2*(random(0)*2-1)") else { return };
    let net = splice_app::separate::State::new(dir.join("unused")).net;
    copy(&dir, "voice");
    h.state_mut().separate.net = net;
    h.state_mut().run(Command::Separate(Do::Into(vec![id], SeparateInto::Voice))).unwrap();
    parts_worked_out(&mut h);
    let (level, _) = exported(&mut h, &dir, "voice", (2.0, 24.0));
    println!("noise that is taken for a voice: {level:.1} dB");
    assert!(level < -20.0);
    let _ = std::fs::remove_dir_all(&dir);
    let Some((mut h, dir, id)) = with_sound("separate-real-music", "0.4*sin(2*PI*55*t)") else { return };
    copy(&dir, "stems");
    h.state_mut().separate.net = net;
    h.state_mut().run(Command::Separate(Do::Into(vec![id.clone()], SeparateInto::Music))).unwrap();
    parts_worked_out(&mut h);
    let mut bass = Separate::new(SeparateInto::Music);
    ["voice", "drums", "rest"].iter().for_each(|p| bass.set_level(p, -60.0));
    h.state_mut().run(Command::Separate(Do::Set(vec![(id, Some(bass))]))).unwrap();
    let (level, _) = exported(&mut h, &dir, "bass", (2.0, 24.0));
    println!("a low tone that is taken for a bass: {level:.1} dB");
    assert!(level > -3.0);
    let _ = std::fs::remove_dir_all(&dir);
}
