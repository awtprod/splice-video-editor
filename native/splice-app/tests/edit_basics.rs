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
use splice_engine::plan::{Content, Pick, SAMPLE_TOLERANCE, Strictness, plan_frame};
use splice_model::edit::Ids;
use splice_model::edit::clipboard::PasteMode;
use splice_model::edit::ops::{self, Ctx, PlaceMode};
use splice_model::edit::project_ops::ClipLook;
use splice_model::edit::replace::{freeze_from, insert_freeze};
use splice_model::edit::sequence::SequenceSettings;
use splice_model::migrate::{ImportOptions, import_reference};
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

/// Ctrl+V with nothing on the system clipboard but Splice's own line about the copied clips.
fn paste(h: &mut Harness<'_, SpliceApp>) {
    clipboard(h, Event::Paste(String::new()));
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
    let said = h.output().platform_output.commands.iter().any(
        |c| matches!(c, egui::OutputCommand::CopyText(t) if t.starts_with("2 clips from Splice: camera-a.mov [clips ")),
    );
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
fn a_paste_after_reopening_a_project_with_relative_media_adds_no_second_item() {
    let dir = common::scratch("basics-reopened");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let clip = one_clip(&mut app, &[&m.prores]);
    let file = dir.join("p.splice");
    app.run(Command::SaveAs(file.clone())).unwrap();
    common::settle(&mut app);
    for src in [None, Some("camera-a.mov")] {
        if let Some(src) = src {
            let mut saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            *saved.pointer_mut("/media/0/src").expect("the saved file names its media") = src.into();
            std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
        }
        app.run(Command::Open(file.clone())).unwrap();
        let before = app.doc.project().clone();
        app.run(Command::Select(vec![clip.clone()], SelectMode::Replace)).unwrap();
        app.run(Command::Action(Action::Copy)).unwrap();
        app.run(Command::Open(file.clone())).unwrap();
        app.run(Command::Seek(before.timeline_end())).unwrap();
        app.run(Command::Action(Action::Paste)).unwrap();
        let p = app.doc.project();
        assert_eq!((p.clips.len(), &p.media), (4, &before.media), "{src:?}");
        assert!(p.clips.iter().all(|c| c.media_id.as_ref() == Some(&before.media[0].id)));
        app.run(Command::Action(Action::Undo)).unwrap();
    }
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

    // Right-clicking one of several selected clips keeps them all.
    h.state_mut().run(Command::Select(vec![first.clone(), second.clone()], SelectMode::Replace)).unwrap();
    let both = h.state().selection.clone();
    menu_on(&mut h, &second);
    assert_eq!(h.state().selection, both);
    press(&mut h, Modifiers::NONE, Key::Escape);
    steps(&mut h, 2);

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
    app.run(Command::Action(Action::AddMarker)).unwrap();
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
    assert!(h.query_by_label("Also: 1 marker moved.").is_some(), "and what else changes");
    choose(&mut h, "Clips that move (4)");
    steps(&mut h, 20);
    shoot(&mut h, "basics-sequence-settings");
    assert_eq!(*h.state().doc.project(), before, "nothing yet");
    choose(&mut h, "Apply");
    assert!(h.state().dialog.is_none());
    let said = h.state().status.as_ref().unwrap().text.clone();
    assert!(said.ends_with("moved to the nearest new frame. Also: 1 marker moved."), "{said}");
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

/// Where the open dialog's rate list is (the panels under it have lists of their own).
fn rate_list(h: &Harness<'_, SpliceApp>) -> Pos2 {
    h.get_all_by_role(egui::accesskit::Role::ComboBox).last().unwrap().rect().center()
}

/// Opens the dialog's rate list and picks `label` with the mouse: the click goes to where the
/// entry is, and so to whatever is drawn on top there.
fn pick_rate(h: &mut Harness<'_, SpliceApp>, label: &str, within_a_frame: bool) {
    let combo = rate_list(h);
    let tap = |h: &mut Harness<'_, SpliceApp>, pos: Pos2| {
        if !within_a_frame {
            return click(h, pos, PointerButton::Primary);
        }
        h.event(Event::PointerMoved(pos));
        h.step();
        // (The harness gives each queued event a frame of its own.)
        for pressed in [true, false] {
            let button = PointerButton::Primary;
            h.input_mut().events.push(Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE });
        }
        steps(h, 4);
    };
    tap(h, combo);
    let at = h.get_all_by_label(label).last().unwrap().rect().center();
    tap(h, at);
    assert!(!egui::Popup::is_any_open(&h.ctx), "the click on {label} closed the list");
}

