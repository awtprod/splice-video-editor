//! The everyday edits on clips with sound settings, through the interface: copy, cut and paste,
//! paste attributes and Reverse carry the effects, fades, automation and transitions, and each
//! is one undo step. (What is heard after them is measured in `splice-audio/tests/edits.rs`.)

mod common;

use common::gui::{gpu_app, harness, press, shoot};
use egui::{Event, Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, KeyEdit, SelectMode, SoundTarget};
use splice_app::transitions::shown;
use splice_model::edit::Edge;
use splice_model::edit::ops::{PlaceMode, clip_before};
use splice_model::edit::project_ops::ClipSound;
use splice_model::schema::{AudioFx, ChannelMap, Clip, ClipKind, Project, Transition};
use splice_model::{ClipId, FrameRate, Time};

/// One software GPU: one test at a time (Windows' is slow enough for a wait to time out).
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn rate() -> FrameRate {
    FrameRate::new(24000, 1001).unwrap()
}

/// Two shots of a second with linked sound and a dissolve between them that the sound follows;
/// the second one's sound has a fade out, a boost, a compressor, one channel and moving volume.
fn scene(name: &str) -> Option<Harness<'static, SpliceApp>> {
    let dir = common::scratch(name);
    let m = common::media(&dir);
    let (mut app, rs) = gpu_app(&dir)?;
    app.run(Command::NewProject { name: "Edits".into(), width: 1280, height: 720, rate: rate() }).unwrap();
    app.run(Command::Import(vec![m.prores.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &m.prores);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::SetTargets { picture: Some(1), sound: SoundTarget::Track(1) }).unwrap();
    app.run(Command::SourceMark(Edge::Start, Some(rate().frames(12)))).unwrap();
    app.run(Command::SourceMark(Edge::End, Some(rate().frames(36)))).unwrap();
    for _ in 0..2 {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    let p = app.doc.project().clone();
    let (picture, sound) = (nth(&p, ClipKind::Video, 1), nth(&p, ClipKind::Audio, 1));
    app.run(Command::AddTransition(picture.id, Transition::Dissolve)).unwrap();
    let fx: AudioFx =
        serde_json::from_value(serde_json::json!({"boost": 6, "comp": {"threshold": -20, "ratio": 2}})).unwrap();
    let set = ClipSound {
        fade_out: Some(rate().frames(6)),
        channel_map: Some(ChannelMap::Left),
        fx: Some(Some(fx)),
        ..Default::default()
    };
    app.run(Command::SetSound(sound.id.clone(), Box::new(set))).unwrap();
    for (frame, value) in [(28, 100.0), (36, 20.0), (44, 80.0)] {
        app.run(Command::Seek(rate().frames(frame))).unwrap();
        let edit = if frame == 28 { KeyEdit::Animate(true) } else { KeyEdit::Value(value) };
        app.run(Command::Key { clip: sound.id.clone(), prop: "volume", edit }).unwrap();
    }
    app.run(Command::Select(Vec::new(), SelectMode::Replace)).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    h.step();
    assert_eq!(keys(&nth(h.state().doc.project(), ClipKind::Audio, 1)), [(4, 100.0), (12, 20.0), (20, 80.0)]);
    Some(h)
}

fn nth(p: &Project, kind: ClipKind, n: usize) -> Clip {
    let mut v: Vec<_> = p.clips.iter().filter(|c| c.kind == kind).collect();
    v.sort_by_key(|c| c.start);
    (**v[n]).clone()
}

/// Every transition with a part before its cut has a clip there to come from.
fn no_transition_hangs(p: &Project, what: &str) {
    for c in p.clips.iter() {
        let leads = shown(p, c).is_some_and(|s| s.before > Time::ZERO);
        assert!(!leads || clip_before(p, c).is_some(), "{what}: {} comes in from a clip that is not there", c.id);
    }
}

/// The volume keys, in frames of the clip.
fn keys(c: &Clip) -> Vec<(i64, f64)> {
    let all = c.keyframes.as_ref().and_then(|k| k.get("volume").cloned()).unwrap_or_default();
    all.iter().map(|k| (rate().frame_round(k.time), k.value)).collect()
}

/// A clip but for its place and names.
fn bare(c: &Clip) -> Clip {
    Clip { id: "".into(), link_group: None, start: Time::ZERO, ..c.clone() }
}

fn select(h: &mut Harness<'_, SpliceApp>, ids: Vec<ClipId>) {
    h.state_mut().run(Command::Select(ids, SelectMode::Replace)).unwrap();
    h.step();
}

fn seek(h: &mut Harness<'_, SpliceApp>, frame: i64) {
    h.state_mut().run(Command::Seek(rate().frames(frame))).unwrap();
    h.step();
}

/// Makes an edit by `with` and gives the project after it, having checked that it is one undo
/// step and that undoing it brings everything back.
fn one_step(h: &mut Harness<'_, SpliceApp>, what: &str, with: impl FnOnce(&mut Harness<'_, SpliceApp>)) -> Project {
    let (before, depth) = (h.state().doc.project().clone(), h.state().doc.editor.undo_depth());
    with(h);
    for _ in 0..3 {
        h.step();
    }
    assert_eq!(h.state().doc.editor.undo_depth(), depth + 1, "{what}: one undo step");
    let after = h.state().doc.project().to_project();
    press(h, Modifiers::COMMAND, Key::Z);
    h.step();
    assert_eq!(*h.state().doc.project(), before, "{what}: undone whole");
    after
}

fn event(e: Event) -> impl FnOnce(&mut Harness<'_, SpliceApp>) {
    move |h| h.event(e)
}

