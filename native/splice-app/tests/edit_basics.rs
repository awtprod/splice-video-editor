//! The everyday clip edits through the interface: copy, cut and paste as the window system
//! reports them, the right-click menu, paste attributes, sequence settings and the offer to
//! match the first clip, reverse, freeze and replace.

mod common;

use std::path::Path;

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use splice_app::app::{SpliceApp, Tab};
use splice_app::clipboard::ClipEdit;
use splice_app::commands::{Command, SelectMode};
use splice_app::dialogs::Dialog;
use splice_app::keymap::Action;
use splice_model::edit::clipboard::PasteMode;
use splice_model::edit::ops::PlaceMode;
use splice_model::edit::project_ops::ClipLook;
use splice_model::edit::sequence::SequenceSettings;
use splice_model::schema::{Clip, ClipKind};
use splice_model::{ClipId, FrameRate, Project, Time};

fn film() -> FrameRate {
    FrameRate::new(24000, 1001).unwrap()
}

fn settings(app: &SpliceApp) -> SequenceSettings {
    SequenceSettings::of(app.doc.project())
}

/// A 1080p 23.976 project with `media` imported and the first opened in the source monitor.
fn project(app: &mut SpliceApp, media: &[&Path]) {
    app.run(Command::NewProject { name: "Basics".into(), width: 1920, height: 1080, rate: film() }).unwrap();
    app.run(Command::Import(media.iter().map(|p| p.to_path_buf()).collect())).unwrap();
    common::wait_probes(app);
    app.run(Command::OpenSource(common::media_id(app, media[0]))).unwrap();
}

/// The project with its first clip placed at the start and the playhead there; the picture's id.
fn one_clip(app: &mut SpliceApp, media: &[&Path]) -> ClipId {
    project(app, media);
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
    pictures(app.doc.project())[0].id.clone()
}

fn pictures(p: &Project) -> Vec<Clip> {
    let mut v: Vec<Clip> = p.clips.iter().filter(|c| c.kind == ClipKind::Video).map(|c| (**c).clone()).collect();
    v.sort_by_key(|c| c.start);
    v
}

fn on_grid(rate: FrameRate, t: Time) -> bool {
    rate.frames(rate.frame_round(t)) == t
}

/// A clip's sideways position and rotation.
fn turn(c: &Clip) -> (Option<f64>, Option<f64>) {
    c.transform.as_ref().map_or((None, None), |t| (t.x, t.rotation))
}