#[test]
fn a_list_in_a_dialog_is_on_top_of_it_every_time_and_escape_closes_the_list_first() {
    let dir = common::scratch("basics-lists");
    let rate_of = |h: &Harness<'_, SpliceApp>| settings(h.state()).rate;
    let whole = |n| FrameRate::whole(n).unwrap();
    for within_a_frame in [false, true] {
        for action in [Action::SequenceSettings, Action::NewProject] {
            let mut h = harness(common::app(&dir), None, [1600.0, 900.0]);
            let done = if action == Action::NewProject { "Create" } else { "Apply" };
            for (label, rate) in [("25", whole(25)), ("24", whole(24)), ("23.976", film()), ("60", whole(60))] {
                h.state_mut().run(Command::Action(action)).unwrap();
                steps(&mut h, 3);
                pick_rate(&mut h, label, within_a_frame);
                choose(&mut h, done);
                assert!(h.state().dialog.is_none());
                assert_eq!(rate_of(&h), rate, "{action:?}, one frame a click: {within_a_frame}");
            }
        }
    }
    // Escape: the list, then the dialog.
    for action in [Action::SequenceSettings, Action::NewProject] {
        let mut h = harness(common::app(&dir), None, [1600.0, 900.0]);
        h.state_mut().run(Command::Action(action)).unwrap();
        steps(&mut h, 3);
        let combo = rate_list(&h);
        click(&mut h, combo, PointerButton::Primary);
        assert!(egui::Popup::is_any_open(&h.ctx));
        press(&mut h, Modifiers::NONE, Key::Escape);
        assert!(!egui::Popup::is_any_open(&h.ctx) && h.state().dialog.is_some(), "{action:?}: the list alone");
        press(&mut h, Modifiers::NONE, Key::Escape);
        assert!(h.state().dialog.is_none(), "{action:?}");
    }
}

/// The source frame the monitor shows at timeline frame `frame`, of a source at `rate`.
fn source_frame(p: &Project, frame: i64, rate: FrameRate) -> i64 {
    let plan = plan_frame(p, frame, Strictness::Monitor).unwrap();
    let layer = plan.layers().next().expect("a picture");
    let Content::Video { time, pick, .. } = &layer.content else { panic!("not a video") };
    match pick {
        Pick::Before => rate.frame_floor(*time - SAMPLE_TOLERANCE),
        _ => rate.frame_floor(*time + SAMPLE_TOLERANCE),
    }
}

