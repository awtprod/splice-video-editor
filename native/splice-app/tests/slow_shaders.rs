//! What an editor meets while the graphics processor's programs for a picture are being made,
//! which takes Direct3D's compiler up to a second each. The compiler is made slow here
//! ([`splice_render::Gpu::slow_pipelines`]): the interface goes on, the sound goes on, the picture
//! before stays, what hides something is never left out, an export waits and is exact, and closing
//! waits for nobody. That the picture is an old one is said, and at once if it still shows what was
//! hidden just now.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, shoot, step_until};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;
use splice_app::commands::{Command, SelectMode};
use splice_app::effects::ClipFx;
use splice_app::engine::{NOT_HIDDEN, PREPARING};
use splice_app::export::{ExportSettings, Mixdown};
use splice_app::full_screen::Screen;
use splice_app::monitor::MonitorView;
use splice_app::program::Drawn;
use splice_app::proxies::{Do, State};
use splice_app::resolution::Resolution;
use splice_model::edit::ops::PlaceMode;
use splice_model::finish::{Finish, Grain, Sharpen};
use splice_model::schema::ClipKind;
use splice_model::secondary::{self, Correction, Secondary};
use splice_model::{ClipId, FrameRate, Time};
use splice_testmedia as tm;

type App<'a> = Harness<'a, SpliceApp>;