fn steps(h: &mut Harness<'_, SpliceApp>, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

/// A clipboard event as the window system reports it, instead of the keys.
fn clipboard(h: &mut Harness<'_, SpliceApp>, e: Event) {
    h.event(e);
    steps(h, 2);
}

fn paste(h: &mut Harness<'_, SpliceApp>) {
    clipboard(h, Event::Paste("1 clip from Splice".into()));
}

fn click(h: &mut Harness<'_, SpliceApp>, pos: Pos2, button: PointerButton) {
    h.event(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    steps(h, 3);
}

/// Right-clicks the middle of clip `id`.
fn menu_on(h: &mut Harness<'_, SpliceApp>, id: &ClipId) {
    let p = h.state().doc.project().clone();
    let at = h.state().timeline.clip_center(&p, id).expect("the clip is in view");
    click(h, at, PointerButton::Secondary);
}

fn choose(h: &mut Harness<'_, SpliceApp>, label: &str) {
    h.get_by_label(label).click();
    steps(h, 3);
}

fn greyed(h: &Harness<'_, SpliceApp>, label: &str) -> bool {
    h.get_by_label(label).accesskit_node().is_disabled()
}

fn seek(h: &mut Harness<'_, SpliceApp>, frame: i64) {
    let rate = h.state().doc.project().frame_rate;
    h.state_mut().run(Command::Seek(rate.frames(frame))).unwrap();
    h.step();
}

/// Marks In on the source monitor at frame `n`.
fn mark_in(h: &mut Harness<'_, SpliceApp>, n: usize) {
    h.state_mut().run(Command::Action(Action::FocusSource)).unwrap();
    press(h, Modifiers::NONE, Key::Home);
    for _ in 0..n {
        press(h, Modifiers::NONE, Key::ArrowRight);
    }
    press(h, Modifiers::NONE, Key::I);
    assert_eq!(h.state().source.mark_in, Some(film().frames(n as i64)));
}

fn undo(h: &mut Harness<'_, SpliceApp>) {
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    h.step();
}

#[test]
fn copy_cut_and_paste_arrive_as_clipboard_events_and_text_fields_keep_them() {
    let dir = common::scratch("basics-clipboard");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = one_clip(&mut app, &[&m.prores]);
    let mut h = harness(app, None, [1600.0, 960.0]);
    let len = h.state().doc.project().clip(&clip).unwrap().duration;
    let p = h.state().doc.project().clone();
    let at = h.state().timeline.clip_center(&p, &clip).unwrap();
    click(&mut h, at, PointerButton::Primary);
    assert_eq!(h.state().selection.len(), 2, "picture and sound");

    h.event(Event::Copy);
    h.step();
    // Without text there the system reports no Ctrl+V.
    let said = h
        .output()
        .platform_output
        .commands
        .iter()
        .any(|c| matches!(c, egui::OutputCommand::CopyText(t) if t == "2 clips from Splice"));
    assert!(said, "a line of text goes on the system clipboard: {:?}", h.output().platform_output.commands);
    h.step();
    assert_eq!(*h.state().doc.project(), p, "copying changes nothing");

    // Over the middle of the original: that part of it goes, in one undo step.
    seek(&mut h, 6);
    h.state_mut().run(Command::Razor { id: clip.clone(), at: film().frames(24), linked: true }).unwrap();
    let cut = h.state().doc.project().clone();
    let half = pictures(&cut)[1].id.clone();
    h.state_mut().run(Command::Select(vec![half], SelectMode::Replace)).unwrap();
    clipboard(&mut h, Event::Copy);
    paste(&mut h);
    let q = h.state().doc.project().clone();
    let (six, rest) = (film().frames(6), len - film().frames(24));
    let v: Vec<_> = pictures(&q).iter().map(|c| (c.start, c.end())).collect();
    assert_eq!(v, vec![(Time::ZERO, six), (six, six + rest), (six + rest, len)], "it lands across the cut");
    assert_eq!(q.clips.len(), 6, "the sound the same");
    undo(&mut h);
    assert_eq!(*h.state().doc.project(), cut, "one undo step");
    undo(&mut h);
    h.state_mut().run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    clipboard(&mut h, Event::Copy);
    assert_eq!(*h.state().doc.project(), p);
    // At the end: both halves, linked to each other, selected, and the playhead after them.
    h.state_mut().run(Command::Seek(len)).unwrap();
    paste(&mut h);
    let q = h.state().doc.project().clone();
    assert_eq!(q.clips.len(), 4);
    let new = pictures(&q)[1].clone();
    assert_eq!((new.start, new.duration), (len, len));
    let sound = q.clips.iter().find(|c| c.kind == ClipKind::Audio && c.start == len).unwrap();
    assert_eq!(sound.link_group, new.link_group);
    assert_ne!(new.link_group, p.clip(&clip).unwrap().link_group, "its own link, not the original's");
    assert_eq!(h.state().selection, [new.id.clone(), sound.id.clone()].into());
    assert_eq!(h.state().doc.editor.time, new.end());
    let t = &h.state().timeline;
    assert!(t.x_of(new.end()) < t.rect.width(), "the playhead stays in view");
    // So the next one follows it.
    paste(&mut h);
    assert_eq!(pictures(h.state().doc.project()).len(), 3);
    undo(&mut h);
    undo(&mut h);
    assert_eq!(*h.state().doc.project(), p, "one undo step each");

    // Cut leaves a gap and pastes back.
    h.state_mut().run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    clipboard(&mut h, Event::Cut);
    assert!(h.state().doc.project().clips.is_empty());
    seek(&mut h, 12);
    paste(&mut h);
    let back = pictures(h.state().doc.project());
    assert_eq!((back.len(), back[0].start, back[0].duration), (1, film().frames(12), len));

    // In a text field they are the field's.
    let q = h.state().doc.project().clone();
    h.get_by_label("Search").click();
    h.step();
    type_text(&mut h, "tone");
    press(&mut h, Modifiers::COMMAND, Key::A);
    h.event(Event::Copy);
    h.step();
    let copied = h.output().platform_output.commands.clone();
    assert!(
        copied.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(t) if t == "tone")),
        "the text was copied: {copied:?}"
    );
    clipboard(&mut h, Event::Paste("camera".into()));
    assert_eq!(h.state().bins.filter, "camera");
    clipboard(&mut h, Event::Cut);
    assert_eq!(*h.state().doc.project(), q, "no clip was pasted or cut");
}

