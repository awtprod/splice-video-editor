//! Blur, sharpening, grain and a hidden selection through scripted interface sessions on the
//! software GPU: the effect controls' groups, keyframes, resets, and that what is hidden stays
//! hidden on the monitor, in the split, in the timeline's thumbnails, in a pasted grade and in the
//! exported file.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use serde_json::{Value, json};
use splice_app::app::{SpliceApp, Tab};
use splice_app::clipboard::ClipEdit;
use splice_app::commands::{Command, SelectMode};
use splice_app::dialogs::Dialog;
use splice_app::export::{ExportSettings, Mixdown, Span};
use splice_app::grade::GradeCopy;
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_app::queue::State;
use splice_model::edit::attributes::Attributes;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::{Clip, ClipColor, ClipKind, Keyframe};
use splice_model::{ClipId, FrameRate, Time};
use splice_testmedia as tm;

type App<'a> = Harness<'a, SpliceApp>;

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn from<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// Keyframes at frames.
fn keys<const N: usize>(at: [(i64, f64); N]) -> Vec<Keyframe> {
    at.map(|(frame, value)| from(json!({"time": rate().frames(frame), "value": value}))).into()
}

fn rate() -> FrameRate {
    FrameRate::new(24, 1).unwrap()
}

/// Fine upright lines ("writing") in the left half, flat grey in the right one.
fn lines(dir: &Path) -> PathBuf {
    let path = dir.join("lines.mov");
    let code = "'if(lt(X,320),if(lt(mod(X,8),4),220,40),128)'";
    let picture = format!("nullsrc=s=640x360:r=24:d=2,format=gbrp,geq=r={code}:g={code}:b={code}");
    let filter = "scale=out_color_matrix=bt709:out_range=tv,format=yuv444p10le";
    let mut args = vec!["-f", "lavfi", "-i", &picture, "-vf", filter, "-c:v", "prores_ks", "-profile:v", "4"];
    args.extend(["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]);
    args.push(path.to_str().unwrap());
    tm::ffmpeg(&args);
    path
}

/// The lines once on V1, selected, with `tab` open.
fn opened<'a>(name: &str, tab: Tab) -> Option<(App<'a>, ClipId, PathBuf)> {
    let dir = common::scratch(name);
    let media = lines(&dir);
    let (mut app, rs) = gpu_app(&dir)?;
    app.run(Command::NewProject { name: "Finish".into(), width: 640, height: 360, rate: rate() }).unwrap();
    app.run(Command::Import(vec![media.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &media);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let clip = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).map(|c| c.id.clone()).unwrap();
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    app.show_tab(tab);
    let mut h = harness(app, Some(rs), [1600.0, 1400.0]);
    settle(&mut h);
    let fold: &[&str] = if tab == Tab::Colour { &["Basic", "Wheels", "Curves", "Look LUT"] } else { &["Speed ramp"] };
    for group in fold {
        h.get_all_by_label_contains(group).next().unwrap().click();
        settle(&mut h);
    }
    Some((h, clip, dir))
}

/// Waits until the paused monitor shows the playhead's frame of the current project.
fn settle(h: &mut App<'_>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut still = 0;
    while still < 3 {
        h.step();
        let a = h.state();
        let there = a.program.last != Drawn::Waiting && a.program.renderer.shown() == Some((a.doc.editor.time, false));
        still = if there { still + 1 } else { 0 };
        assert!(Instant::now() < deadline, "the program monitor did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[track_caller]
fn click(h: &mut App<'_>, label: &str) {
    h.get_by_label(label).click();
    settle(h);
}

/// Clicks what may be scrolled out of the panel.
#[track_caller]
fn reach(h: &mut App<'_>, label: &str) {
    h.get_by_label(label).scroll_to_me();
    settle(h);
    click(h, label);
}

fn open_group(h: &mut App<'_>, title: &str) {
    h.get_by_label(title).click();
    settle(h);
}

/// Types into the number on the row called `label` in the effect controls, by the keyboard alone.
#[track_caller]
fn enter_fx(h: &mut App<'_>, label: &str, text: &str) {
    // (The group's title may be the same word. The number is beside the name, or under it.)
    h.get_all_by_label(label).last().unwrap().scroll_to_me();
    settle(h);
    let row = h.get_all_by_label(label).last().unwrap().rect();
    let numbers = h.get_all_by_role(Role::SpinButton).filter(|n| {
        let by = n.rect().center().y - row.center().y;
        n.rect().min.x > row.min.x && (-6.0..40.0).contains(&by)
    });
    let number = numbers.min_by(|a, b| a.rect().min.y.total_cmp(&b.rect().min.y));
    number.unwrap_or_else(|| panic!("no number beside {label}")).focus();
    typed(h, text);
}

/// Types into the number a screen reader calls `label`.
#[track_caller]
fn enter(h: &mut App<'_>, label: &str, text: &str) {
    let node = h.get_all_by_label(label).find(|n| n.accesskit_node().role() == Role::SpinButton);
    node.unwrap_or_else(|| panic!("no number called {label}")).focus();
    typed(h, text);
}

fn typed(h: &mut App<'_>, text: &str) {
    h.step();
    h.step();
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, text);
    press(h, Modifiers::NONE, Key::Enter);
    settle(h);
}

fn clip_of(h: &App<'_>, id: &ClipId) -> Clip {
    (**h.state().doc.project().clip(id).unwrap()).clone()
}

fn depth(h: &App<'_>) -> usize {
    h.state().doc.editor.undo_depth()
}

fn undo(h: &mut App<'_>) {
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    settle(h);
}

type Picture = (u32, u32, Vec<u8>);

fn monitor(h: &App<'_>) -> Picture {
    h.state().program.view.read_display(&h.state().gpu.clone().unwrap()).unwrap()
}

/// The spread (standard deviation) of the green codes in a part of a picture.
fn spread((w, h, px): &Picture, (u0, u1): (f64, f64), (v0, v1): (f64, f64)) -> f64 {
    let at = |r: f64, n: u32| (r * f64::from(n)) as u32;
    let stride = px.len() / (w * h) as usize;
    let codes: Vec<f64> = (at(v0, *h)..at(v1, *h))
        .flat_map(|y| (at(u0, *w)..at(u1, *w)).map(move |x| (y * w + x) as usize * stride + 1))
        .map(|i| f64::from(px[i]))
        .collect();
    let mean = codes.iter().sum::<f64>() / codes.len() as f64;
    (codes.iter().map(|c| (c - mean).powi(2)).sum::<f64>() / codes.len() as f64).sqrt()
}

/// Where the lines are, and the flat half.
const LINES: (f64, f64) = (0.1, 0.4);
const FLAT: (f64, f64) = (0.6, 0.9);
const TALL: (f64, f64) = (0.3, 0.7);

/// The frame at the playhead, exported and decoded.
fn exported(h: &mut App<'_>, dir: &Path, name: &str) -> Picture {
    h.state_mut().focus = splice_app::app::Focus::Program;
    h.state_mut().run(Command::Action(Action::MarkIn)).unwrap();
    h.state_mut().run(Command::Action(Action::MarkOut)).unwrap();
    let out = dir.join(format!("{name}.mov"));
    let mut s = ExportSettings::new(name, dir);
    s.path = out.clone();
    s.span = Span::InOut;
    s.mixdown = Mixdown::None;
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(h, "the export", |a| a.export.is_none());
    if let Some(State::Failed(why, _)) = h.state().queue.jobs.last().map(|j| &j.state) {
        panic!("the export of {name} failed: {why}");
    }
    h.step();
    if let Some(close) = h.query_by_label("Close") {
        close.click();
    }
    settle(h);
    let filter = "scale=in_color_matrix=bt709:in_range=tv:out_range=pc:flags=accurate_rnd+full_chroma_int,format=rgb24";
    let file = out.to_str().unwrap();
    let args = ["-v", "error", "-i", file, "-frames:v", "1", "-vf", filter, "-f", "rawvideo", "-"];
    (640, 360, tm::ffmpeg_output(&args))
}

#[test]
fn blur_sharpening_and_grain_are_typed_undone_and_reset_each_by_itself() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("finish-panel", Tab::Effects) else { return };
    let plain = monitor(&h);
    let there = spread(&plain, LINES, TALL);
    assert!(there > 30.0 && spread(&plain, FLAT, TALL) < 1.0, "lines and a flat half: {there}");
    for group in ["Blur", "Sharpen", "Grain"] {
        open_group(&mut h, group);
    }
    shoot(&mut h, "finish-01-groups");
    // Blur: one step, gone from the picture when it is undone.
    let steps = depth(&h);
    enter_fx(&mut h, "Blur", "2");
    assert_eq!(depth(&h), steps + 1);
    let amount = |h: &App<'_>, field: &str| clip_of(h, &clip).finish.as_ref().and_then(|f| f.value(field));
    assert_eq!(amount(&h, "blur.amount"), Some(2.0));
    assert!(spread(&monitor(&h), LINES, TALL) < there * 0.05);
    undo(&mut h);
    assert!(monitor(&h) == plain && clip_of(&h, &clip).finish.is_none(), "as it was");
    // One way only: upright lines stand a blur up and down.
    enter_fx(&mut h, "Blur", "2");
    reach(&mut h, "Only up and down");
    assert!((spread(&monitor(&h), LINES, TALL) - there).abs() < 1.0);
    reach(&mut h, "Only across");
    let across = monitor(&h);
    assert!(spread(&across, LINES, TALL) < there * 0.05);
    // The exported file is the monitor's picture (its codes are another display's: compared by
    // what is left of the lines).
    let file = exported(&mut h, &dir, "blurred");
    assert!(spread(&file, LINES, TALL) < there * 0.05, "{}", spread(&file, LINES, TALL));
    // Grain on the flat half; coloured or not, another pattern, all kept with the clip.
    enter_fx(&mut h, "Grain", "50");
    let grainy = monitor(&h);
    let strength = spread(&grainy, FLAT, TALL);
    assert!(strength > 5.0, "grain: {strength}");
    reach(&mut h, "New pattern");

    let other = monitor(&h);
    assert!(other != grainy, "another pattern");
    assert!((spread(&other, FLAT, TALL) - strength).abs() < strength * 0.05, "of the same strength");
    let coloured =
        |p: &Picture| p.2.as_chunks::<4>().0.iter().filter(|c| c[0].abs_diff(c[2]) > 3).count() * 4 > p.2.len() / 5;
    assert!(!coloured(&other));
    reach(&mut h, "Coloured grain");
    assert!(coloured(&monitor(&h)), "in colour");
    shoot(&mut h, "finish-02-used");
    // Each is reset by itself.
    reach(&mut h, "Reset grain");
    assert!(monitor(&h) == across, "the blur alone");
    let left = clip_of(&h, &clip).finish.unwrap();
    assert!(left.grain.is_none() && left.blur.is_some());
    enter_fx(&mut h, "Sharpen", "200");
    enter_fx(&mut h, "Threshold", "0");
    reach(&mut h, "Reset blur");
    assert!(spread(&monitor(&h), LINES, TALL) > there * 1.02, "sharper than it was");
    // Bypass switches them off, "Reset effects" removes them.
    reach(&mut h, "Bypass effects");
    assert!(monitor(&h) == plain, "switched off");
    reach(&mut h, "Bypass effects");
    reach(&mut h, "Reset effects");
    assert!(monitor(&h) == plain && clip_of(&h, &clip).finish.is_none(), "as it was");
}

#[test]
fn a_blur_is_keyframed_copied_as_an_attribute_and_saved() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("finish-keys", Tab::Effects) else { return };
    let plain = spread(&monitor(&h), LINES, TALL);
    open_group(&mut h, "Blur");
    h.get_all_by_label("Blur").last().unwrap().scroll_to_me();
    settle(&mut h);
    reach(&mut h, "Animate blur");
    h.state_mut().run(Command::Seek(rate().frames(24))).unwrap();
    settle(&mut h);
    enter_fx(&mut h, "Blur", "2");
    let keys = |h: &App<'_>, id: &ClipId| -> Vec<f64> {
        let k = clip_of(h, id).keyframes.unwrap_or_default();
        k.get("finish.blur.amount").into_iter().flatten().map(|k| k.value).collect()
    };
    assert_eq!(keys(&h, &clip), [0.0, 2.0]);
    assert!(spread(&monitor(&h), LINES, TALL) < plain * 0.05, "blurred at the second key");
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    settle(&mut h);
    assert!((spread(&monitor(&h), LINES, TALL) - plain).abs() < 0.01, "and not at the first");
    shoot(&mut h, "finish-03-keys");
    // On another clip with the attributes' effects, its keyframes too.
    h.state_mut().run(Command::Seek(rate().frames(48))).unwrap();
    h.state_mut().run(Command::Place(PlaceMode::Append)).unwrap();
    settle(&mut h);
    let clips = h.state().doc.project().clips.clone();
    let other = clips.iter().find(|c| c.kind == ClipKind::Video && c.id != clip).unwrap().id.clone();
    h.state_mut().run(ClipEdit::Copy(vec![clip.clone()]).into()).unwrap();
    let what = Attributes { effects: true, ..Attributes::default() };
    h.state_mut().run(ClipEdit::Attributes(vec![other.clone()], what).into()).unwrap();
    assert_eq!(keys(&h, &other), [0.0, 2.0]);
    // Saved and opened again.
    let path = dir.join("keys.splice");
    h.state_mut().run(Command::SaveAs(path.clone())).unwrap();
    common::settle(h.state_mut());
    let saved = h.state().doc.project().clone();
    let mut again = common::app(&dir);
    again.run(Command::Open(path)).unwrap();
    assert_eq!(*again.doc.project(), saved);
}

/// A window over the lines, which hides them with a mosaic.
fn hide(h: &mut App<'_>) {
    click(h, "+ Correction");
    let window = h.get_all_by_label("Window").find(|n| n.accesskit_node().role() == Role::ComboBox);
    window.expect("the window's shapes").click();
    h.step();
    h.step();
    click(h, "Rectangle");
    enter(h, "Correction 1 window centre x", "25");
    enter(h, "Correction 1 window feather", "0");
    enter(h, "Correction 1 mosaic", "8");
}

/// Set on the colour page; hidden with the grade bypassed, on both sides of the split, in the
/// thumbnails and in the file.
#[test]
fn what_is_hidden_stays_hidden_everywhere_it_is_shown() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("finish-hide", Tab::Colour) else { return };
    let plain = monitor(&h);
    let there = spread(&plain, LINES, TALL);
    let keys = |h: &App<'_>| h.state().strips.keys().iter().map(|k| k.hidden).collect::<Vec<_>>();
    assert!(!keys(&h).is_empty() && keys(&h).iter().all(|hidden| !hidden), "thumbnails of the picture as it is");
    hide(&mut h);
    let hidden = monitor(&h);
    let limit = there * 0.12;
    assert!(spread(&hidden, LINES, TALL) < limit, "{} of {there}", spread(&hidden, LINES, TALL));
    h.get_by_label_contains("A soft edge shows part of what is under it");
    shoot(&mut h, "finish-04-hidden");
    // The timeline's thumbnails, made of the source, are covered now.
    (0..3).for_each(|_| h.step());
    assert!(keys(&h).iter().any(|hidden| *hidden), "the filmstrip asks for covered thumbnails");
    // With the grade bypassed.
    reach(&mut h, "Bypass");
    assert!(spread(&monitor(&h), LINES, TALL) < limit);
    reach(&mut h, "Bypass");
    // The split's "before" side.
    let p = h.state_mut().shown_project();
    h.state_mut().colour.split = Some(0.5);
    let before = h.state_mut().before_project(&p).expect("a before");
    assert!(splice_engine::secondary::hides(before.clip(&clip).unwrap()), "the ungraded picture hides it too");
    h.state_mut().colour.split = None;
    settle(&mut h);
    // The correction's own reset is of its colour; what it hides has another.
    enter(&mut h, "Correction 1 exposure", "1");
    reach(&mut h, "Reset Correction 1's correction");
    assert!(monitor(&h) == hidden, "still hidden, without the exposure");
    let file = exported(&mut h, &dir, "hidden");
    assert!(spread(&file, LINES, TALL) < limit, "{}", spread(&file, LINES, TALL));
    // Handed to another program, which shows what is under it: said before anything else.
    let mut out = splice_app::timeline_io::TimelineExport::new("handed over", &dir);
    out.formats = vec!["fcpxml".into()];
    h.state_mut().run(Command::ExportTimeline(Box::new(out))).unwrap();
    step_until(&mut h, "the timeline's export", |a| a.dialog.is_some());
    let Some(Dialog::Notes(_, lines)) = &h.state().dialog else { panic!("no report") };
    assert!(
        lines[0].starts_with("WARNING: hidden parts of the picture (a face, a number plate) will be visible"),
        "{lines:#?}"
    );
    assert!(lines[1].starts_with("Wrote 2 files"), "{lines:#?}");
    (0..3).for_each(|_| h.step());
    shoot(&mut h, "finish-06-report");
    h.state_mut().dialog = None;
    settle(&mut h);
    reach(&mut h, "Reset what Correction 1 hides");
    assert!(monitor(&h) == plain, "the window alone changes nothing");
    undo(&mut h);
    // A pasted grade, and pasted attributes, that show it say so.
    let told = |h: &App<'_>| h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    h.state_mut().run(Command::Seek(rate().frames(48))).unwrap();
    h.state_mut().run(Command::Place(PlaceMode::Append)).unwrap();
    settle(&mut h);
    let clips = h.state().doc.project().clips.clone();
    let other = clips.iter().find(|c| c.kind == ClipKind::Video && c.id != clip).unwrap().id.clone();
    let grade: ClipColor = serde_json::from_value(serde_json::json!({"exposure": 0.5})).unwrap();
    h.state_mut().run(Command::SetColour(other.clone(), Some(Box::new(grade)))).unwrap();
    h.state_mut().run(Command::CopyGrade(other.clone())).unwrap();
    h.state_mut().run(Command::PasteGrade(vec![clip.clone()])).unwrap();
    assert!(told(&h).contains("What a clip hid is visible now"), "{}", told(&h));
    undo(&mut h);
    assert!(!told(&h).contains("visible now"), "it is hidden again: {}", told(&h));
    h.state_mut().run(ClipEdit::Copy(vec![other]).into()).unwrap();
    let what = Attributes { colour: true, ..Attributes::default() };
    h.state_mut().run(ClipEdit::Attributes(vec![clip.clone()], what).into()).unwrap();
    assert!(told(&h).contains("What a clip hid is visible now"), "{}", told(&h));

    // So with a mosaic over the whole clip, when the other clip's effects take its place.
    let set = |h: &mut App<'_>, finish: serde_json::Value| {
        let mut fx = splice_app::effects::ClipFx::of(h.state().doc.project().clip(&clip).unwrap());
        fx.finish = serde_json::from_value(finish).unwrap();
        h.state_mut().run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
    };
    let what = Attributes { effects: true, ..Attributes::default() };
    for (finish, says) in [(serde_json::json!({"mosaic": {"amount": 8}}), true), (serde_json::json!({}), false)] {
        set(&mut h, finish);
        h.state_mut().status = None;
        h.state_mut().run(ClipEdit::Attributes(vec![clip.clone()], what).into()).unwrap();
        assert_eq!(told(&h).contains("What a clip hid is visible now"), says, "{}", told(&h));
    }
}