/// The compiler is the shared GPU's: one test at a time, and quick again after it.
struct Slow(Option<std::sync::Arc<splice_render::Gpu>>, #[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl Drop for Slow {
    fn drop(&mut self) {
        if let Some(gpu) = &self.0 {
            gpu.slow_pipelines(Duration::ZERO);
            gpu.refuse_pipelines(0);
            let until = Instant::now() + Duration::from_secs(20);
            while gpu.pipelines().1 > 0 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

impl Slow {
    fn new() -> Slow {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        Slow(None, ONE.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// From here on everything is made anew, each taking `ms` longer.
    fn by(&mut self, app: &SpliceApp, ms: u64) {
        let gpu = self.0.get_or_insert_with(|| app.gpu.as_ref().unwrap().gpu.clone());
        gpu.slow_pipelines(Duration::from_millis(ms));
    }
}

fn rate() -> FrameRate {
    FrameRate::new(24, 1).unwrap()
}

/// Longer than this and the interface is felt to stand still.
const STILL: Duration = Duration::from_millis(250);

/// 4 s of a dark grey with a tone, and of small black and white squares: hidden, they are one grey
/// lighter than the first.
fn files(dir: &Path) -> [PathBuf; 2] {
    let make = |name: &str, lum: &str| {
        let path = dir.join(name);
        let picture = format!("nullsrc=s=640x360:r=24:d=4,format=yuv420p,geq=lum='{lum}':cb=128:cr=128");
        let tags = ["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"];
        let sound = "sine=r=48000:f=330:d=4";
        let mut args = vec!["-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", sound];
        args.extend(["-c:v", "libx264", "-crf", "4", "-g", "12"]);
        args.extend(tags);
        args.push(path.to_str().unwrap());
        tm::ffmpeg(&args);
        path
    };
    [make("grey.mp4", "60"), make("squares.mp4", "if(mod(floor(X/8)+floor(Y/8),2),235,16)")]
}

/// The two files one after the other on V1/A1, not hidden yet; the squares' clip.
fn cut(app: &mut SpliceApp, files: &[PathBuf]) -> ClipId {
    app.run(Command::NewProject { name: "Slow".into(), width: 640, height: 360, rate: rate() }).unwrap();
    app.run(Command::Import(files.to_vec())).unwrap();
    common::wait_probes(app);
    for f in files {
        let id = common::media_id(app, f);
        app.run(Command::OpenSource(id)).unwrap();
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    app.source.close();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let p = app.doc.project();
    p.clips.iter().filter(|c| c.kind == ClipKind::Video).max_by_key(|c| c.start).unwrap().id.clone()
}

/// Draws a clip in a mode that no other has.
fn blend(app: &mut SpliceApp, clip: &ClipId) {
    let mut fx = ClipFx::of(app.doc.project().clips.iter().find(|c| &c.id == clip).unwrap());
    fx.effects = Some(serde_json::from_value(serde_json::json!({"blend": "screen"})).unwrap());
    app.run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
}

/// Hides all of a clip under a mosaic.
fn hide(app: &mut SpliceApp, clip: &ClipId) {
    let mut c = (**app.doc.project().clips.iter().find(|c| &c.id == clip).unwrap()).clone();
    let correction = Some(Correction { mosaic: Some(25.0), ..Default::default() });
    secondary::add(&mut c, Secondary { correction, ..Default::default() }).unwrap();
    app.run(Command::SetColour(clip.clone(), c.color.map(Box::new))).unwrap();
}

fn finish(app: &mut SpliceApp, clip: &ClipId, finish: Finish) {
    let mut fx = ClipFx::of(app.doc.project().clips.iter().find(|c| &c.id == clip).unwrap());
    fx.finish = Some(finish);
    app.run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Seen {
    Nothing,
    Grey,
    Hidden,
    /// The squares.
    Open,
}

/// What stands in the program monitor.
fn seen(a: &SpliceApp) -> Seen {
    look(a, &a.program.view)
}

fn look(a: &SpliceApp, view: &MonitorView) -> Seen {
    let Some((w, h, px)) = view.read_display(a.gpu.as_ref().unwrap()) else { return Seen::Nothing };
    let px = px.as_chunks::<4>().0;
    let white = px.iter().filter(|p| p[1] > 240).count();
    match px[(h / 2 * w + w / 2) as usize][1] {
        _ if white * 10 > px.len() => Seen::Open,
        0..=10 => Seen::Nothing,
        11..=90 => Seen::Grey,
        _ => Seen::Hidden,
    }
}

fn shown_at(a: &SpliceApp) -> bool {
    a.program.last != Drawn::Waiting && a.program.renderer.shown() == Some((a.doc.editor.time, false))
}

/// Steps until the monitor at rest shows the playhead's frame, the project has been gone through and
/// nothing is left to be made.
fn rest(h: &mut App<'_>) {
    h.step();
    let still = |a: &SpliceApp| shown_at(a) && a.program.renderer.warmed() && a.program.renderer.idle();
    step_until(h, "the picture at rest", still);
    let gpu = h.state().gpu.as_ref().unwrap().gpu.clone();
    step_until(h, "what is made ahead", |_| gpu.pipelines().1 == 0);
    h.step();
}

/// One step of the interface, timed.
fn step(h: &mut App<'_>, worst: &mut Duration) {
    let t = Instant::now();
    h.step();
    *worst = (*worst).max(t.elapsed());
    std::thread::sleep(Duration::from_millis(5));
}

#[test]
fn at_rest_the_interface_goes_on_and_says_so_and_what_is_hidden_is_never_seen_open() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-rest");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let squares = cut(&mut app, &files(&dir));
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    rest(&mut h);
    assert_eq!(seen(h.state()), Seen::Grey);
    // Hidden, and at once the playhead goes there.
    slow.by(h.state(), 1500);
    hide(h.state_mut(), &squares);
    let asked = Instant::now();
    h.state_mut().run(Command::Seek(rate().frames(120))).unwrap();
    let (mut worst, mut said, mut steps) = (Duration::ZERO, None, 0);
    while !shown_at(h.state()) {
        assert!(asked.elapsed() < Duration::from_secs(30), "the picture never came");
        step(&mut h, &mut worst);
        steps += 1;
        if !shown_at(h.state()) {
            assert_eq!(seen(h.state()), Seen::Grey, "the picture before stays");
        }
        let says = h.query_by_label(PREPARING).is_some();
        if says && said.is_none() {
            said = Some(asked.elapsed());
            shoot(&mut h, "slow-01-preparing");
        }
    }
    let took = asked.elapsed();
    h.step();
    h.step();
    println!("{steps} steps in {took:?}, slowest {worst:?}; said after {said:?}");
    assert!(took > Duration::from_millis(1400), "nothing was slow: {took:?}");
    assert!(worst < STILL, "the interface stood still for {worst:?}");
    let said = said.expect("a word about it");
    assert!((Duration::from_millis(450)..Duration::from_millis(1300)).contains(&said), "said after {said:?}");
    assert_eq!(seen(h.state()), Seen::Hidden);
    assert!(h.query_by_label(PREPARING).is_none(), "nothing is said any more");
    shoot(&mut h, "slow-02-there");
}

#[test]
fn while_playing_the_sound_goes_on_the_picture_before_stays_and_the_late_ones_are_counted() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-play");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let squares = cut(&mut app, &files(&dir));
    app.prefs.playback_resolution = Resolution::Automatic;
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    h.state_mut().run(Command::Seek(rate().frames(84))).unwrap();
    rest(&mut h);
    // Hidden half a second before the playhead gets there: too late to have it ready.
    slow.by(h.state(), 700);
    hide(h.state_mut(), &squares);
    h.state_mut().play_program(1.0);
    let started = Instant::now();
    let (mut worst, mut last, mut stayed, mut heard) = (Duration::ZERO, Seen::Grey, 0, Vec::new());
    while started.elapsed() < Duration::from_millis(3200) {
        step(&mut h, &mut worst);
        let a = h.state();
        let now = seen(a);
        assert!(now == Seen::Grey || now == Seen::Hidden, "{now:?} at {:?}", a.doc.editor.time);
        assert!(now == last || now == Seen::Hidden, "the picture went back");
        last = now;
        if a.doc.editor.time >= rate().frames(97) && now == Seen::Grey {
            stayed += 1;
        }
        heard.push((started.elapsed().as_secs_f64(), a.program.audio.position().unwrap_or(0.0)));
    }
    let a = h.state();
    let (late, status, at) =
        (a.program.renderer.counted().1, a.program.audio.status(), a.doc.editor.time.as_secs_f64());
    println!("slowest {worst:?}; {late} late, {stayed} steps with the picture before; at {at:.2} s; {status}");
    assert!(worst < STILL, "the interface stood still for {worst:?}");
    assert!(stayed > 0 && late > 5, "the cut was not late: {stayed} steps, {late} frames");
    assert_eq!(last, Seen::Hidden, "the picture came while playing");
    assert_eq!(a.program.renderer.halvings(), 0, "a smaller picture would not have come sooner");
    // The sound kept time from its first moment on, and the playhead with it.
    assert!(!status.contains("wall clock"), "{status}");
    let first = heard.iter().position(|(_, p)| *p > 3.55).expect("sound");
    let (from, to) = (heard[first], *heard.last().unwrap());
    let ran = (to.1 - from.1) / (to.0 - from.0);
    assert!((0.9..1.1).contains(&ran), "the sound ran at {ran:.2} of its speed");
    assert!((to.1 - at).abs() < 0.3, "the playhead at {at:.2}, the sound at {:.2}", to.1);
    let dropped = h.query_by_label_contains(" dropped").is_some();
    assert!(dropped, "the monitor says that frames were dropped");
    h.state_mut().stop_program();
}

#[test]
fn what_was_made_while_nothing_else_happened_is_not_waited_for() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-ahead");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    slow.by(&app, 150);
    let squares = cut(&mut app, &files(&dir));
    hide(&mut app, &squares);
    // (Not what is made for the clip at the playhead in case someone hides a part of it next.)
    let sharpen = Some(Sharpen { amount: Some(50.0), ..Default::default() });
    finish(&mut app, &squares, Finish { sharpen, ..Default::default() });
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    h.state_mut().run(Command::Seek(rate().frames(84))).unwrap();
    rest(&mut h);
    let gpu = h.state().gpu.as_ref().unwrap().gpu.clone();
    // (Not how many were made: what someone may do next to the clip at the playhead is, too.)
    let lacked = gpu.lacked();
    // From here on it would be felt.
    h.state_mut().play_program(1.0);
    step_until(&mut h, "the cut", |a| a.doc.editor.time > rate().frames(110));
    // (Not the frames dropped: a busy computer drops some without waiting for a pipeline.)
    let dropped = h.state().program.renderer.counted().1;
    assert_eq!(gpu.lacked(), lacked, "a picture had to wait ({dropped} frames dropped)");
    assert_eq!(seen(h.state()), Seen::Hidden);
    h.state_mut().stop_program();
    // An edit elsewhere is gone through as well: the playhead is not on that clip.
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    rest(&mut h);
    let grain = Some(Grain { amount: Some(20.0), ..Default::default() });
    let (made, lacked) = (gpu.pipelines().0, gpu.lacked());
    finish(h.state_mut(), &squares, Finish { grain, ..Default::default() });
    rest(&mut h);
    assert!(gpu.pipelines().0 > made, "it takes nothing new: this shows nothing");
    h.state_mut().run(Command::Seek(rate().frames(120))).unwrap();
    step_until(&mut h, "the edited clip", shown_at);
    assert_eq!(gpu.lacked(), lacked, "the edited clip had to wait");
}

#[test]
fn an_export_waits_and_is_exact() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-export");
    let Some((mut app, _rs)) = gpu_app(&dir) else { return };
    let squares = cut(&mut app, &files(&dir));
    hide(&mut app, &squares);
    app.run(Command::Seek(rate().frames(94))).unwrap();
    app.focus = splice_app::app::Focus::Program;
    app.run(Command::Action(splice_app::keymap::Action::MarkIn)).unwrap();
    app.run(Command::Seek(rate().frames(99))).unwrap();
    app.run(Command::Action(splice_app::keymap::Action::MarkOut)).unwrap();
    let mut export = |ms: u64| {
        slow.by(&app, ms);
        let out = dir.join(format!("slow-{ms}.mov"));
        let mut s = ExportSettings::new("slow", &dir);
        s.path = out.clone();
        s.span = splice_app::export::Span::InOut;
        s.mixdown = Mixdown::None;
        let started = Instant::now();
        app.run(Command::Export(Box::new(s))).unwrap();
        while app.export.is_some() {
            app.take_export();
            std::thread::sleep(Duration::from_millis(5));
            assert!(started.elapsed() < Duration::from_secs(60), "the export goes on and on");
        }
        let args = ["-v", "error", "-i", out.to_str().unwrap(), "-map", "0:v", "-f", "framemd5", "-"];
        (started.elapsed(), String::from_utf8(tm::ffmpeg_output(&args)).unwrap())
    };
    let (quick, there) = export(0);
    let (waited, same) = export(700);
    println!("{quick:?}, {waited:?}\n{same}");
    assert!(waited > quick + Duration::from_millis(500), "nothing was slow: {quick:?}, {waited:?}");
    assert_eq!(there.lines().filter(|l| !l.starts_with('#')).count(), 6);
    assert_eq!(same, there);
}

#[test]
fn the_source_monitor_does_not_hold_up_the_interface() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-source");
    let Some((app, rs)) = gpu_app(&dir) else { return };
    let [grey, _] = files(&dir);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let app = h.state_mut();
    app.run(Command::NewProject { name: "Slow".into(), width: 640, height: 360, rate: rate() }).unwrap();
    app.run(Command::Import(vec![grey.clone()])).unwrap();
    common::wait_probes(app);
    slow.by(app, 1200);
    let id = common::media_id(app, &grey);
    app.run(Command::OpenSource(id)).unwrap();
    let started = Instant::now();
    let (mut worst, mut said) = (Duration::ZERO, false);
    while look(h.state(), &h.state().source.view) == Seen::Nothing {
        assert!(started.elapsed() < Duration::from_secs(30), "the source's picture never came");
        step(&mut h, &mut worst);
        said |= h.query_by_label(PREPARING).is_some();
    }
    println!("{:?}, slowest step {worst:?}", started.elapsed());
    assert!(worst < STILL, "the interface stood still for {worst:?}");
    assert!(said, "a word about it");
}

#[test]
fn closing_a_project_or_the_program_waits_for_nothing_and_leaves_nothing_to_make() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-close");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    slow.by(&app, 1500);
    let clips = files(&dir);
    let squares = cut(&mut app, &clips);
    hide(&mut app, &squares);
    let gpu = app.gpu.as_ref().unwrap().gpu.clone();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let busy = |h: &mut App<'_>| step_until(h, "something to be made", |_| gpu.pipelines().1 > 3);
    busy(&mut h);
    let again = Command::NewProject { name: "Empty".into(), width: 640, height: 360, rate: rate() };
    let t = Instant::now();
    h.state_mut().dialog = None;
    h.state_mut().run(again).unwrap();
    h.step();
    assert!(t.elapsed() < STILL, "a new project took {:?}", t.elapsed());
    // What was being made is finished, the rest is not begun.
    step_until(&mut h, "the end of what was being made", |_| gpu.pipelines().1 == 0);
    println!("all quiet after {:?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_millis(3500), "went on for {:?}", t.elapsed());
    // The program: the same, in the middle of it.
    slow.by(h.state(), 1500);
    let squares = cut(h.state_mut(), &clips);
    hide(h.state_mut(), &squares);
    busy(&mut h);
    let t = Instant::now();
    drop(h);
    assert!(t.elapsed() < STILL, "closing took {:?}", t.elapsed());
    while gpu.pipelines().1 > 0 {
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("all quiet {:?} after the close", t.elapsed());
    assert!(t.elapsed() < Duration::from_millis(3500), "went on for {:?}", t.elapsed());
}

/// A clip whose grade begins to move in its middle, played after everything was made: nothing is
/// left to make there.
#[test]
fn a_grade_that_begins_in_the_middle_of_a_clip_does_not_stop_the_picture() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-key");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &files(&dir));
    let mut p = (**app.doc.project()).clone();
    let first = p.clips.iter().position(|c| c.kind == ClipKind::Video && c.start == Time::ZERO).unwrap();
    let keys = serde_json::json!({"exposure": [{"time": Time::from_secs(1), "value": 0}, {"time": Time::from_secs(2), "value": 1}]});
    p.clips.make_mut(first).keyframes = Some(serde_json::from_value(keys).unwrap());
    let path = dir.join("keys.splice");
    std::fs::write(&path, serde_json::to_string(&p).unwrap()).unwrap();
    app.run(Command::Open(path)).unwrap();
    common::wait_probes(&mut app);
    slow.by(&app, 150);
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    rest(&mut h);
    let gpu = h.state().gpu.as_ref().unwrap().gpu.clone();
    let lacked = gpu.lacked();
    h.state_mut().play_program(1.0);
    step_until(&mut h, "the last keyframe", |a| a.doc.editor.time > rate().frames(60));
    assert_eq!(gpu.lacked(), lacked, "a picture had to wait");
    h.state_mut().stop_program();
}

/// Someone plays from the end of a project that nobody has gone through yet: what comes next there
/// is made before what is nearer to where the playhead was.
#[test]
fn what_is_about_to_play_is_made_before_the_rest() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-soon");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let [grey, _] = files(&dir);
    let clips: Vec<PathBuf> = vec![grey; 10];
    app.run(Command::NewProject { name: "Slow".into(), width: 640, height: 360, rate: rate() }).unwrap();
    app.run(Command::Import(clips[..1].to_vec())).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &clips[0]);
    app.run(Command::OpenSource(id)).unwrap();
    clips.iter().for_each(|_| app.run(Command::Place(PlaceMode::Append)).unwrap());
    app.source.close();
    // Each clip has a mode of its own.
    let mut p = (**app.doc.project()).clone();
    let modes = ["multiply", "screen", "overlay", "add", "darken", "lighten", "softLight", "hardLight", "difference"];
    for i in 0..p.clips.len() {
        let c = p.clips[i].clone();
        let n = (c.start.as_secs_f64() / 4.0).round() as usize;
        if n == modes.len() {
            // (Over before the frame that is looked at when playing starts.)
            p.clips.make_mut(i).duration = rate().frames(12);
        }
        if c.kind == ClipKind::Video && n > 0 {
            p.clips.make_mut(i).effects =
                Some(serde_json::from_value(serde_json::json!({"blend": modes[n - 1]})).unwrap());
        }
    }
    let path = dir.join("modes.splice");
    std::fs::write(&path, serde_json::to_string(&p).unwrap()).unwrap();
    app.run(Command::Open(path)).unwrap();
    common::wait_probes(&mut app);
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    slow.by(h.state(), 800);
    step_until(&mut h, "the first picture", shown_at);
    // 2.4 s before the last cut.
    h.state_mut().run(Command::Seek(rate().frames(9 * 96 - 58))).unwrap();
    step_until(&mut h, "the picture there", shown_at);
    h.state_mut().play_program(1.0);
    let mut over = None;
    while over.is_none_or(|t: Instant| t.elapsed() < Duration::from_millis(1300)) {
        h.step();
        assert!(h.query_by_label(PREPARING).is_none(), "it waits at {:?}", h.state().doc.editor.time);
        if h.state().doc.editor.time >= rate().frames(9 * 96) {
            over.get_or_insert_with(Instant::now);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(h.state().gpu.as_ref().unwrap().gpu.pipelines().1 > 0, "all was made before: this shows nothing");
    h.state_mut().stop_program();
}

/// Hidden while it plays: the open picture stays until the hidden one can be drawn, and that is
/// said from the first moment. What passes meanwhile is counted.
#[test]
fn what_was_hidden_just_now_and_is_still_on_screen_is_said_at_once() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-hidden");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let squares = cut(&mut app, &files(&dir));
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    h.state_mut().run(Command::Seek(rate().frames(100))).unwrap();
    rest(&mut h);
    assert_eq!(seen(h.state()), Seen::Open);
    h.state_mut().play_program(1.0);
    step_until(&mut h, "it plays", |a| a.program.renderer.shown().is_some_and(|s| s.0 > rate().frames(104)));
    slow.by(h.state(), 1500);
    let before = h.state().program.renderer.counted();
    hide(h.state_mut(), &squares);
    let asked = Instant::now();
    let (mut said, mut worst, mut shot, mut most) = (None, Duration::ZERO, false, 0);
    // (Nothing on screen but the old picture: as long as no new one was counted as shown.)
    while seen(h.state()) == Seen::Open {
        assert!(asked.elapsed() < Duration::from_secs(20), "it is never hidden");
        step(&mut h, &mut worst);
        let row = h.query_by_label(NOT_HIDDEN).map(|n| n.rect());
        if let Some(row) = row {
            said.get_or_insert(asked.elapsed());
            most = most.max(h.state().program.renderer.counted().1);
            let room = h.state().program_rect.expect("a program monitor");
            assert!(row.max.x <= room.max.x && row.width() > 150.0, "cut off: {row:?} in {room:?}");
            if !shot && asked.elapsed() > Duration::from_millis(900) {
                shoot(&mut h, "slow-03-not-hidden");
                shot = true;
            }
        } else if said.is_some() && seen(h.state()) == Seen::Open {
            panic!("it is no longer said, and still open");
        }
        assert!(h.query_by_label(PREPARING).is_none());
    }
    println!(
        "said after {said:?}, there after {:?}; {before:?} counted before, {most} dropped meanwhile",
        asked.elapsed()
    );
    assert!(said.expect("it is said") < Duration::from_millis(400), "said after {said:?}");
    assert!(worst < STILL, "the interface stood still for {worst:?}");
    assert!(most > before.1 + 15, "{most} counted while they passed, {} before", before.1);
    assert_eq!(seen(h.state()), Seen::Hidden);
    h.state_mut().stop_program();

    // At rest the same; hidden otherwise is hidden just now, too, a grade is not.
    let mut again = |h: &mut App<'_>, edit: &dyn Fn(&mut SpliceApp)| {
        // (What the clip may take next is made quickly.)
        slow.by(h.state(), 0);
        rest(h);
        slow.by(h.state(), 900);
        edit(h.state_mut());
        h.step();
        let (mut hidden, mut preparing) = (false, false);
        while !shown_at(h.state()) {
            h.step();
            hidden |= h.query_by_label(NOT_HIDDEN).is_some();
            preparing |= h.query_by_label(PREPARING).is_some();
            std::thread::sleep(Duration::from_millis(5));
        }
        h.step();
        assert!(h.query_by_label(NOT_HIDDEN).is_none() && h.query_by_label(PREPARING).is_none());
        (hidden, preparing)
    };
    let colour = |app: &SpliceApp| app.doc.project().clip(&squares).unwrap().color.clone().unwrap();
    let grade = |app: &mut SpliceApp| {
        let c = splice_model::schema::ClipColor { exposure: Some(-0.5), ..colour(app) };
        app.run(Command::SetColour(squares.clone(), Some(Box::new(c)))).unwrap();
    };
    assert_eq!(again(&mut h, &grade), (false, true));
    let softer = |app: &mut SpliceApp| {
        let mut c = colour(app);
        c.secondaries.as_mut().unwrap()[0].correction.as_mut().unwrap().blur = Some(5.0);
        app.run(Command::SetColour(squares.clone(), Some(Box::new(c)))).unwrap();
    };
    assert_eq!(again(&mut h, &softer), (true, false));
    // A correction beside it hides nothing.
    let beside = |app: &mut SpliceApp| {
        let mut c = (**app.doc.project().clip(&squares).unwrap()).clone();
        let correction = Some(Correction { exposure: Some(-0.5), ..Default::default() });
        secondary::add(&mut c, Secondary { correction, ..Default::default() }).unwrap();
        app.run(Command::SetColour(squares.clone(), c.color.map(Box::new))).unwrap();
    };
    assert_eq!(again(&mut h, &beside), (false, true));
    // An adjustment over it that is switched on does.
    let at = rate().frames(96);
    h.state_mut().run(Command::NewAdjustment { lane: None, at }).unwrap();
    let over = h.state().doc.editor.selected.clone().expect("the adjustment");
    h.state_mut().run(Command::SetEnabled(over.clone(), false)).unwrap();
    hide(h.state_mut(), &over);
    let on = |app: &mut SpliceApp| app.run(Command::SetEnabled(over.clone(), true)).unwrap();
    assert_eq!(again(&mut h, &on), (true, false));
}

