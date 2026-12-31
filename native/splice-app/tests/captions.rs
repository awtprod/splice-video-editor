//! Captions through scripted interface sessions: added at the playhead from the Captions panel,
//! their text, start and length edited there (one edit each), shown over the program monitor
//! while the playhead is in them, imported from SubRip (a bad file refused whole), written out
//! as SubRip and WebVTT, written beside an export cut to its range, undone, removed, saved and
//! reopened.

mod common;

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::Command;
use splice_app::export::{ExportSettings, Mixdown, Span};
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_model::edit::captions::CaptionFile;
use splice_model::migrate;
use splice_model::{FrameRate, Time};

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The captions as (start s, length s, text), in start order.
fn cues(app: &SpliceApp) -> Vec<(f64, f64, String)> {
    splice_model::edit::captions::ordered(app.doc.project())
        .iter()
        .map(|c| (c.start.as_secs_f64(), c.duration.as_secs_f64(), c.text.clone()))
        .collect()
}

fn set_number(h: &mut Harness<'_, SpliceApp>, label: &str, nth: usize, text: &str) {
    h.get_all_by_label(label).nth(nth).expect("the field").click();
    h.step();
    h.step();
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, text);
    press(h, Modifiers::NONE, Key::Enter);
    h.step();
}

fn seek(h: &mut Harness<'_, SpliceApp>, secs: f64) {
    h.state_mut().run(Command::Seek(Time::from_secs_f64(secs).unwrap())).unwrap();
    h.step();
    step_until(h, "the program monitor", |a| {
        a.program.last != Drawn::Waiting && a.program.renderer.shown() == Some((a.doc.editor.time, false))
    });
}

/// Where the monitor's picture has the captions, in the sequence's pixels: left, top, right, bottom.
fn shown(h: &Harness<'_, SpliceApp>) -> Option<[f64; 4]> {
    let layer = splice_model::ClipId::from(splice_engine::captions::LAYER);
    Some(h.state().program.renderer.placement(&layer)?.ink)
}