#[test]
fn a_freeze_match_frame_and_clip_marker_take_the_frame_the_monitor_shows() {
    let (first, len) = (10, 40);
    for (fps, src) in [24.0, 25.0, 29.97].into_iter().flat_map(|r| [24, 50, 60].map(|s| (r, s))) {
        for (speed, reverse, start) in
            [0.5, 1.0, 2.0].into_iter().flat_map(|s| [(s, false, 2.0), (s, true, 2.0), (s, true, 2.013)])
        {
            let p = import_reference(
                &serde_json::json!({"name": "P", "width": 640, "height": 360, "fps": fps,
                    "media": [{"id": "m", "name": "I", "src": "/c/i.mov", "type": "video", "duration": 60, "fps": src}],
                    "clips": [{"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": f64::from(first) / fps,
                        "duration": f64::from(len) / fps, "in": start, "speed": speed, "reverse": reverse,
                        "embeddedAudio": false}]}),
                ImportOptions::default(),
            )
            .and_then(|i| i.valid())
            .unwrap();
            let source = FrameRate::whole(src).unwrap();
            let (first, last) = (i64::from(first), i64::from(first + len) - 1);
            for f in [first, first + 1, first + 20, last - 1, last] {
                let what = format!("{src} in {fps} at {speed}, reversed {reverse}, frame {f}");
                let t = p.frame_rate.frames(f);
                let ctx = Ctx { time: t, selected: None, linking: true, block: None };
                let shown = source_frame(&p, f, source);
                let mut ids = Ids::counter("n");
                let forwards = |t: Time| source.frame_floor(t + SAMPLE_TOLERANCE);

                let next = freeze_from(&p, "v", t, ctx, &mut ids, &mut None).unwrap().unwrap();
                assert_eq!([f, last].map(|g| source_frame(&next, g, source)), [shown; 2], "freeze, {what}");
                let next = insert_freeze(&p, "v", t, Time::from_secs(2), ctx, &mut ids, &mut None).unwrap().unwrap();
                assert_eq!([f, f + 20].map(|g| source_frame(&next, g, source)), [shown; 2], "inserted, {what}");
                let clip = p.clip("v").unwrap();
                assert_eq!(forwards(ops::source_at(clip, t - clip.start)), shown, "match frame, {what}");
                let next = ops::add_clip_marker(&p, ctx, &mut ids).unwrap().unwrap();
                let marker = next.clip("v").unwrap().markers.as_ref().unwrap()[0].time;
                assert_eq!(forwards(marker), shown, "marker, {what}");
            }
        }
    }
}