/// The picture alone on the screen says so itself when the editor, which does, is behind it. On
/// another screen than the editor's there is the picture and nothing else.
#[test]
fn full_screen_says_so_where_the_editor_cannot_be_seen() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-full");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let squares = cut(&mut app, &files(&dir));
    app.run(Command::Seek(rate().frames(120))).unwrap();
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    let screen = |name: &str, x| Screen { name: name.into(), position: (x, 0), size: (1920, 1080) };
    h.state().full_screen.screens.set(vec![screen("left", 0), screen("right", 1920)]);
    // (Where the editor's window is comes from the window system.)
    let place = egui::Rect::from_min_size(egui::pos2(2000.0, 100.0), egui::vec2(1366.0, 768.0));
    h.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().outer_rect = Some(place);
    for (on, times) in [(1, 2), (0, 1)] {
        h.state_mut().run(Command::FullScreenOn(on)).unwrap();
        step_until(&mut h, "the window", |a| a.full_screen.size().is_some());
        rest(&mut h);
        slow.by(h.state(), 1200);
        if on == 1 {
            hide(h.state_mut(), &squares)
        } else {
            blend(h.state_mut(), &squares)
        }
        let said = if on == 1 { NOT_HIDDEN } else { PREPARING };
        let mut most = 0;
        h.step();
        while !shown_at(h.state()) {
            h.step();
            let now = h.query_all_by_label(said).count();
            if now > most && on == 1 {
                shoot(&mut h, "slow-04-full-screen");
            }
            most = most.max(now);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(most, times, "in the editor, and in the window over it (screen {on})");
        h.step();
        h.step();
        assert_eq!(h.query_all_by_label(said).count(), 0, "nothing is said any more");
    }
}