#[test]
fn paste_insert_makes_room_and_duplicate_follows_the_selection() {
    let dir = common::scratch("basics-insert");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = one_clip(&mut app, &[&m.prores]);
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    let mut h = harness(app, None, [1600.0, 960.0]);
    let len = h.state().doc.project().clip(&clip).unwrap().duration;
    clipboard(&mut h, Event::Copy);
    seek(&mut h, 12);
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::V);
    // The clip under the playhead is split, the copy between its halves.
    let v = pictures(h.state().doc.project());
    let twelve = film().frames(12);
    assert_eq!(v.iter().map(|c| c.start).collect::<Vec<_>>(), vec![Time::ZERO, twelve, twelve + len]);
    assert_eq!(v[1].duration, len);
    assert_eq!(v[2].end(), len + len);
    undo(&mut h);
    assert_eq!(pictures(h.state().doc.project()).len(), 1, "one undo step");

    // Duplicate: right after the clip, whatever the playhead does; twice is two.
    h.state_mut().run(Command::Select(vec![clip], SelectMode::Replace)).unwrap();
    for _ in 0..2 {
        press(&mut h, Modifiers::COMMAND | Modifiers::ALT, Key::D);
    }
    let v = pictures(h.state().doc.project());
    assert_eq!(v.iter().map(|c| c.start).collect::<Vec<_>>(), vec![Time::ZERO, len, len + len]);
    assert!(h.state().selection.contains(&v[2].id), "the last copy is selected");
}

#[test]
fn clips_paste_into_another_project_with_their_media() {
    let dir = common::scratch("basics-projects");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = one_clip(&mut app, &[&m.prores]);
    // A project that names its media from its own folder, as the reference's can.
    let first = dir.join("first.splice");
    app.run(Command::SaveAs(first.clone())).unwrap();
    common::settle(&mut app);
    let mut saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&first).unwrap()).unwrap();
    let src = saved.pointer_mut("/media/0/src").expect("the saved file names its media");
    assert_eq!(src.as_str().map(Path::new), Some(m.prores.as_path()));
    *src = "camera-a.mov".into();
    std::fs::write(&first, serde_json::to_vec(&saved).unwrap()).unwrap();
    app.run(Command::Open(first)).unwrap();
    assert!(Path::new(&app.doc.project().media[0].src).is_relative(), "{}", app.doc.project().media[0].src);
    app.run(Command::Select(vec![clip], SelectMode::Replace)).unwrap();
    app.run(Command::Action(Action::Copy)).unwrap();

    app.run(Command::NewProject { name: "Second".into(), width: 1280, height: 720, rate: film() }).unwrap();
    assert!(app.doc.project().media.is_empty());
    app.run(Command::Action(Action::Paste)).unwrap();
    common::wait_probes(&mut app);
    let p = app.doc.project().clone();
    assert_eq!((p.clips.len(), p.media.len()), (2, 1), "clips and the media they use");
    let file = app.resolve_media(&p.media[0]).expect("the file is found").path;
    assert_eq!(file.canonicalize().unwrap(), m.prores.canonicalize().unwrap());
    // Again: the same media item, not a second one.
    app.run(Command::Action(Action::Paste)).unwrap();
    assert_eq!((app.doc.project().clips.len(), app.doc.project().media.len()), (4, 1));
    // Undone, the media goes too.
    app.run(Command::Action(Action::Undo)).unwrap();
    app.run(Command::Action(Action::Undo)).unwrap();
    assert!(app.doc.project().media.is_empty() && app.doc.project().clips.is_empty());
}

