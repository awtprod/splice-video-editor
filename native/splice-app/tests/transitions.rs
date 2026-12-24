//! Transitions on the timeline, with the pointer and the keyboard: selected, dragged by an edge
//! and by the middle, removed without the clips, set in the inspector, the sound crossfade of
//! Ctrl+Shift+D, a cut without unused footage, an imported transition, and the menu's entries.

mod common;

use common::gui::{gpu_app, harness, press, shoot, step_until};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use splice_app::app::SpliceApp;
use splice_app::commands::{Command, SelectMode, SoundTarget};
use splice_app::export::{ExportSettings, Mixdown};
use splice_app::keymap::Action;
use splice_app::transitions::{self, Look, TransitionEdit};
use splice_model::edit::Edge;
use splice_model::edit::ops::PlaceMode;
use splice_model::schema::{AudioTransition, Clip, ClipKind, Transition};
use splice_model::{ClipId, FrameRate, Time};

/// One software GPU: one test at a time (Windows' is slow enough for a wait to time out).
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn rate() -> FrameRate {
    FrameRate::new(24000, 1001).unwrap()
}

fn button(h: &mut Harness<'_, SpliceApp>, pos: Pos2, b: PointerButton, pressed: bool, modifiers: Modifiers) {
    h.event_modifiers(Event::PointerButton { pos, button: b, pressed, modifiers }, modifiers);
    h.step();
}

fn click(h: &mut Harness<'_, SpliceApp>, pos: Pos2, b: PointerButton) {
    h.event(Event::PointerMoved(pos));
    h.step();
    button(h, pos, b, true, Modifiers::NONE);
    button(h, pos, b, false, Modifiers::NONE);
    h.step();
}

fn drag(h: &mut Harness<'_, SpliceApp>, from: Pos2, dx: f32, mods: Modifiers) {
    h.event_modifiers(Event::PointerMoved(from), mods);
    h.step();
    button(h, from, PointerButton::Primary, true, mods);
    for i in 1..=6 {
        h.event_modifiers(Event::PointerMoved(from + vec2(dx * i as f32 / 6.0, 0.0)), mods);
        h.step();
    }
    button(h, from + vec2(dx, 0.0), PointerButton::Primary, false, mods);
    h.step();
}

/// Two shots of 1 s with linked sound, cut together at 1 s. `spare`: half a second of unused
/// footage on both sides of each.
fn cut(name: &str, spare: bool) -> Option<Harness<'static, SpliceApp>> {
    let dir = common::scratch(name);
    let m = common::media(&dir);
    let (mut app, rs) = gpu_app(&dir)?;
    app.run(Command::NewProject { name: "Cut".into(), width: 1280, height: 720, rate: rate() }).unwrap();
    app.run(Command::Import(vec![m.prores.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &m.prores);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::SetTargets { picture: Some(1), sound: SoundTarget::Track(1) }).unwrap();
    if spare {
        app.run(Command::SourceMark(Edge::Start, Some(rate().frames(12)))).unwrap();
        app.run(Command::SourceMark(Edge::End, Some(rate().frames(36)))).unwrap();
    }
    for _ in 0..2 {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    app.run(Command::Select(Vec::new(), SelectMode::Replace)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 900.0]);
    h.step();
    let at = second(&h, ClipKind::Video).start;
    h.state_mut().run(Command::Seek(at)).unwrap();
    h.state_mut().timeline.pps = 200.0;
    h.step();
    Some(h)
}

fn second(h: &Harness<'_, SpliceApp>, kind: ClipKind) -> Clip {
    let p = h.state().doc.project();
    p.clips.iter().filter(|c| c.kind == kind).max_by_key(|c| c.start).map(|c| (**c).clone()).unwrap()
}

/// (frames, frames before the cut) of the transition into the second clip.
fn span(h: &Harness<'_, SpliceApp>, kind: ClipKind) -> Option<(i64, i64)> {
    let s = transitions::shown(h.state().doc.project(), &second(h, kind))?;
    Some((rate().frame_round(s.length), rate().frame_round(s.before)))
}

fn undo_depth(h: &Harness<'_, SpliceApp>) -> usize {
    h.state().doc.editor.undo_depth()
}