/// A grade, pasted attributes and a look that hide another place than before, or less, say so; those
/// that hide as much say nothing.
#[test]
fn a_grade_that_hides_another_place_says_what_is_no_longer_hidden() {
    let _serial = serial();
    let Some((mut h, one, dir)) = opened("finish-other", Tab::Colour) else { return };
    h.state_mut().run(Command::Seek(rate().frames(48))).unwrap();
    h.state_mut().run(Command::Place(PlaceMode::Append)).unwrap();
    settle(&mut h);
    let clips = h.state().doc.project().clips.clone();
    let two = clips.iter().find(|c| c.kind == ClipKind::Video && c.id != one).unwrap().id.clone();
    let window = |x: f64| json!({"shape": "rectangle", "x": x, "y": 50, "width": 40, "height": 40});
    let key = |v: f64| keys([(0, v), (24, v + 1.0)]);
    let hide = |s: Value| GradeCopy { color: Some(from(json!({"secondaries": [s]}))), keys: Vec::new() };
    let left = hide(json!({"id": 1, "window": window(25.0), "correction": {"mosaic": 12}}));
    let keyed = |name: &str, v: f64| GradeCopy { keys: vec![(name.into(), key(v))], ..left.clone() };
    let red = |exposure: f64, bypass: bool| {
        let red = json!({"id": 1, "qualifier": {"hue": {"low": 330, "high": 30}}, "correction": {"mosaic": 12}});
        GradeCopy {
            color: Some(from(json!({"exposure": exposure, "grade": {"bypass": bypass}, "secondaries": [red]}))),
            keys: Vec::new(),
        }
    };
    let range = json!({"hue": {"low": 330, "high": 30}});
    let ranged = hide(json!({"id": 1, "window": window(25.0), "qualifier": range, "correction": {"mosaic": 12}}));
    let bare = hide(json!({"id": 1, "window": window(25.0)}));
    let (gone, less) = (Some("What a clip hid is visible now"), Some("What a clip hid may be visible now"));
    let cases = [
        ("another place", &left, &hide(json!({"id": 1, "window": window(75.0), "correction": {"mosaic": 12}})), less),
        ("smaller squares", &left, &hide(json!({"id": 1, "window": window(25.0), "correction": {"mosaic": 3}})), less),
        ("a cover that moves", &left, &keyed("secondary.1.window.x", 25.0), less),
        ("moving otherwise", &keyed("secondary.1.window.x", 25.0), &keyed("secondary.1.window.x", 30.0), less),
        ("squares that change", &left, &keyed("secondary.1.mosaic", 12.0), less),
        (
            "inverted",
            &left,
            &hide(json!({"id": 1, "invert": true, "window": window(25.0), "correction": {"mosaic": 12}})),
            less,
        ),
        ("a colour range in it", &left, &ranged, less),
        ("a colour range on another grade", &red(0.0, false), &red(1.0, false), less),
        ("nothing", &left, &bare, gone),
        // (Hidden by keyframes alone.)
        (
            "keyframes are gone",
            &GradeCopy { keys: vec![("secondary.1.blur".into(), key(8.0))], ..bare.clone() },
            &bare,
            gone,
        ),
        ("the same", &left, &left, None),
        (
            "larger squares, another number",
            &left,
            &hide(
                json!({"id": 4, "name": "Plate", "window": window(25.0), "correction": {"mosaic": 20, "exposure": 1}}),
            ),
            None,
        ),
        ("the same colour range, bypassed", &red(1.0, false), &red(1.0, true), None),
        ("a first cover", &bare, &left, None),
    ];
    let told = |h: &App<'_>| h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    let set = |h: &mut App<'_>, id: &ClipId, g: &GradeCopy| {
        // (The grade's keys are set with the playhead over the clip: a key is not set off it.)
        let start = h.state().doc.project().clip(id).unwrap().start;
        h.state_mut().run(Command::Seek(start)).unwrap();
        h.state_mut().run(Command::SetGrade(id.clone(), Box::new(g.clone()))).unwrap();
        assert!(!told(h).contains("visible now"), "one's own work on a grade says nothing: {}", told(h));
    };
    let check = |h: &App<'_>, what: &str, want: Option<&str>| match want {
        Some(text) => assert!(told(h).starts_with(text), "{what}: {}", told(h)),
        None => assert!(!told(h).contains("visible now"), "{what}: {}", told(h)),
    };
    for (what, before, after, want) in cases {
        for attributes in [false, true] {
            h.state_mut().notify("");
            set(&mut h, &one, before);
            set(&mut h, &two, after);
            if attributes {
                h.state_mut().run(ClipEdit::Copy(vec![two.clone()]).into()).unwrap();
                let colour = Attributes { colour: true, ..Attributes::default() };
                h.state_mut().run(ClipEdit::Attributes(vec![one.clone()], colour).into()).unwrap();
            } else {
                h.state_mut().run(Command::CopyGrade(two.clone())).unwrap();
                h.state_mut().run(Command::PasteGrade(vec![one.clone()])).unwrap();
            }
            check(&h, &format!("{what} (attributes: {attributes})"), want);
        }
    }
    // A look changes the colours a range selects, and nothing of what a window covers.
    let look = dir.join("look.cube");
    std::fs::write(&look, "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
    for (what, before, want) in [("a window", &left, None), ("a colour range", &red(0.0, false), less)] {
        h.state_mut().notify("");
        set(&mut h, &one, before);
        h.state_mut().run(Command::LoadLut(one.clone(), look.clone())).unwrap();
        check(&h, &format!("a look over {what}"), want);
    }
}