/// Clip markers wherever a clip reads its source: near its start and an hour in, on and between
/// its frames, through a subclip, and from an item that stores no rate, whose file has one.
#[test]
fn a_clip_marker_is_on_the_frame_shown_and_listed_where_it_was_made() {
    let len = 40;
    let mut wrong = Vec::new();
    let mut made = 0;
    for (fps, src) in [24.0, 23.976, 29.97, 59.94].into_iter().flat_map(|r| [r, 24.0, 50.0].map(|s| (r, s))) {
        let source = FrameRate::from_fps(src).unwrap();
        for (speed, start, sub) in [0.5, 1.0, 1.37, 2.0]
            .into_iter()
            .flat_map(|s| [2.013, 900.013, 3600.013].map(|i| (s, i)))
            .flat_map(|(s, i)| [None, Some(7.31)].map(|sub| (s, i, sub)))
        {
            for (way, stored) in
                ["forwards", "reversed", "ramped"].into_iter().flat_map(|w| [true, false].map(|r| (w, r)))
            {
                let mut item = serde_json::json!({"id": "m", "name": "I", "src": "/c/i.mov", "type": "video",
                    "duration": 7200, "fps": source.as_f64()});
                if !stored {
                    item.as_object_mut().unwrap().remove("fps");
                }
                let part = serde_json::json!({"id": "s", "name": "S", "src": "/c/i.mov", "type": "video",
                    "duration": 7000, "parentMediaId": "m", "subclipIn": sub});
                let mut clip = serde_json::json!({"id": "v", "mediaId": if sub.is_some() { "s" } else { "m" },
                    "type": "video", "track": 1, "start": 10.0 / fps, "duration": f64::from(len) / fps, "in": start,
                    "speed": speed, "reverse": way == "reversed", "embeddedAudio": false});
                if way == "ramped" {
                    let end = f64::from(len) / fps;
                    clip["keyframes"] = serde_json::json!({"speed": [{"time": 0, "value": speed * 100.0},
                        {"time": end / 2.0, "value": speed * 200.0}, {"time": end, "value": 25}]});
                }
                let media = if sub.is_some() { vec![item, part] } else { vec![item] };
                let p = import_reference(
                    &serde_json::json!({"name": "P", "width": 640, "height": 360, "fps": fps, "media": media,
                        "clips": [clip]}),
                    ImportOptions::default(),
                )
                .and_then(|i| i.valid())
                .unwrap();
                // (The plan reads the rate as the app does.)
                let shift = Time::from_secs_f64(sub.unwrap_or(0.0)).unwrap();
                for f in [10, 11, 27, 48, 49] {
                    let t = p.frame_rate.frames(f);
                    let ctx = Ctx { time: t, selected: None, linking: true, block: None };
                    let next = ops::add_clip_marker_probed(&p, ctx, &mut Ids::counter("n"), |_| Some(source)).unwrap();
                    let next = next.unwrap();
                    let marker = next.clip("v").unwrap().markers.as_ref().unwrap()[0].time;
                    let what =
                        format!("{src} in {fps} at {speed} from {start}+{sub:?}, {way}, stored {stored}, frame {f}");
                    made += 1;
                    if source.frame_floor(marker + shift + SAMPLE_TOLERANCE) != source_frame(&p, f, source) {
                        wrong.push(format!("frame: {what}"));
                    }
                    let rows = splice_app::markers::rows(&next);
                    if rows.iter().map(|r| p.frame_rate.frame_round(r.at)).collect::<Vec<_>>() != [f] {
                        wrong.push(format!(
                            "listed at {:?}: {what}",
                            rows.first().map(|r| p.frame_rate.frame_round(r.at))
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong of {made}: {:#?}", wrong.len(), &wrong[..wrong.len().min(12)]);
}

/// Makes `project` the open one.
fn show(app: &mut SpliceApp, project: &serde_json::Value) {
    let p = import_reference(project, ImportOptions::default()).and_then(|i| i.valid()).unwrap();
    app.edit(|_, _, _| Ok(Some(p.clone()))).unwrap();
}

#[test]
fn a_transition_with_no_room_at_the_start_of_the_sequence_says_so() {
    let mut app = common::app(&common::scratch("basics-early-transition"));
    show(
        &mut app,
        &serde_json::json!({"name": "P", "width": 640, "height": 360, "fps": 25,
            "media": [{"id": "m", "name": "I", "src": "/c/i.mov", "type": "video", "duration": 60}],
            "clips": [{"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": 2, "duration": 3, "in": 20,
                "transition": "dissolve", "transitionBefore": 0.16, "transitionDuration": 0.32}]}),
    );
    let to = ops::Move { id: "v".into(), start: Time::ZERO, track: 1 };
    let why = app.edit(|p, ctx, _| ops::move_clips(p, std::slice::from_ref(&to), ctx)).unwrap_err();
    assert!(why.contains("before the start of the sequence"), "{why}");
}

#[test]
fn match_frame_steps_into_a_nest_on_the_frame_shown() {
    let dir = common::scratch("basics-match-nest");
    let title = |id: &str, start: f64, len: f64| {
        serde_json::json!({"id": id, "type": "title", "track": 1, "start": start,
        "duration": len, "in": 0, "title": id})
    };
    let shot = |id: &str, start: f64, len: f64| {
        serde_json::json!({"id": id, "mediaId": "i", "type": "video", "track": 1,
        "start": start, "duration": len, "in": 0, "embeddedAudio": false})
    };
    let inside = serde_json::json!({"name": "N", "width": 640, "height": 360, "fps": 25,
        "media": [{"id": "i", "name": "I", "src": "/c/i.mov", "type": "video", "duration": 60}],
        "clips": [shot("one", 0.0, 1.2), shot("two", 1.2, 1.2), title("three", 2.4, 1.6)]});
    // (reversed, the outer frame) → the inner frame shown and the clip there.
    for (reverse, frame, there, clip) in [
        (false, 24, 12, Some("one")), // 0.5 s in
        (false, 41, 30, Some("two")), // 0.5 + 17/24 = 1.208 s
        (false, 71, 61, None),        // 2.458 s, under a title
        (true, 24, 62, None),         // just before 2.5 s
        (true, 71, 13, Some("one")),  // just before 0.542 s
    ] {
        let mut app = common::app(&dir);
        show(
            &mut app,
            &serde_json::json!({"name": "P", "width": 640, "height": 360, "fps": 24,
            "media": [{"id": "n", "name": "Opening", "src": "", "type": "video", "duration": 4, "fps": 25,
                "nestedSequence": "nest-n", "nestedProject": inside}],
            "clips": [{"id": "v", "mediaId": "n", "type": "video", "track": 1, "start": 1, "duration": 2, "in": 0.5,
                "reverse": reverse, "nestedSequence": "nest-n", "embeddedAudio": false}]}),
        );
        app.run(Command::Seek(FrameRate::whole(24).unwrap().frames(frame))).unwrap();
        app.run(Command::Action(Action::MatchFrame)).unwrap();
        let what = format!("reversed {reverse}, frame {frame}");
        assert_eq!(app.doc.nests.len(), 1, "{what}: stepped into the nest");
        assert_eq!(app.doc.editor.time, FrameRate::whole(25).unwrap().frames(there), "{what}");
        if let Some(clip) = clip {
            assert_eq!(app.selection, [ClipId::from(clip)].into(), "{what}");
        }
        assert!(app.source.media.is_none(), "nothing opened in the source monitor");
        assert!(app.status.as_ref().unwrap().text.starts_with("Stepped into Opening at "), "{what}");
    }
}

#[test]
fn match_frame_on_a_nested_premiere_sequence_says_where_to_look() {
    let dir = common::scratch("basics-match-premiere");
    let mut app = common::app(&dir);
    let inside = serde_json::json!({"name": "N", "width": 640, "height": 360, "fps": 24, "media": [], "clips": []});
    show(
        &mut app,
        &serde_json::json!({"name": "P", "width": 640, "height": 360, "fps": 24,
        "media": [{"id": "n", "name": "N", "src": "", "type": "video", "duration": 4, "nestedSequence": 7,
            "nestedProject": inside}],
        "clips": [{"id": "v", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0,
            "nestedSequence": 7, "embeddedAudio": false}]}),
    );
    let e = app.run(Command::MatchFrameOf("v".into())).unwrap_err();
    assert!(e.starts_with("Open this nested Premiere sequence"), "{e}");
    assert!(app.source.media.is_none() && app.doc.nests.is_empty());
}

#[test]
fn match_frame_opens_the_angle_a_multicam_clip_plays() {
    let dir = common::scratch("basics-match-angle");
    let m = common::media(&dir);
    let cam = |id: &str, path: &Path| {
        serde_json::json!({"id": id, "name": id, "src": path.to_str().unwrap(),
        "type": "video", "duration": 2, "fps": 24, "audioChannels": 2})
    };
    let mut app = common::app(&dir);
    let v = serde_json::json!({"name": "P", "width": 640, "height": 360, "fps": 24,
        "media": [cam("cam a", &m.h264), cam("cam b", &m.prores), {"id": "mc", "name": "Both", "src": "", "type": "video",
            "duration": 3, "fps": 24, "multicam": {"audioMode": "camera1", "angles": [{"mediaId": "cam a"},
                {"mediaId": "cam b", "offset": 0.5, "in": 0.25}]}}],
        "clips": [
            {"id": "v", "mediaId": "mc", "type": "video", "track": 1, "start": 1, "duration": 1, "in": 0.75,
                "multicamAngle": 1, "embeddedAudio": false},
            {"id": "a", "mediaId": "mc", "type": "audio", "track": -1, "start": 1, "duration": 1, "in": 0.75,
                "multicamAngle": 1},
            {"id": "early", "mediaId": "mc", "type": "video", "track": 1, "start": 3, "duration": 0.5, "in": 0,
                "multicamAngle": 1, "embeddedAudio": false},
            {"id": "before", "mediaId": "mc", "type": "video", "track": 1, "start": 4, "duration": 0.25, "in": 0,
                "multicamAngle": 1, "embeddedAudio": false}]});
    show(&mut app, &v);
    let secs = |s: f64| Time::from_secs_f64(s).unwrap();
    // Multicam second 1.25 is camera B's 1.25 - 0.5 + 0.25; its sound is camera A's.
    for (clip, at, media, pos, marks) in [
        ("v", 1.5, "cam b", 1.0, (0.5, 1.5)),
        ("a", 1.5, "cam a", 1.25, (0.75, 1.75)),
        // The angle begins a quarter of a second into this clip.
        ("early", 3.375, "cam b", 0.125, (0.0, 0.25)),
    ] {
        app.run(Command::Seek(secs(at))).unwrap();
        app.run(Command::MatchFrameOf(clip.into())).unwrap();
        let s = &app.source;
        assert_eq!(s.media.as_ref().map(|m| m.as_str()), Some(media), "{clip}");
        assert!(s.file.is_some(), "{clip}: the angle's file: {}", s.status);
        assert_eq!((s.pos, s.mark_in, s.mark_out), (secs(pos), Some(secs(marks.0)), Some(secs(marks.1))), "{clip}");
    }
    let open = app.doc.project().clone();
    let e = app.run(Command::MatchFrameOf("before".into())).unwrap_err();
    assert_eq!(e, "This clip's frames lie outside cam b.");
    assert_eq!(*app.doc.project(), open, "and nothing changed");
    // An angle whose file is gone is found all the same, and said to be offline.
    let mut gone = v;
    gone["media"][1]["src"] = serde_json::json!(dir.join("gone.mov").to_str().unwrap());
    show(&mut app, &gone);
    app.run(Command::Seek(secs(1.5))).unwrap();
    app.run(Command::MatchFrameOf("v".into())).unwrap();
    let s = app.status.as_ref().unwrap();
    assert_eq!((s.text.as_str(), s.error), ("cam b (angle 2) is offline.", true));
    assert_eq!((app.source.media.as_ref().unwrap().as_str(), app.source.pos), ("cam b", secs(1.0)));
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

/// In and Out are around what the clip plays: a ramp's own amount, and a freeze frame's frame.
#[test]
fn match_frame_marks_what_a_ramped_clip_plays() {
    let dir = common::scratch("basics-match-ramp");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    let secs = |s: f64| Time::from_secs_f64(s).unwrap();
    for (from, to, out) in [(100, 100, 1.25), (100, 50, 1.0), (0, 100, 0.75), (0, 0, 0.25 + 1.0 / 24.0)] {
        let clip = serde_json::json!({"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": 1, "duration": 1,
            "in": 0.25, "embeddedAudio": false,
            "keyframes": {"speed": [{"time": 0, "value": from}, {"time": 1, "value": to}]}});
        show(
            &mut app,
            &serde_json::json!({"name": "P", "width": 640, "height": 360, "fps": 24, "clips": [clip],
                "media": [{"id": "m", "name": "cam", "src": m.h264.to_str().unwrap(), "type": "video", "duration": 2,
                    "fps": 24}]}),
        );
        app.run(Command::Seek(secs(1.5))).unwrap();
        app.run(Command::MatchFrameOf("v".into())).unwrap();
        let near = |t: Option<Time>, s: f64| (t.unwrap() - secs(s)).abs() < secs(1e-4);
        let s = &app.source;
        assert!(near(s.mark_in, 0.25) && near(s.mark_out, out), "{from} to {to}: {:?} {:?}", s.mark_in, s.mark_out);
    }
}

/// Previous and Next marker stop at the sequence's markers, the ends of those with a length, and
/// the selected clip's own, wherever its speed and direction put them; never twice on one frame.
#[test]
fn previous_and_next_marker_stop_at_the_selected_clips_markers_too() {
    let dir = common::scratch("basics-marker-stops");
    let mut app = common::app(&dir);
    let marker = |id: &str, time: f64| serde_json::json!({"id": id, "name": id, "time": time});
    let clip = |id: &str, start: i64, reverse: bool, speed: f64, markers: Vec<serde_json::Value>| {
        serde_json::json!({"id": id, "mediaId": "m", "type": "video", "track": 1, "start": start, "duration": 2, "in": 1,
            "reverse": reverse, "speed": speed, "embeddedAudio": false, "markers": markers})
    };
    let mut long = marker("long", 4.5);
    long["duration"] = serde_json::json!(0.5);
    show(
        &mut app,
        &serde_json::json!({"name": "P", "width": 640, "height": 360, "fps": 24,
            "media": [{"id": "m", "name": "I", "src": "/c/i.mov", "type": "video", "duration": 60, "fps": 24}],
            "clips": [
                // Between two frames (12.4 and 30.4), and one the clip does not show.
                clip("forward", 0, false, 2.0, vec![marker("a", 1.0 + 24.8 / 24.0), marker("b", 1.0 + 60.8 / 24.0), marker("c", 9.0)]),
                // The first frame shown and the tenth.
                clip("back", 2, true, 1.0, vec![marker("d", 1.0 + 47.0 / 24.0), marker("e", 1.0 + 38.0 / 24.0)])],
            "markers": [marker("one", 0.75), long]}),
    );
    for (selected, stops) in [
        (None, vec![18, 108, 120]),
        (Some("forward"), vec![12, 18, 30, 108, 120]),
        (Some("back"), vec![18, 48, 57, 108, 120]),
    ] {
        app.select(selected.into_iter().map(ClipId::from).collect(), SelectMode::Replace);
        let mut go = |a: Action, from: i64| {
            let rate = FrameRate::whole(24).unwrap();
            app.run(Command::Seek(rate.frames(from))).unwrap();
            let mut at = Vec::new();
            loop {
                let before = app.doc.editor.time;
                app.run(Command::Action(a)).unwrap();
                if app.doc.editor.time == before || at.len() > 9 {
                    break at;
                }
                at.push(rate.frame_round(app.doc.editor.time));
            }
        };
        assert_eq!(go(Action::NextMarker, 0), stops, "{selected:?}");
        let back: Vec<i64> = stops.iter().rev().copied().collect();
        assert_eq!(go(Action::PrevMarker, 130), back, "{selected:?}");
    }
}

/// A marker in the last half frame of a clip is on the clip's last frame, not on the one after it:
/// in the panel, for Previous and Next marker, and in the exported list and timelines.
#[test]
fn a_marker_in_the_last_half_frame_is_on_the_clips_last_frame_everywhere() {
    let dir = common::scratch("basics-last-half-frame");
    let mut app = common::app(&dir);
    let clip = |id: &str, start: i64, speed: f64, at: f64| {
        serde_json::json!({"id": id, "mediaId": "m", "type": "video", "track": 1, "start": start, "duration": 2, "in": 1,
            "speed": speed, "embeddedAudio": false, "markers": [{"id": id, "name": id, "time": 1.0 + at / 24.0}]})
    };
    show(
        &mut app,
        &serde_json::json!({"name": "P", "width": 640, "height": 360, "fps": 24,
            "media": [{"id": "m", "name": "I", "src": "/c/i.mov", "type": "video", "duration": 60, "fps": 24}],
            "clips": [clip("one", 0, 1.0, 47.7), clip("two", 2, 2.0, 95.8), clip("three", 4, 1.0, 47.4)]}),
    );
    let p = app.doc.project().clone();
    let rate = p.frame_rate;
    let last = [47, 95, 143];
    let rows = splice_app::markers::rows(&p);
    assert_eq!(rows.iter().map(|r| r.at).collect::<Vec<_>>(), last.map(|f| rate.frames(f)));
    let list = splice_app::markers::export_text(&p, &rows, true);
    assert!(["01:23", "03:23", "05:23"].iter().all(|t| list.contains(t)), "{list}");
    let exported = splice_model::migrate::export_reference(&p);
    for ((id, frame), c) in ["one", "two", "three"].into_iter().zip(last).zip(exported["clips"].as_array().unwrap()) {
        app.select(vec![id.into()], SelectMode::Replace);
        app.run(Command::Seek(rate.frames(frame - 20))).unwrap();
        app.run(Command::Action(Action::NextMarker)).unwrap();
        assert_eq!(rate.frame_round(app.doc.editor.time), frame, "{id}");
        let shown = splice_model::migrate::marker_frames(c.as_object().unwrap(), 24.0);
        assert_eq!(shown(c["markers"][0]["time"].as_f64().unwrap()), Some(frame), "{id}");
    }
}

/// The letters each line of text in the picture has.
fn letters(h: &Harness<'_, SpliceApp>) -> Vec<String> {
    fn lines(s: &egui::Shape, clip: egui::Rect, out: &mut Vec<String>) {
        match s {
            egui::Shape::Vec(v) => v.iter().for_each(|s| lines(s, clip, out)),
            egui::Shape::Text(t) => {
                // (egui leaves out the lines that are not in view.)
                let place = |r: &egui::epaint::text::PlacedRow| r.rect().translate(t.pos.to_vec2());
                let rows = t.galley.rows.iter().filter(|r| place(r).y_range().intersects(clip.y_range()));
                out.extend(rows.map(|r| r.glyphs.iter().map(|g| g.chr).collect::<String>()));
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    h.output().shapes.iter().for_each(|s| lines(&s.shape, s.clip_rect, &mut out));
    out
}

/// A project whose names are far longer than any window opens, and draws what of each is in view:
/// all their letters at once are more than the graphics card's buffer holds. The names stay whole.
#[test]
fn of_huge_names_what_is_in_view_is_drawn_and_they_are_kept_whole() {
    let dir = common::scratch("basics-huge-names");
    let mut app = common::app(&dir);
    let huge = "Name ".repeat(20_000);
    let lines = format!("first\n{huge}\nlast");
    show(
        &mut app,
        &serde_json::json!({"name": huge, "width": 640, "height": 360, "fps": 24,
            "media": [{"id": "m", "name": huge, "src": "/c/i.mov", "type": "video", "duration": 60, "fps": 24}],
            "clips": [
                {"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 1, "title": huge,
                    "embeddedAudio": false},
                {"id": "t", "mediaId": null, "type": "title", "track": 2, "start": 0, "duration": 2, "in": 0,
                    "title": lines}]}),
    );
    let mut h = harness(app, None, [1600.0, 960.0]);
    for (tab, clip) in [(Tab::Inspector, "v"), (Tab::Inspector, "t"), (Tab::Effects, "v"), (Tab::Markers, "v")] {
        h.state_mut().show_tab(tab);
        h.state_mut().select(vec![clip.into()], SelectMode::Replace);
        h.step();
        h.step();
        let drawn = letters(&h);
        let longest = drawn.iter().map(|l| l.chars().count()).max().unwrap();
        assert!(longest <= 1_000, "a line of {longest} letters in {tab:?}");
        assert!(drawn.iter().any(|l| l.starts_with("Name Name ")), "{tab:?}: the start of one is there");
    }
    let p = h.state().doc.project();
    assert_eq!((&p.name, &p.media[0].name), (&huge, &huge));
    let title = |id: &str| p.clip(id).unwrap().title.clone().unwrap();
    assert_eq!((title("v"), title("t")), (huge.clone(), lines));
}

/// Three hundred clips in view, each with a name of 5 MB: the picture has far fewer letters than the
/// graphics card's buffer holds, and each clip shows the start of its name.
#[test]
fn three_hundred_clips_with_huge_names_are_one_small_picture() {
    let dir = common::scratch("basics-many-huge-names");
    let mut app = common::app(&dir);
    let huge = "W".repeat(5_000_000);
    let clip = |i: usize| {
        serde_json::json!({"id": format!("c{i}"), "mediaId": "m", "type": "video", "track": i % 10 + 1, "start": i / 10 * 2,
            "duration": 2, "in": 1, "embeddedAudio": false})
    };
    show(
        &mut app,
        &serde_json::json!({"name": "P", "width": 640, "height": 360, "fps": 24,
            "media": [{"id": "m", "name": huge, "src": "/c/i.mov", "type": "video", "duration": 600, "fps": 24}],
            "clips": (0..300).map(clip).collect::<Vec<_>>()}),
    );
    let mut h = harness(app, None, [1900.0, 1400.0]);
    let started = std::time::Instant::now();
    h.step();
    h.step();
    let drawn = letters(&h);
    let names = drawn.iter().filter(|l| l.contains("WWW")).count();
    let all: usize = drawn.iter().map(|l| l.chars().count()).sum();
    println!("{names} names, {all} letters, two pictures in {:?}", started.elapsed());
    assert!(names >= 100, "{names} names in view");
    assert!(all < 50_000, "{all} letters");
}