#[test]
fn captions_are_added_edited_shown_imported_exported_undone_removed_saved_and_reopened() {
    let _serial = serial();
    let dir = common::scratch("captions");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Captions".into(), width: 640, height: 360, rate }).unwrap();
    // Eight seconds of title to caption.
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    app.run(Command::NewTitle { at: Time::from_secs(4) }).unwrap();
    app.show_tab(Tab::Captions);
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    for _ in 0..4 {
        h.step();
    }
    assert!(h.query_by_label_contains("Add a caption at the playhead").is_some(), "the empty panel says what to do");
    seek(&mut h, 1.0);
    let depth = h.state().doc.editor.undo_depth();
    h.get_by_label("Add caption").click();
    h.step();
    h.step();
    assert_eq!(cues(h.state()), vec![(1.0, 2.0, "Caption".to_string())], "two seconds at the playhead");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one edit");
    // Shown over the program picture while the playhead is in it: centred, its bottom 5 % up.
    seek(&mut h, 1.5);
    let one = shown(&h).expect("the caption shows");
    assert!(((one[0] + one[2]) / 2.0 - 320.0).abs() <= 1.0, "centred: {one:?}");
    assert!((one[3] - 342.0).abs() <= 1.0, "5 % up: {one:?}");
    seek(&mut h, 3.5);
    assert_eq!(shown(&h), None, "gone after its end");
    // Its text, on two lines, committed when the field is left; then its start and length.
    h.get_by_label("Caption text").click();
    h.step();
    press(&mut h, Modifiers::COMMAND, Key::A);
    type_text(&mut h, "Hello");
    press(&mut h, Modifiers::NONE, Key::Enter);
    type_text(&mut h, "there");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "nothing while typing");
    set_number(&mut h, "Caption start", 0, "2.5");
    assert_eq!(cues(h.state())[0].2, "Hello\nthere", "the text");
    assert!((cues(h.state())[0].0 - 2.5).abs() < 1e-9, "the start: {:?}", cues(h.state()));
    set_number(&mut h, "Caption duration", 0, "1.5");
    assert!((cues(h.state())[0].1 - 1.5).abs() < 1e-9, "the length: {:?}", cues(h.state()));
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 4, "one edit each");
    // A length under a frame is held to one frame; undone.
    set_number(&mut h, "Caption duration", 0, "0.01");
    assert!((cues(h.state())[0].1 - 0.04).abs() < 1e-9, "a frame at least: {:?}", cues(h.state()));
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert!((cues(h.state())[0].1 - 1.5).abs() < 1e-9, "undone: {:?}", cues(h.state()));
    seek(&mut h, 3.0);
    let two = shown(&h).expect("the edited caption shows");
    assert!(two[3] == one[3] && two[1] < one[1] - 20.0, "on two lines: {two:?}, {one:?}");
    // Its times button goes to its start.
    h.get_by_label_contains("00:00:02,500 → 00:00:04,000").click();
    h.step();
    let at = h.state().doc.editor.time.as_secs_f64();
    assert!((at - 2.5).abs() <= 0.02 + 1e-9, "went to its start's frame: {at}");
    // SubRip imported: two cues after the sequence's own, one edit. A bad file changes nothing.
    let good = dir.join("good.srt");
    std::fs::write(
        &good,
        "1\r\n00:00:05,000 --> 00:00:06,000\r\nFive\r\n\r\n2\r\n00:00:00,500 --> 00:00:01,200\r\nFirst\r\n",
    )
    .unwrap();
    let bad = dir.join("bad.srt");
    std::fs::write(&bad, "1\n00:00:01,000 --> 00:00:02,000\nfine\n\n2\n00:00:03,000 -> 00:00:04,000\nbroken\n")
        .unwrap();
    let before = h.state().doc.editor.undo_depth();
    let e = h.state_mut().run(Command::ImportCaptions(bad)).unwrap_err();
    assert!(e.contains("caption 2"), "says which cue: {e}");
    assert_eq!(cues(h.state()).len(), 1, "nothing imported from a bad file");
    h.state_mut().run(Command::ImportCaptions(good)).unwrap();
    assert_eq!(h.state().doc.editor.undo_depth(), before + 1, "one edit");
    let all = cues(h.state());
    assert_eq!(all.iter().map(|c| c.2.as_str()).collect::<Vec<_>>(), ["First", "Hello\nthere", "Five"]);
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert_eq!(cues(h.state()).len(), 1, "the import undone");
    h.state_mut().run(Command::Action(Action::Redo)).unwrap();
    assert_eq!(cues(h.state()), all, "and redone");
    // Four thousand emoji are twice what the field takes, and no reason to refuse the file; nor
    // is a project file refused for them.
    let emoji = dir.join("emoji.srt");
    let cue = |n| format!("1\n00:00:20,000 --> 00:00:21,000\n{}\n", "😀".repeat(n));
    std::fs::write(&emoji, cue(4001)).unwrap();
    assert!(h.state_mut().run(Command::ImportCaptions(emoji.clone())).unwrap_err().contains("caption 1"));
    std::fs::write(&emoji, cue(4000)).unwrap();
    h.state_mut().run(Command::ImportCaptions(emoji)).unwrap();
    assert_eq!(cues(h.state()).last().unwrap().2, "😀".repeat(4000));
    let p = h.state().doc.project().to_project();
    for file in [migrate::save_native(&p), migrate::export_reference(&p).to_string()] {
        let opened = migrate::open_any(&file).and_then(|f| f.valid()).unwrap();
        let texts = |p: &splice_model::Project| p.captions.iter().flatten().map(|c| c.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(&opened), texts(&p));
    }
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    // The import dialog opens on SubRip files.
    h.get_by_label("Import SRT…").click();
    h.step();
    h.step();
    assert!(h.query_by_label_contains("Import SubRip captions").is_some(), "the import dialog");
    press(&mut h, Modifiers::NONE, Key::Escape);
    // Written as SubRip and WebVTT (by the name).
    let srt = dir.join("out.srt");
    let vtt = dir.join("out.vtt");
    h.state_mut().run(Command::ExportCaptions(srt.clone(), None)).unwrap();
    h.state_mut().run(Command::ExportCaptions(vtt.clone(), None)).unwrap();
    assert_eq!(
        std::fs::read_to_string(&srt).unwrap(),
        "1\n00:00:00,500 --> 00:00:01,200\nFirst\n\n2\n00:00:02,500 --> 00:00:04,000\nHello\nthere\n\n3\n00:00:05,000 --> 00:00:06,000\nFive\n"
    );
    assert_eq!(
        std::fs::read_to_string(&vtt).unwrap(),
        "WEBVTT\n\n1\n00:00:00.500 --> 00:00:01.200\nFirst\n\n2\n00:00:02.500 --> 00:00:04.000\nHello\nthere\n\n3\n00:00:05.000 --> 00:00:06.000\nFive\n\n"
    );
    assert!(h.state_mut().run(Command::ExportCaptions(srt.clone(), None)).is_err(), "asks before replacing");
    // Written beside an export of 2 s to 5.5 s, cut to it and timed from its first frame.
    {
        let a = h.state_mut();
        a.run(Command::Seek(Time::from_secs(2))).unwrap();
        a.run(Command::Action(Action::MarkIn)).unwrap();
        a.run(Command::Seek(Time::from_secs_f64(5.5).unwrap())).unwrap();
        a.run(Command::Action(Action::MarkOut)).unwrap();
    }
    let out = dir.join("cut.mov");
    let mut s = ExportSettings::new("cut", &dir);
    s.path = out.clone();
    s.span = Span::InOut;
    s.mixdown = Mixdown::None;
    s.caption_files = vec![CaptionFile::Srt, CaptionFile::Vtt];
    h.state_mut().run(Command::Export(Box::new(s.clone()))).unwrap();
    step_until(&mut h, "the export", |a| a.export.is_none());
    let side = std::fs::read_to_string(dir.join("cut.srt")).expect("the SubRip beside it");
    println!("beside the export:\n{side}");
    let mark_out = h.state().doc.project().marks.clone().unwrap().mark_out.unwrap().as_secs_f64() - 2.0;
    let end = format!("{:02}:{:02}:{:02},{:03}", 0, 0, mark_out as u64, ((mark_out.fract()) * 1000.0).round() as u64);
    assert!(side.starts_with("1\n00:00:00,500 --> 00:00:02,000\nHello\nthere\n\n2\n00:00:03,000 --> "), "{side}");
    assert!(side.contains(&format!("--> {end}\nFive")), "cut at the Out point ({end}): {side}");
    assert!(std::fs::read_to_string(dir.join("cut.vtt")).unwrap().starts_with("WEBVTT\n\n1\n00:00:00.500 -->"));
    // None asked for: SubRip anyway, said in the report (the file carries no subtitle track).
    s.path = dir.join("plain.mov");
    s.caption_files.clear();
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(&mut h, "the export", |a| a.export.is_none());
    assert!(dir.join("plain.srt").is_file(), "a SubRip beside it");
    assert!(!dir.join("plain.vtt").exists(), "WebVTT only when asked");
    h.step();
    assert!(h.query_by_label_contains("sidecar SRT").is_some(), "the report says so");
    if let Some(close) = h.query_by_label("Close") {
        close.click();
        h.step();
    }
    seek(&mut h, 2.6);
    shoot(&mut h, "cap-01-panel-monitor");
    // Remove one with its button (one edit).
    let depth = h.state().doc.editor.undo_depth();
    h.get_all_by_label("Remove").next().expect("a Remove button").click();
    h.step();
    h.step();
    assert_eq!(cues(h.state()).len(), 2, "removed");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "one edit");
    // Saved and reopened: the same captions.
    let path = dir.join("captions.splice");
    h.state_mut().run(Command::SaveAs(path.clone())).unwrap();
    common::settle(h.state_mut());
    let saved = h.state().doc.project().clone();
    let mut again = common::app(&dir);
    again.run(Command::Open(path)).unwrap();
    assert_eq!(*again.doc.project(), saved, "reopened as saved");
    assert_eq!(cues(&again), cues(h.state()));
}