/// A program that cannot be made is the picture's error at rest, and nobody has to touch anything
/// for it to be tried again.
#[test]
fn a_picture_that_failed_at_rest_comes_by_itself() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-refused");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clips = files(&dir);
    let squares = cut(&mut app, &clips);
    app.run(Command::Seek(rate().frames(120))).unwrap();
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    rest(&mut h);
    slow.by(h.state(), 0);
    let gpu = h.state().gpu.as_ref().unwrap().gpu.clone();
    gpu.refuse_pipelines(1);
    hide(h.state_mut(), &squares);
    let failed = |a: &SpliceApp| matches!(&a.program.last, Drawn::Unavailable(e) if e.contains("refused"));
    step_until(&mut h, "the error", failed);
    let since = Instant::now();
    assert_eq!(seen(h.state()), Seen::Nothing);
    assert!(h.state().program.renderer.tries_again().is_some(), "the interface is woken for it");
    step_until(&mut h, "the picture", |a| shown_at(a) && !failed(a));
    println!("there {:?} after the error", since.elapsed());
    assert!(since.elapsed() > Duration::from_secs(2), "tried again at once");
    assert_eq!(seen(h.state()), Seen::Hidden);
    assert_eq!(h.state().program.renderer.tries_again(), None);
    // The source monitor, whose pictures of a file are drawn by the interface.
    slow.by(h.state(), 0);
    gpu.refuse_pipelines(1);
    let id = common::media_id(h.state(), &clips[1]);
    h.state_mut().run(Command::OpenSource(id)).unwrap();
    // (Seen half a second after it was refused: it can be made that much before it is asked for again.)
    let opened = Instant::now();
    while !h.state().source.status.contains("refused") {
        assert!(opened.elapsed() < Duration::from_secs(60), "the source's error");
        h.step();
        std::thread::sleep(Duration::from_millis(500));
    }
    assert!(h.state().source.tries_again().is_some());
    step_until(&mut h, "the source's picture", |a| look(a, &a.source.view) == Seen::Open);
    assert!(h.state().source.status.is_empty() && h.state().source.tries_again().is_none());
}

