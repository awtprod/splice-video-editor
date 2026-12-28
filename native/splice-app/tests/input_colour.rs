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
use splice_model::edit::project_ops::{MediaPatch, update_media};
use splice_model::input_color::InputColor;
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
    h.get_by_label("Order: input colour or LUT, basic, wheels, curves, secondaries from the top down, look LUT.");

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

/// A flat H.264 clip; with `recorded` (gamma, gamut), Sony's clip metadata says what it is.
fn camera_file(path: &Path, recorded: Option<(&str, &str)>) -> PathBuf {
    camera_file_in(path, recorded, "yuv420p")
}

fn camera_file_in(path: &Path, recorded: Option<(&str, &str)>, pixels: &str) -> PathBuf {
    let name = path.to_string_lossy().into_owned();
    let picture = "color=c=0x666666:s=320x180:r=24:d=1";
    tm::ffmpeg(&["-f", "lavfi", "-i", picture, "-c:v", "libx264", "-pix_fmt", pixels, &name]);
    if let Some((gamma, gamut)) = recorded {
        let boxed = |kind: &[u8], body: &[u8]| [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat();
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><NonRealTimeMeta><AcquisitionRecord>\
             <Group name=\"CameraUnitMetadataSet\"><Item name=\"CaptureGammaEquation\" value=\"{gamma}\"/>\
             <Item name=\"CaptureColorPrimaries\" value=\"{gamut}\"/></Group></AcquisitionRecord></NonRealTimeMeta>"
        );
        let handler = boxed(b"hdlr", &[&[0; 8][..], b"nrtm", &[0; 13]].concat());
        let xml = boxed(b"xml ", &[&[0; 4][..], xml.as_bytes()].concat());
        let mut file = std::fs::read(path).unwrap();
        file.extend(boxed(b"meta", &[&[0; 4][..], &handler, &xml].concat()));
        std::fs::write(path, file).unwrap();
    }
    path.to_path_buf()
}

fn undo(app: &mut SpliceApp) {
    app.run(Command::Action(Action::Undo)).unwrap();
    common::wait_probes(app);
}

/// An item relinked to another file is read as that file says, in the relink's own undo step; a
/// colour somebody chose stays; an offline file keeps what it said.
#[test]
fn a_relinked_item_is_read_as_its_new_file_says() {
    let dir = common::scratch("input-relink");
    let cine = camera_file(&dir.join("cine.mp4"), Some(("s-log3-cine", "s-gamut3-cine")));
    let wide = camera_file(&dir.join("wide.mp4"), Some(("s-log3", "s-gamut3")));
    let plain = camera_file(&dir.join("graded.mp4"), None);
    let mut app = common::app(&dir);
    let ids = opened(&mut app, &[&cine]);
    let relink = |app: &mut SpliceApp, to: &PathBuf| {
        app.run(Command::Relink(ids[0].clone(), to.clone())).unwrap();
        common::wait_probes(app);
    };
    assert_eq!(inputs(&app), ["sony-slog3-cine (file)"]);
    let before = app.doc.project().clone();
    relink(&mut app, &plain);
    assert_eq!(inputs(&app), ["-"], "an ordinary file");
    relink(&mut app, &wide);
    assert_eq!(inputs(&app), ["-"], "looked up only where the old file had named one");
    undo(&mut app);
    undo(&mut app);
    assert_eq!(*app.doc.project(), before, "one step each");

    relink(&mut app, &wide);
    assert_eq!(inputs(&app), ["sony-slog3 (file)"]);
    undo(&mut app);
    assert_eq!(*app.doc.project(), before, "the file's word is in the relink's step");
    app.run(Command::Action(Action::Redo)).unwrap();
    assert_eq!(inputs(&app), ["sony-slog3 (file)"], "and comes back with it");
    common::wait_probes(&mut app);
    // What is known of the item is of the file it plays: Automatic asks the right one.
    undo(&mut app);
    app.run(Command::SetInput(ids.clone(), InputChoice::Space("rec709"))).unwrap();
    app.run(Command::SetInput(ids.clone(), InputChoice::Automatic)).unwrap();
    assert_eq!(inputs(&app), ["sony-slog3-cine (file)"]);

    // Undone before the new file has been read: the redone state has its word all the same.
    app.run(Command::Relink(ids[0].clone(), wide.clone())).unwrap();
    undo(&mut app);
    assert_eq!(inputs(&app), ["sony-slog3-cine (file)"]);
    // The late answer is not taken for one of the file the item plays again.
    assert_eq!(app.probed[&ids[0]].path, cine);
    app.run(Command::SetInput(ids.clone(), InputChoice::Automatic)).unwrap();
    assert_eq!(*app.doc.project(), before, "nothing new");
    app.run(Command::Action(Action::Redo)).unwrap();
    common::wait_probes(&mut app);
    assert_eq!(inputs(&app), ["sony-slog3 (file)"]);

    // A chosen colour is the person's.
    app.run(Command::SetInput(ids.clone(), InputChoice::Space("sony-slog3"))).unwrap();
    relink(&mut app, &plain);
    assert_eq!(inputs(&app), ["sony-slog3"]);

    // Automatic on a file that is not there keeps what it said when it was.
    relink(&mut app, &cine);
    app.run(Command::SetInput(ids.clone(), InputChoice::Automatic)).unwrap();
    let saved = dir.join("saved.splice");
    app.run(Command::SaveAs(saved.clone())).unwrap();
    common::settle(&mut app);
    std::fs::rename(&cine, dir.join("away.bin")).unwrap();
    app.run(Command::Open(saved)).unwrap();
    common::settle(&mut app);
    assert!(app.probed.is_empty(), "offline");
    app.run(Command::SetInput(ids, InputChoice::Automatic)).unwrap();
    assert_eq!(inputs(&app), ["sony-slog3-cine (file)"]);
}

