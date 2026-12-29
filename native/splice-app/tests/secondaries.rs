//! Secondary corrections through scripted interface sessions on the software GPU: the list, the
//! eyedropper, the ranges, the window's handles and keyframes, "Show selection", and the monitor
//! against the export.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::effects::Handle;
use splice_app::export::{ExportSettings, Mixdown, Span};
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::{Clip, ClipColor, ClipKind, Grade};
use splice_model::secondary::{self, Secondary};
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

/// The test picture's columns: four flat colours, and where their middles are.
const TILES: [(&str, f64); 4] = [("0xc29682", 0.125), ("0xb02020", 0.375), ("0x3050b0", 0.625), ("0x808080", 0.875)];
const SKIN: usize = 0;
const RED: usize = 1;
const BLUE: usize = 2;
const GREY: usize = 3;

fn tiles(dir: &Path) -> PathBuf {
    let path = dir.join("tiles.mov");
    let boxes: Vec<String> = (TILES.iter().enumerate())
        .map(|(i, (c, _))| format!("drawbox=x={}:y=0:w=160:h=360:color={c}:t=fill", i * 160))
        .collect();
    let picture = format!("color=c=black:s=640x360:r=24:d=2,format=gbrp,{}", boxes.join(","));
    let filter = "scale=out_color_matrix=bt709:out_range=tv,format=yuv444p10le";
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &picture,
        "-vf",
        filter,
        "-c:v",
        "prores_ks",
        "-profile:v",
        "4",
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        path.to_str().unwrap(),
    ]);
    path
}

/// The tiles once on V1, selected, with the colour page open.
fn opened<'a>(name: &str) -> Option<(App<'a>, ClipId, PathBuf)> {
    let dir = common::scratch(name);
    let media = tiles(&dir);
    let (mut app, rs) = gpu_app(&dir)?;
    app.run(Command::NewProject { name: "Secondaries".into(), width: 640, height: 360, rate: rate() }).unwrap();
    app.run(Command::Import(vec![media.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &media);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    let clip = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Video).map(|c| c.id.clone()).unwrap();
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Colour);
    let mut h = harness(app, Some(rs), [1600.0, 1400.0]);
    settle(&mut h);
    // The other groups folded away: the secondaries' controls fit the panel.
    for group in ["Basic", "Wheels", "Curves", "Look LUT"] {
        h.get_by_label(group).click();
        settle(&mut h);
    }
    Some((h, clip, dir))
}

/// Waits until the paused monitor shows the playhead's frame of the current project, with the
/// view the panel asks for.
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

fn point(h: &mut App<'_>, pos: Pos2, pressed: bool) {
    h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    h.step();
}

fn click_at(h: &mut App<'_>, pos: Pos2) {
    h.event(Event::PointerMoved(pos));
    h.step();
    point(h, pos, true);
    point(h, pos, false);
    settle(h);
}

/// Drags; `during` looks while the button is still down.
fn drag_with(h: &mut App<'_>, from: Pos2, to: Pos2, during: impl FnOnce(&mut App<'_>)) {
    h.event(Event::PointerMoved(from));
    h.step();
    point(h, from, true);
    for i in 1..=8 {
        h.event(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
    during(h);
    point(h, to, false);
    settle(h);
}

fn drag(h: &mut App<'_>, from: Pos2, to: Pos2) {
    drag_with(h, from, to, |_| {});
}

fn clip_of(h: &App<'_>, id: &ClipId) -> Clip {
    (**h.state().doc.project().clip(id).unwrap()).clone()
}

fn list(h: &App<'_>, id: &ClipId) -> Vec<Secondary> {
    secondary::list(&clip_of(h, id)).to_vec()
}

fn names(h: &App<'_>, id: &ClipId) -> Vec<String> {
    list(h, id).iter().map(splice_app::secondaries::name_of).collect()
}

fn depth(h: &App<'_>) -> usize {
    h.state().doc.editor.undo_depth()
}

fn undo(h: &mut App<'_>) {
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    settle(h);
}

/// The monitor's display codes in the middle of each tile, at height `v`.
fn shown_at(h: &mut App<'_>, v: f64) -> [[u8; 3]; 4] {
    let gpu = h.state().gpu.clone().unwrap();
    let (w, hh, px) = h.state().program.view.read_display(&gpu).unwrap();
    TILES.map(|(_, u)| {
        let i = (((v * f64::from(hh)) as u32 * w + (u * f64::from(w)) as u32) * 4) as usize;
        [px[i], px[i + 1], px[i + 2]]
    })
}

fn shown(h: &mut App<'_>) -> [[u8; 3]; 4] {
    shown_at(h, 0.5)
}

fn near(a: [u8; 3], b: [u8; 3], by: u8) -> bool {
    (0..3).all(|k| a[k].abs_diff(b[k]) <= by)
}

/// Clicks a tile with the eyedropper that is on.
fn pick(h: &mut App<'_>, tile: usize) {
    let at = h.state_mut().picture_point(TILES[tile].1, 0.5).unwrap();
    click_at(h, at);
}

/// Types a value into the number a screen reader calls `label`, by the keyboard alone.
fn enter(h: &mut App<'_>, label: &str, text: &str) {
    let node = h.get_all_by_label(label).find(|n| n.accesskit_node().role() == egui::accesskit::Role::SpinButton);
    node.unwrap_or_else(|| panic!("no number called {label}")).focus();
    h.step();
    h.step();
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, text);
    press(h, Modifiers::NONE, Key::Enter);
    settle(h);
}

/// The frame at the playhead exported and decoded, as display codes in the tiles' middles.
fn exported(h: &mut App<'_>, dir: &Path, name: &str) -> [[u8; 3]; 4] {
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
    h.step();
    if let Some(close) = h.query_by_label("Close") {
        close.click();
    }
    settle(h);
    let filter = "scale=in_color_matrix=bt709:in_range=tv:out_range=pc:flags=accurate_rnd+full_chroma_int,format=rgb24";
    let px = tm::ffmpeg_output(&[
        "-v",
        "error",
        "-i",
        out.to_str().unwrap(),
        "-frames:v",
        "1",
        "-vf",
        filter,
        "-f",
        "rawvideo",
        "-",
    ]);
    TILES.map(|(_, u)| {
        let i = (180 * 640 + (u * 640.0) as usize) * 3;
        [px[i], px[i + 1], px[i + 2]].map(|c| {
            let l = (f64::from(c) / 255.0).powf(2.4);
            (if l <= 0.0031308 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 } * 255.0).round() as u8
        })
    })
}