/// The colour page's picture without the grade is not shown unfinished either, and is no error.
#[test]
fn the_picture_before_the_grade_waits_with_the_one_after() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-before");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let squares = cut(&mut app, &files(&dir));
    let grade = splice_model::schema::ClipColor { exposure: Some(-0.5), ..Default::default() };
    app.run(Command::SetColour(squares.clone(), Some(Box::new(grade)))).unwrap();
    blend(&mut app, &squares);
    app.run(Command::Seek(rate().frames(120))).unwrap();
    app.run(Command::Select(vec![squares], SelectMode::Replace)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    rest(&mut h);
    slow.by(h.state(), 700);
    h.state_mut().colour.split = Some(0.5);
    let mut late = false;
    let started = Instant::now();
    loop {
        h.step();
        let (_, error) = h.state().program.renderer.grid();
        assert!(error.is_none(), "{error:?}");
        let there = shown_at(h.state()) && h.state().program.renderer.extra_ready();
        late |= !there;
        if there {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "it never comes");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(late, "nothing was slow");
    let gpu = h.state().gpu.clone().unwrap();
    let (_, _, px) = h.state().program.extra_view.read_display(&gpu).expect("a second picture");
    assert!(px.iter().any(|v| *v > 200), "it is black");
}

/// Proxies are other files: what they take is made when they are switched on.
#[test]
fn proxies_switched_on_are_gone_through_anew() {
    let _slow = Slow::new();
    let dir = common::scratch("slow-proxies");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let squares = cut(&mut app, &files(&dir));
    // (Not what a hidden part would take: that is made for the clip at the playhead.)
    blend(&mut app, &squares);
    let ids = app.doc.project().media.iter().map(|m| m.id.clone()).collect();
    app.run(Command::Proxies(Do::Make(ids))).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "the proxies", |a| {
        let jobs = a.proxies.jobs();
        !jobs.is_empty() && jobs.iter().all(|j| j.state == State::Done)
    });
    rest(&mut h);
    let gpu = h.state().gpu.as_ref().unwrap().gpu.clone();
    let before = gpu.pipelines().0;
    h.state_mut().run(Command::Proxies(Do::Show(true))).unwrap();
    rest(&mut h);
    assert!(gpu.pipelines().0 > before, "proxies take nothing new: this shows nothing");
    let lacked = gpu.lacked();
    h.state_mut().run(Command::Seek(rate().frames(120))).unwrap();
    step_until(&mut h, "the other clip", shown_at);
    assert_eq!(seen(h.state()), Seen::Open);
    assert_eq!(gpu.lacked(), lacked, "its proxy had to wait");
}