/// The new file's colour is not lost when something else happens before it has been read: another
/// relink, Automatic, a nest left or entered, the project saved and closed.
#[test]
fn a_relinked_files_colour_outlives_what_happens_before_it_is_read() {
    let dir = common::scratch("input-unread");
    let cine = camera_file(&dir.join("cine.mp4"), Some(("s-log3-cine", "s-gamut3-cine")));
    let wide = camera_file(&dir.join("wide.mp4"), Some(("s-log3", "s-gamut3")));
    let plain = camera_file(&dir.join("graded.mp4"), None);
    let other = dir.join("other.mp4");
    std::fs::copy(&cine, &other).unwrap();
    let mut app = common::app(&dir);
    let ids = opened(&mut app, &[&cine]);
    let relink = |app: &mut SpliceApp, to: &PathBuf| app.run(Command::Relink(ids[0].clone(), to.clone())).unwrap();
    let auto = |app: &mut SpliceApp| {
        app.run(Command::SetInput(ids.clone(), InputChoice::Automatic)).unwrap();
        app.status.as_ref().unwrap().text.clone()
    };

    relink(&mut app, &plain);
    relink(&mut app, &wide);
    common::wait_probes(&mut app);
    assert_eq!(inputs(&app), ["sony-slog3 (file)"], "relinked twice");
    undo(&mut app);
    assert_eq!(inputs(&app), ["-"], "the file in between named none");
    undo(&mut app);
    assert_eq!(inputs(&app), ["sony-slog3-cine (file)"]);

    // Automatic says that it waits, and never takes the old file's word for the new one's.
    relink(&mut app, &plain);
    let said = auto(&mut app);
    assert!(said.contains("0 of 1") && said.contains("1 still being read"), "{said}");
    assert_eq!(inputs(&app), ["-"]);
    common::wait_probes(&mut app);
    assert_eq!(inputs(&app), ["-"]);
    assert!(!auto(&mut app).contains("being read"));
    app.run(Command::SetInput(ids.clone(), InputChoice::Space("panasonic-vlog"))).unwrap();
    relink(&mut app, &wide);
    assert!(auto(&mut app).contains("1 still being read"));
    common::wait_probes(&mut app);
    let said = auto(&mut app);
    assert!(said.contains("1 of 1") && !said.contains("shift"), "the file's own colour: {said}");
    assert_eq!(inputs(&app), ["sony-slog3 (file)"]);
    undo(&mut app);
    assert_eq!(inputs(&app), ["panasonic-vlog"], "one step");

    // Inside a nest that is left before the answer, and around one that is entered before it.
    app.run(Command::SetInput(ids.clone(), InputChoice::Automatic)).unwrap();
    let clip = app.doc.project().clips[0].id.clone();
    app.run(Command::Select(vec![clip], SelectMode::Replace)).unwrap();
    app.run(Command::Nest("N".into())).unwrap();
    let nest = app.doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    let inside = |app: &SpliceApp| {
        let n = app.doc.project().media_by_id(&nest).unwrap().nested_project.clone().unwrap();
        n.media[0].input_color.as_ref().map_or("-".into(), |c| c.space.clone())
    };
    let inner = |app: &mut SpliceApp, to: &PathBuf| {
        app.run(Command::EnterNest(nest.clone())).unwrap();
        let id = app.doc.project().media[0].id.clone();
        app.run(Command::Relink(id, to.clone())).unwrap();
    };
    assert_eq!(inside(&app), "sony-slog3");
    inner(&mut app, &cine);
    app.run(Command::ExitNest(0)).unwrap();
    let steps = app.doc.editor.undo_depth();
    common::wait_probes(&mut app);
    assert_eq!(inside(&app), "sony-slog3-cine");
    // The two share an id and named the same file, so the relink inside reached the one outside.
    assert_eq!(app.probed[&ids[0]].path, cine, "outside");
    app.run(Command::EnterNest(nest.clone())).unwrap();
    common::wait_probes(&mut app);
    assert_eq!((&app.doc.project().media[0].id, &app.probed[&ids[0]].path), (&ids[0], &cine), "inside");
    app.run(Command::ExitNest(0)).unwrap();
    common::wait_probes(&mut app);
    assert_eq!(app.probed[&ids[0]].path, cine, "outside again");
    relink(&mut app, &wide);
    app.run(Command::EnterNest(nest.clone())).unwrap();
    common::wait_probes(&mut app);
    app.run(Command::ExitNest(0)).unwrap();
    assert!(inputs(&app).contains(&"sony-slog3 (file)".to_string()), "{:?}", inputs(&app));
    assert_eq!(app.doc.editor.undo_depth(), steps + 1, "the relink's step alone");

    // Saved and closed before the answers, one of them inside the nest: asked again when opened.
    inner(&mut app, &wide);
    app.run(Command::ExitNest(0)).unwrap();
    relink(&mut app, &other);
    let saved = dir.join("unread.splice");
    app.run(Command::SaveAs(saved.clone())).unwrap();
    common::settle(&mut app);
    let text = std::fs::read_to_string(&saved).unwrap();
    assert_eq!(text.matches("inputColorAsk").count(), 2, "saved as it was then");
    let mut app = common::app(&dir);
    app.run(Command::Open(saved)).unwrap();
    common::settle(&mut app);
    assert!(inputs(&app).contains(&"sony-slog3-cine (file)".to_string()), "{:?}", inputs(&app));
    // (The nest's copy was relinked with the one outside, to a copy of the cine file.)
    assert_eq!(inside(&app), "sony-slog3-cine");
}