#[test]
fn a_transition_is_selected_dragged_and_deleted_on_the_timeline() {
    let _serial = serial();
    let Some(mut h) = cut("tr-timeline", true) else { return };
    press(&mut h, Modifiers::COMMAND, Key::D);
    assert_eq!(span(&h, ClipKind::Video), Some((24, 12)));
    let v = second(&h, ClipKind::Video).id;
    let (at, half) = h.state().transition_center(&v).expect("drawn");
    // A click selects it, and no clip; a click on the clip selects that instead.
    click(&mut h, at, PointerButton::Primary);
    assert_eq!(h.state().joins.selected, Some(v.clone()));
    assert!(h.state().selection.is_empty());
    assert!(h.query_by_label("Remove transition").is_some(), "the inspector shows it");
    shoot(&mut h, "tr-01-selected");
    let clip = h.state().timeline.clip_center(h.state().doc.project(), &v).unwrap();
    click(&mut h, clip + vec2(60.0, 0.0), PointerButton::Primary);
    assert_eq!(h.state().joins.selected, None);
    assert!(h.state().selection.contains(&v));
    // An edge pushed in by 6 frames: the other side of a centred one follows.
    let px = 200.0 / rate().as_f64() as f32;
    let depth = undo_depth(&h);
    drag(&mut h, at + vec2(half - 2.0, 0.0), -6.0 * px, Modifiers::NONE);
    assert_eq!(span(&h, ClipKind::Video), Some((12, 6)));
    assert_eq!(undo_depth(&h), depth + 1, "one undo step");
    // With Shift only the held side.
    let (at, half) = h.state().transition_center(&v).unwrap();
    drag(&mut h, at - vec2(half - 2.0, 0.0), -3.0 * px, Modifiers::SHIFT);
    assert_eq!(span(&h, ClipKind::Video), Some((15, 9)));
    // By the middle it moves over the cut.
    let (at, _) = h.state().transition_center(&v).unwrap();
    drag(&mut h, at, 4.0 * px, Modifiers::NONE);
    assert_eq!(span(&h, ClipKind::Video), Some((15, 5)));
    // Past the unused footage it stops, and says so.
    let (at, half) = h.state().transition_center(&v).unwrap();
    drag(&mut h, at + vec2(half - 2.0, 0.0), 80.0 * px, Modifiers::NONE);
    assert_eq!(span(&h, ClipKind::Video), Some((17, 5)), "12 frames of the outgoing clip");
    let status = h.state().status.clone().unwrap().text;
    assert!(status.contains("no more unused footage"), "{status}");
    // Delete takes the transition alone, in one step.
    let clips = h.state().doc.project().clips.len();
    let (at, _) = h.state().transition_center(&v).unwrap();
    click(&mut h, at, PointerButton::Primary);
    press(&mut h, Modifiers::NONE, Key::Delete);
    assert_eq!(span(&h, ClipKind::Video), None);
    assert_eq!(h.state().doc.project().clips.len(), clips);
    assert_eq!(h.state().joins.selected, None);
    press(&mut h, Modifiers::COMMAND, Key::Z);
    assert_eq!(span(&h, ClipKind::Video), Some((17, 5)));
}

/// Picks `item` in the list labelled `list`.
fn choose(h: &mut Harness<'_, SpliceApp>, list: &str, item: &str) {
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, list).click();
    h.step();
    h.step();
    h.get_all_by_label(item).last().expect("the entry").click();
    h.step();
    h.step();
}

#[test]
fn the_inspector_sets_type_length_and_alignment() {
    let _serial = serial();
    let Some(mut h) = cut("tr-inspector", true) else { return };
    press(&mut h, Modifiers::COMMAND, Key::D);
    let v = second(&h, ClipKind::Video).id;
    let (at, _) = h.state().transition_center(&v).unwrap();
    click(&mut h, at, PointerButton::Primary);
    choose(&mut h, "Type", "Wipe left to right");
    assert_eq!(second(&h, ClipKind::Video).transition, Some(Transition::Wipe));
    // 24 frames before the cut are more than the 12 unused there: refused, and it says so.
    choose(&mut h, "Alignment", "Ends at the cut");
    assert_eq!(span(&h, ClipKind::Video), Some((24, 12)));
    assert!(h.state().joins.note.as_ref().is_some_and(|n| n.contains("incoming clip 12 frames")));
    h.state_mut().run(Command::EditTransition(v, transitions::TransitionEdit::Length(12))).unwrap();
    h.step();
    choose(&mut h, "Alignment", "Ends at the cut");
    assert_eq!(span(&h, ClipKind::Video), Some((12, 12)), "still 12 frames, now before the cut");
    assert_eq!(h.state().joins.note, None);
}

#[test]
fn a_typed_length_is_one_edit() {
    let _serial = serial();
    let Some(mut h) = cut("tr-length", true) else { return };
    press(&mut h, Modifiers::COMMAND, Key::D);
    let v = second(&h, ClipKind::Video).id;
    h.state_mut().run(Command::SelectTransition(Some(v))).unwrap();
    h.step();
    let depth = undo_depth(&h);
    h.get_by_label("Length").click();
    h.step();
    h.step();
    press(&mut h, Modifiers::COMMAND, Key::A);
    common::gui::type_text(&mut h, "10");
    press(&mut h, Modifiers::NONE, Key::Enter);
    assert_eq!(span(&h, ClipKind::Video), Some((10, 5)));
    assert_eq!(undo_depth(&h), depth + 1);
}

