//! Flip, lens correction, luma key, mosaic, glow, vignette and drop shadow in the effect controls:
//! typed, undone in one step, reset each by itself, keyframed, copied as attributes and saved, and
//! the handles on the monitor staying on what they mark.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, shoot, type_text};
use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};
use splice_app::app::{SpliceApp, Tab};
use splice_app::clipboard::ClipEdit;
use splice_app::commands::{Command, SelectMode};
use splice_app::grade;
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_model::edit::attributes::Attributes;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::{Clip, ClipKind};
use splice_model::{ClipId, FrameRate, Time};
use splice_testmedia as tm;

type App<'a> = Harness<'a, SpliceApp>;

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn rate() -> FrameRate {
    FrameRate::new(24, 1).unwrap()
}

/// A shot with a lamp and straight lines: grey, a white disc at the upper left, bars.
fn shot(dir: &Path) -> PathBuf {
    let path = dir.join("shot.mov");
    let code = "'if(lt(hypot(X-150,Y-100),30),250,if(lt(mod(X,80),6)+lt(mod(Y,60),5),60,40+X/5))'";
    let picture = format!("nullsrc=s=640x360:r=24:d=2,format=gbrp,geq=r={code}:g={code}:b={code}");
    let filter = "scale=out_color_matrix=bt709:out_range=tv,format=yuv444p10le";
    let mut args = vec!["-f", "lavfi", "-i", &picture, "-vf", filter, "-c:v", "prores_ks", "-profile:v", "4"];
    args.extend(["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]);
    args.push(path.to_str().unwrap());
    tm::ffmpeg(&args);
    path
}

/// The shot once on V1, selected, with the effect controls open.
fn opened<'a>(name: &str, size: [f32; 2]) -> Option<(App<'a>, ClipId, PathBuf)> {
    let dir = common::scratch(name);
    let media = shot(&dir);
    let (mut app, rs) = gpu_app(&dir)?;
    app.run(Command::NewProject { name: "Looks".into(), width: 640, height: 360, rate: rate() }).unwrap();
    app.run(Command::Import(vec![media.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &media);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let clip = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).map(|c| c.id.clone()).unwrap();
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Effects);
    let mut h = harness(app, Some(rs), size);
    settle(&mut h);
    h.get_all_by_label_contains("Speed ramp").next().unwrap().click();
    settle(&mut h);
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

/// Clicks what may be scrolled out of the panel.
#[track_caller]
fn reach(h: &mut App<'_>, label: &str) {
    h.get_all_by_label(label).next().unwrap_or_else(|| panic!("no {label}")).scroll_to_me();
    settle(h);
    h.get_all_by_label(label).next().unwrap().click();
    settle(h);
}

/// Types into the number on the row called `label`.
#[track_caller]
fn enter(h: &mut App<'_>, label: &str, text: &str) {
    h.get_all_by_label(label).last().unwrap_or_else(|| panic!("no {label}")).scroll_to_me();
    settle(h);
    let row = h.get_all_by_label(label).last().unwrap().rect();
    let numbers = h.get_all_by_role(Role::SpinButton).filter(|n| {
        let by = n.rect().center().y - row.center().y;
        n.rect().min.x > row.min.x && (-6.0..40.0).contains(&by)
    });
    let number = numbers.min_by(|a, b| a.rect().min.y.total_cmp(&b.rect().min.y));
    number.unwrap_or_else(|| panic!("no number beside {label}")).focus();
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

fn finish_of(h: &App<'_>, id: &ClipId) -> Value {
    serde_json::to_value(clip_of(h, id).finish).unwrap()
}

fn depth(h: &App<'_>) -> usize {
    h.state().doc.editor.undo_depth()
}

type Picture = (u32, u32, Vec<u8>);

fn monitor(h: &App<'_>) -> Picture {
    h.state().program.view.read_display(&h.state().gpu.clone().unwrap()).unwrap()
}

fn undo(h: &mut App<'_>) {
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    settle(h);
}

/// Each group's number typed is one undo step, changes the picture, and is reset by itself.
#[test]
fn every_group_is_typed_in_one_step_undone_and_reset() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("looks-panel", [1366.0, 768.0]) else { return };
    let plain = monitor(&h);
    // (The clip is half as large for its shadow to have a place.)
    for (n, (group, row, text, part, field)) in [
        ("Lens correction", "Lens correction", "60", "lens", "lens.amount"),
        ("Luma key", "Darkest kept", "35", "lumaKey", "lumaKey.low"),
        ("Mosaic", "Mosaic", "6", "mosaic", "mosaic.amount"),
        ("Glow", "Glow", "120", "glow", "glow.amount"),
        ("Vignette", "Vignette", "-80", "vignette", "vignette.amount"),
        ("Drop shadow", "Shadow opacity", "70", "shadow", "shadow.opacity"),
    ]
    .into_iter()
    .enumerate()
    {
        reach(&mut h, group);
        let steps = depth(&h);
        enter(&mut h, row, text);
        assert_eq!(depth(&h), steps + 1, "{group}");
        let own = clip_of(&h, &clip).finish.unwrap();
        assert_eq!(own.value(field), Some(text.parse().unwrap()), "{group}");
        let now = monitor(&h);
        // (A shadow under a clip that fills the frame is not seen.)
        assert_eq!(now == plain, part == "shadow", "{group}");
        assert!(h.query_by_label_contains(&format!("{group}  ·  on")).is_some(), "{group} is marked");
        shoot(&mut h, &format!("looks-{:02}-{part}", n + 1));
        undo(&mut h);
        assert!(monitor(&h) == plain && clip_of(&h, &clip).finish.is_none(), "{group}: as it was");
        h.state_mut().run(Command::Action(Action::Redo)).unwrap();
        settle(&mut h);
        assert!(monitor(&h) == now, "{group}: again");
        reach(&mut h, &format!("Reset {}", group.to_lowercase()));
        assert!(monitor(&h) == plain && clip_of(&h, &clip).finish.is_none(), "{group}: reset");
        reach(&mut h, group);
    }
}

#[test]
fn a_flip_a_reversed_key_and_a_shadows_colour_are_one_step_each() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("looks-switches", [1366.0, 768.0]) else { return };
    let plain = monitor(&h);
    reach(&mut h, "Flip");
    let steps = depth(&h);
    reach(&mut h, "Flip horizontally");
    assert_eq!((finish_of(&h, &clip), depth(&h)), (json!({"flip": {"horizontal": true}}), steps + 1));
    let (w, height, px) = monitor(&h);
    let stride = plain.2.len() / (w * height) as usize;
    let at = |p: &[u8], x: u32, y: u32| i32::from(p[(y * w + x) as usize * stride + 1]);
    let off = (0..height).flat_map(|y| (0..w).map(move |x| (x, y)));
    let off = off.map(|(x, y)| (at(&px, x, y) - at(&plain.2, w - 1 - x, y)).abs()).max().unwrap();
    assert!(off <= 1, "mirrored: {off}");
    shoot(&mut h, "looks-10-flip");
    reach(&mut h, "Flip vertically");
    assert_eq!(finish_of(&h, &clip), json!({"flip": {"horizontal": true, "vertical": true}}));
    reach(&mut h, "Flip horizontally");
    reach(&mut h, "Flip vertically");
    assert!(clip_of(&h, &clip).finish.is_none() && monitor(&h) == plain);
    // The bypass switches effects off; a flip is where the clip is.
    reach(&mut h, "Flip horizontally");
    let mirrored = monitor(&h);
    reach(&mut h, "Bypass effects");
    assert!(monitor(&h) == mirrored);
    reach(&mut h, "Bypass effects");
    reach(&mut h, "Reset flip");
    reach(&mut h, "Flip");

    reach(&mut h, "Luma key");
    enter(&mut h, "Brightest kept", "80");
    let kept = monitor(&h);
    let steps = depth(&h);
    reach(&mut h, "Reverse the key");
    assert!(depth(&h) == steps + 1 && monitor(&h) != kept);
    assert_eq!(finish_of(&h, &clip), json!({"lumaKey": {"high": 80.0, "invert": true}}));
}

/// The attributes, the keyframes and a saved file keep all of them.
#[test]
fn they_are_keyframed_copied_as_attributes_and_saved() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("looks-keys", [1366.0, 1000.0]) else { return };
    reach(&mut h, "Vignette");
    reach(&mut h, "Animate vignette");
    h.state_mut().run(Command::Seek(rate().frames(24))).unwrap();
    settle(&mut h);
    enter(&mut h, "Vignette", "-90");
    // Every value has its keyframes by name: the panel's rows and the commands are one list.
    for (field, ..) in splice_model::finish::FIELDS {
        let p = grade::prop_named(&format!("finish.{field}")).unwrap_or_else(|| panic!("{field}"));
        assert_eq!(p.suffix, if field == "shadow.angle" { "°" } else { " %" }, "{field}");
    }
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    settle(&mut h);
    let keys = |h: &App<'_>, id: &ClipId| -> Vec<f64> {
        let k = clip_of(h, id).keyframes.unwrap_or_default();
        k.get("finish.vignette.amount").into_iter().flatten().map(|k| k.value).collect()
    };
    assert_eq!(keys(&h, &clip), [0.0, -90.0]);
    let mut c = clip_of(&h, &clip);
    splice_model::finish::edit(&mut c, |f| f.set_flip([false, true]));
    splice_model::finish::edit(&mut c, |f| f.set("glow.amount", Some(40.0)));
    let fx = splice_app::effects::ClipFx::of(&c);
    h.state_mut().run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
    h.state_mut().run(Command::Seek(rate().frames(48))).unwrap();
    h.state_mut().run(Command::Place(PlaceMode::Append)).unwrap();
    settle(&mut h);
    let clips = h.state().doc.project().clips.clone();
    let other = clips.iter().find(|c| c.kind == ClipKind::Video && c.id != clip).unwrap().id.clone();
    h.state_mut().run(ClipEdit::Copy(vec![clip.clone()]).into()).unwrap();
    let what = Attributes { effects: true, ..Attributes::default() };
    let steps = depth(&h);
    h.state_mut().run(ClipEdit::Attributes(vec![other.clone()], what).into()).unwrap();
    assert_eq!(depth(&h), steps + 1);
    assert_eq!((keys(&h, &other), finish_of(&h, &other)), (vec![0.0, -90.0], finish_of(&h, &clip)));
    let path = dir.join("looks.splice");
    h.state_mut().run(Command::SaveAs(path.clone())).unwrap();
    common::settle(h.state_mut());
    let saved = h.state().doc.project().clone();
    let mut again = common::app(&dir);
    again.run(Command::Open(path)).unwrap();
    assert_eq!(*again.doc.project(), saved);
}