#[test]
fn a_colour_is_picked_corrected_shown_and_exported() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("sec-pick") else { return };
    let plain = shown(&mut h);
    click(&mut h, "+ Correction");
    assert_eq!(names(&h, &clip), ["Correction 1"]);
    // The eyedropper sets the ranges from the red tile in one step and is done.
    let before = depth(&h);
    click(&mut h, "Pick colour");
    pick(&mut h, RED);
    assert_eq!(depth(&h), before + 1, "{:?}", h.state().status.as_ref().map(|s| s.text.clone()));
    assert_eq!(h.state().secondaries.picking, None);
    let q = list(&h, &clip)[0].qualifier.clone().expect("ranges");
    let hue = q.hue.expect("a hue range");
    assert!(hue.low > 340.0 && hue.high < 20.0, "round red: {hue:?}");
    assert_eq!(shown(&mut h), plain, "a selection alone changes nothing");
    // The correction, by the keyboard: only the red tile loses its colour.
    enter(&mut h, "Correction 1 saturation", "0");
    assert_eq!(list(&h, &clip)[0].value("saturation"), Some(0.0));
    let graded = shown(&mut h);
    let [r, g, b] = graded[RED];
    assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1, "red is grey now: {graded:?}");
    for tile in [SKIN, BLUE, GREY] {
        assert_eq!(graded[tile], plain[tile], "tile {tile} is as it was");
    }
    // Added: the skin tile too; a grey one cannot be, and says why; taken out again: only red.
    click(&mut h, "Add colour");
    pick(&mut h, GREY);
    let told = h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    assert!(told.contains("nearly grey"), "{told}");
    pick(&mut h, SKIN);
    let both = shown(&mut h);
    assert_ne!(both[SKIN], plain[SKIN]);
    assert_eq!(both[BLUE], plain[BLUE]);
    click(&mut h, "Take colour out");
    pick(&mut h, SKIN);
    assert_eq!(shown(&mut h), graded);
    // Escape puts it away.
    press(&mut h, Modifiers::NONE, Key::Escape);
    assert_eq!(h.state().secondaries.picking, None);
    assert!(h.state().selection.contains(&clip), "and the clip is still selected");
    // "Show selection": the rest is grey on the monitor, and only there.
    shoot(&mut h, "sec-01-picked");
    click(&mut h, "Show selection");
    let view = shown(&mut h);
    assert_eq!(view[RED], graded[RED], "the selected part is shown as it is");
    // The scopes say what they measure then.
    h.state_mut().show_tab(Tab::Scopes);
    (0..3).for_each(|_| h.step());
    h.get_by_label("Selection view");
    h.state_mut().show_tab(Tab::Colour);
    settle(&mut h);
    // The eyedropper sees the picture, not the grey it is shown in.
    click(&mut h, "Add colour");
    pick(&mut h, BLUE);
    let hue = list(&h, &clip)[0].qualifier.clone().unwrap().hue.unwrap();
    assert!(hue.low > 190.0 && hue.low < 240.0 && hue.high < 20.0, "blue is in: {hue:?}");
    undo(&mut h);
    press(&mut h, Modifiers::NONE, Key::Escape);
    assert_eq!(shown(&mut h), view);
    let [r, g, b] = view[BLUE];
    assert!(r == g && g == b && view[BLUE] != graded[BLUE], "the rest is grey: {view:?}");
    shoot(&mut h, "sec-02-show");
    let file = exported(&mut h, &dir, "shown");
    for tile in 0..4 {
        assert!(near(file[tile], graded[tile], 3), "tile {tile}: exported {file:?}, the monitor had {graded:?}");
    }
    // Another panel in front: the monitor shows the picture again.
    h.state_mut().show_tab(Tab::Inspector);
    settle(&mut h);
    settle(&mut h);
    assert_eq!(shown(&mut h), graded);
}