#[test]
fn a_length_dragged_in_the_inspector_is_one_edit() {
    let _serial = serial();
    let Some(mut h) = cut("tr-length-drag", true) else { return };
    press(&mut h, Modifiers::COMMAND, Key::D);
    let v = second(&h, ClipKind::Video).id;
    h.state_mut().run(Command::SelectTransition(Some(v))).unwrap();
    h.step();
    h.step();
    let (depth, before) = (undo_depth(&h), span(&h, ClipKind::Video).unwrap().0);
    let at = h.get_by_label("Length").rect().center();
    h.event(Event::PointerMoved(at));
    h.step();
    button(&mut h, at, PointerButton::Primary, true, Modifiers::NONE);
    for i in 1..=10 {
        h.event(Event::PointerMoved(at - vec2(4.0 * i as f32, 0.0)));
        h.step();
        assert_eq!(undo_depth(&h), depth, "nothing is stored while it is held");
    }
    button(&mut h, at - vec2(40.0, 0.0), PointerButton::Primary, false, Modifiers::NONE);
    h.step();
    h.step();
    let after = span(&h, ClipKind::Video).unwrap().0;
    assert!(after < before - 4, "{before} frames, then {after}");
    assert_eq!(undo_depth(&h), depth + 1);
    press(&mut h, Modifiers::COMMAND, Key::Z);
    assert_eq!(span(&h, ClipKind::Video).unwrap().0, before, "one undo puts it back");
}

#[test]
fn a_dip_typed_longer_than_its_clip_is_stored_as_long_as_it_is_shown() {
    let _serial = serial();
    let Some(mut h) = cut("tr-long-dip", true) else { return };
    // (A whole clip's length of unused footage before it: the longest centred dip needs that.)
    let slipped = second(&h, ClipKind::Video).id;
    h.state_mut().run(Command::Slip { id: slipped, delta: rate().frames(12) }).unwrap();
    for kind in [ClipKind::Video, ClipKind::Audio] {
        let id = second(&h, kind.clone()).id;
        let edit = |h: &mut Harness<'_, SpliceApp>, e| {
            h.state_mut().run(Command::EditTransition(id.clone(), e)).unwrap();
            h.step();
        };
        h.state_mut().run(Command::AddTransition(id.clone(), Transition::Fade)).unwrap();
        edit(&mut h, TransitionEdit::Align("start"));
        edit(&mut h, TransitionEdit::Length(500));
        let stored = |h: &Harness<'_, SpliceApp>| {
            let c = second(h, kind.clone());
            [c.transition_duration, c.transition_before].map(|t| rate().frame_round(t.unwrap_or(Time::ZERO)))
        };
        // (The clip is 24 frames long.)
        assert_eq!(span(&h, kind.clone()), Some((24, 0)));
        assert_eq!(stored(&h), [24, 0]);
        // So its alignment asks for footage for 24 frames, not for 500.
        edit(&mut h, TransitionEdit::Align("center"));
        assert_eq!((span(&h, kind.clone()), stored(&h)), (Some((24, 12)), [24, 12]));
        // Centred, half of it lies before the cut: twice the clip's length plays.
        edit(&mut h, TransitionEdit::Length(500));
        assert_eq!((span(&h, kind.clone()), stored(&h)), (Some((48, 24)), [48, 24]));
        edit(&mut h, TransitionEdit::Span(6, 400));
        assert_eq!((span(&h, kind.clone()), stored(&h)), (Some((30, 6)), [30, 6]));
    }
}

#[test]
fn removing_a_sounds_transition_that_follows_its_picture_leaves_a_cut() {
    let _serial = serial();
    let Some(mut h) = cut("tr-follows", true) else { return };
    press(&mut h, Modifiers::COMMAND, Key::D);
    assert_eq!(span(&h, ClipKind::Audio), Some((24, 12)), "the sound follows");
    let depth = undo_depth(&h);
    let a = second(&h, ClipKind::Audio).id;
    let (at, _) = h.state().transition_center(&a).unwrap();
    click(&mut h, at, PointerButton::Primary);
    assert_eq!(h.state().joins.selected, Some(a.clone()));
    press(&mut h, Modifiers::NONE, Key::Delete);
    // Nothing is drawn on it, and nothing is mixed.
    assert_eq!(span(&h, ClipKind::Audio), None);
    let p = h.state().doc.project();
    let heard = splice_audio::plan::sound_in(p, p.clip(&a).unwrap()).unwrap();
    assert!(heard.is_none(), "still plays {heard:?}");
    assert_eq!(span(&h, ClipKind::Video), Some((24, 12)), "the picture keeps its own");
    assert_eq!(undo_depth(&h), depth + 1);
}