#[test]
fn a_locked_track_and_an_empty_clipboard_refuse_with_the_reason() {
    let dir = common::scratch("basics-refused");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = one_clip(&mut app, &[&m.prores]);
    let e = app.run(Command::Action(Action::Paste)).unwrap_err();
    assert!(e.contains("Copy clips"), "{e}");
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    app.run(Command::Action(Action::Copy)).unwrap();
    let track = app.doc.project().clip(&clip).unwrap().track;
    app.run(Command::TrackLock(track, true)).unwrap();
    app.run(Command::Seek(film().frames(200))).unwrap();
    let before = app.doc.project().clone();
    for a in [Action::Paste, Action::PasteInsert, Action::Cut, Action::Duplicate] {
        let e = app.run(Command::Action(a)).unwrap_err();
        assert!(e.to_lowercase().contains("lock"), "{a:?}: {e}");
    }
    app.run(Command::Seek(film().frames(12))).unwrap();
    let e = app.run(Command::Action(Action::FreezeFrame)).unwrap_err();
    assert!(e.to_lowercase().contains("lock"), "{e}");
    assert_eq!(*app.doc.project(), before);
}

#[test]
fn paste_attributes_applies_what_is_ticked_to_every_selected_clip_in_one_step() {
    let dir = common::scratch("basics-attributes");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = one_clip(&mut app, &[&m.prores]);
    for _ in 0..2 {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    let look = ClipLook { opacity: Some(40.0), x: Some(25.0), rotation: Some(15.0), ..Default::default() };
    app.run(Command::SetLook(clip.clone(), look)).unwrap();
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    let mut h = harness(app, None, [1600.0, 960.0]);
    clipboard(&mut h, Event::Copy);
    let others: Vec<ClipId> = pictures(h.state().doc.project())[1..].iter().map(|c| c.id.clone()).collect();
    h.state_mut().run(Command::Select(others.clone(), SelectMode::Replace)).unwrap();
    press(&mut h, Modifiers::COMMAND | Modifiers::ALT, Key::V);
    steps(&mut h, 2);
    shoot(&mut h, "basics-attributes");
    // Opacity off, the rest on.
    h.get_all_by_label("Opacity").last().unwrap().click();
    h.step();
    let depth = h.state().doc.editor.undo_depth();
    choose(&mut h, "Paste");
    assert!(h.state().dialog.is_none());
    let p = h.state().doc.project().clone();
    for id in &others {
        let c = p.clip(id).unwrap();
        assert_eq!(turn(c), (Some(25.0), Some(15.0)));
        assert_ne!(c.opacity, Some(40.0), "opacity was not ticked");
    }
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1);
    undo(&mut h);
    assert!(others.iter().all(|id| turn(h.state().doc.project().clip(id).unwrap()).1.is_none()));
}

#[test]
fn the_right_click_menu_acts_on_the_clip_under_it_and_says_why_not() {
    let dir = common::scratch("basics-menu");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let first = one_clip(&mut app, &[&m.prores, &m.h264]);
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let second = pictures(app.doc.project())[1].id.clone();
    app.run(Command::Select(vec![first.clone()], SelectMode::Replace)).unwrap();
    app.run(Command::Seek(film().frames(12))).unwrap();
    let mut h = harness(app, None, [1600.0, 960.0]);
    let end = h.state().doc.project().timeline_end();
    h.state_mut().timeline.zoom_to_fit(end + end);
    h.step();

    menu_on(&mut h, &second);
    assert!(h.state().selection.contains(&second), "the clip under the pointer is selected");
    assert!(!h.state().selection.contains(&first));
    // Nothing copied, and the playhead is elsewhere.
    for label in ["Paste Ctrl+V", "Paste attributes… Ctrl+Alt+V", "Split at playhead S, Ctrl+K"] {
        assert!(greyed(&h, label), "{label}");
    }
    assert!(!greyed(&h, "Copy Ctrl+C") && !greyed(&h, "Match frame F"));
    h.get_by_label("Split at playhead S, Ctrl+K").hover();
    std::thread::sleep(std::time::Duration::from_millis(600));
    steps(&mut h, 4);
    shoot(&mut h, "basics-menu");
    assert!(h.query_by_label("Move the playhead inside the clip.").is_some(), "the reason shows");
    choose(&mut h, "Copy Ctrl+C");

    // On empty track, past the end: paste lands at the playhead, so move it there.
    h.state_mut().run(Command::Seek(end)).unwrap();
    h.step();
    let p = h.state().doc.project().clone();
    let on = h.state().timeline.clip_center(&p, &second).unwrap();
    let empty = Pos2::new(h.state().timeline.rect.min.x + h.state().timeline.x_of(end) + 60.0, on.y);
    click(&mut h, empty, PointerButton::Secondary);
    assert!(h.query_by_label("Duplicate Ctrl+Alt+D").is_none(), "no clip there");
    choose(&mut h, "Paste Ctrl+V");
    assert_eq!(pictures(h.state().doc.project()).len(), 3);

    // Paste is offered over a clip too: it overwrites.
    h.state_mut().run(Command::Seek(film().frames(12))).unwrap();
    menu_on(&mut h, &first);
    assert!(!greyed(&h, "Paste Ctrl+V"));
    choose(&mut h, "Paste Ctrl+V");
    assert_eq!(pictures(h.state().doc.project())[1].start, film().frames(12));
    undo(&mut h);

    // Disable, unlink, ripple delete.
    menu_on(&mut h, &first);
    choose(&mut h, "Disable Shift+E");
    assert!(!h.state().doc.project().clip(&first).unwrap().is_enabled());
    menu_on(&mut h, &first);
    choose(&mut h, "Unlink Ctrl+L");
    assert!(h.state().doc.project().clip(&first).unwrap().link_group.is_none());
    undo(&mut h);
    menu_on(&mut h, &first);
    choose(&mut h, "Ripple delete Shift+Delete, Shift+Backspace");
    assert_eq!(pictures(h.state().doc.project())[0].id, second);
    assert_eq!(pictures(h.state().doc.project())[0].start, Time::ZERO);
}