#[test]
fn the_eyedropper_sees_what_the_ranges_are_compared_with() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("sec-signal") else { return };
    // A primary grade that turns the blue tile dark, a look and effects after the corrections.
    let c: ClipColor = serde_json::from_value(serde_json::json!({
        "exposure": -1.0,
        "lut": {"size": 2, "data": [1,1,1, 1,1,1, 1,1,1, 1,1,1, 1,1,1, 1,1,1, 1,1,1, 1,1,1]},
        "secondaries": [
            {"id": 1, "name": "First", "correction": {"saturation": 50.0}},
            {"id": 2, "name": "Second"},
            {"id": 3, "name": "Third", "correction": {"saturation": 0.0}}
        ]
    }))
    .unwrap();
    h.state_mut().run(Command::SetColour(clip.clone(), Some(Box::new(c)))).unwrap();
    // It has faded out, blends with what is below, and a mask leaves a third of the blue tile.
    let fx: splice_app::effects::ClipFx = splice_app::effects::ClipFx {
        effects: serde_json::from_value(serde_json::json!({
            "blend": "screen",
            "masks": [{"shape": "rectangle", "x": 62.5, "y": 50, "width": 25, "height": 100, "opacity": 30}]
        }))
        .unwrap(),
        finish: None,
        denoise: None,
        pin: None,
        keyframes: None,
    };
    h.state_mut().run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
    let opacity = splice_app::commands::KeyEdit::Value(0.0);
    h.state_mut().run(Command::Key { clip: clip.clone(), prop: "opacity", edit: opacity }).unwrap();
    settle(&mut h);
    click(&mut h, "Second");
    click(&mut h, "Pick colour");
    pick(&mut h, BLUE);
    let q = list(&h, &clip)[1].qualifier.clone().expect("ranges");
    // The tile's signal after the exposure and the first correction, by the engine's own plan.
    let sig = [0x30, 0x50, 0xb0].map(|v| v as f32 / 255.0);
    let dark = sig.map(|v| v * 0.5);
    let mut own = clip_of(&h, &clip);
    if let Some(l) = own.color.as_mut().and_then(|c| c.secondaries.as_mut()) {
        l.truncate(1);
    }
    let first = splice_engine::secondary::at(&own, 0.0)[0].drawn.correction.apply(dark, false);
    let want = splice_render::secondary::Reading::of(first);
    let middle = |r: &secondary::Range| (r.low + r.high) / 2.0;
    let (sat, luma, hue) = (q.saturation.unwrap(), q.luma.unwrap(), q.hue.unwrap());
    let near = |a: f64, b: f32, by: f64| assert!((a - f64::from(b)).abs() < by, "{a} is not {b}");
    near(middle(&hue), want.hue.unwrap() * 360.0, 2.0);
    near(sat.high - 20.0, want.saturation * 100.0, 2.0);
    near(luma.high - 25.0, want.luma * 100.0, 2.0);
    // The same while the grade is bypassed (the ranges are of the graded picture), and with the
    // before/after split on (which waits: the second picture is the eyedropper's).
    let mut c = clip_of(&h, &clip).color.unwrap();
    c.secondaries.as_mut().unwrap()[1].qualifier = None;
    c.grade = Some(Grade { bypass: Some(true), ..Default::default() });
    h.state_mut().run(Command::SetColour(clip.clone(), Some(Box::new(c)))).unwrap();
    settle(&mut h);
    // Its slider does not push the controls out of the panel, however wide that is.
    let mut ends = |width: f32, split| {
        h.set_size(egui::vec2(width, 1000.0));
        h.state_mut().colour.split = split;
        (0..4).for_each(|_| h.step());
        h.get_all_by_label("Second exposure").map(|n| n.rect().right()).collect::<Vec<_>>()
    };
    for width in (0..12).map(|i| 1200.0 + 50.0 * i as f32) {
        assert_eq!(ends(width, Some(0.5)), ends(width, None), "in a window {width} wide");
    }
    h.state_mut().colour.split = Some(0.5);
    settle(&mut h);
    assert!(h.state().program.aux_before.is_some(), "the split shows");
    h.get_by_label("Pick colour").scroll_to_me();
    settle(&mut h);
    click(&mut h, "Pick colour");
    settle(&mut h);
    assert!(h.state().program.aux_before.is_none(), "the split waits");
    pick(&mut h, BLUE);
    let again = list(&h, &clip)[1].qualifier.clone().expect("ranges");
    assert_eq!((again.hue, again.saturation, again.luma), (Some(hue), Some(sat), Some(luma)));
    // Off the clip's picture there is nothing to pick.
    h.state_mut().run(Command::Seek(rate().frames(200))).unwrap();
    click(&mut h, "Pick colour");
    let rect = h.state().program_rect.unwrap();
    let edits = depth(&h);
    click_at(&mut h, rect.center());
    assert_eq!(depth(&h), edits);
}

/// A colour is picked from the picture the ranges are compared with: before the clip's blur and
/// grain, and before another correction's mosaic.
#[test]
fn the_eyedropper_sees_through_a_blur_and_a_mosaic() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("sec-finish") else { return };
    click(&mut h, "+ Correction");
    click(&mut h, "Pick colour");
    pick(&mut h, RED);
    let plain = list(&h, &clip)[0].qualifier.clone().expect("ranges");
    let c: ClipColor = serde_json::from_value(serde_json::json!({
        "secondaries": [{"id": 1, "name": "First"}, {"id": 2, "name": "Second", "correction": {"mosaic": 25.0}}]
    }))
    .unwrap();
    h.state_mut().run(Command::SetColour(clip.clone(), Some(Box::new(c)))).unwrap();
    let fx = splice_app::effects::ClipFx {
        effects: None,
        finish: serde_json::from_value(serde_json::json!({"blur": {"amount": 25.0}, "grain": {"amount": 100.0}}))
            .unwrap(),
        denoise: None,
        pin: None,
        keyframes: None,
    };
    h.state_mut().run(Command::SetFx(clip.clone(), Box::new(fx))).unwrap();
    settle(&mut h);
    click(&mut h, "Pick colour");
    pick(&mut h, RED);
    assert_eq!(list(&h, &clip)[0].qualifier.clone(), Some(plain));
}