fn pasted() -> Event {
    Event::Paste("1 clip from Splice".into())
}

#[test]
fn copy_cut_and_paste_carry_the_sound_and_leave_no_transition_behind() {
    let _serial = serial();
    let Some(mut h) = scene("edits-paste") else { return };
    let p = h.state().doc.project().clone();
    let pictures = [0, 1].map(|n| nth(&p, ClipKind::Video, n).id);
    assert!(shown(&p, &nth(&p, ClipKind::Audio, 1)).is_some(), "the sound follows the dissolve");

    // Both, past the end: the same again, dissolve and all.
    select(&mut h, pictures.to_vec());
    h.event(Event::Copy);
    h.step();
    seek(&mut h, 72);
    let after = one_step(&mut h, "paste of both", event(pasted()));
    no_transition_hangs(&after, "paste of both");
    for kind in [ClipKind::Video, ClipKind::Audio] {
        for n in 0..2 {
            assert_eq!(bare(&nth(&after, kind.clone(), n + 2)), bare(&nth(&p, kind.clone(), n)));
        }
        assert!(shown(&after, &nth(&after, kind, 3)).is_some());
    }

    // The second alone, over the end of the first: its settings, and no transition at its start
    // (it came with none of what it crossed from), nor at the piece left after it.
    select(&mut h, vec![pictures[1].clone()]);
    h.event(Event::Copy);
    h.step();
    seek(&mut h, 12);
    let after = one_step(&mut h, "overwrite paste", event(pasted()));
    no_transition_hangs(&after, "overwrite paste");
    let sound = nth(&after, ClipKind::Audio, 1);
    let original = nth(&p, ClipKind::Audio, 1);
    assert_eq!((rate().frame_round(sound.start), keys(&sound)), (12, keys(&original)));
    assert_eq!(
        (&sound.audio_fx, sound.fade_out, &sound.channel_map),
        (&original.audio_fx, original.fade_out, &original.channel_map)
    );
    // The rest of the clip under it plays on where it was, on its own piece of the curve.
    let rest = nth(&after, ClipKind::Audio, 2);
    assert_eq!((rate().frame_round(rest.start), rest.fade_out), (36, original.fade_out));
    assert_eq!(keys(&rest)[..2], [(0, 20.0), (8, 80.0)]);
    for n in 1..3 {
        assert!(shown(&after, &nth(&after, ClipKind::Audio, n)).is_none(), "sound {n}");
        assert!(shown(&after, &nth(&after, ClipKind::Video, n)).is_none(), "picture {n}");
    }

    // Cut is Copy and Delete in one step: it leaves what Delete leaves (the second clip, whose
    // dissolve now comes up from nothing).
    select(&mut h, vec![pictures[0].clone()]);
    let cut = one_step(&mut h, "cut", event(Event::Cut));
    let ids = vec![pictures[0].clone()];
    let deleted = one_step(&mut h, "delete", |h| h.state_mut().run(Command::Delete { ids, ripple: false }).unwrap());
    assert_eq!((cut.clips.len(), cut), (2, deleted));
}

#[test]
fn paste_attributes_offers_the_sound_and_fits_its_curve() {
    let _serial = serial();
    let Some(mut h) = scene("edits-attributes") else { return };
    // The first shot at half speed: twice as long.
    let p = h.state().doc.project().clone();
    let (first, second) = (nth(&p, ClipKind::Audio, 0).id, nth(&p, ClipKind::Audio, 1));
    seek(&mut h, 96);
    select(&mut h, vec![first.clone()]);
    h.event(Event::Copy);
    h.step();
    h.event(pasted());
    h.step();
    let slow = nth(h.state().doc.project(), ClipKind::Audio, 2).id;
    h.state_mut().run(Command::SetSpeed(slow.clone(), 0.5)).unwrap();
    select(&mut h, vec![second.id.clone()]);
    h.event(Event::Copy);
    h.step();
    select(&mut h, vec![first.clone(), slow.clone()]);
    let after = one_step(&mut h, "paste attributes", |h| {
        press(h, Modifiers::COMMAND | Modifiers::ALT, Key::V);
        h.step();
        shoot(h, "edits-attributes");
        assert!(!h.get_by_label("Volume, pan and sound effects").accesskit_node().is_disabled(), "offered");
        h.get_by_label("Paste").click();
    });
    let [first, slow] = [first, slow].map(|id| after.clip(&id).unwrap().clone());
    assert_eq!((first.audio_fx.clone(), slow.audio_fx.clone()), (second.audio_fx.clone(), second.audio_fx.clone()));
    assert_eq!(rate().frame_round(slow.duration), 48);
    assert_eq!(keys(&first), [(4, 100.0), (12, 20.0), (20, 80.0)]);
    assert_eq!(keys(&slow), [(8, 100.0), (24, 20.0), (40, 80.0)], "over the whole of the longer clip");
}

#[test]
fn reverse_leaves_the_sounds_curve_and_fades_in_place() {
    let _serial = serial();
    let Some(mut h) = scene("edits-reverse") else { return };
    let before = nth(h.state().doc.project(), ClipKind::Audio, 1);
    let picture = nth(h.state().doc.project(), ClipKind::Video, 1).id;
    select(&mut h, vec![picture]);
    h.state_mut().show_tab(Tab::Inspector);
    h.step();
    let after = one_step(&mut h, "reverse", |h| h.get_by_label("Reverse").click());
    let sound = nth(&after, ClipKind::Audio, 1);
    assert!(sound.is_reverse(), "with its picture");
    assert_eq!(Clip { reverse: before.reverse, ..sound }, before, "and nothing else about it changed");
}