/// Nothing is said in a new project of a picture that the old one was waiting for.
#[test]
fn a_new_project_does_not_wait_for_the_old_ones_picture() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-new");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let squares = cut(&mut app, &files(&dir));
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    rest(&mut h);
    slow.by(h.state(), 2000);
    hide(h.state_mut(), &squares);
    h.state_mut().run(Command::Seek(rate().frames(120))).unwrap();
    step_until(&mut h, "a word about it", |a| a.program.renderer.preparing().is_some());
    h.state_mut().dialog = None;
    let again = Command::NewProject { name: "Empty".into(), width: 640, height: 360, rate: rate() };
    h.state_mut().run(again).unwrap();
    assert_eq!(h.state().program.renderer.preparing(), None);
    for _ in 0..20 {
        h.step();
        assert!(h.query_by_label(PREPARING).is_none());
    }
}

/// The project is a clip with noise in it, with the playhead on it.
fn noisy(app: &mut SpliceApp, dir: &Path) -> ClipId {
    let path = dir.join("noisy.mp4");
    // (Shades: on a flat grey ffmpeg's noise, which repeats from line to line, looks like a cut.)
    let picture = "nullsrc=s=640x360:r=24:d=4,format=yuv420p,geq=lum='90+50*sin(X/90)*cos(Y/70)':cb=118:cr=136,\
                   noise=alls=16:allf=t";
    let tags = ["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"];
    let sound = ["-f", "lavfi", "-i", "sine=r=48000:f=330:d=4", "-c:v", "libx264", "-crf", "4", "-g", "12"];
    tm::ffmpeg(&[&["-f", "lavfi", "-i", picture][..], &sound, &tags, &[path.to_str().unwrap()]].concat());
    cut(app, &[path]);
    let clip = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).unwrap().id.clone();
    app.run(Command::Seek(rate().frames(30))).unwrap();
    clip
}