/// A mask's middle on the monitor is where the picture's middle of it is, flipped and through a
/// lens correction; and a point of the monitor is found again.
#[test]
fn the_handles_stay_on_the_picture() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("looks-handles", [1366.0, 768.0]) else { return };
    // The lamp's middle.
    let (u, v) = (150.0 / 640.0, 100.0 / 360.0);
    let mut lamp = |finish: Value| {
        let mut c = clip_of(&h, &clip);
        c.finish = serde_json::from_value(finish).unwrap();
        let fx = splice_app::effects::ClipFx::of(&c);
        h.state_mut().run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
        settle(&mut h);
        let at = h.state_mut().picture_point(u, v).expect("on the monitor");
        let rect = h.state().program_rect.unwrap();
        let (w, height, px) = monitor(&h);
        let stride = px.len() / (w * height) as usize;
        let x = ((at.x - rect.min.x) / rect.width() * w as f32) as i64;
        let y = ((at.y - rect.min.y) / rect.height() * height as f32) as i64;
        // As far to the left as to the right, and up as down, the lamp ends.
        let lit = |x: i64, y: i64| px[(y * i64::from(w) + x) as usize * stride + 1] > 225;
        assert!(lit(x, y), "the lamp is not at {x},{y}");
        let run = |dx: i64, dy: i64| (1..).find(|n| !lit(x + n * dx, y + n * dy)).unwrap();
        let off = ((run(1, 0) - run(-1, 0)).abs(), (run(0, 1) - run(0, -1)).abs());
        assert!(off.0 <= 4 && off.1 <= 4, "off its middle by {off:?}");
        let map = h.state().picture_map(&clip, rect).unwrap();
        let back = map.picture(at);
        assert!((back.0 - u).abs() < 1e-3 && (back.1 - v).abs() < 1e-3, "{back:?}");
        (at.x - rect.center().x, at.y - rect.center().y)
    };
    let (x, y) = lamp(Value::Null);
    let near =
        |a: (f32, f32), b: (f32, f32)| assert!((a.0 - b.0).abs() < 0.1 && (a.1 - b.1).abs() < 0.1, "{a:?} {b:?}");
    near(lamp(json!({"flip": {"horizontal": true}})), (-x, y));
    near(lamp(json!({"flip": {"horizontal": true, "vertical": true}})), (-x, -y));
    let out = lamp(json!({"lens": {"amount": 60}}));
    assert!(out.0 < x - 1.0, "further out: {out:?} for {x}");
    let both = lamp(json!({"lens": {"amount": 60}, "flip": {"vertical": true}}));
    near(both, (out.0, -out.1));
    let inwards = lamp(json!({"lens": {"amount": -60}}));
    assert!((inwards.0 - x).abs() > 1.0, "{inwards:?} for {x}");
}