/// A nest copied before a file inside it has been read, and pasted into another project: the
/// file is read for that project too, and once for each paste only.
#[test]
fn a_pasted_nest_asks_for_the_files_inside_it() {
    let dir = common::scratch("input-pasted-nest");
    let wide = camera_file(&dir.join("wide.mp4"), Some(("s-log3", "s-gamut3")));
    let project = |media: serde_json::Value, clips: serde_json::Value| serde_json::json!({"name": "p", "width": 320, "height": 180, "fps": 24, "media": media, "clips": clips});
    let clip = |m: &str| {
        serde_json::json!([{"id": "c", "mediaId": m, "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
                            "nestedSequence": if m == "n" { Some("s1") } else { None }}])
    };
    let item = serde_json::json!([{"id": "v", "name": "v", "src": wide, "type": "video", "duration": 1, "inputColorAsk": true}]);
    let nest = serde_json::json!([{"id": "n", "name": "N", "src": "", "type": "video", "duration": 1,
                                   "nestedSequence": "s1", "nestedProject": project(item, clip("v"))}]);
    let file = dir.join("p.json");
    std::fs::write(&file, project(nest, clip("n")).to_string()).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(file)).unwrap();
    app.run(Command::Select(vec!["c".into()], SelectMode::Replace)).unwrap();
    app.run(Command::Action(Action::Copy)).unwrap();
    let rate = FrameRate::whole(24).unwrap();
    app.run(Command::NewProject { name: "Two".into(), width: 320, height: 180, rate }).unwrap();
    common::settle(&mut app);
    for n in 1..=2 {
        app.run(Command::Action(Action::Paste)).unwrap();
        assert_eq!(app.prober.pending(), n, "the new nest's file alone");
    }
    common::wait_probes(&mut app);
    assert_eq!(app.doc.project().media.len(), 2);
    for m in &app.doc.project().media {
        let inside = &m.nested_project.as_ref().unwrap().media[0];
        assert_eq!(inside.input_color.as_ref().map(|c| c.space.as_str()), Some("sony-slog3"));
    }
}

/// A project from before input colours: undo goes back to it as it was opened, whatever files
/// its item was relinked to since.
#[test]
fn undo_returns_to_the_project_as_it_was_opened() {
    let dir = common::scratch("input-history");
    let cine = camera_file(&dir.join("cine.mp4"), Some(("s-log3-cine", "s-gamut3-cine")));
    let wide = camera_file(&dir.join("wide.mp4"), Some(("s-log3", "s-gamut3")));
    let file = dir.join("old.json");
    let v = serde_json::json!({"name": "old", "width": 320, "height": 180, "fps": 24,
        "media": [{"id": "m", "name": "A001", "src": cine, "type": "video", "duration": 1}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]});
    std::fs::write(&file, v.to_string()).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(file)).unwrap();
    common::settle(&mut app);
    let first = app.doc.project().clone();
    assert_eq!(inputs(&app), ["-"]);
    app.run(Command::SetInput(vec!["m".into()], InputChoice::Automatic)).unwrap();
    for (to, want) in [(&wide, "sony-slog3 (file)"), (&cine, "sony-slog3-cine (file)")] {
        app.run(Command::Relink("m".into(), to.clone())).unwrap();
        common::wait_probes(&mut app);
        assert_eq!(inputs(&app), [want]);
    }
    for _ in 0..3 {
        undo(&mut app);
    }
    assert_eq!(*app.doc.project(), first);
}

/// An input colour brings its own matrix: chosen for a standard-definition file that names none
/// it moves the colours a little, and Splice says so; nowhere else.
#[test]
fn choosing_a_colour_for_an_untagged_sd_file_says_that_it_shifts() {
    let dir = common::scratch("input-shift");
    let make = |name: &str, size: &str, matrix: &str| {
        let path = dir.join(name);
        let picture = format!("color=c=0x806040:s={size}:r=24:d=0.2");
        let tag = format!("setparams=colorspace={matrix}");
        let out = path.to_string_lossy().into_owned();
        tm::ffmpeg(&["-f", "lavfi", "-i", &picture, "-vf", &tag, "-c:v", "libx264", "-pix_fmt", "yuv420p", &out]);
        path
    };
    let files = [
        make("sd.mp4", "720x480", "unknown"),
        make("hd.mp4", "1280x720", "unknown"),
        make("tagged.mp4", "720x480", "smpte170m"),
    ];
    let named = camera_file(&dir.join("named.mp4"), Some(("s-log3", "s-gamut3")));
    let mut app = common::app(&dir);
    let ids = opened(&mut app, &files.each_ref());
    let mut said = |ids: &[MediaId], choice: &str| {
        let choice = match choice {
            "auto" => InputChoice::Automatic,
            "rec709" => InputChoice::Space("rec709"),
            "hlg" => InputChoice::Space("hlg"),
            _ => InputChoice::Space("sony-slog3"),
        };
        app.run(Command::SetInput(ids.to_vec(), choice)).unwrap();
        app.status.as_ref().unwrap().text.clone()
    };
    for choice in ["rec709", "sony-slog3", "hlg"] {
        let all = said(&ids, choice);
        assert!(all.contains("The colours of 1 shift a little"), "{all}");
        let rest = said(&ids[1..], choice);
        assert!(!rest.contains("shift"), "{rest}");
    }
    assert!(!said(&ids, "auto").contains("shift"));
    // The project's own matrix counts: nothing shifts from BT.709's, and an HD file does that the
    // project reads with BT.601's.
    let matrix = |app: &mut SpliceApp, id: &MediaId, m: &str| {
        let patch = MediaPatch { color_matrix: Some(Some(m.into())), ..Default::default() };
        app.edit(|p, c, _| update_media(p, std::slice::from_ref(id), &patch, c)).unwrap();
    };
    matrix(&mut app, &ids[0], "bt709");
    matrix(&mut app, &ids[1], "bt601");
    let mut said = |ids: &[MediaId]| {
        app.run(Command::SetInput(ids.to_vec(), InputChoice::Space("rec709"))).unwrap();
        app.status.as_ref().unwrap().text.clone()
    };
    assert!(!said(&ids[..1]).contains("shift"));
    assert!(said(&ids[1..2]).contains("shift"));
    for _ in 0..4 {
        undo(&mut app);
    }
    // Nor from what Automatic is for a file that names its camera.
    app.run(Command::Import(vec![named])).unwrap();
    common::wait_probes(&mut app);
    let own = app.doc.project().media.last().unwrap().id.clone();
    app.run(Command::SetInput(vec![own], InputChoice::Space("rec709"))).unwrap();
    let text = &app.status.as_ref().unwrap().text;
    assert!(!text.contains("shift"), "{text}");
    app.run(Command::SetInput(ids.clone(), InputChoice::Space("rec709"))).unwrap();
    // The inspector says it of the clip's file.
    for (i, shifts) in [(0, true), (1, false), (2, false)] {
        app.run(Command::OpenSource(ids[i].clone())).unwrap();
        app.run(Command::Place(PlaceMode::Append)).unwrap();
        let clip = app.doc.project().clips.iter().rfind(|c| c.media_id.as_ref() == Some(&ids[i])).unwrap().id.clone();
        app.run(Command::Select(vec![clip], SelectMode::Replace)).unwrap();
        app.show_tab(Tab::Inspector);
        let mut h = harness(app, None, [1600.0, 1000.0]);
        h.step();
        h.step();
        assert_eq!(h.query_by_label_contains("the colours shift a little").is_some(), shifts, "{i}");
        app = std::mem::replace(h.state_mut(), common::app(&dir));
    }
}