#[test]
fn the_menu_renames_sets_speed_and_reveals_the_source() {
    let dir = common::scratch("basics-menu-dialogs");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = one_clip(&mut app, &[&m.prores, &m.h264]);
    let media = common::media_id(&app, &m.prores);
    let mut h = harness(app, None, [1600.0, 960.0]);
    let len = h.state().doc.project().clip(&clip).unwrap().duration;

    menu_on(&mut h, &clip);
    choose(&mut h, "Rename…");
    press(&mut h, Modifiers::COMMAND, Key::A);
    type_text(&mut h, "Wide shot");
    press(&mut h, Modifiers::NONE, Key::Enter);
    steps(&mut h, 2);
    assert!(h.state().dialog.is_none());
    assert_eq!(h.state().doc.project().clip(&clip).unwrap().title.as_deref(), Some("Wide shot"));

    menu_on(&mut h, &clip);
    choose(&mut h, "Speed…");
    steps(&mut h, 2);
    // The inspector has a Reverse of its own: the dialog's is the last drawn.
    h.get_all_by_label("Reverse").last().unwrap().click();
    h.step();
    let depth = h.state().doc.editor.undo_depth();
    choose(&mut h, "Apply");
    let p = h.state().doc.project();
    let c = p.clip(&clip).unwrap();
    assert!(c.is_reverse() && c.duration == len);
    let sound = p.clips.iter().find(|o| o.kind == ClipKind::Audio).unwrap();
    assert!(sound.is_reverse(), "its sound too");
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1);

    h.state_mut().bins.filter = "camera-b".into();
    menu_on(&mut h, &clip);
    choose(&mut h, "Reveal in bin");
    assert_eq!(h.state().bins.selected, [media].into());
    assert!(h.state().bins.filter.is_empty(), "a filter could hide it");
    assert!(h.state().visible.contains(&Tab::Bins));
}