#[test]
fn an_adjustment_s_eyedropper_sees_the_picture_below() {
    let _serial = serial();
    let Some((mut h, _, _)) = opened("sec-adjust") else { return };
    h.state_mut().run(Command::Action(Action::NewAdjustmentClip)).unwrap();
    settle(&mut h);
    let p = h.state().doc.project().clone();
    let media = p.media.iter().find(|m| m.adjustment == Some(true)).expect("an adjustment").id.clone();
    let adjust = p.clips.iter().find(|c| c.media_id.as_ref() == Some(&media)).expect("its clip").id.clone();
    h.state_mut().run(Command::Select(vec![adjust.clone()], SelectMode::Replace)).unwrap();
    h.state_mut().show_tab(Tab::Colour);
    settle(&mut h);
    click(&mut h, "+ Correction");
    click(&mut h, "Pick colour");
    pick(&mut h, BLUE);
    let q = list(&h, &adjust)[0].qualifier.clone().expect("ranges");
    let hue = q.hue.expect("a hue");
    assert!(hue.low > 200.0 && hue.high < 250.0, "{hue:?}");
}

/// The eyedropper and "Show selection" on, for the open correction.
#[track_caller]
fn on(h: &mut App<'_>) {
    click(h, "Add colour");
    if !h.state().secondaries.show {
        click(h, "Show selection");
    }
    let s = &h.state().secondaries;
    assert!(s.picking.is_some() && s.show);
    // (It reads the original's whole picture, whatever a paused monitor is drawn from.)
    let app = h.state_mut();
    app.prefs.paused_resolution = splice_app::resolution::Resolution::Quarter;
    let proxies = std::mem::replace(&mut app.prefs.use_proxies, true);
    assert!(app.paused_resolution() == splice_app::resolution::Resolution::Full && !app.proxies_shown());
    app.prefs.use_proxies = proxies;
}

/// The eyedropper and "Show selection" are the correction's they were chosen for: each way to
/// another one ends both, and the way back does not begin them again.
#[test]
fn the_eyedropper_and_the_view_end_with_their_correction() {
    let _serial = serial();
    let Some((mut h, a, dir)) = opened("sec-ends") else { return };
    let run = |h: &mut App<'_>, c: Command| {
        h.state_mut().run(c).unwrap();
        settle(h);
    };
    let select = |h: &mut App<'_>, id: &ClipId| run(h, Command::Select(vec![id.clone()], SelectMode::Replace));
    let ended = |h: &App<'_>, how: &str| {
        let s = &h.state().secondaries;
        assert!(s.picking.is_none() && !s.show, "{how}: {:?} {}", s.picking, s.show);
    };
    // Two clips above one another, each with a first correction (of the same id).
    click(&mut h, "+ Skin");
    let media = clip_of(&h, &a).media_id.unwrap();
    run(&mut h, Command::Seek(rate().frames(48)));
    run(&mut h, Command::OpenSource(media));
    run(&mut h, Command::Place(PlaceMode::Append));
    let video = |h: &App<'_>| -> Vec<ClipId> {
        let p = h.state().doc.project();
        p.clips.iter().filter(|c| c.kind == ClipKind::Video).map(|c| c.id.clone()).collect()
    };
    let b = video(&h).into_iter().find(|c| *c != a).unwrap();
    h.state_mut().show_tab(Tab::Colour);
    select(&mut h, &b);
    click(&mut h, "+ Sky");
    assert_eq!((list(&h, &a)[0].id, list(&h, &b)[0].id), (1, 1));
    // Another clip: the click there is nobody's.
    run(&mut h, Command::Seek(rate().frames(48)));
    select(&mut h, &a);
    on(&mut h);
    select(&mut h, &b);
    ended(&h, "another clip");
    let steps = depth(&h);
    pick(&mut h, RED);
    assert_eq!((depth(&h), list(&h, &b)[0].qualifier.clone()), (steps, splice_app::secondaries::preset("Sky")));
    select(&mut h, &a);
    ended(&h, "back");
    // Nothing selected.
    on(&mut h);
    run(&mut h, Command::Select(vec![], SelectMode::Replace));
    select(&mut h, &a);
    ended(&h, "nothing selected");
    // Another correction of the clip, by its line in the list, a new one, and the copy.
    click(&mut h, "+ Foliage");
    on(&mut h);
    click(&mut h, "Skin");
    ended(&h, "another correction");
    on(&mut h);
    click(&mut h, "+ Correction");
    ended(&h, "a new correction");
    on(&mut h);
    click(&mut h, "Remove Correction 1");
    ended(&h, "its removal");
    // Another grade on the clip, whose correction has the same number.
    run(&mut h, Command::CopyGrade(b.clone()));
    h.state_mut().secondaries.open = Some(1);
    settle(&mut h);
    on(&mut h);
    run(&mut h, Command::PasteGrade(vec![a.clone()]));
    assert_eq!((names(&h, &a), h.state().secondaries.open), (vec!["Sky".to_string()], Some(1)));
    ended(&h, "another grade");
    // Into a nest and out again, and to another project: there too the clip in hand is "c" and its
    // correction 1.
    let clip = |media: &str| {
        serde_json::json!({"id": "c", "mediaId": media, "type": "video", "track": 1, "start": 0, "duration": 1,
            "in": 0, "color": {"secondaries": [{"id": 1, "qualifier": {"luma": {"low": 0, "high": 50}}}]}})
    };
    let tiles = dir.join("tiles.mov");
    let sequence = |media: serde_json::Value, clip: serde_json::Value| serde_json::json!({"name": "p", "width": 640, "height": 360, "fps": 24, "media": [media], "clips": [clip]});
    let file = serde_json::json!({"id": "m", "name": "m", "src": tiles, "type": "video", "duration": 2});
    let flat = sequence(file, clip("m"));
    let nest = serde_json::json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 1,
        "nestedSequence": "n", "nestedProject": flat});
    let nested = dir.join("nested.json");
    std::fs::write(&nested, sequence(nest, clip("n")).to_string()).unwrap();
    let other = dir.join("other.json");
    std::fs::write(&other, flat.to_string()).unwrap();
    let c = ClipId::from("c");
    let open = |h: &mut App<'_>, path: &Path| {
        h.state_mut().run(Command::Open(path.to_path_buf())).unwrap();
        h.state_mut().run(Command::Select(vec![c.clone()], SelectMode::Replace)).unwrap();
        h.state_mut().secondaries.open = Some(1);
    };
    h.state_mut().run(Command::SaveAs(dir.join("first.splice"))).unwrap();
    common::settle(h.state_mut());
    open(&mut h, &nested);
    settle(&mut h);
    on(&mut h);
    h.state_mut().enter_nest(&splice_model::MediaId::from("n")).unwrap();
    assert!(h.state().selection.contains(&c) && h.state().secondaries.open == Some(1));
    ended(&h, "into a nest");
    settle(&mut h);
    on(&mut h);
    h.state_mut().exit_nest().unwrap();
    assert!(h.state().selection.contains(&c) && h.state().secondaries.open == Some(1));
    ended(&h, "out of a nest");
    settle(&mut h);
    on(&mut h);
    open(&mut h, &other);
    ended(&h, "another project");
    settle(&mut h);
    ended(&h, "another project, drawn");
}