/// An existing caption file beside an export is never replaced unasked: the dialog asks, as for
/// the movie; kept, it is untouched and the report says so; replaced, it is written. SubRip
/// written unasked (both boxes clear) and WebVTT both follow the rule.
#[test]
fn an_existing_caption_file_beside_an_export_is_replaced_only_when_confirmed() {
    let _serial = serial();
    let dir = common::scratch("captions-sidecar-guard");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Sidecar".into(), width: 320, height: 180, rate }).unwrap();
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    app.run(Command::AddCaption).unwrap();
    let srt = dir.join("plain.srt");
    let vtt = dir.join("plain.vtt");
    std::fs::write(&srt, "Translator original").unwrap();
    std::fs::write(&vtt, "WEBVTT\n\nTranslator VTT").unwrap();
    let mut s = ExportSettings::new("plain", &dir);
    s.path = dir.join("plain.mov");
    s.mixdown = Mixdown::None;
    // Both boxes clear: the SubRip it would write unasked is asked about; nothing starts.
    let e = app.start_export(s.clone()).unwrap_err();
    assert!(e.contains("plain.srt") && e.ends_with("Replace the caption files?"), "{e}");
    assert!(app.export.is_none() && !s.path.exists(), "nothing started");
    assert_eq!(std::fs::read_to_string(&srt).unwrap(), "Translator original");
    // Through the dialog: Export asks; "Keep them" exports without touching it.
    app.dialog = Some(splice_app::dialogs::Dialog::Export(Box::new(s.clone()), None));
    let mut h = harness(app, Some(rs), [1400.0, 1000.0]);
    h.step();
    h.step();
    h.get_all_by_role_and_label(egui::accesskit::Role::Button, "Export").last().expect("the button").click();
    h.step();
    h.step();
    assert!(h.query_by_label_contains("Replace the caption files?").is_some(), "the dialog asks");
    shoot(&mut h, "cap-02-sidecar-asked");
    h.get_by_label("Keep them (no caption files)").click_accesskit();
    h.step();
    h.step();
    step_until(&mut h, "the export", |a| a.export.is_none());
    h.step();
    assert!(s.path.is_file(), "the movie was written");
    assert_eq!(std::fs::read_to_string(&srt).unwrap(), "Translator original", "kept");
    assert!(h.query_by_label_contains("was kept").is_some(), "the report says so");
    h.state_mut().dialog = None;
    // SubRip and WebVTT ticked, the movie replaced: both are asked about; confirmed, written.
    s.caption_files = vec![CaptionFile::Srt, CaptionFile::Vtt];
    s.replace = Some(splice_app::guard::Leave::of(&s.path));
    let e = h.state_mut().start_export(s.clone()).unwrap_err();
    assert!(e.contains("plain.srt") && e.contains("plain.vtt"), "both asked about: {e}");
    let (_, asked) = h.state().caption_plan(&s).unwrap();
    s.caption_replace = asked;
    h.state_mut().start_export(s).unwrap();
    step_until(&mut h, "the export", |a| a.export.is_none());
    assert!(std::fs::read_to_string(&srt).unwrap().starts_with("1\n00:00:00,000 --> "), "replaced as confirmed");
    assert!(std::fs::read_to_string(&vtt).unwrap().starts_with("WEBVTT\n\n1\n"), "replaced as confirmed");
}