/// What the panel says about a cover that does not cover, and where the new controls are.
#[test]
fn the_panel_says_what_a_cover_needs() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("finish-words", Tab::Colour) else { return };
    // As the page opens, with everything over the corrections unfolded.
    for group in ["Basic", "Wheels", "Curves"] {
        h.get_all_by_label_contains(group).next().unwrap().scroll_to_me();
        settle(&mut h);
        h.get_all_by_label_contains(group).next().unwrap().click();
        settle(&mut h);
    }
    h.set_size(egui::vec2(1366.0, 768.0));
    settle(&mut h);
    h.get_by_label("+ Correction").scroll_to_me();
    settle(&mut h);
    let add = h.get_by_label("+ Correction").rect();
    click(&mut h, "+ Correction");
    // The new controls are in sight at once, where the buttons were or over it.
    let name = h.get_by_label("Selection").rect();
    shoot(&mut h, "finish-07-new-correction");
    assert!(name.max.y < add.max.y, "the new controls at {name:?}, the buttons were at {add:?}");
    let set = |h: &mut App<'_>, opacity: Option<f64>, key: Option<[f64; 2]>| {
        let mut window = json!({"shape": "rectangle", "x": 25, "y": 50, "width": 40, "height": 40});
        opacity.into_iter().for_each(|v| window["opacity"] = json!(v));
        let one = json!({"id": 1, "window": window, "correction": {"mosaic": 12}});
        let keys =
            key.into_iter().map(|k| ("secondary.1.window.opacity".into(), keys([(0, k[0]), (24, k[1])]))).collect();
        let grade = GradeCopy { color: Some(from(json!({"secondaries": [one]}))), keys };
        h.state_mut().run(Command::SetGrade(clip.clone(), Box::new(grade))).unwrap();
        settle(h);
        h.query_by_label_contains("Opacity is under 100 %").is_some()
    };
    assert!(!set(&mut h, None, None));
    assert!(set(&mut h, Some(90.0), None));
    assert!(!set(&mut h, Some(100.0), None));
    assert!(set(&mut h, None, Some([100.0, 60.0])));
    assert!(!set(&mut h, Some(50.0), Some([100.0, 100.0])), "the keyframes count, not the value under them");
    h.get_by_label_contains("8 % for letters of 5 % of the picture's height");
}