/// A proxy a project came with says nothing of its original's colour: while it stands in, what the
/// original said stays, and the inspector does not advise against it.
#[test]
fn a_proxy_in_place_of_the_original_does_not_change_its_colour() {
    let dir = common::scratch("input-proxy");
    let wide = camera_file(&dir.join("wide.mp4"), Some(("s-log3", "s-gamut3")));
    let proxy = camera_file(&dir.join("proxy.mp4"), None);
    let original = dir.join("A001.mp4");
    // As the reference application writes it: in full, relative to the project, as a URL.
    for (n, src) in [proxy.to_string_lossy().into_owned(), "proxy.mp4".into(), format!("file://{}", proxy.display())]
        .into_iter()
        .enumerate()
    {
        let project = serde_json::json!({"name": "p", "width": 320, "height": 180, "fps": 24,
            "media": [{"id": "m", "name": "A001", "src": src, "originalSrc": original, "type": "video", "duration": 1,
                "inputColor": {"space": "sony-slog3-cine", "detected": true}}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]});
        let file = dir.join(format!("p{n}.json"));
        std::fs::write(&file, project.to_string()).unwrap();
        let hint = |app: SpliceApp| {
            let mut h = harness(app, None, [1600.0, 1000.0]);
            h.step();
            h.step();
            h.query_by_label_contains("choose Automatic to").is_some()
        };
        for there in [false, true] {
            let _ = std::fs::remove_file(&original);
            if there {
                std::fs::copy(&wide, &original).unwrap();
            }
            let mut app = common::app(&dir);
            app.run(Command::Open(file.clone())).unwrap();
            common::settle(&mut app);
            let id = MediaId::from("m");
            let played = if there { &original } else { &proxy };
            assert_eq!(app.probed.get(&id).map(|i| &i.path), Some(played), "{src}");
            app.run(Command::SetInput(vec![id], InputChoice::Automatic)).unwrap();
            let kept = if there { "sony-slog3 (file)" } else { "sony-slog3-cine (file)" };
            assert_eq!(inputs(&app), [kept], "{src}");
            app.run(Command::Open(file.clone())).unwrap();
            common::settle(&mut app);
            app.run(Command::Select(vec!["c".into()], SelectMode::Replace)).unwrap();
            app.show_tab(Tab::Inspector);
            assert_eq!(hint(app), there, "{src}: the original has another word, a proxy has none");
        }
    }
}

/// A question left open when the project was saved waits for the original: its proxy does not
/// answer it.
#[test]
fn a_question_left_open_is_answered_by_the_original_only() {
    let dir = common::scratch("input-proxy-asked");
    let wide = camera_file(&dir.join("wide.mp4"), Some(("s-log3", "s-gamut3")));
    let proxy = camera_file(&dir.join("proxy.mp4"), None);
    let original = dir.join("A001.mp4");
    let project = serde_json::json!({"name": "p", "width": 320, "height": 180, "fps": 24,
        "media": [{"id": "m", "name": "A001", "src": proxy, "originalSrc": original, "type": "video", "duration": 1,
            "inputColorAsk": true}], "clips": []});
    let file = dir.join("p.json");
    std::fs::write(&file, project.to_string()).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(file.clone())).unwrap();
    common::settle(&mut app);
    assert_eq!(app.probed.get(&MediaId::from("m")).map(|i| &i.path), Some(&proxy));
    let open = |app: &SpliceApp| app.doc.project().media[0].extra.contains_key("inputColorAsk");
    assert!(open(&app) && inputs(&app) == ["-"], "{:?}", inputs(&app));
    std::fs::copy(&wide, &original).unwrap();
    app.run(Command::Open(file)).unwrap();
    common::settle(&mut app);
    assert!(!open(&app) && inputs(&app) == ["sony-slog3 (file)"], "{:?}", inputs(&app));
}

