//! Input colour through the interface: one chart recorded in S-Log3 shows the same colours in
//! the bins, both monitors, the filmstrip, the scopes, before/after and an export; what a file
//! says for certain is used at import; a LUT takes the same slot; every choice is one undo step.

mod common;

use std::path::{Path, PathBuf};

use common::gui::{browse_to, gpu_app, harness, shoot, step_until};
use egui::{Event, Modifiers, PointerButton, Pos2, Rect, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::input_colour::{InputChoice, Reading};
use splice_app::keymap::Action;
use splice_app::monitor::MonitorView;
use splice_app::program::Drawn;
use splice_model::edit::ops::PlaceMode;
use splice_model::{FrameRate, MediaId, Time};
use splice_testmedia as tm;

/// S-Log3 code values at 10 bits (Sony: 95 is black, 420 is 18 % grey, 598 is 90 % white), a
/// highlight, and two colours.
const CODES: [[u32; 3]; 6] =
    [[95, 95, 95], [420, 420, 420], [598, 598, 598], [800, 800, 800], [520, 420, 380], [380, 480, 420]];
/// Those as S-Log3 / S-Gamut3.Cine on a Rec. 709 timeline, in the 8-bit sRGB values a monitor
/// draws, and as their Rec. 709 signal. Worked out apart from Splice, from Sony's formula and
/// primaries.
const SHOWN: [[u8; 3]; 6] = [[0; 3], [96; 3], [199; 3], [245; 3], [180, 74, 55], [6, 148, 87]];
const SIGNAL: [[f32; 3]; 6] =
    [[0.0; 3], [0.409; 3], [0.7912; 3], [0.9623; 3], [0.7209, 0.3278, 0.2583], [0.0741, 0.6036, 0.3738]];
/// The recorded signal itself, and through an inverting LUT.
const RAW: [[u8; 3]; 6] = [[1; 3], [95; 3], [150; 3], [212; 3], [126, 95, 83], [83, 114, 95]];
const INVERTED: [[u8; 3]; 6] = [[245; 3], [146; 3], [91; 3], [29; 3], [115, 146, 158], [158, 127, 146]];

fn chart(path: &Path) -> PathBuf {
    let signal = CODES.map(|p| p.map(|c| (f64::from(c) - 64.0) / 876.0));
    tm::chart(path, &signal, false, 48, "");
    path.to_path_buf()
}

fn inverting_lut(dir: &Path) -> PathBuf {
    let path = dir.join("invert.cube");
    let mut text = String::from("LUT_3D_SIZE 2\n");
    for i in 0..8 {
        text += &format!("{} {} {}\n", 1 - (i & 1), 1 - (i >> 1 & 1), 1 - (i >> 2 & 1));
    }
    std::fs::write(&path, text).unwrap();
    path
}

/// A project of the chart's shape with `files` imported and the first on the timeline and in the
/// source monitor.
fn opened(app: &mut SpliceApp, files: &[&PathBuf]) -> Vec<MediaId> {
    let rate = FrameRate::whole(24).unwrap();
    app.run(Command::NewProject { name: "Chart".into(), width: 576, height: 96, rate }).unwrap();
    app.run(Command::Import(files.iter().map(|f| f.to_path_buf()).collect())).unwrap();
    common::wait_probes(app);
    let ids: Vec<MediaId> = files.iter().map(|f| common::media_id(app, f)).collect();
    app.run(Command::OpenSource(ids[0].clone())).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    ids
}

/// The middle of each patch of `rect` in an RGBA picture `w` pixels wide.
fn patches(px: &[u8], w: u32, rect: Rect) -> Vec<[u8; 3]> {
    (0..CODES.len())
        .map(|i| {
            let x = rect.min.x + rect.width() * (i as f32 + 0.5) / CODES.len() as f32;
            let at = (rect.center().y as u32 * w + x as u32) as usize * 4;
            [px[at], px[at + 1], px[at + 2]]
        })
        .collect()
}

fn view(h: &Harness<'_, SpliceApp>, v: &MonitorView) -> Vec<[u8; 3]> {
    let (w, hh, px) = v.read_display(h.state().gpu.as_ref().unwrap()).expect("a picture");
    patches(&px, w, Rect::from_min_size(Pos2::ZERO, vec2(w as f32, hh as f32)))
}

#[track_caller]
fn same(what: &str, got: &[[u8; 3]], want: &[[u8; 3]; 6], off: i32) {
    let near =
        got.iter().flatten().zip(want.iter().flatten()).all(|(a, b)| (i32::from(*a) - i32::from(*b)).abs() <= off);
    assert!(near && got.len() == want.len(), "{what}: {got:?}, not {want:?}");
}

/// Steps until the monitors, thumbnails and filmstrip have caught up.
fn settle(h: &mut Harness<'_, SpliceApp>) {
    h.step();
    h.step();
    step_until(h, "the pictures", |a| {
        a.program.last == Drawn::Picture && a.source.shown.is_some() && !a.source.redraw && a.strips.pending() == 0
    });
    for _ in 0..3 {
        h.step();
    }
}

/// The bin's thumbnail and the clip's first filmstrip tile as they are on the screen.
fn on_screen(h: &mut Harness<'_, SpliceApp>, name: &str) -> (Vec<[u8; 3]>, Vec<[u8; 3]>) {
    let cell = h.get_by_role_and_label(egui::accesskit::Role::ListItem, name).rect();
    let img = h.render().expect("a screenshot");
    let shape = |w: f32| vec2(w, w * 32.0 / 192.0);
    let pic = Rect::from_min_size(cell.min + vec2(5.0, 5.0), vec2(cell.width() - 10.0, cell.height() - 30.0));
    let bin = patches(&img, img.width(), Rect::from_center_size(pic.center(), shape(pic.width())));
    let app = h.state();
    let p = app.doc.project();
    let key = app.strips.keys();
    let c = p.clips.iter().find(|c| !c.track.is_audio()).unwrap();
    let reading = Reading::of_clip(p, c);
    assert!(key.iter().any(|k| k.reading == reading), "the filmstrip asks for the item's reading");
    // The tile: its left end is the clip's, under the name.
    let mid = app.timeline.clip_center(p, &c.id).expect("in view");
    let x0 = app.panel_rects[&Tab::Timeline].min.x;
    let row: Vec<[u8; 3]> = (0..240)
        .map(|dx| {
            let px = img.get_pixel((x0 + dx as f32) as u32, (mid.y + 7.0) as u32).0;
            [px[0], px[1], px[2]]
        })
        .collect();
    (bin, row)
}

fn choose(h: &mut Harness<'_, SpliceApp>, ids: &[MediaId], choice: InputChoice) {
    h.state_mut().run(Command::SetInput(ids.to_vec(), choice)).unwrap();
    settle(h);
}

/// What every place shows of one chart: nothing chosen, S-Log3, a LUT.
#[test]
fn every_place_shows_the_same_colours() {
    let dir = common::scratch("input-places");
    let file = chart(&dir.join("log.mkv"));
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let ids = opened(&mut app, &[&file]);
    app.prefs.bin_thumbnails = true;
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    settle(&mut h);
    let mut rows = Vec::new();
    for (what, choice, want) in [
        ("nothing chosen", None, RAW),
        ("S-Log3", Some(InputChoice::Space("sony-slog3-cine")), SHOWN),
        ("a LUT", Some(InputChoice::Lut(inverting_lut(&dir))), INVERTED),
    ] {
        if let Some(c) = choice {
            choose(&mut h, &ids, c);
        }
        same(&format!("{what}: program"), &view(&h, &h.state().program.view), &want, 1);
        same(&format!("{what}: source"), &view(&h, &h.state().source.view), &want, 1);
        let (bin, row) = on_screen(&mut h, "log.mkv");
        same(&format!("{what}: bin"), &bin, &want, 1);
        rows.push(row);
        shoot(&mut h, &format!("input-{}", what.replace(' ', "-").to_lowercase()));
    }
    // The filmstrip is drawn over the clip's colour, a little see-through: its brightest patch
    // follows the item (212, then 245, then the black that the LUT makes white).
    let top = |r: &[[u8; 3]]| r.iter().map(|p| *p.iter().min().unwrap()).max().unwrap();
    let tops = [&rows[0], &rows[1], &rows[2]].map(|r| i32::from(top(r)));
    for (got, want) in tops.iter().zip([212, 245, 245]) {
        // (230 of 255 parts of the tile over a darker clip.)
        assert!((want * 230 / 255..=want).contains(got), "the filmstrip: {tops:?}");
    }

    // Undo and redo, one step each, and every place follows.
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    settle(&mut h);
    same("undone: program", &view(&h, &h.state().program.view), &SHOWN, 1);
    same("undone: source", &view(&h, &h.state().source.view), &SHOWN, 1);
    same("undone: bin", &on_screen(&mut h, "log.mkv").0, &SHOWN, 1);

    // The scopes measure the same signal: every patch's R', G' and B' and nothing between.
    h.state_mut().show_tab(Tab::Scopes);
    step_until(&mut h, "the scopes", |a| a.scopes.updates > 0);
    let d = h.state().scopes.data.clone().unwrap();
    let levels = d.levels as f32;
    for c in 0..3 {
        for v in SIGNAL.map(|p| p[c]) {
            let at = (v * (levels - 1.0)).round() as usize;
            let near: u32 = d.histogram[c][at.saturating_sub(1)..=(at + 1).min(d.levels as usize - 1)].iter().sum();
            assert!(near > d.samples / 10, "channel {c}: {near} of {} samples at {v}", d.samples);
        }
    }

    // Raw signal, in the source monitor only.
    h.state_mut().show_tab(Tab::Source);
    settle(&mut h);
    h.get_by_label("Raw signal").click();
    settle(&mut h);
    same("raw: source", &view(&h, &h.state().source.view), &RAW, 1);
    same("raw: program", &view(&h, &h.state().program.view), &SHOWN, 1);
    h.get_by_label("Raw signal").click();
    settle(&mut h);
    same("raw off: source", &view(&h, &h.state().source.view), &SHOWN, 1);

    // Before/after: the ungraded side keeps the input colour.
    let clip = h.state().doc.project().clips.iter().next().unwrap().id.clone();
    h.state_mut().run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    let graded = splice_model::schema::ClipColor { exposure: Some(-1.0), ..Default::default() };
    h.state_mut().run(Command::SetColour(clip, Some(Box::new(graded)))).unwrap();
    h.state_mut().show_tab(Tab::Colour);
    h.state_mut().colour.split = Some(0.0);
    step_until(&mut h, "the before picture", |a| a.program.aux_before.is_some() && a.program.extra_view.presented > 0);
    settle(&mut h);
    same("before", &view(&h, &h.state().program.extra_view), &SHOWN, 1);
    let after = view(&h, &h.state().program.view);
    assert!(after[2][0] < SHOWN[2][0] - 30, "the graded side is darker: {after:?}");
}

/// The application's export is the picture the monitor showed.
#[test]
fn the_export_has_the_input_colour() {
    let dir = common::scratch("input-export");
    let file = chart(&dir.join("log.mkv"));
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let ids = opened(&mut app, &[&file]);
    app.run(Command::SetInput(ids, InputChoice::Space("sony-slog3-cine"))).unwrap();
    let mut h = harness(app, Some(rs), [1200.0, 800.0]);
    let out = dir.join("out.mov");
    let mut s = splice_app::export::ExportSettings::new("out", &dir);
    s.path = out.clone();
    s.preset = "prores_hq".into();
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(&mut h, "the export", |a| a.export.is_none());
    let mut dec = splice_media::VideoDecoder::open(&out, &Default::default()).unwrap();
    let f = dec.seek_frame(12).unwrap();
    for (i, want) in SIGNAL.iter().enumerate() {
        // Luma of the patch's middle, in video range.
        let y = f.sample(0, f.width * (2 * i as u32 + 1) / 12, f.height / 2) as f32;
        let max = (1u32 << f.layout.bit_depth) as f32;
        let got = (y / max * 1024.0 - 64.0) / 876.0;
        let want = 0.2126 * want[0] + 0.7152 * want[1] + 0.0722 * want[2];
        assert!((got - want).abs() < 0.004, "patch {i}: {got} for {want}");
    }
}

fn right_click(h: &mut Harness<'_, SpliceApp>, pos: Pos2) {
    h.event(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    for _ in 0..3 {
        h.step();
    }
}

fn click(h: &mut Harness<'_, SpliceApp>, label: &str) {
    // (The button, where a panel has a label of the same words.)
    h.get_by(|n| n.label().as_deref() == Some(label) && n.role() != egui::accesskit::Role::Label).click();
    for _ in 0..4 {
        h.step();
    }
}

/// Each item's input, by the items' names (imports end in any order).
fn inputs(app: &SpliceApp) -> Vec<String> {
    let name = |m: &splice_model::schema::Media| match (&m.input_lut, &m.input_color) {
        (None, None) => "-".to_string(),
        (Some(_), None) => "LUT".to_string(),
        (None, Some(c)) => format!("{}{}", c.space, if c.detected { " (file)" } else { "" }),
        _ => "both".to_string(),
    };
    let mut items: Vec<_> = app.doc.project().media.iter().map(|m| (m.name.clone(), name(m))).collect();
    items.sort();
    items.into_iter().map(|(_, input)| input).collect()
}

/// The menus of a bin's selection, of a bin and of a clip; the file dialog; one undo step for
/// many items; sound is left alone.
#[test]
fn the_menus_set_many_items_in_one_step() {
    let dir = common::scratch("input-menus");
    let (a, b) = (chart(&dir.join("a.mkv")), chart(&dir.join("b.mkv")));
    let sound = common::media(&dir).tone;
    let cube = inverting_lut(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let ids = opened(&mut app, &[&a, &b, &sound]);
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    settle(&mut h);
    // The bin list: everything selected, one of them right-clicked.
    h.state_mut().bins.selected = ids.iter().cloned().collect();
    h.step();
    let row = h.get_by_label("video b.mkv").rect().center();
    right_click(&mut h, row);
    click(&mut h, "Input colour");
    shoot(&mut h, "input-menu");
    click(&mut h, "Panasonic V-Log / V-Gamut");
    assert_eq!(inputs(h.state()), ["panasonic-vlog", "panasonic-vlog", "-"]);
    let said = h.state().status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    assert!(said.contains("2 items") && said.contains("1 without"), "{said}");
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert_eq!(inputs(h.state()), ["-", "-", "-"], "one step");
    h.state_mut().run(Command::Action(Action::Redo)).unwrap();
    assert_eq!(inputs(h.state()), ["panasonic-vlog", "panasonic-vlog", "-"]);

    // A bin's menu: what is in it (and in a bin inside it), with a LUT from the file dialog.
    for bin in ["Day 1", "Day 1/B camera"] {
        h.state_mut().run(Command::AddBin(bin.into())).unwrap();
    }
    h.state_mut().run(Command::FileMedia(vec![ids[1].clone()], Some("Day 1/B camera".into()))).unwrap();
    h.step();
    let bin = h.get_by_label("[Day 1]").rect().center();
    right_click(&mut h, bin);
    click(&mut h, "Input colour of its media");
    click(&mut h, "LUT…");
    browse_to(&mut h, &cube);
    click(&mut h, "Apply");
    assert_eq!(inputs(h.state()), ["panasonic-vlog", "LUT", "-"], "the LUT takes the input colour's place");

    // The clip's menu: its file.
    let p = h.state().doc.project().clone();
    let clip = p.clips.iter().find(|c| c.media_id.as_ref() == Some(&ids[0])).unwrap().id.clone();
    let at = h.state().timeline.clip_center(&p, &clip).expect("in view");
    right_click(&mut h, at);
    click(&mut h, "Input colour (every clip of the file)");
    click(&mut h, "HLG (Rec. 2100)");
    assert_eq!(inputs(h.state()), ["hlg", "LUT", "-"]);
    // The inspector and the colour panel say so.
    h.state_mut().show_tab(Tab::Inspector);
    settle(&mut h);
    assert!(h.query_all_by_label("HLG (Rec. 2100)").count() >= 1);
    shoot(&mut h, "input-inspector");
    h.state_mut().show_tab(Tab::Colour);
    settle(&mut h);
    h.get_by_label("Order: input colour or LUT, basic, wheels, curves, look LUT.");

    // The LUT is in the project, not beside it.
    std::fs::remove_file(&cube).unwrap();
    let saved = dir.join("saved.splice");
    h.state_mut().run(Command::SaveAs(saved.clone())).unwrap();
    common::settle(h.state_mut());
    h.state_mut().run(Command::Open(saved)).unwrap();
    common::settle(h.state_mut());
    assert_eq!(inputs(h.state()), ["hlg", "LUT", "-"]);
    let lut = h.state().doc.project().media.iter().find_map(|m| m.input_lut.clone()).unwrap();
    assert_eq!((lut.size, splice_app::grade::lut_title(&lut)), (2, "invert".to_string()));

    // Sound alone is refused, and changes nothing.
    let before = h.state().doc.project().clone();
    let e = h.state_mut().run(Command::SetInput(vec![ids[2].clone()], InputChoice::Space("hlg"))).unwrap_err();
    assert!(e.contains("picture files"), "{e}");
    assert_eq!(*h.state().doc.project(), before);
}

/// A file whose camera says what it recorded is read so when it is imported, and only then: a
/// project that names the file already is left as it is, with a word about it.
#[test]
fn what_a_file_says_is_used_at_import_and_never_changes_a_project() {
    let dir = common::scratch("input-auto");
    let plain = chart(&dir.join("log.mkv"));
    let arri = dir.join("arri.mov");
    let tag = |file: &Path, iso: &str| {
        let iso = format!("com.arri.camera.ExposureIndexAsa={iso}");
        tm::ffmpeg(&[
            "-i",
            plain.to_str().unwrap(),
            "-c:v",
            "prores_ks",
            "-movflags",
            "use_metadata_tags",
            "-metadata",
            "com.arri.camera.ColorGammaSxS=LOG-C",
            "-metadata",
            &iso,
            file.to_str().unwrap(),
        ]);
    };
    tag(&arri, "800");
    let other = dir.join("arri-1600.mov");
    tag(&other, "1600");
    let mut app = common::app(&dir);
    let ids = opened(&mut app, &[&plain, &arri, &other]);
    assert_eq!(inputs(&app), ["-", "arri-logc3 (file)", "-"], "log that does not say so is not guessed");
    // Chosen, then automatic again.
    app.run(Command::SetInput(ids.clone(), InputChoice::Space("rec709"))).unwrap();
    assert_eq!(inputs(&app), ["rec709", "rec709", "rec709"]);
    app.run(Command::SetInput(ids, InputChoice::Automatic)).unwrap();
    assert_eq!(inputs(&app), ["-", "arri-logc3 (file)", "-"]);

    // An older project with the same file: nothing in it changes when it is probed.
    let old = dir.join("old.json");
    let v = serde_json::json!({"name": "Old", "width": 640, "height": 360, "fps": 24,
        "media": [{"id": "m", "name": "arri.mov", "src": arri.to_str().unwrap(), "type": "video", "duration": 2}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]});
    std::fs::write(&old, v.to_string()).unwrap();
    app.run(Command::Open(old)).unwrap();
    common::settle(&mut app);
    common::wait_probes(&mut app);
    assert_eq!(inputs(&app), ["-"]);
    app.run(Command::Select(vec!["c".into()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Inspector);
    let mut h = harness(app, None, [1600.0, 1000.0]);
    h.step();
    h.get_by_label("The file says ARRI LogC3 (EI 800): choose Automatic to use it.");
}