#[test]
fn sequence_settings_say_what_moves_and_undo_whole() {
    let dir = common::scratch("basics-sequence");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = one_clip(&mut app, &[&m.prores]);
    app.run(Command::Razor { id: clip, at: film().frames(11), linked: true }).unwrap();
    app.run(Command::Seek(film().frames(11))).unwrap();
    let before = app.doc.project().clone();
    let mut h = harness(app, None, [1600.0, 960.0]);
    h.get_by_label("File").click();
    steps(&mut h, 2);
    h.get_by_label_contains("Sequence settings…").click();
    steps(&mut h, 3);
    choose(&mut h, "1080×1920");
    h.get_by_label("Frame rate").click();
    steps(&mut h, 2);
    choose(&mut h, "25");
    // It says what a new rate does before it does it.
    assert!(h.query_by_label_contains("Clips that move").is_some());
    choose(&mut h, "Clips that move (4)");
    steps(&mut h, 20);
    shoot(&mut h, "basics-sequence-settings");
    assert_eq!(*h.state().doc.project(), before, "nothing yet");
    choose(&mut h, "Apply");
    assert!(h.state().dialog.is_none());
    let s = settings(h.state());
    let pal = FrameRate::new(25, 1).unwrap();
    assert_eq!((s.width, s.height, s.rate), (1080, 1920, pal));
    let p = h.state().doc.project().clone();
    for c in &p.clips {
        assert!(on_grid(pal, c.start) && on_grid(pal, c.end()), "{} {}", c.start.as_secs_f64(), c.end().as_secs_f64());
    }
    assert!(on_grid(pal, h.state().doc.editor.time), "the playhead is on a frame");
    undo(&mut h);
    assert_eq!(*h.state().doc.project(), before, "one undo step");
    assert!(on_grid(film(), h.state().doc.editor.time));

    // A bad start timecode: the reason, and no Apply.
    h.state_mut().run(Command::Action(Action::SequenceSettings)).unwrap();
    steps(&mut h, 3);
    h.get_by_label("Start timecode").click();
    h.step();
    press(&mut h, Modifiers::COMMAND, Key::A);
    type_text(&mut h, "01:00:00:99");
    steps(&mut h, 2);
    assert!(greyed(&h, "Apply"));
    press(&mut h, Modifiers::COMMAND, Key::A);
    type_text(&mut h, "01:00:00:00");
    steps(&mut h, 2);
    choose(&mut h, "Apply");
    let start = settings(h.state()).start_timecode;
    assert_eq!(h.state().doc.project().timecode().label(Time::ZERO), "01:00:00:00", "starts at {start:?}");
}

#[test]
fn the_first_clip_offers_its_format_once() {
    let dir = common::scratch("basics-match");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    project(&mut app, &[&m.h264]);
    let mut h = harness(app, None, [1600.0, 960.0]);
    // Cancelled: nothing placed, asked again.
    press(&mut h, Modifiers::NONE, Key::Period);
    steps(&mut h, 2);
    assert!(matches!(h.state().dialog, Some(Dialog::MatchSequence(_))));
    shoot(&mut h, "basics-match");
    choose(&mut h, "Cancel");
    assert!(h.state().doc.project().clips.is_empty());
    // Matched: the settings and the clip.
    press(&mut h, Modifiers::NONE, Key::Period);
    steps(&mut h, 2);
    let zoom = h.state().timeline.pps;
    choose(&mut h, "Match the clip");
    assert_eq!(h.state().timeline.pps, zoom, "the timeline keeps its zoom");
    let s = settings(h.state());
    assert_eq!((s.width, s.height, s.rate), (1280, 720, film()));
    assert_eq!(pictures(h.state().doc.project()).len(), 1);
    // Undone back to the empty sequence: not asked a second time.
    undo(&mut h);
    undo(&mut h);
    assert_eq!(settings(h.state()).width, 1920);
    press(&mut h, Modifiers::NONE, Key::Period);
    steps(&mut h, 2);
    assert!(h.state().dialog.is_none());
    assert_eq!((settings(h.state()).width, pictures(h.state().doc.project()).len()), (1920, 1));

    // Kept: another project asks again, and stays as it is.
    project(h.state_mut(), &[&m.h264]);
    steps(&mut h, 2);
    press(&mut h, Modifiers::NONE, Key::Period);
    steps(&mut h, 2);
    choose(&mut h, "Keep the sequence");
    assert_eq!((settings(h.state()).width, pictures(h.state().doc.project()).len()), (1920, 1));
}

#[test]
fn a_clip_of_the_sequences_own_format_is_placed_without_asking() {
    let dir = common::scratch("basics-match-same");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    project(&mut app, &[&m.prores]);
    let mut h = harness(app, None, [1600.0, 960.0]);
    press(&mut h, Modifiers::NONE, Key::Period);
    steps(&mut h, 2);
    assert!(h.state().dialog.is_none());
    assert_eq!(pictures(h.state().doc.project()).len(), 1);
}

#[test]
fn reverse_is_a_checkbox_beside_speed() {
    let dir = common::scratch("basics-reverse");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = one_clip(&mut app, &[&m.prores]);
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Inspector);
    let mut h = harness(app, None, [1600.0, 960.0]);
    let before = h.state().doc.project().clone();
    choose(&mut h, "Reverse");
    let p = h.state().doc.project().clone();
    assert!(p.clips.iter().all(|c| c.is_reverse()), "picture and sound");
    assert_eq!(p.clip(&clip).unwrap().duration, before.clip(&clip).unwrap().duration);
    shoot(&mut h, "basics-reverse");
    choose(&mut h, "Reverse");
    assert!(!h.state().doc.project().clip(&clip).unwrap().is_reverse());
    undo(&mut h);
    undo(&mut h);
    assert_eq!(*h.state().doc.project(), before);
}