/// Its noise is reduced, with so many frames on each side.
fn reduce(app: &mut SpliceApp, clip: &ClipId, frames: u32) {
    let noise =
        serde_json::json!({"luma": 3.0, "lumaGrain": 45, "color": 3.0, "colorGrain": 40, "levels": [1, 1, 1, 1, 1]});
    let mut fx = ClipFx::of(app.doc.project().clip(clip).unwrap());
    fx.denoise = Some(serde_json::from_value(serde_json::json!({"noise": noise, "frames": frames})).unwrap());
    app.run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
}

fn picture(h: &App<'_>) -> Vec<u8> {
    h.state().program.view.read_display(h.state().gpu.as_ref().unwrap()).unwrap().2
}

/// Noise reduction switched on where the playhead stands: the picture before stays until the clean one
/// is there, which is never seen by halves, and the interface goes on. Once all is made, neither
/// playing nor stopping makes anything or waits.
#[test]
fn a_clip_is_cleaned_when_all_it_takes_is_there_and_playing_and_stopping_take_nothing_more() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-noise");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = noisy(&mut app, &dir);
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    rest(&mut h);
    let noisy = picture(&h);
    // Within the frame, which takes another way to draw the clip as well; then with the frames beside
    // it, which takes nothing but shaders of its own.
    let (mut before, mut firsts, mut worst) = (noisy, Vec::new(), Duration::ZERO);
    for frames in [0, 1] {
        slow.by(h.state(), 120);
        reduce(h.state_mut(), &clip, frames);
        let (asked, mut said) = (Instant::now(), None);
        let first = loop {
            step(&mut h, &mut worst);
            if h.query_by_label(PREPARING).is_some() {
                said.get_or_insert(asked.elapsed());
            }
            let now = picture(&h);
            if now != before {
                break now;
            }
            assert!(asked.elapsed() < Duration::from_secs(60), "it is never cleaned");
        };
        println!("{frames}: clean after {:?}, said after {said:?}, slowest step {worst:?}", asked.elapsed());
        assert!(asked.elapsed() > Duration::from_millis(500), "nothing was slow");
        // (All its shaders one after the other would take two seconds and more.)
        assert!(said.expect("it is said") < Duration::from_millis(1200), "said after {said:?}");
        before = first.clone();
        firsts.push(first);
    }
    assert!(worst < STILL, "the interface stood still for {worst:?}");
    rest(&mut h);
    let gpu = h.state().gpu.as_ref().unwrap().gpu.clone();
    // Two frames each side, though nobody has asked for them yet.
    let made = gpu.pipelines();
    reduce(h.state_mut(), &clip, 2);
    let started = Instant::now();
    while picture(&h) == firsts[1] {
        assert!(h.query_by_label(PREPARING).is_none(), "it waits");
        assert!(started.elapsed() < Duration::from_secs(30), "it never comes");
        h.step();
    }
    rest(&mut h);
    let clean = picture(&h);
    for from in [30, 0] {
        h.state_mut().run(Command::Seek(rate().frames(from))).unwrap();
        h.state_mut().play_program(1.0);
        step_until(&mut h, "it plays", |a| {
            a.program.renderer.shown().is_some_and(|s| s.1 && s.0 > rate().frames(from + 4))
        });
        h.state_mut().stop_program();
        h.state_mut().run(Command::Seek(rate().frames(30))).unwrap();
        while !shown_at(h.state()) {
            h.step();
            assert!(h.query_by_label(PREPARING).is_none(), "stopping waits");
        }
        h.step();
        assert!(picture(&h) == clean, "stopped, played from {from}: another picture");
    }
    // As at first: those were the whole pictures.
    let mut now = clean;
    for frames in [1, 0] {
        reduce(h.state_mut(), &clip, frames);
        let started = Instant::now();
        while picture(&h) == now {
            assert!(started.elapsed() < Duration::from_secs(30), "it never comes");
            h.step();
        }
        now = picture(&h);
        assert!(now == firsts[frames as usize], "{frames}: what was shown first was not the clean picture");
    }
    assert_eq!(gpu.pipelines(), made, "something was left to make");
}