/// "Keep them (no caption files)" writes none at all: with an existing SubRip, no WebVTT and
/// both formats ticked, the SubRip is kept and no WebVTT appears.
#[test]
fn keeping_existing_caption_files_writes_no_caption_file_at_all() {
    let _serial = serial();
    let dir = common::scratch("captions-keep-none");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Keep".into(), width: 320, height: 180, rate }).unwrap();
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    app.run(Command::AddCaption).unwrap();
    let srt = dir.join("plain.srt");
    let vtt = dir.join("plain.vtt");
    std::fs::write(&srt, "Translator original").unwrap();
    let mut s = ExportSettings::new("plain", &dir);
    s.path = dir.join("plain.mov");
    s.mixdown = Mixdown::None;
    s.caption_files = vec![CaptionFile::Srt, CaptionFile::Vtt];
    app.dialog = Some(splice_app::dialogs::Dialog::Export(Box::new(s.clone()), None));
    let mut h = harness(app, Some(rs), [1400.0, 1000.0]);
    h.step();
    h.step();
    h.get_all_by_role_and_label(egui::accesskit::Role::Button, "Export").last().expect("the button").click();
    h.step();
    h.step();
    assert!(h.query_by_label_contains("Replace the caption files?").is_some(), "the dialog asks about the SubRip");
    h.get_by_label("Keep them (no caption files)").click_accesskit();
    h.step();
    h.step();
    step_until(&mut h, "the export", |a| a.export.is_none());
    h.step();
    assert!(s.path.is_file(), "the movie was written");
    assert_eq!(std::fs::read_to_string(&srt).unwrap(), "Translator original", "the SubRip kept");
    assert!(!vtt.exists(), "no WebVTT written: Keep means no caption files");
    assert!(h.query_by_label_contains("no caption files were written").is_some(), "the report says so");
}

/// At 29.97 fps one frame is 33.367 ms: the length field can be set to exactly that, though the
/// field is read to the millisecond.
#[test]
fn a_caption_can_be_one_frame_long_at_29_97_fps() {
    let _serial = serial();
    let dir = common::scratch("captions-one-frame");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let rate = FrameRate::new(30000, 1001).unwrap();
    app.run(Command::NewProject { name: "Frame".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    app.run(Command::AddCaption).unwrap();
    app.show_tab(Tab::Captions);
    let mut h = harness(app, Some(rs), [1600.0, 1000.0]);
    for _ in 0..4 {
        h.step();
    }
    let frame = rate.frames(1).as_secs_f64();
    set_number(&mut h, "Caption duration", 0, "0.01");
    let got = cues(h.state())[0].1;
    assert!((got - frame).abs() < 1e-9, "one frame, not 0.033 s: {got} (a frame is {frame})");
}