/// A proxied item whose original is lost, relinked: the chosen file is its original now. It says
/// what it was recorded in, is no proxy, and is played also when the lost original comes back.
#[test]
fn a_file_chosen_for_a_lost_original_is_the_original() {
    let dir = common::scratch("input-lost");
    let wide = camera_file(&dir.join("wide.mp4"), Some(("s-log3", "s-gamut3")));
    let proxy = camera_file(&dir.join("proxy.mp4"), None);
    let lost = dir.join("card").join("A001.mp4");
    let found = dir.join("copy").join("A001.mp4");
    for f in [&lost, &found] {
        std::fs::create_dir(f.parent().unwrap()).unwrap();
    }
    std::fs::copy(&wide, &found).unwrap();
    for (n, src) in [&proxy, &dir.join("no-proxy.mp4")].into_iter().enumerate() {
        let item = serde_json::json!({"id": "m", "name": "A001", "src": src, "originalSrc": lost, "type": "video",
            "duration": 1, "inputColor": {"space": "sony-slog3-cine", "detected": true}});
        let mut nest = serde_json::json!({"id": "n", "name": "N", "src": "", "type": "video", "duration": 1});
        nest["nestedProject"] = serde_json::json!({"name": "N", "width": 320, "height": 180, "fps": 24,
            "media": [item], "clips": []});
        let project = serde_json::json!({"name": "p", "width": 320, "height": 180, "fps": 24, "media": [item, nest], "clips": []});
        let file = dir.join(format!("p{n}.json"));
        std::fs::write(&file, project.to_string()).unwrap();
        // One file chosen, or the folder it is in searched (which looks for offline items only).
        for folder in [false, true] {
            if folder && src == &proxy {
                continue;
            }
            let what = format!("{}, folder {folder}", src.display());
            let mut app = common::app(&dir);
            app.run(Command::Open(file.clone())).unwrap();
            common::settle(&mut app);
            let before = app.doc.project().clone();
            let how = match folder {
                true => Command::RelinkFolder(found.parent().unwrap().into()),
                false => Command::Relink("m".into(), found.clone()),
            };
            app.run(how).unwrap();
            common::settle(&mut app);
            assert_eq!(inputs(&app), ["sony-slog3 (file)", "-"], "{what}");
            let playing = |app: &SpliceApp| app.resolve_media(&app.doc.project().media[0]).map(|f| (f.path, f.proxy));
            assert_eq!(playing(&app), Some((found.clone(), false)), "{what}");
            let inside = |p: &splice_model::Project| {
                let m = &p.media[1].nested_project.as_ref().unwrap().media[0];
                (m.src.clone(), m.original_src.clone(), m.input_color.clone())
            };
            let found_name = found.to_string_lossy().into_owned();
            assert_eq!(
                inside(app.doc.project()),
                (
                    found_name.clone(),
                    Some(found_name),
                    Some(InputColor { detected: true, ..InputColor::new("sony-slog3") })
                ),
                "{what}: a nest's copy is relinked with it"
            );
            std::fs::copy(&proxy, &lost).unwrap();
            assert_eq!(playing(&app), Some((found.clone(), false)), "{what}: the lost one is back");
            std::fs::remove_file(&lost).unwrap();
            app.run(Command::SetInput(vec!["m".into()], InputChoice::Automatic)).unwrap();
            assert!(app.status.as_ref().unwrap().text.contains("1 of 1"), "{what}");
            undo(&mut app);
            assert_eq!(*app.doc.project(), before, "{what}: one step");
            app.run(Command::Action(Action::Redo)).unwrap();
            // The bins know no proxy with a missing original any more.
            let mut h = harness(app, None, [1600.0, 1000.0]);
            step_until(&mut h, "the file found", |a| {
                let m = a.doc.project().media[0].clone();
                a.media_files.peek(&m, a.doc.base_dir()).is_some()
            });
            h.step();
            assert!(h.query_by_label_contains("original missing").is_none(), "{what}");
        }
    }
}

/// However a project writes the name of a file, its answer is found: relative, through `.` and
/// `..`, as a URL, under `path` while an original is missing; also in a nest inside a nest, and
/// with the file's range.
#[test]
fn an_answer_is_for_the_file_however_it_is_named() {
    let dir = common::scratch("input-names");
    std::fs::create_dir(dir.join("sub")).unwrap();
    let wide = camera_file(&dir.join("wide.mp4"), Some(("s-log3", "s-gamut3")));
    let full = camera_file_in(&dir.join("full.mp4"), Some(("s-log3", "s-gamut3")), "yuvj420p");
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let item = |id: &str, src: &str| serde_json::json!({"id": id, "name": id, "src": src, "type": "video", "duration": 1, "inputColorAsk": true});
    let project = |media: serde_json::Value| serde_json::json!({"name": "p", "width": 320, "height": 180, "fps": 24, "media": media, "clips": []});
    let nest = |id: &str, inner: serde_json::Value| serde_json::json!({"id": id, "name": id, "src": "", "type": "video", "duration": 1, "nestedProject": inner});
    let mut path = item("5", "/nowhere/proxy.mp4");
    path["path"] = serde_json::json!(wide);
    path["originalSrc"] = serde_json::json!("/nowhere/A001.mp4");
    let mut both = item("6", &text(&wide));
    both["path"] = serde_json::json!(wide);
    both["originalSrc"] = serde_json::json!("/nowhere/A001.mp4");
    // Alone in its file, so that no other item's answer is its own too.
    let deep = dir.join("deep.mp4");
    std::fs::copy(&wide, &deep).unwrap();
    let nests =
        nest("8", project(serde_json::json!([nest("in", project(serde_json::json!([item("deep", "deep.mp4")])))])));
    let items = [
        item("0", "wide.mp4"),
        item("1", "./wide.mp4"),
        item("2", "sub/../wide.mp4"),
        item("3", &format!("{}/sub/../wide.mp4", dir.display())),
        item("4", &format!("file://{}", wide.display())),
        path,
        both,
        item("7", &text(&full)),
        nests,
    ];
    let file = dir.join("p.json");
    for (i, one) in items.iter().enumerate() {
        std::fs::write(&file, project(serde_json::json!([one])).to_string()).unwrap();
        let mut app = common::app(&dir);
        app.run(Command::Open(file.clone())).unwrap();
        common::settle(&mut app);
        let mut p = app.doc.project().project().clone();
        while let Some(n) = p.media[0].nested_project.clone() {
            p = *n;
        }
        let got = p.media[0].input_color.as_ref().map(|c| (c.space.as_str(), c.detected, c.full_range));
        assert_eq!(got, Some(("sony-slog3", true, i == 7)), "{one}");
        assert!(!p.media[0].extra.contains_key("inputColorAsk"));
    }
}

/// Saving into another folder names the files anew (`../`): what was read of them is still known.
#[test]
fn a_project_saved_elsewhere_still_knows_its_files() {
    let dir = common::scratch("input-elsewhere");
    let sony = Some(("s-log3", "s-gamut3"));
    camera_file_in(&dir.join("full.mp4"), sony, "yuvj420p");
    camera_file(&dir.join("sd.mp4"), None);
    camera_file(&dir.join("late.mp4"), sony);
    std::fs::create_dir(dir.join("other")).unwrap();
    let item = |id: &str| serde_json::json!({"id": id, "name": id, "src": format!("{id}.mp4"), "type": "video", "duration": 1});
    let project = serde_json::json!({"name": "p", "width": 320, "height": 180, "fps": 24,
        "media": [item("full"), item("sd"), item("late")], "clips": []});
    let file = dir.join("p.json");
    std::fs::write(&file, project.to_string()).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(file)).unwrap();
    common::settle(&mut app);
    app.run(Command::SaveAs(dir.join("other/p.splice"))).unwrap();
    common::settle(&mut app);
    assert_eq!(app.doc.project().media[0].src, "../full.mp4");
    let mut set = |id: &str, choice: InputChoice| {
        app.run(Command::SetInput(vec![id.into()], choice)).unwrap();
        let color = app.doc.project().media_by_id(&MediaId::from(id)).unwrap().input_color.clone();
        (app.status.as_ref().unwrap().text.clone(), color)
    };
    assert!(set("full", InputChoice::Space("sony-slog3")).1.unwrap().full_range);
    assert!(set("sd", InputChoice::Space("rec709")).0.contains("shift"));
    let (said, color) = set("late", InputChoice::Automatic);
    assert!(said.contains("1 of 1") && color.is_some_and(|c| c.detected), "{said}");
}