/// A shader of the noise reduction that cannot be made: the clip is shown as it is, that is said, and
/// it is cleaned by itself a while later.
#[test]
fn a_clip_that_could_not_be_cleaned_at_rest_is_cleaned_by_itself() {
    let mut slow = Slow::new();
    let dir = common::scratch("slow-noise-refused");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let clip = noisy(&mut app, &dir);
    // (The rest of the picture has been drawn before: what is asked for next is the noise reduction's.)
    reduce(&mut app, &clip, 0);
    let mut h = harness(app, Some(rs), [1366.0, 768.0]);
    rest(&mut h);
    slow.by(h.state(), 0);
    h.state().gpu.as_ref().unwrap().gpu.refuse_pipelines(1);
    reduce(h.state_mut(), &clip, 1);
    let said =
        |a: &SpliceApp| a.program.renderer.notices().iter().any(|n| n.to_string().contains("could not be reduced"));
    step_until(&mut h, "the notice", said);
    let since = Instant::now();
    h.step();
    let noisy = picture(&h);
    assert!(h.state().program.renderer.tries_again().is_some(), "the interface is woken for it");
    step_until(&mut h, "the clean picture", |a| shown_at(a) && !said(a));
    assert!(since.elapsed() > Duration::from_secs(2), "tried again at once");
    h.step();
    assert!(picture(&h) != noisy, "the notice went, the noise did not");
    assert_eq!(h.state().program.renderer.tries_again(), None);
}