/// In a panel as narrow as one is made, everything of a correction is inside it and readable.
#[test]
fn a_narrow_panel_shows_names_and_numbers() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("sec-narrow") else { return };
    click(&mut h, "+ Skin");
    click(&mut h, "+ Sky");
    click(&mut h, "+ Skin");
    let rect = |h: &App<'_>| h.state().panel_rects[&Tab::Colour];
    // Narrower until the panel is.
    let mut width = 1600.0;
    while rect(&h).width() > 175.0 && width > 400.0 {
        width -= 50.0;
        h.set_size(egui::vec2(width, 1400.0));
        (0..4).for_each(|_| h.step());
    }
    settle(&mut h);
    let panel = rect(&h);
    assert!((120.0..=175.0).contains(&panel.width()), "{panel:?}");
    shoot(&mut h, "sec-05-narrow");
    let inside = |h: &App<'_>, label: &str, at_least: f32| {
        for n in h.get_all_by_label(label) {
            let r = n.rect();
            assert!(r.min.x >= panel.min.x && r.max.x <= panel.max.x, "{label} is cut off: {r:?} of {panel:?}");
            assert!(r.width() >= at_least, "{label} is {} wide", r.width());
        }
    };
    for name in ["Skin", "Sky", "Skin 2"] {
        inside(&h, name, 0.0);
        inside(&h, &format!("Remove {name}"), 10.0);
    }
    for kind in ["hue", "saturation", "luma"] {
        for end in ["from", "to", "softness"] {
            inside(&h, &format!("Skin 2 {kind} {end}"), 48.0);
        }
        inside(&h, &format!("Skin 2 {kind} range"), 100.0);
    }
    inside(&h, "Skin 2 clean up black", 40.0);
    inside(&h, "Skin 2 clean up white", 40.0);
    // (The menu has a "Window" too.)
    let shapes: Vec<_> = h.get_all_by_label("Window").map(|n| n.rect()).filter(|r| r.min.x >= panel.min.x).collect();
    assert!(!shapes.is_empty() && shapes.iter().all(|r| r.max.x <= panel.max.x), "{shapes:?} of {panel:?}");
    inside(&h, "Skin 2 exposure", 40.0);
    // And they work there.
    enter(&mut h, "Skin 2 saturation to", "70");
    assert_eq!(list(&h, &clip)[2].qualifier.clone().unwrap().saturation.unwrap().high, 70.0);
    h.get_by_label("Skin 2 luma range").scroll_to_me();
    settle(&mut h);
    shoot(&mut h, "sec-06-narrow-ranges");
}

fn choose_window(h: &mut App<'_>, shape: &str) {
    let node = h.get_all_by_label("Window").find(|n| n.accesskit_node().role() == egui::accesskit::Role::ComboBox);
    node.expect("the window's shapes").click();
    h.step();
    h.step();
    click(h, shape);
}