#[test]
fn removing_a_pictures_transition_takes_the_sounds_with_it() {
    let _serial = serial();
    let Some(mut h) = cut("tr-together", true) else { return };
    let (v, a) = (second(&h, ClipKind::Video).id, second(&h, ClipKind::Audio).id);
    let sound = |h: &Harness<'_, SpliceApp>| {
        let p = h.state().doc.project();
        splice_audio::plan::sound_in(p, p.clip(&a).unwrap()).unwrap()
    };
    let run = |h: &mut Harness<'_, SpliceApp>, id: &ClipId, e| {
        h.state_mut().run(Command::EditTransition(id.clone(), e)).unwrap();
        h.step();
    };
    for (style, to) in [
        (Transition::Fade, AudioTransition::Crossfade),
        (Transition::Dissolve, AudioTransition::Dip),
        (Transition::Dissolve, AudioTransition::Cut),
    ] {
        h.state_mut().run(Command::AddTransition(v.clone(), style)).unwrap();
        assert!(sound(&h).is_some(), "it follows the picture, whatever the one before was told");
        run(&mut h, &a, TransitionEdit::Sound(to.clone()));
        let crossfades = (to != AudioTransition::Cut).then_some(to == AudioTransition::Crossfade);
        assert_eq!(sound(&h).map(|s| s.crossfade), crossfades);
        let (depth, before) = (undo_depth(&h), h.state().doc.project().clone());
        // By the menu's entry, and with Delete.
        if to == AudioTransition::Dip {
            run(&mut h, &v, TransitionEdit::Remove);
        } else {
            let (at, _) = h.state().transition_center(&v).unwrap();
            click(&mut h, at, PointerButton::Primary);
            press(&mut h, Modifiers::NONE, Key::Delete);
        }
        assert_eq!((span(&h, ClipKind::Video), span(&h, ClipKind::Audio), sound(&h)), (None, None, None), "{to:?}");
        assert_eq!(undo_depth(&h), depth + 1);
        press(&mut h, Modifiers::COMMAND, Key::Z);
        assert_eq!(*h.state().doc.project(), before, "one undo brings both back");
        run(&mut h, &v, TransitionEdit::Remove);
    }
    // A transition the sound has of its own is not the picture's to take.
    h.state_mut().run(Command::AddTransition(v.clone(), Transition::Dissolve)).unwrap();
    h.state_mut().run(Command::AddTransition(a.clone(), Transition::Dissolve)).unwrap();
    run(&mut h, &v, TransitionEdit::Remove);
    assert!(sound(&h).is_some_and(|s| s.crossfade));
    run(&mut h, &a, TransitionEdit::Remove);
    // Nor is a sound on a locked track changed.
    h.state_mut().run(Command::AddTransition(v.clone(), Transition::Dissolve)).unwrap();
    let lock = |h: &mut Harness<'_, SpliceApp>, on| {
        h.state_mut().run(Command::TrackLock(splice_model::schema::TrackRef::audio(1).unwrap(), on)).unwrap()
    };
    for to in [AudioTransition::Crossfade, AudioTransition::Cut] {
        run(&mut h, &a, TransitionEdit::Sound(to.clone()));
        lock(&mut h, true);
        run(&mut h, &v, TransitionEdit::Remove);
        assert_eq!(second(&h, ClipKind::Audio).audio_transition, Some(to));
        lock(&mut h, false);
        press(&mut h, Modifiers::COMMAND, Key::Z);
        press(&mut h, Modifiers::COMMAND, Key::Z);
        press(&mut h, Modifiers::COMMAND, Key::Z);
        assert!(second(&h, ClipKind::Video).transition_kind() == Transition::Dissolve);
    }
}

/// `project` as a Premiere project, its media in `folder`.
fn as_premiere(project: &splice_model::ValidProject, folder: &std::path::Path) -> Vec<u8> {
    let mut p = splice_model::migrate::export_reference(project);
    for m in p["media"].as_array_mut().unwrap() {
        let name = m["name"].as_str().unwrap().to_owned();
        m["src"] = format!("/media/{name}").into();
        m.as_object_mut().unwrap().remove("path");
    }
    let roots = splice_nleprojects::cli::Roots { media: Some(folder.to_path_buf()), assets: None };
    splice_nleprojects::premiere::save_project(&p, &roots).unwrap()
}

/// The sound of the sequence as the export dialog delivers it, as 16-bit samples.
fn mix(h: &mut Harness<'_, SpliceApp>, dir: &std::path::Path, name: &str) -> Vec<u8> {
    let mut s = ExportSettings::new(name, dir);
    s.preset = "prores_proxy".into();
    s.mixdown = Mixdown::Stereo;
    // The picture is not looked at.
    s.size = Some((160, 90));
    let (film, sound) = (s.path.clone(), dir.join(format!("{name}.pcm")));
    h.state_mut().run(Command::Export(Box::new(s))).unwrap();
    step_until(h, "the export", |a| a.export.is_none());
    h.state_mut().dialog = None;
    splice_testmedia::ffmpeg(&["-i", film.to_str().unwrap(), "-vn", "-f", "s16le", sound.to_str().unwrap()]);
    std::fs::read(sound).unwrap()
}