/// A colour chosen for a full-range original remembers that it is one (its proxy may not be).
#[test]
fn a_chosen_colour_keeps_the_originals_range() {
    let dir = common::scratch("input-range");
    let signal = CODES.map(|p| p.map(|c| f64::from(c) / 1023.0));
    let (full, video) = (dir.join("full.mkv"), chart(&dir.join("video.mkv")));
    tm::chart(&full, &signal, true, 48, "");
    let mut app = common::app(&dir);
    let ids = opened(&mut app, &[&full, &video]);
    app.run(Command::SetInput(ids.clone(), InputChoice::Space("panasonic-vlog"))).unwrap();
    let range = |id| app.doc.project().media_by_id(id).unwrap().input_color.as_ref().unwrap().full_range;
    assert_eq!((range(&ids[0]), range(&ids[1])), (true, false));
}

/// The matrix a project gives a file (`colorMatrix`) is the same in the bins, the source monitor
/// and the program.
#[test]
fn the_projects_matrix_is_used_everywhere() {
    let dir = common::scratch("input-matrix");
    let file = dir.join("log.mkv");
    let signal = CODES.map(|p| p.map(|c| (f64::from(c) - 64.0) / 876.0));
    // (A tag of the file itself would win.)
    tm::chart(&file, &signal, false, 48, "colorspace=unknown");
    let Some((app, rs)) = gpu_app(&dir) else { return };
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    let mut shown = Vec::new();
    for matrix in ["bt709", "bt601"] {
        let project = dir.join(format!("{matrix}.json"));
        let v = serde_json::json!({"name": "M", "width": 576, "height": 96, "fps": 24,
            "media": [{"id": "m", "name": "log.mkv", "src": file.to_str().unwrap(), "type": "video", "duration": 2,
                       "colorMatrix": matrix},
                      {"id": "s", "name": "part", "src": file.to_str().unwrap(), "type": "video", "duration": 1,
                       "parentMediaId": "m", "subclipIn": 0, "subclipOut": 1}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]});
        std::fs::write(&project, v.to_string()).unwrap();
        let app = h.state_mut();
        app.run(Command::Open(project)).unwrap();
        common::settle(app);
        common::wait_probes(app);
        app.prefs.bin_thumbnails = true;
        app.run(Command::OpenSource("m".into())).unwrap();
        app.show_tab(Tab::Source);
        settle(&mut h);
        let program = view(&h, &h.state().program.view);
        let want: [[u8; 3]; 6] = program.clone().try_into().unwrap();
        same(&format!("{matrix}: source"), &view(&h, &h.state().source.view), &want, 1);
        same(&format!("{matrix}: bin"), &on_screen(&mut h, "log.mkv").0, &want, 1);
        // (A part of it says nothing itself.)
        h.state_mut().run(Command::OpenSource("s".into())).unwrap();
        settle(&mut h);
        same(&format!("{matrix}: a subclip"), &view(&h, &h.state().source.view), &want, 1);
        same(&format!("{matrix}: its thumbnail"), &on_screen(&mut h, "part").0, &want, 1);
        shown.push(program);
    }
    same("bt709", &shown[0], &RAW, 1);
    assert!(i32::from(shown[0][5][1]).abs_diff(i32::from(shown[1][5][1])) > 3, "{shown:?}");
}

/// A file that names its own matrix keeps it, whatever the project says (`colorMatrix`), in the
/// bins and the source monitor as in the program; `colorMatrixOverride` goes over it where the
/// program has it so.
#[test]
fn a_files_own_matrix_wins_everywhere_as_in_the_program() {
    let dir = common::scratch("input-own-matrix");
    let lut = inverting_lut(&dir);
    let signal = CODES.map(|p| p.map(|c| (f64::from(c) - 64.0) / 876.0));
    for (name, tags) in [("709.mkv", ""), ("240.mkv", "colorspace=smpte240m"), ("fcc.mkv", "colorspace=fcc")] {
        tm::chart(&dir.join(name), &signal, false, 48, tags);
    }
    let Some((app, rs)) = gpu_app(&dir) else { return };
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    let fields = [
        ("709.mkv", serde_json::json!({"colorMatrix": "bt601"})),
        ("709.mkv", serde_json::json!({"colorMatrixOverride": "bt601"})),
        ("240.mkv", serde_json::json!({"colorMatrixOverride": "bt601"})),
        ("240.mkv", serde_json::json!({"colorMatrix": "bt709", "colorMatrixOverride": "bt601"})),
        ("fcc.mkv", serde_json::json!({})),
    ];
    let mut plain = Vec::new();
    for (i, (name, says)) in fields.iter().enumerate() {
        let project = dir.join(format!("{i}.json"));
        let mut v = serde_json::json!({"name": "M", "width": 576, "height": 96, "fps": 24,
            "media": [{"id": "m", "name": name, "src": dir.join(name), "type": "video", "duration": 2}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]});
        v["media"][0].as_object_mut().unwrap().extend(says.as_object().unwrap().clone());
        std::fs::write(&project, v.to_string()).unwrap();
        let app = h.state_mut();
        app.run(Command::Open(project)).unwrap();
        common::settle(app);
        common::wait_probes(app);
        app.prefs.bin_thumbnails = true;
        app.run(Command::OpenSource("m".into())).unwrap();
        app.show_tab(Tab::Source);
        let choices = [
            ("automatic", InputChoice::Automatic),
            ("S-Log3", InputChoice::Space("sony-slog3-cine")),
            ("a LUT", InputChoice::Lut(lut.clone())),
        ];
        for (what, choice) in choices {
            choose(&mut h, &["m".into()], choice);
            let program = view(&h, &h.state().program.view);
            let want: [[u8; 3]; 6] = program.clone().try_into().unwrap();
            let what = format!("{name}, {says}, {what}");
            same(&format!("{what}: source"), &view(&h, &h.state().source.view), &want, 1);
            same(&format!("{what}: bin"), &on_screen(&mut h, name).0, &want, 1);
            if what.ends_with("automatic") {
                plain.push(program);
            }
        }
    }
    same("the file's own", &plain[0], &RAW, 1);
    assert_eq!(plain[0], plain[1]);
}