fn handle(h: &App<'_>, which: Handle) -> Pos2 {
    let all = h.state().window_handles().expect("the window's handles");
    all.into_iter().find(|(k, _)| *k == which).expect("the handle").1
}

fn field(h: &App<'_>, clip: &ClipId, field: &str) -> f64 {
    let c = clip_of(h, clip);
    let p = splice_app::grade::secondary_prop(1, field).unwrap();
    splice_app::grade::value_at(&c, p, h.state().clip_local(&c))
}

#[test]
fn a_window_is_drawn_dragged_keyframed_and_exported() {
    let _serial = serial();
    let Some((mut h, clip, dir)) = opened("sec-window") else { return };
    let plain = shown(&mut h);
    click(&mut h, "+ Correction");
    enter(&mut h, "Correction 1 saturation", "0");
    assert!(h.state().window_handles().is_none());
    choose_window(&mut h, "Rectangle");
    assert_eq!(list(&h, &clip)[0].window.as_ref().unwrap().shape, "rectangle");
    // Half the picture's width: the red and blue tiles.
    let half = shown(&mut h);
    assert_ne!(half[RED], plain[RED]);
    assert_eq!(half[SKIN], plain[SKIN]);
    // Moved to the left edge with its centre: one step, on the monitor while it is dragged.
    let steps = depth(&h);
    let from = handle(&h, Handle::Move);
    let to = h.state_mut().picture_point(0.25, 0.5).unwrap();
    drag_with(&mut h, from, to, |h| {
        settle(h);
        assert_eq!(depth(h), steps, "not an edit yet");
        let now = shown(h);
        assert_ne!(now[SKIN], plain[SKIN], "shown while it is dragged");
        assert_eq!(now[BLUE], plain[BLUE]);
    });
    assert_eq!(depth(&h), steps + 1);
    assert!((field(&h, &clip, "window.x") - 25.0).abs() < 1.0);
    // Undone in one step, and redone.
    undo(&mut h);
    assert_eq!(field(&h, &clip, "window.x"), 50.0);
    h.state_mut().run(Command::Action(Action::Redo)).unwrap();
    settle(&mut h);
    // By any place inside it: it goes as far as the pointer, and one outside is not its.
    let steps = depth(&h);
    let (x, y) = (field(&h, &clip, "window.x"), field(&h, &clip, "window.y"));
    let mut at = |u: f64, v: f64| h.state_mut().picture_point(u, v).unwrap();
    let (from, to, outside) = (at(0.37, 0.65), at(0.47, 0.55), at(0.9, 0.5));
    drag(&mut h, from, to);
    assert_eq!(depth(&h), steps + 1);
    let moved = (field(&h, &clip, "window.x") - x, field(&h, &clip, "window.y") - y);
    assert!((moved.0 - 10.0).abs() < 0.5 && (moved.1 + 10.0).abs() < 0.5, "{moved:?}");
    drag(&mut h, outside, to);
    assert_eq!(depth(&h), steps + 1);
    undo(&mut h);
    // Its handles are turned with it: the one of the right side is then below.
    let right = handle(&h, Handle::Size(1.0, 1.0));
    enter(&mut h, "Correction 1 window rotation", "90");
    let (centre, turned) = (handle(&h, Handle::Move), handle(&h, Handle::Size(1.0, 1.0)));
    let (a, b) = (right - centre, turned - centre);
    assert!((b.x + a.y).abs() < 1.0 && (b.y - a.x).abs() < 1.0, "{a:?} turned is {b:?}");
    let number = h.query_all_by_label("Correction 1 window rotation").find_map(|n| n.value());
    assert!(number.as_deref().is_some_and(|v| v.contains("90")), "{number:?}");
    undo(&mut h);
    // "Reset" is of the correction alone.
    let before = list(&h, &clip)[0].clone();
    h.get_by_label("Reset Correction 1's correction").scroll_to_me();
    settle(&mut h);
    click(&mut h, "Reset Correction 1's correction");
    let after = list(&h, &clip)[0].clone();
    assert_eq!((after.correction, &after.window), (None, &before.window));
    undo(&mut h);
    h.get_by_label("+ Correction").scroll_to_me();
    settle(&mut h);
    // Sized with a corner about its centre.
    let to = h.state_mut().picture_point(0.25 + 0.1, 0.5 + 0.4).unwrap();
    let from = handle(&h, Handle::Size(1.0, 1.0));
    drag(&mut h, from, to);
    assert!((field(&h, &clip, "window.width") - 20.0).abs() < 1.0, "{}", field(&h, &clip, "window.width"));
    assert!((field(&h, &clip, "window.height") - 80.0).abs() < 1.0);
    assert!(clip_of(&h, &clip).effects.is_none(), "the clip's own masks are untouched");
    // Another shape stays where the old one was, as large.
    choose_window(&mut h, "Ellipse");
    let w = list(&h, &clip)[0].window.clone().unwrap();
    let round = |v: Option<f64>| v.unwrap_or(50.0).round();
    assert_eq!((w.shape.as_str(), round(w.x), round(w.width), round(w.height)), ("ellipse", 25.0, 20.0, 80.0));
    choose_window(&mut h, "Rectangle");
    // Animated: the handle at a later frame sets a key there and leaves the first.
    click(&mut h, "Animate position");
    h.state_mut().run(Command::Seek(rate().frames(24))).unwrap();
    settle(&mut h);
    let from = handle(&h, Handle::Move);
    let to = h.state_mut().picture_point(0.75, 0.5).unwrap();
    drag(&mut h, from, to);
    let c = clip_of(&h, &clip);
    let keys: Vec<f64> = c.keyframes.as_ref().unwrap()["secondary.1.window.x"].iter().map(|k| k.value).collect();
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert!((keys[0] - 25.0).abs() < 1.0 && (keys[1] - 75.0).abs() < 1.0, "{keys:?}");
    // One stopwatch for the position: Y has its keys with X, and nothing else has any.
    let animated: Vec<&String> = c.keyframes.as_ref().unwrap().keys().collect();
    assert_eq!(animated, ["secondary.1.window.x", "secondary.1.window.y"]);
    // Easing knows it by name.
    let name = splice_app::secondaries::key_name(&c, "secondary.1.window.x");
    assert_eq!(name.as_deref(), Some("Correction 1: window centre x"));
    // Halfway it is halfway, in the export as on the monitor.
    h.state_mut().run(Command::Seek(rate().frames(12))).unwrap();
    settle(&mut h);
    assert!((field(&h, &clip, "window.x") - 50.0).abs() < 1.0);
    shoot(&mut h, "sec-03-window");
    let now = shown(&mut h);
    let file = exported(&mut h, &dir, "window");
    for tile in 0..4 {
        assert!(near(file[tile], now[tile], 3), "tile {tile}: {file:?}, {now:?}");
    }
    // Saved and opened again: the same corrections and keyframes.
    let path = dir.join("window.splice");
    h.state_mut().run(Command::SaveAs(path.clone())).unwrap();
    common::settle(h.state_mut());
    let saved = h.state().doc.project().clone();
    let mut again = common::app(&dir);
    again.run(Command::Open(path)).unwrap();
    assert_eq!(*again.doc.project(), saved);
    // Without its window the window's keyframes are gone too.
    choose_window(&mut h, "None");
    let c = clip_of(&h, &clip);
    assert!(secondary::list(&c)[0].window.is_none() && c.keyframes.is_none(), "{:?}", c.keyframes);
}