#[test]
fn a_sound_opened_as_a_cut_is_undone_pasted_and_exported_as_one() {
    let _serial = serial();
    let Some(mut h) = cut("tr-opened-cut", true) else { return };
    let dir = std::path::PathBuf::from(&*h.state().doc.project().media[0].src).parent().unwrap().to_path_buf();
    // The picture dissolves and the sound cuts, in a Premiere project of the two shots.
    press(&mut h, Modifiers::COMMAND, Key::D);
    let a = second(&h, ClipKind::Audio).id;
    h.state_mut().run(Command::EditTransition(a, TransitionEdit::Sound(AudioTransition::Cut))).unwrap();
    let file = dir.join("opened.prproj");
    std::fs::write(&file, as_premiere(h.state().doc.project(), &dir)).unwrap();
    let wait = |h: &mut Harness<'_, SpliceApp>| {
        h.state_mut().wait_background(std::time::Duration::from_secs(60));
        h.state_mut().dialog = None;
        h.step();
    };
    h.state_mut().run(Command::OpenForeign(file, 0)).unwrap();
    wait(&mut h);
    let opened = h.state().doc.project().clone();
    assert!(h.state().doc.foreign.is_some());
    let kept = opened.media.iter().filter_map(|m| m.path.as_deref()).collect::<Vec<_>>();
    assert!(!kept.is_empty() && kept.iter().all(|p| !p.contains(r"\\?\")), "{kept:?}");
    let sound = |p: &splice_model::ValidProject, c: &Clip| splice_audio::plan::sound_in(p, c).unwrap();
    let now = |h: &Harness<'_, SpliceApp>| sound(h.state().doc.project(), &second(h, ClipKind::Audio));
    assert_eq!(second(&h, ClipKind::Audio).audio_transition, Some(AudioTransition::Cut), "marked");
    assert!(now(&h).is_none() && span(&h, ClipKind::Video) == Some((24, 12)));

    // Another dissolve in its place crossfades; undone, it cuts as it did.
    let v = second(&h, ClipKind::Video).id;
    h.state_mut().run(Command::EditTransition(v.clone(), TransitionEdit::Remove)).unwrap();
    let removed = h.state().doc.project().clone();
    h.state_mut().run(Command::AddTransition(v, Transition::Dissolve)).unwrap();
    assert!(now(&h).is_some_and(|s| s.crossfade));
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert_eq!(*h.state().doc.project(), removed);
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert_eq!(*h.state().doc.project(), opened, "one step each");

    // Both shots pasted after themselves come in as they do; and as an FCPXML brings them back.
    let all: Vec<ClipId> = opened.clips.iter().map(|c| c.id.clone()).collect();
    h.state_mut().run(Command::Select(all, SelectMode::Replace)).unwrap();
    h.state_mut().run(Command::Action(Action::Copy)).unwrap();
    h.state_mut().run(Command::Seek(rate().frames(48))).unwrap();
    h.state_mut().run(Command::Action(Action::Paste)).unwrap();
    let pasted = h.state().doc.project().clone();
    assert_eq!(pasted.clips.len(), 8);
    let s = splice_app::timeline_io::TimelineExport::new("Marked", &dir);
    h.state_mut().run(Command::ExportTimeline(Box::new(s))).unwrap();
    wait(&mut h);
    let aaf = splice_app::interchange::AafSettings::new("Marked", &dir, rate());
    splice_app::interchange::turnover(&pasted, None, &aaf).unwrap();
    // The mix as exported is that of the shots without a dissolve, until the sound follows one.
    let marked = mix(&mut h, &dir, "marked");
    let pictures = pasted.clips.iter().filter(|c| c.transition_kind() == Transition::Dissolve);
    let pictures: Vec<ClipId> = pictures.map(|c| c.id.clone()).collect();
    for id in &pictures {
        h.state_mut().run(Command::EditTransition(id.clone(), TransitionEdit::Remove)).unwrap();
    }
    assert!(!marked.is_empty() && mix(&mut h, &dir, "plain") == marked, "the marked sound is not a cut");
    h.state_mut().run(Command::AddTransition(pictures[0].clone(), Transition::Dissolve)).unwrap();
    assert!(mix(&mut h, &dir, "crossed") != marked, "a crossfade is not heard");
    h.state_mut().run(Command::ImportTimeline(dir.join("Marked.fcpxml"))).unwrap();
    wait(&mut h);
    let imported = h.state().doc.project().clone();
    for (what, p) in [("pasted", &pasted), ("from FCPXML", &imported)] {
        let of = |kind| p.clips.iter().filter(move |c| c.kind == kind);
        let pictures = of(ClipKind::Video).filter(|c| c.transition_kind() == Transition::Dissolve).count();
        assert_eq!((pictures, of(ClipKind::Audio).count()), (2, 4), "{what}");
        assert!(of(ClipKind::Audio).all(|c| sound(p, c).is_none()), "{what}: a sound crossfades");
    }
    let read = splice_aaf::reader::Aaf::read(&std::fs::read(&aaf.path).unwrap()).unwrap();
    let comp = splice_aaf::inspect::composition(&read).unwrap();
    assert!(!comp.tracks.is_empty() && comp.tracks.iter().all(|t| t.transitions.is_empty()), "in the AAF");
}

#[test]
fn removing_a_pictures_transition_takes_that_of_its_own_sound_too() {
    let _serial = serial();
    let Some(mut h) = cut("tr-camera-sound", true) else { return };
    // The same shot twice, placed with the sound left in the picture.
    h.state_mut().run(Command::SetTargets { picture: Some(1), sound: SoundTarget::None }).unwrap();
    for _ in 0..2 {
        h.state_mut().run(Command::Place(PlaceMode::Append)).unwrap();
    }
    h.step();
    let clip = second(&h, ClipKind::Video);
    assert!(clip.embedded_audio.is_none() && clip.link_group.is_none(), "it has its own sound");
    let v = clip.id;
    let sound = |h: &Harness<'_, SpliceApp>| {
        let p = h.state().doc.project();
        splice_audio::plan::sound_in(p, p.clip(&v).unwrap()).unwrap()
    };
    for (style, to) in [
        (Transition::Fade, AudioTransition::Crossfade),
        (Transition::Dissolve, AudioTransition::Dip),
        (Transition::Dissolve, AudioTransition::Cut),
    ] {
        h.state_mut().run(Command::AddTransition(v.clone(), style)).unwrap();
        h.state_mut().run(Command::EditTransition(v.clone(), TransitionEdit::Sound(to.clone()))).unwrap();
        let crossfades = (to != AudioTransition::Cut).then_some(to == AudioTransition::Crossfade);
        assert_eq!(sound(&h).map(|s| s.crossfade), crossfades, "{to:?}");
        let (depth, before) = (undo_depth(&h), h.state().doc.project().clone());
        h.state_mut().run(Command::EditTransition(v.clone(), TransitionEdit::Remove)).unwrap();
        h.step();
        let left = second(&h, ClipKind::Video);
        assert_eq!((span(&h, ClipKind::Video), sound(&h)), (None, None), "{to:?}");
        assert!(matches!(left.audio_transition, None | Some(AudioTransition::Auto)), "{:?}", left.audio_transition);
        assert_eq!(undo_depth(&h), depth + 1);
        press(&mut h, Modifiers::COMMAND, Key::Z);
        assert_eq!(*h.state().doc.project(), before, "one undo brings both back");
        h.state_mut().run(Command::EditTransition(v.clone(), TransitionEdit::Remove)).unwrap();
    }
}

#[test]
fn ctrl_shift_d_crossfades_the_sound_alone() {
    let _serial = serial();
    let Some(mut h) = cut("tr-sound", true) else { return };
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::D);
    assert_eq!(span(&h, ClipKind::Audio), Some((24, 12)));
    assert_eq!(span(&h, ClipKind::Video), None, "the picture still cuts");
    let a = second(&h, ClipKind::Audio);
    assert_eq!(transitions::shown(h.state().doc.project(), &a).unwrap().look, Look::Crossfade);
    // Selected and set to a dip, and back to a cut, from the inspector.
    let (at, _) = h.state().transition_center(&a.id).unwrap();
    click(&mut h, at, PointerButton::Primary);
    shoot(&mut h, "tr-02-sound");
    choose(&mut h, "Type", "Dip (out, then in)");
    let now = second(&h, ClipKind::Audio);
    assert_eq!(now.audio_transition, Some(AudioTransition::Dip));
    assert_eq!(transitions::shown(h.state().doc.project(), &now).unwrap().look, Look::SoundDip);
    press(&mut h, Modifiers::NONE, Key::Delete);
    assert_eq!(span(&h, ClipKind::Audio), None);
    // A picture dissolve is followed by its sound, whose own length is not to be set.
    press(&mut h, Modifiers::COMMAND, Key::D);
    let s = transitions::shown(h.state().doc.project(), &second(&h, ClipKind::Audio)).expect("follows");
    assert_eq!(s.follows, Some(second(&h, ClipKind::Video).id));
    assert!(!s.resizable());
}