/// An adjustment clip that hides covers the thumbnails of the clips under it, and only those.
#[test]
fn an_adjustment_that_hides_covers_the_thumbnails_under_it() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("finish-adjust", Tab::Colour) else { return };
    h.state_mut().run(Command::Action(Action::NewAdjustmentClip)).unwrap();
    settle(&mut h);
    let p = h.state().doc.project().clone();
    let media = p.media.iter().find(|m| m.adjustment == Some(true)).expect("an adjustment").id.clone();
    let adjust = p.clips.iter().find(|c| c.media_id.as_ref() == Some(&media)).expect("its clip").id.clone();
    let covered = |h: &mut App<'_>| {
        let p = h.state().doc.project().clone();
        h.state_mut().hidden.of(&p).contains(&clip)
    };
    assert!(!covered(&mut h));
    let there = spread(&monitor(&h), LINES, TALL);
    let grade = |value: serde_json::Value| Some(Box::new(serde_json::from_value::<ClipColor>(value).unwrap()));
    let hiding = serde_json::json!({"secondaries": [{"id": 1, "correction": {"mosaic": 8.0}}]});
    h.state_mut().run(Command::SetColour(adjust.clone(), grade(hiding))).unwrap();
    settle(&mut h);
    assert!(covered(&mut h));
    assert!(spread(&monitor(&h), LINES, TALL) < there * 0.12);
    // Switched off it hides nothing.
    let off = serde_json::json!({"secondaries": [{"id": 1, "enabled": false, "correction": {"mosaic": 8.0}}]});
    h.state_mut().run(Command::SetColour(adjust, grade(off))).unwrap();
    assert!(!covered(&mut h));
    // Hidden by keyframes alone, in the middle of the clip only.
    let grade = GradeCopy {
        color: Some(from(json!({"secondaries": [{"id": 1}]}))),
        keys: vec![("secondary.1.mosaic".into(), keys([(0, 0.0), (12, 8.0), (24, 0.0)]))],
    };
    h.state_mut().run(Command::SetGrade(clip.clone(), Box::new(grade))).unwrap();
    assert!(covered(&mut h));
}