#[test]
fn the_list_adds_copies_switches_moves_renames_and_removes() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("sec-list") else { return };
    let plain = shown(&mut h);
    for name in ["Skin", "Sky", "Foliage"] {
        click(&mut h, &format!("+ {name}"));
        let q = list(&h, &clip).pop().unwrap().qualifier;
        assert_eq!(q, splice_app::secondaries::preset(name));
    }
    assert_eq!(names(&h, &clip), ["Skin", "Sky", "Foliage"]);
    // Skin picks the skin tile: switched off it does nothing.
    click(&mut h, "Skin");
    enter(&mut h, "Skin saturation", "0");
    let on = shown(&mut h);
    assert!(on[SKIN] != plain[SKIN] && on[RED] == plain[RED] && on[BLUE] == plain[BLUE], "{plain:?} {on:?}");
    click(&mut h, "Switch Skin off");
    assert_eq!(shown(&mut h), plain);
    click(&mut h, "Switch Skin on");
    assert_eq!(shown(&mut h), on);
    // Every change is one step.
    let mut steps = depth(&h);
    let mut one = |h: &App<'_>| {
        steps += 1;
        assert_eq!(depth(h), steps, "one step");
    };
    click(&mut h, "Move Skin down");
    one(&h);
    assert_eq!(names(&h, &clip), ["Sky", "Skin", "Foliage"]);
    click(&mut h, "Move Foliage up");
    one(&h);
    assert_eq!(names(&h, &clip), ["Sky", "Foliage", "Skin"]);
    click(&mut h, "Duplicate Skin");
    one(&h);
    assert_eq!(names(&h, &clip), ["Sky", "Foliage", "Skin", "Skin 2"]);
    let l = list(&h, &clip);
    assert_eq!((&l[2].correction, &l[2].qualifier), (&l[3].correction, &l[3].qualifier));
    assert_eq!(h.state().secondaries.open, Some(l[3].id), "the copy is open");
    // Renamed by the keyboard.
    h.get_by_label("Name").focus();
    h.step();
    press(&mut h, Modifiers::COMMAND, Key::A);
    type_text(&mut h, "Her jacket");
    press(&mut h, Modifiers::NONE, Key::Enter);
    settle(&mut h);
    one(&h);
    assert_eq!(names(&h, &clip), ["Sky", "Foliage", "Skin", "Her jacket"]);
    let jacket = h.state().secondaries.open;
    click(&mut h, "Remove Sky");
    one(&h);
    assert_eq!(names(&h, &clip), ["Foliage", "Skin", "Her jacket"]);
    assert_eq!(h.state().secondaries.open, jacket, "the open one stays open");
    // With the open one gone the next is open; after the last, the one before; after all, none.
    let l = list(&h, &clip);
    click(&mut h, "Foliage");
    click(&mut h, "Remove Foliage");
    assert_eq!(h.state().secondaries.open, Some(l[1].id));
    h.get_all_by_label("Skin exposure").next().expect("its controls");
    click(&mut h, "Her jacket");
    click(&mut h, "Remove Her jacket");
    assert_eq!(h.state().secondaries.open, Some(l[1].id));
    click(&mut h, "Remove Skin");
    assert_eq!(h.state().secondaries.open, None);
    (0..3).for_each(|_| undo(&mut h));
    shoot(&mut h, "sec-04-list");
    // The most there can be: then the buttons give way to the reason.
    for _ in 3..secondary::MAX {
        click(&mut h, "+ Correction");
    }
    assert_eq!(names(&h, &clip)[3..], ["Correction 1", "Correction 2", "Correction 3", "Correction 4", "Correction 5"]);
    assert!(h.query_by_label("+ Correction").is_none());
    h.get_by_label("A clip has at most 8 secondary corrections. Remove one first.");
    let full = clip_of(&h, &clip);
    h.get_by_label("Duplicate Skin").click();
    settle(&mut h);
    assert_eq!(clip_of(&h, &clip), full);
}