#[test]
fn a_cut_without_unused_footage_says_why_and_a_dip_needs_none() {
    let _serial = serial();
    let Some(mut h) = cut("tr-room", false) else { return };
    press(&mut h, Modifiers::COMMAND, Key::D);
    let status = h.state().status.clone().expect("told");
    assert!(status.error, "{}", status.text);
    assert!(status.text.contains("A dip needs none."), "{}", status.text);
    assert_eq!(span(&h, ClipKind::Video), None);
    shoot(&mut h, "tr-03-no-footage");
    let v = second(&h, ClipKind::Video).id;
    h.state_mut().run(Command::AddTransition(v.clone(), Transition::Fade)).unwrap();
    assert_eq!(second(&h, ClipKind::Video).transition, Some(Transition::Fade));
    // What was refused is no longer said once an edit is made; a failure of something else is.
    assert!(h.state().status.as_ref().is_none_or(|s| !s.error), "{:?}", h.state().status);
    h.state_mut().notify_failure("Export: the disk is full");
    press(&mut h, Modifiers::COMMAND, Key::Z);
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
    assert_eq!(second(&h, ClipKind::Video).transition, Some(Transition::Fade));
    assert!(h.state().status.as_ref().is_some_and(|s| s.text.contains("disk is full")));
    // Made a dissolve it is refused, and the inspector keeps the reason on screen.
    h.state_mut().run(Command::SelectTransition(Some(v.clone()))).unwrap();
    h.step();
    choose(&mut h, "Type", "Cross dissolve");
    assert_eq!(second(&h, ClipKind::Video).transition, Some(Transition::Fade));
    let note = h.state().joins.note.clone().expect("the reason");
    assert!(note.contains("Unused footage at the cut: outgoing clip 0 frames"), "{note}");
}