/// At the narrowest dock nothing of the new groups runs past the panel.
#[test]
fn the_groups_fit_a_narrow_panel() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("finish-narrow", Tab::Effects) else { return };
    for group in ["Blur", "Sharpen", "Grain"] {
        open_group(&mut h, group);
    }
    let zero = Time::ZERO;
    h.state_mut().run(Command::Seek(zero)).unwrap();
    reach(&mut h, "Animate blur");
    assert!(clip_of(&h, &clip).keyframes.is_some());
    h.set_size(egui::vec2(900.0, 1000.0));
    settle(&mut h);
    for (i, last) in ["Reset blur", "Reset sharpen", "Reset grain"].into_iter().enumerate() {
        h.get_by_label(last).scroll_to_me();
        settle(&mut h);
        shoot(&mut h, &format!("finish-05-narrow-{i}"));
        let (tab, left) = (h.get_by_label("Effect controls").rect(), h.get_by_label("Inspector").rect().min.x - 6.0);
        for n in h.query_all(egui_kittest::kittest::by().predicate(|_| true)) {
            let Some(b) = n.accesskit_node().bounding_box() else { continue };
            let inside = b.x0 as f32 >= left && b.y0 as f32 >= tab.max.y + 2.0 && b.x1 > b.x0;
            assert!(!inside || b.x1 as f32 <= 900.5, "{n:?} ends at {:.0}", b.x1);
        }
    }
}