/// The bins make the thumbnails in view, away from the interface, and the name of a file has the
/// room of its row before the tag of its colour; the tooltip has both.
#[test]
fn the_bins_make_what_is_in_view_and_put_the_name_first() {
    let dir = common::scratch("input-bins");
    let first = chart(&dir.join("A001_C001_SLog3.mov.mkv"));
    // (A short name, whose row has room for the tag.)
    let mut files = vec![first.clone(), chart(&dir.join("0.mkv"))];
    for i in 2..=60 {
        let path = dir.join(format!("A001_C{i:03}_SLog3.mov.mkv"));
        std::fs::hard_link(&first, &path).or_else(|_| std::fs::copy(&first, &path).map(drop)).unwrap();
        files.push(path);
    }
    let long = dir.join("A001_C061_a name so long that nothing else fits beside it in the whole of the row.mkv");
    std::fs::copy(&first, &long).unwrap();
    files.push(long);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let ids = opened(&mut app, &files.iter().collect::<Vec<_>>());
    app.run(Command::SetInput(ids.clone(), InputChoice::Space("sony-slog3-cine"))).unwrap();
    app.prefs.bin_thumbnails = true;
    let mut h = harness(app, Some(rs), [1600.0, 900.0]);
    h.step();
    let asked = |h: &Harness<'_, SpliceApp>| {
        h.state().strips.keys().iter().filter(|k| k.ms == splice_app::strips::PROBED).count()
    };
    // Asked for on the first frames, not made by them.
    let rows = |h: &Harness<'_, SpliceApp>| {
        h.query_all(egui_kittest::kittest::By::new().predicate(|n| {
            n.role() == egui::accesskit::Role::ListItem && n.label().is_some_and(|l| l.ends_with(".mkv"))
        }))
        .count()
    };
    let seen = rows(&h);
    assert!((1..ids.len()).contains(&seen), "{seen} cells in view");
    assert!((1..=seen).contains(&asked(&h)), "{} asked for, {seen} in view", asked(&h));
    settle(&mut h);
    assert!((1..=rows(&h)).contains(&h.state().thumbs.len()), "{} made", h.state().thumbs.len());

    h.state_mut().prefs.bin_thumbnails = false;
    for _ in 0..4 {
        h.step();
    }
    shoot(&mut h, "input-bin-names");
    // What a row's name column paints: its text and where, from the frame's shapes.
    let texts = |h: &Harness<'_, SpliceApp>| -> Vec<(String, Rect, Rect)> {
        fn walk(s: &egui::Shape, clip: Rect, out: &mut Vec<(String, Rect, Rect)>) {
            match s {
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, clip, out)),
                egui::Shape::Text(t) => {
                    let words: String = t.galley.rows.iter().map(|r| r.text()).collect();
                    out.push((words, t.visual_bounding_rect(), clip));
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for s in &h.output().shapes {
            walk(&s.shape, s.clip_rect, &mut out);
        }
        out
    };
    let all = texts(&h);
    let (_, name, clip) = all.iter().find(|t| t.0 == "A001_C001_SLog3.mov.mkv").expect("the first row");
    assert!(name.max.x <= clip.max.x + 0.5, "the whole name shows: {name:?} in {clip:?}");
    let tags = all.iter().filter(|t| t.0.starts_with("Sony S-Log3")).count();
    assert!(tags >= 1, "the tag where there is room: {all:?}");
    for (words, tag, _) in all.iter().filter(|t| t.0.starts_with("Son")) {
        let over = all.iter().find(|(n, r, _)| n.starts_with("A001_C") && r.intersects(tag.shrink(1.0)));
        assert!(over.is_none(), "{words} over {over:?}");
    }
    // Both in the tooltip.
    let row = h.get_by_label("video A001_C001_SLog3.mov.mkv").rect().center();
    h.event(Event::PointerMoved(row));
    for _ in 0..60 {
        h.step();
        if texts(&h).iter().any(|t| t.0.contains("Input colour: ")) {
            break;
        }
    }
    let tip = texts(&h).into_iter().find(|t| t.0.contains("Input colour: ")).expect("a tooltip").0;
    assert!(tip.contains("A001_C001_SLog3.mov.mkv") && tip.contains("Sony S-Log3 / S-Gamut3.Cine"), "{tip}");
}