#[test]
fn replace_takes_the_source_from_its_in_mark_and_keeps_the_rest() {
    let dir = common::scratch("basics-replace");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = one_clip(&mut app, &[&m.prores, &m.h264]);
    // One second of it, moved and turned.
    app.run(Command::Trim {
        id: clip.clone(),
        edge: splice_model::edit::Edge::End,
        at: film().frames(24),
        ripple: false,
        linked: true,
    })
    .unwrap();
    app.run(Command::SetLook(clip.clone(), ClipLook { x: Some(50.0), ..Default::default() })).unwrap();
    app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
    app.run(Command::OpenSource(common::media_id(&app, &m.h264))).unwrap();
    let mut h = harness(app, None, [1600.0, 960.0]);
    mark_in(&mut h, 10);
    let before = h.state().doc.project().clone();
    press(&mut h, Modifiers::NONE, Key::F11);
    let p = h.state().doc.project().clone();
    let (old, new) = (before.clip(&clip).unwrap(), p.clip(&clip).unwrap());
    assert_eq!(new.media_id, Some(common::media_id(h.state(), &m.h264)));
    assert_eq!((new.start, new.duration, turn(new).0), (old.start, old.duration, Some(50.0)));
    assert_eq!(new.source_in, film().frames(10));
    undo(&mut h);
    assert_eq!(*h.state().doc.project(), before);
    // Too little source after the In mark: refused.
    mark_in(&mut h, 40);
    let before = h.state().doc.project().clone();
    let e = h.state_mut().run(Command::Action(Action::ReplaceClip)).unwrap_err();
    assert!(e.contains("too short from its In mark"), "{e}");
    assert_eq!(*h.state().doc.project(), before);
}

#[test]
fn a_source_opened_again_shows_its_picture() {
    let dir = common::scratch("basics-reopen");
    let m = common::media(&dir);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    project(&mut app, &[&m.prores, &m.h264]);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    for file in [&m.prores, &m.h264, &m.prores] {
        let id = common::media_id(h.state(), file);
        h.state_mut().run(Command::OpenSource(id)).unwrap();
        step_until(&mut h, "the source's picture", |a| a.source.shown == Some(0) && !a.source.redraw);
    }
}

#[test]
fn clips_paste_into_a_nested_sequence_but_a_nest_not_into_itself() {
    let dir = common::scratch("basics-nest");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = one_clip(&mut app, &[&m.prores]);
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let second = pictures(app.doc.project())[1].id.clone();
    app.run(Command::Select(vec![clip], SelectMode::Replace)).unwrap();
    app.run(Command::Nest("Opening".into())).unwrap();
    let nest = app.doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    let of_nest = app.doc.project().clips.iter().find(|c| c.media_id.as_ref() == Some(&nest)).unwrap().id.clone();
    // The plain clip goes in.
    app.run(Command::Select(vec![second], SelectMode::Replace)).unwrap();
    app.run(Command::Action(Action::Copy)).unwrap();
    app.run(Command::EnterNest(nest.clone())).unwrap();
    let n = app.doc.project().clips.len();
    app.run(Command::Seek(app.doc.project().timeline_end())).unwrap();
    app.run(Command::Action(Action::Paste)).unwrap();
    assert_eq!(app.doc.project().clips.len(), n + 2);
    app.run(Command::ExitNest(0)).unwrap();
    // The nest does not go into itself.
    app.run(Command::Select(vec![of_nest], SelectMode::Replace)).unwrap();
    app.run(Command::Action(Action::Copy)).unwrap();
    app.run(Command::EnterNest(nest)).unwrap();
    app.run(Command::Seek(app.doc.project().timeline_end())).unwrap();
    let before = app.doc.project().clone();
    let e = app.run(ClipEdit::Paste(PasteMode::Overwrite).into()).unwrap_err();
    assert!(e.contains("itself"), "{e}");
    assert_eq!(*app.doc.project(), before);
}