#[test]
fn ranges_are_dragged_on_their_strips_and_typed() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("sec-ranges") else { return };
    click(&mut h, "+ Skin");
    let strip = h.get_by_label("Skin saturation range").rect();
    let x = |v: f64| Pos2::new(strip.min.x + 5.0 + (strip.width() - 10.0) * (v / 100.0) as f32, strip.center().y);
    let sat = |h: &App<'_>| {
        let r = list(h, &clip)[0].qualifier.clone().unwrap().saturation.unwrap();
        (r.low, r.high, r.soft.unwrap_or(0.0))
    };
    let start = sat(&h);
    let steps = depth(&h);
    drag(&mut h, x(start.1), x(80.0));
    assert!((sat(&h).1 - 80.0).abs() < 1.0 && sat(&h).0 == start.0 && sat(&h).2 == start.2, "{:?}", sat(&h));
    assert_eq!(depth(&h), steps + 1, "one drag, one step");
    // The soft edge, then the whole range.
    drag(&mut h, x(80.0 + start.2), x(85.0));
    assert!((sat(&h).2 - 5.0).abs() < 1.0, "{:?}", sat(&h));
    drag(&mut h, x(50.0), x(60.0));
    assert!((sat(&h).0 - start.0 - 10.0).abs() < 1.0 && (sat(&h).1 - 90.0).abs() < 1.5, "{:?}", sat(&h));
    assert_eq!(depth(&h), steps + 3);
    // By the keyboard; an end cannot pass the other.
    enter(&mut h, "Skin saturation from", "40");
    assert_eq!(sat(&h).0, 40.0);
    enter(&mut h, "Skin saturation to", "10");
    assert_eq!(sat(&h).1, 40.0);
    enter(&mut h, "Skin hue softness", "0");
    enter(&mut h, "Skin clean up black", "99.5");
    let q = list(&h, &clip)[0].qualifier.clone().unwrap();
    assert_eq!((q.hue.unwrap().soft, q.black), (None, Some(99.0)));
    // A range switched off is gone; without any the clean-up goes with them.
    for kind in ["hue", "saturation", "luma"] {
        click(&mut h, &format!("Select Skin by {kind}"));
    }
    assert_eq!(list(&h, &clip)[0].qualifier, None);
}

#[test]
fn a_grade_is_copied_compared_and_reset_with_its_corrections() {
    let _serial = serial();
    let Some((mut h, clip, _)) = opened("sec-copy") else { return };
    let plain = shown(&mut h);
    click(&mut h, "+ Correction");
    enter(&mut h, "Correction 1 exposure", "-2");
    click(&mut h, "Animate exposure");
    let dark = shown(&mut h);
    assert_ne!(dark, plain);
    // Beside it, a second clip takes the grade with the keyframes.
    h.state_mut().run(Command::Seek(rate().frames(48))).unwrap();
    h.state_mut().run(Command::Place(PlaceMode::Append)).unwrap();
    settle(&mut h);
    let other =
        h.state().doc.project().clips.iter().find(|c| c.kind == ClipKind::Video && c.id != clip).unwrap().id.clone();
    h.state_mut().run(Command::CopyGrade(clip.clone())).unwrap();
    h.state_mut().run(Command::PasteGrade(vec![other.clone()])).unwrap();
    let (a, b) = (clip_of(&h, &clip), clip_of(&h, &other));
    assert_eq!((&a.color, &a.keyframes), (&b.color, &b.keyframes));
    assert!(b.keyframes.as_ref().unwrap().contains_key("secondary.1.exposure"));
    // The before of before/after is without them; so is a reset clip.
    h.state_mut().run(Command::Seek(Time::ZERO)).unwrap();
    h.state_mut().run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    settle(&mut h);
    let p = h.state_mut().shown_project();
    h.state_mut().colour.split = Some(0.5);
    let before = h.state_mut().before_project(&p).expect("a before");
    let c = before.clip(&clip).unwrap();
    assert!(c.color.is_none() && c.keyframes.is_none(), "{:?}", c.keyframes);
    h.state_mut().colour.split = None;
    assert_eq!(shown(&mut h), dark);
    let steps = depth(&h);
    click(&mut h, "Reset grade");
    let c = clip_of(&h, &clip);
    assert!(c.color.is_none() && c.keyframes.is_none(), "{:?}", c.keyframes);
    assert_eq!((depth(&h), shown(&mut h)), (steps + 1, plain));
    // Bypass switches them off with the rest.
    undo(&mut h);
    assert_eq!(shown(&mut h), dark);
    click(&mut h, "Bypass");
    assert_eq!(shown(&mut h), plain);
}