/// Clips pasted into a project that has their file already are read as that project reads it,
/// and it says so; what Premiere is not given names the sources inside nests and multicam clips.
#[test]
fn what_is_not_carried_is_said() {
    let dir = common::scratch("input-said");
    let [a, b, c, d] = ["a.mkv", "b.mkv", "c.mkv", "d.mkv"].map(|n| chart(&dir.join(n)));
    let mut app = common::app(&dir);
    let ids = opened(&mut app, &[&a]);
    app.run(Command::SetInput(ids, InputChoice::Space("sony-slog3"))).unwrap();
    let clip = app.doc.project().clips.iter().next().unwrap().id.clone();
    app.run(Command::Select(vec![clip], SelectMode::Replace)).unwrap();
    app.run(Command::Action(Action::Copy)).unwrap();
    app.run(Command::SaveAs(dir.join("one.splice"))).unwrap();
    common::settle(&mut app);
    let paste = |app: &mut SpliceApp| {
        app.run(Command::Action(Action::Paste)).unwrap();
        app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
    };
    // A project without the file gets the item as it was.
    let rate = FrameRate::whole(24).unwrap();
    let new = |app: &mut SpliceApp| {
        app.run(Command::NewProject { name: "Two".into(), width: 576, height: 96, rate }).unwrap();
    };
    new(&mut app);
    let said = paste(&mut app);
    assert_eq!(inputs(&app), ["sony-slog3"]);
    assert!(!said.contains("input colour"), "{said}");
    app.run(Command::SaveAs(dir.join("two.splice"))).unwrap();
    common::settle(&mut app);
    // One that has it, read otherwise, keeps its own.
    let ids = opened(&mut app, &[&a]);
    let said = paste(&mut app);
    assert_eq!(inputs(&app), ["-"]);
    assert!(
        said.contains("a.mkv keeps the input colour it has in this project (Automatic), not Sony S-Log3 / S-Gamut3."),
        "{said}"
    );
    // One that reads it the same has nothing to say.
    app.run(Command::SetInput(ids, InputChoice::Space("sony-slog3"))).unwrap();
    let said = paste(&mut app);
    assert!(said.starts_with("Pasted") && !said.contains("input colour"), "{said}");
    app.run(Command::SaveAs(dir.join("three.splice"))).unwrap();
    common::settle(&mut app);

    // Two items left to the file, one of them not read yet, do not differ. A choice does.
    let named = camera_file(&dir.join("named.mp4"), Some(("s-log3", "s-gamut3")));
    let plain = camera_file(&dir.join("plain.mp4"), None);
    let ids = opened(&mut app, &[&plain]);
    app.run(Command::Relink(ids[0].clone(), named.clone())).unwrap();
    app.run(Command::SetInput(ids, InputChoice::Automatic)).unwrap();
    let clip = app.doc.project().clips.iter().next().unwrap().id.clone();
    app.run(Command::Select(vec![clip], SelectMode::Replace)).unwrap();
    app.run(Command::Action(Action::Copy)).unwrap();
    app.run(Command::SaveAs(dir.join("four.splice"))).unwrap();
    common::settle(&mut app);
    let ids = opened(&mut app, &[&named]);
    assert_eq!(inputs(&app), ["sony-slog3 (file)"]);
    let said = paste(&mut app);
    assert!(!said.contains("input colour") && app.doc.project().media.len() == 1, "{said}");
    app.run(Command::SetInput(ids, InputChoice::Space("rec709"))).unwrap();
    let said = paste(&mut app);
    assert!(said.contains("(Rec. 709), not Automatic"), "{said}");
    app.run(Command::SaveAs(dir.join("five.splice"))).unwrap();
    common::settle(&mut app);

    // Premiere: a file on the timeline, and in a nest beside it the angles of a multicam clip.
    let ids = opened(&mut app, &[&a, &b, &c, &d]);
    app.run(Command::SetInput(ids.clone(), InputChoice::Space("sony-slog3"))).unwrap();
    assert_eq!(app.inputs_not_carried(), ["a.mkv: its input colour (Sony S-Log3 / S-Gamut3); set it there."]);
    let mut v = splice_model::migrate::export_reference(app.doc.project());
    let item = |id: &str| serde_json::json!({"id": id, "name": id, "src": "", "type": "video", "duration": 1});
    let clip = |media: &str, start: i64| {
        serde_json::json!({"id": format!("on-{media}"), "mediaId": media, "type": "video", "track": 1,
                           "start": start, "duration": 1, "in": 0})
    };
    let mut angles = item("mc");
    angles["multicam"] =
        serde_json::json!({"angles": [{"mediaId": ids[0]}, {"mediaId": ids[1]}], "audioMode": "camera1"});
    let mut inner = v.clone();
    inner["media"].as_array_mut().unwrap().push(angles);
    inner["clips"] = serde_json::json!([clip("mc", 0)]);
    let mut nest = item("n");
    nest["nestedSequence"] = "s2".into();
    nest["nestedProject"] = inner;
    v["media"].as_array_mut().unwrap().push(nest);
    v["clips"] = serde_json::json!([clip("n", 0), clip(&ids[2], 1)]);
    let nested = dir.join("nested.json");
    std::fs::write(&nested, v.to_string()).unwrap();
    app.run(Command::Open(nested)).unwrap();
    common::settle(&mut app);
    let lines = |app: &SpliceApp| {
        let mut l = app.inputs_not_carried();
        l.sort();
        l.iter().map(|l| l.split(':').next().unwrap().to_string()).collect::<Vec<_>>()
    };
    assert_eq!(lines(&app), ["a.mkv", "b.mkv", "c.mkv"], "not d.mkv, which nothing plays");
    // Also with the nest open: the whole project is what is saved.
    app.run(Command::EnterNest("n".into())).unwrap();
    assert_eq!(lines(&app), ["a.mkv", "b.mkv", "c.mkv"]);
}

/// A LUT on many items says what it makes of the project file.
#[test]
fn a_large_lut_on_many_items_says_its_size() {
    let dir = common::scratch("input-lut-size");
    let mut files = vec![chart(&dir.join("c0.mkv"))];
    for i in 1..12 {
        let path = dir.join(format!("c{i}.mkv"));
        std::fs::copy(&files[0], &path).unwrap();
        files.push(path);
    }
    let cube = dir.join("big.cube");
    let mut text = String::from("LUT_3D_SIZE 33\n");
    for i in 0..33 * 33 * 33 {
        text += &[i % 33, i / 33 % 33, i / 1089].map(|v| format!("{:.6}", f64::from(v) / 32.0)).join(" ");
        text.push('\n');
    }
    std::fs::write(&cube, text).unwrap();
    let mut app = common::app(&dir);
    let ids = opened(&mut app, &files.iter().collect::<Vec<_>>());
    let mut set = |ids: &[MediaId]| {
        app.run(Command::SetInput(ids.to_vec(), InputChoice::Lut(cube.clone()))).unwrap();
        app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
    };
    let one = set(&ids[..1]);
    assert!(!one.contains("MB"), "{one}");
    let all = set(&ids);
    let saved = dir.join("saved.splice");
    app.run(Command::SaveAs(saved.clone())).unwrap();
    common::settle(&mut app);
    let mb = std::fs::metadata(&saved).unwrap().len() as f64 / 1e6;
    let said: f64 = all.split("about ").nth(1).and_then(|t| t.split(' ').next()).expect(&all).parse().unwrap();
    assert!((said / mb - 1.0).abs() < 0.1, "{all}: the file has {mb:.1} MB");
}