#[test]
fn an_imported_transition_is_shown_and_only_removed() {
    let _serial = serial();
    let Some(mut h) = cut("tr-imported", true) else { return };
    let v = second(&h, ClipKind::Video).id;
    h.state_mut()
        .edit(|p, c, _| {
            splice_app::grade::edit_clip(p, &v, c, |clip| {
                clip.transition = Some(Transition::Native);
                clip.transition_duration = Some(rate().frames(20));
                clip.transition_match_name = Some("Vendor Zoom".into());
            })
        })
        .unwrap();
    h.step();
    let (at, half) = h.state().transition_center(&v).expect("drawn");
    drag(&mut h, at + vec2(half - 2.0, 0.0), -20.0, Modifiers::NONE);
    assert_eq!(second(&h, ClipKind::Video).transition_duration, Some(rate().frames(20)), "its length stays");
    assert_eq!(h.state().joins.selected, Some(v.clone()));
    assert!(h.query_by_label("Not editable").is_some());
    assert!(h.query_by_label_contains("Vendor Zoom was imported").is_some());
    assert!(h.query_by_role_and_label(egui::accesskit::Role::ComboBox, "Type").is_none());
    shoot(&mut h, "tr-04-imported");
    let items = transitions::menu_items(h.state().doc.project(), &v, Edge::Start);
    assert_eq!(items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["Remove transition"]);
    press(&mut h, Modifiers::NONE, Key::Delete);
    assert_eq!(span(&h, ClipKind::Video), None);
}

#[test]
fn the_menu_of_a_cut_adds_changes_and_removes() {
    let _serial = serial();
    let Some(mut h) = cut("tr-menu", true) else { return };
    let v = second(&h, ClipKind::Video);
    let first: ClipId = {
        let p = h.state().doc.project();
        p.clips.iter().find(|c| c.kind == ClipKind::Video && c.start == Time::ZERO).unwrap().id.clone()
    };
    // The end of the first clip and the start of the second are the same cut.
    let of = |h: &Harness<'_, SpliceApp>, id: &ClipId, e| {
        transitions::menu_items(h.state().doc.project(), id, e)
            .into_iter()
            .map(|i| (i.label, i.current))
            .collect::<Vec<_>>()
    };
    let start = of(&h, &v.id, Edge::Start);
    assert_eq!(start.len(), 3, "{start:?}");
    assert_eq!(start, of(&h, &first, Edge::End));
    assert!(of(&h, &v.id, Edge::End).is_empty(), "nothing comes in at the last clip's end");
    let wipe = transitions::menu_items(h.state().doc.project(), &first, Edge::End).remove(1);
    assert_eq!(wipe.label, "Wipe left to right");
    h.state_mut().run(wipe.command).unwrap();
    assert_eq!(second(&h, ClipKind::Video).transition, Some(Transition::Wipe));
    let now = of(&h, &v.id, Edge::Start);
    assert_eq!((now.len(), &now[1]), (4, &("Wipe left to right".into(), true)), "and Remove transition");
    // The transition's own menu, by the right button.
    h.step();
    let (at, _) = h.state().transition_center(&v.id).unwrap();
    let elsewhere = h.query_all_by_label("Remove transition").count();
    click(&mut h, at, PointerButton::Secondary);
    h.step();
    shoot(&mut h, "tr-05-menu");
    // (The right click selects the transition too: the inspector's button, and the menu's.)
    assert_eq!((elsewhere, h.query_all_by_label("Remove transition").count()), (0, 2));
    h.get_all_by_label("Remove transition").last().unwrap().click();
    h.step();
    h.step();
    assert_eq!(span(&h, ClipKind::Video), None);
}