/// At the narrowest dock nothing of the new groups runs past the panel, and a title and an
/// adjustment clip have only the groups that do something to them.
#[test]
fn the_groups_fit_a_narrow_panel() {
    let _serial = serial();
    let Some((mut h, _, _)) = opened("looks-narrow", [900.0, 1000.0]) else { return };
    for (n, (group, last)) in [
        ("Flip", "Reset flip"),
        ("Lens correction", "Reset lens correction"),
        ("Luma key", "Reset luma key"),
        ("Mosaic", "Reset mosaic"),
        ("Glow", "Reset glow"),
        ("Vignette", "Reset vignette"),
        ("Drop shadow", "Reset drop shadow"),
    ]
    .into_iter()
    .enumerate()
    {
        reach(&mut h, group);
        h.get_by_label(last).scroll_to_me();
        settle(&mut h);
        shoot(&mut h, &format!("looks-20-narrow-{n}"));
        let (tab, left) = (h.get_by_label("Effect controls").rect(), h.get_by_label("Inspector").rect().min.x - 6.0);
        for node in h.query_all(egui_kittest::kittest::by().predicate(|_| true)) {
            use egui_kittest::kittest::NodeT as _;
            let Some(b) = node.accesskit_node().bounding_box() else { continue };
            let inside = b.x0 as f32 >= left && b.y0 as f32 >= tab.max.y + 2.0 && b.x1 > b.x0;
            assert!(!inside || b.x1 as f32 <= 900.5, "{group}: {node:?} ends at {:.0}", b.x1);
        }
        reach(&mut h, group);
    }
    h.state_mut().run(Command::Action(Action::NewAdjustmentClip)).unwrap();
    settle(&mut h);
    for (group, there) in [
        ("Flip", false),
        ("Lens correction", false),
        ("Luma key", false),
        ("Drop shadow", false),
        ("Glow", true),
        ("Vignette", true),
    ] {
        assert_eq!(h.query_all_by_label(group).count() > 0, there, "{group} on an adjustment clip");
    }
}