/// Right-clicks a picture on the timeline, `x` pixels from its middle.
fn clip_menu(h: &mut Harness<'_, SpliceApp>, id: &ClipId, x: f32) {
    press(h, Modifiers::NONE, Key::Escape);
    let at = h.state().timeline.clip_center(h.state().doc.project(), id).unwrap();
    click(h, at + vec2(x, 0.0), PointerButton::Secondary);
    h.step();
}

/// How many times each of these labels (or its beginning) is on the screen.
fn seen<const N: usize>(h: &Harness<'_, SpliceApp>, labels: [&str; N]) -> [usize; N] {
    labels.map(|l| h.query_all_by_label_contains(l).count())
}

fn open_submenu(h: &mut Harness<'_, SpliceApp>, label: &str) {
    let at = h.get_by_label_contains(label).rect().center();
    click(h, at, PointerButton::Primary);
    for _ in 0..4 {
        h.step();
    }
}

const SUBMENUS: [&str; 3] = ["Transition at this cut", "Transition at its start", "Transition at its end"];

#[test]
fn the_clip_menu_has_the_transitions_of_the_clips_cuts() {
    let _serial = serial();
    let Some(mut h) = cut("tr-clip-menu", true) else { return };
    let v = second(&h, ClipKind::Video);
    // The last clip has a cut at its start only; on the cut itself there is that one.
    clip_menu(&mut h, &v.id, 50.0);
    assert_eq!(seen(&h, SUBMENUS), [0, 1, 0]);
    let half = (v.duration.as_secs_f64() * 100.0) as f32;
    clip_menu(&mut h, &v.id, 2.0 - half);
    assert_eq!(seen(&h, SUBMENUS), [1, 0, 0]);
    assert_eq!(seen(&h, ["Match frame", "Duplicate"]), [1, 1], "with the clip's own entries");
    // One entry, one edit.
    let depth = undo_depth(&h);
    open_submenu(&mut h, SUBMENUS[0]);
    shoot(&mut h, "tr-06-clip-menu");
    assert_eq!(h.query_all_by_label("Remove transition").count(), 0, "there is none to remove");
    h.get_by_label("Cross dissolve").click();
    h.step();
    h.step();
    assert_eq!((span(&h, ClipKind::Video), undo_depth(&h)), (Some((24, 12)), depth + 1));
    // The same entries from the first clip's end, now with one to remove.
    let first = h.state().doc.project().clips.iter().find(|c| c.id != v.id && c.kind == ClipKind::Video).unwrap();
    let first = first.id.clone();
    clip_menu(&mut h, &first, -50.0);
    assert_eq!(seen(&h, SUBMENUS), [0, 1, 1]);
    open_submenu(&mut h, SUBMENUS[2]);
    h.get_by_label("Remove transition").click();
    h.step();
    h.step();
    assert_eq!((span(&h, ClipKind::Video), undo_depth(&h)), (None, depth + 2));
    // On a transition the menu is the transition's: no clip entries, and nothing twice.
    press(&mut h, Modifiers::COMMAND, Key::D);
    let (at, _) = h.state().transition_center(&v.id).unwrap();
    click(&mut h, at, PointerButton::Secondary);
    h.step();
    assert_eq!(seen(&h, ["Match frame", "Duplicate"]), [0, 0]);
    assert_eq!(seen(&h, SUBMENUS), [0, 0, 0]);
}

#[test]
fn the_clip_menu_greys_a_transition_that_cannot_be_made_and_says_why() {
    let _serial = serial();
    let Some(mut h) = cut("tr-clip-menu-why", false) else { return };
    let v = second(&h, ClipKind::Video).id;
    clip_menu(&mut h, &v, 50.0);
    open_submenu(&mut h, SUBMENUS[1]);
    let off = |h: &Harness<'_, SpliceApp>, l| h.get_by_label(l).accesskit_node().is_disabled();
    assert_eq!((off(&h, "Cross dissolve"), off(&h, "Wipe left to right")), (true, true));
    h.get_by_label("Cross dissolve").hover();
    std::thread::sleep(std::time::Duration::from_millis(600));
    for _ in 0..4 {
        h.step();
    }
    shoot(&mut h, "tr-07-clip-menu-why");
    assert_eq!(seen(&h, ["have no unused footage for a transition"]), [1]);
    // A dip needs no spare footage.
    let dip = transitions::menu_items(h.state().doc.project(), &v, Edge::Start).remove(2);
    assert!(!off(&h, &dip.label));
    h.get_by_label(&dip.label).click();
    h.step();
    h.step();
    assert_eq!(second(&h, ClipKind::Video).transition, Some(Transition::Fade));
}
