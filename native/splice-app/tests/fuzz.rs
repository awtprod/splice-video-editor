//! The edit fuzzer, driven through the application's command layer: random mouse-style edits
//! (moves across tracks, trims, rolls, slips, slides, razor cuts, deletes), keyboard actions,
//! track controls, inspector writes, copy and paste, freezes, new frame rates, undo and redo, on a generated sequence. After every
//! command:
//!
//! * the project validates in full (`ValidProject::check` on a copy agrees it is valid);
//! * a refused command left the project exactly as it was;
//! * an accepted edit is one undo step: undo returns the state before it, redo the state after;
//! * the selection names only clips that exist;
//! * every 25 commands, the project round-trips through the native file format unchanged.
//!
//! `SPLICE_APP_FUZZ_SEED` and `SPLICE_APP_FUZZ_STEPS` change the run (default seed 1, 1500 steps).

mod common;

use splice_app::clipboard::ClipEdit;
use splice_app::commands::{Command, SelectMode};
use splice_app::keymap::Action;
use splice_model::edit::Edge;
use splice_model::edit::attributes::Attributes;
use splice_model::edit::ops::Move;
use splice_model::edit::project_ops::ClipLook;
use splice_model::edit::sequence::SequenceSettings;
use splice_model::schema::{TrackKind, TrackRef};
use splice_model::{Time, ValidProject};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn signed(&mut self, n: i64) -> i64 {
        self.below((2 * n + 1) as u64) as i64 - n
    }
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Puts the editor in a state where a keyboard action can do something (a selected clip with
/// the playhead inside it; In and Out marks for lift and extract), as an editor would before
/// pressing the key. These steps are ordinary commands too.
fn prepare(app: &mut splice_app::SpliceApp, rng: &mut Rng, a: Action) {
    let p = app.doc.project().clone();
    let Some(mut c) = p.clips.get(rng.below(p.clips.len().max(1) as u64) as usize).cloned() else { return };
    // Rippling is mostly refused in the middle of a random sequence (linked clips that would
    // part, a clip in the way): half the time, the clip with nothing after it.
    if matches!(a, Action::RippleTrimStart | Action::RippleTrimEnd | Action::Extract)
        && rng.below(2) == 0
        && let Some(last) = p.clips.iter().max_by_key(|c| c.end())
    {
        c = last.clone();
    }
    let rate = p.frame_rate;
    let inside = c.start + rate.frames(rate.frame_round(c.duration) / 2);
    match a {
        Action::Lift | Action::Extract => {
            let _ = app.run(Command::Seek(c.start));
            let _ = app.run(Command::Action(Action::MarkIn));
            let _ = app.run(Command::Seek(inside));
            let _ = app.run(Command::Action(Action::MarkOut));
        }
        Action::DefaultTransition => {
            let _ = app.run(Command::Select(vec![c.id.clone()], SelectMode::Replace));
            let _ = app.run(Command::Seek(c.start));
        }
        Action::MarkIn | Action::MarkOut | Action::ClearMarks | Action::AddMarker | Action::AddEditAll => {
            let _ = app.run(Command::Seek(inside));
        }
        _ => {
            let _ = app.run(Command::Select(vec![c.id.clone()], SelectMode::Replace));
            let _ = app.run(Command::Seek(inside));
        }
    }
}

fn random_command(app: &mut splice_app::SpliceApp, rng: &mut Rng) -> Command {
    if rng.below(5) == 0 {
        let actions = [
            Action::AddEdit,
            Action::AddEditAll,
            Action::MarkIn,
            Action::MarkOut,
            Action::Lift,
            Action::Extract,
            Action::RippleTrimStart,
            Action::RippleTrimEnd,
            Action::Nudge1Back,
            Action::Nudge5Forward,
            Action::SlipForward,
            Action::SlideBack,
            Action::ToggleEnabled,
            Action::ToggleLink,
            Action::AddMarker,
            Action::DefaultTransition,
            Action::MarkClip,
            Action::ClearMarks,
            Action::SelectForward,
            Action::Delete,
            Action::Cut,
            Action::Copy,
            Action::Paste,
            Action::PasteInsert,
            Action::Duplicate,
            Action::FreezeFrame,
            Action::InsertFreezeFrame,
        ];
        let a = actions[rng.below(actions.len() as u64) as usize];
        prepare(app, rng, a);
        return Command::Action(a);
    }
    let p = app.doc.project();
    let rate = p.frame_rate;
    let n = p.clips.len();
    let pick = |rng: &mut Rng| p.clips.get(rng.below(n as u64) as usize).cloned();
    let frames = |rng: &mut Rng, k: i64| rate.frames(rng.signed(k));
    match rng.below(29) {
        0..=3 => {
            let Some(c) = pick(rng) else { return Command::Action(Action::Undo) };
            let dt = frames(rng, 48);
            let dtrack = if rng.below(3) == 0 { rng.signed(1) as i32 } else { 0 };
            let mut moves = vec![Move {
                id: c.id.clone(),
                start: (c.start + dt).max(Time::ZERO),
                track: c.track.signed() + if c.track.is_audio() { -dtrack } else { dtrack },
            }];
            if app.prefs.linked_selection
                && let Some(g) = &c.link_group
            {
                for o in p.clips.in_group(g).filter(|o| o.id != c.id) {
                    moves.push(Move {
                        id: o.id.clone(),
                        start: (o.start + dt).max(Time::ZERO),
                        track: o.track.signed(),
                    });
                }
            }
            Command::MoveClips(moves)
        }
        4..=6 => {
            let Some(c) = pick(rng) else { return Command::Action(Action::Redo) };
            let edge = if rng.below(2) == 0 { Edge::Start } else { Edge::End };
            let base = if edge == Edge::Start { c.start } else { c.end() };
            Command::Trim {
                id: c.id.clone(),
                edge,
                at: (base + frames(rng, 24)).max(Time::ZERO),
                ripple: rng.below(3) == 0,
                linked: rng.below(4) != 0,
            }
        }
        7 => {
            // A roll at a cut between two clips on one track, if there is one near.
            let Some(c) = pick(rng) else { return Command::Action(Action::Undo) };
            match p.clips.iter().find(|o| o.track == c.track && o.start == c.end()) {
                Some(right) => {
                    Command::Roll { left: c.id.clone(), right: right.id.clone(), at: c.end() + frames(rng, 12) }
                }
                None => Command::Slip { id: c.id.clone(), delta: frames(rng, 10) },
            }
        }
        8 => match pick(rng) {
            Some(c) => Command::Slip { id: c.id.clone(), delta: frames(rng, 20) },
            None => Command::Action(Action::Undo),
        },
        9 => match pick(rng) {
            Some(c) => Command::Slide { id: c.id.clone(), delta: frames(rng, 6) },
            None => Command::Action(Action::Undo),
        },
        10..=11 => match pick(rng) {
            Some(c) => Command::Razor {
                id: c.id.clone(),
                at: c.start + rate.frames(rng.below(rate.frame_round(c.duration).max(1) as u64) as i64),
                linked: rng.below(3) != 0,
            },
            None => Command::Action(Action::Undo),
        },
        12 => {
            let ids: Vec<_> = (0..1 + rng.below(3)).filter_map(|_| pick(rng)).map(|c| c.id.clone()).collect();
            Command::Delete { ids, ripple: rng.below(2) == 0 }
        }
        13..=15 => Command::Action(if rng.below(3) == 0 { Action::Redo } else { Action::Undo }),
        16 => {
            let ids: Vec<_> = (0..1 + rng.below(4)).filter_map(|_| pick(rng)).map(|c| c.id.clone()).collect();
            Command::Select(ids, if rng.below(2) == 0 { SelectMode::Replace } else { SelectMode::Toggle })
        }
        17 => Command::Seek(rate.frames(rng.below(rate.frame_round(p.timeline_end()).max(1) as u64 + 24) as i64)),
        18 => Command::Action(Action::Undo),
        19 => {
            let t = if rng.below(2) == 0 {
                TrackRef::video(1 + rng.below(4) as i64)
            } else {
                TrackRef::audio(1 + rng.below(4) as i64)
            };
            let t = t.expect("in range");
            match rng.below(3) {
                0 => Command::TrackLock(t, rng.below(4) == 0),
                1 => Command::TrackSync(t, rng.below(2) == 0),
                _ if !t.is_audio() => Command::TrackHide(t, rng.below(3) == 0),
                _ => Command::TrackMute(t.index(), rng.below(2) == 0),
            }
        }
        20 => Command::AddTrack(if rng.below(2) == 0 { TrackKind::Video } else { TrackKind::Audio }),
        21 => Command::RemoveTrack(if rng.below(2) == 0 { TrackKind::Video } else { TrackKind::Audio }),
        22 => match pick(rng) {
            Some(c) => Command::SetLook(
                c.id.clone(),
                ClipLook {
                    opacity: Some(rng.below(101) as f64),
                    x: Some(rng.signed(100) as f64),
                    rotation: Some(rng.signed(180) as f64),
                    ..Default::default()
                },
            ),
            None => Command::Action(Action::Undo),
        },
        23 => match pick(rng) {
            Some(c) => Command::SetSpeed(c.id.clone(), [0.5, 1.0, 2.0, 0.25, 4.0][rng.below(5) as usize]),
            None => Command::Action(Action::Undo),
        },
        24 => match pick(rng) {
            Some(c) => Command::SetEnabled(c.id.clone(), rng.below(2) == 0),
            None => Command::Action(Action::Undo),
        },
        25 => match pick(rng) {
            Some(c) => ClipEdit::Reverse(c.id.clone(), rng.below(2) == 0).into(),
            None => Command::Action(Action::Undo),
        },
        26 => {
            let ids: Vec<_> = (0..1 + rng.below(3)).filter_map(|_| pick(rng)).map(|c| c.id.clone()).collect();
            let mut on = || rng.below(2) == 0;
            let what = Attributes {
                title: on(),
                motion: on(),
                opacity: on(),
                effects: on(),
                colour: on(),
                raw: on(),
                speed: on(),
                sound: on(),
            };
            ClipEdit::Attributes(ids, what).into()
        }
        27 => {
            let (n, d) = [(24, 1), (25, 1), (30000, 1001), (50, 1), (24000, 1001)][rng.below(5) as usize];
            let to = splice_model::FrameRate::new(n, d).expect("a rate");
            ClipEdit::Sequence(Box::new(SequenceSettings::of(p).at_rate(to))).into()
        }
        _ => Command::Action(Action::ToggleLinkedSelection),
    }
}

#[test]
fn random_edits_through_the_command_layer_keep_the_project_valid_and_undoable() {
    let seed = env("SPLICE_APP_FUZZ_SEED", 1);
    let steps = env("SPLICE_APP_FUZZ_STEPS", 1500);
    let dir = common::scratch("fuzz");
    let mut app = common::app(&dir);
    app.replace_document(splice_app::document::Document::from_valid(splice_app::document::bench_project(240, None)));
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let (mut accepted, mut refused, mut unchanged) = (0u32, 0u32, 0u32);
    // Per kind: (changed the project, accepted without a change, refused).
    let mut by_kind: std::collections::BTreeMap<String, (u32, u32, u32)> = Default::default();
    for step in 0..steps {
        let cmd = random_command(&mut app, &mut rng);
        let kind = format!("{cmd:?}").split(['(', ' ', '{']).next().unwrap_or("").to_string()
            + &match &cmd {
                Command::Action(a) => format!(":{}", a.name()),
                Command::Clip(ClipEdit::Reverse(..)) => ":reverse".into(),
                Command::Clip(ClipEdit::Attributes(..)) => ":attributes".into(),
                Command::Clip(ClipEdit::Sequence(_)) => ":sequence".into(),
                _ => String::new(),
            };
        let before: ValidProject = app.doc.project().clone();
        let depth = app.doc.editor.undo_depth();
        let is_history = matches!(cmd, Command::Action(Action::Undo) | Command::Action(Action::Redo));
        let result = app.run(cmd.clone());
        let after = app.doc.project().clone();
        // Always valid.
        if let Err(e) = ValidProject::check(after.to_project()) {
            panic!("step {step} ({cmd:?}) left an invalid project: {}", e.message);
        }
        // The selection only names clips that exist.
        assert!(app.selection.iter().all(|id| after.clip(id).is_some()), "step {step}: stale selection");
        let entry = by_kind.entry(kind).or_default();
        match result {
            Err(_) => {
                refused += 1;
                entry.2 += 1;
                assert_eq!(&after, &before, "step {step}: a refused {cmd:?} changed the project");
            }
            Ok(()) if !is_history && !ValidProject::ptr_eq(&before, &after) && after != before => {
                accepted += 1;
                entry.0 += 1;
                // One undo step: undo gives the state before, redo the state after.
                assert_eq!(
                    app.doc.editor.undo_depth(),
                    (depth + 1).min(splice_model::edit::session::HISTORY_LIMIT),
                    "step {step}: {cmd:?}"
                );
                assert!(app.doc.editor.undo(), "step {step}");
                assert_eq!(app.doc.project(), &before, "step {step}: undo of {cmd:?}");
                assert!(app.doc.editor.redo(), "step {step}");
                assert!(ValidProject::ptr_eq(app.doc.project(), &after), "step {step}: redo of {cmd:?}");
                app.after_change();
            }
            Ok(()) => {
                unchanged += 1;
                entry.1 += 1;
            }
        }
        if step % 25 == 0 {
            let text = splice_model::migrate::save_native(&after);
            let back = splice_model::migrate::open_native(&text).expect("reopens");
            assert_eq!(&back, after.project(), "step {step}: native round trip");
        }
    }
    eprintln!("seed {seed}: {steps} commands, {accepted} accepted ({unchanged} without a change), {refused} refused");
    for (k, (changed, ok, no)) in &by_kind {
        eprintln!("  {k:<40} changed {changed:>4}  unchanged {ok:>4}  refused {no:>4}");
    }
    // Every kind of edit must land at least once: an operation that is always refused (or
    // never changes anything) would otherwise hide behind the totals.
    let must_change = [
        "MoveClips",
        "Trim",
        "Roll",
        "Slip",
        "Slide",
        "Razor",
        "Delete",
        "TrackLock",
        "TrackSync",
        "TrackHide",
        "TrackMute",
        "AddTrack",
        "RemoveTrack",
        "SetLook",
        "SetSpeed",
        "SetEnabled",
        "Action:add-edit",
        "Action:add-edit-all",
        "Action:mark-in",
        "Action:mark-out",
        "Action:lift",
        "Action:extract",
        "Action:ripple-trim-start",
        "Action:ripple-trim-end",
        "Action:nudge-back",
        "Action:nudge-forward-5",
        "Action:slip-forward",
        "Action:slide-back",
        "Action:toggle-enabled",
        "Action:toggle-link",
        "Action:add-marker",
        "Action:default-transition",
        "Action:mark-clip",
        "Action:clear-marks",
        "Action:delete",
        "Action:cut",
        "Action:paste",
        "Action:paste-insert",
        "Action:duplicate",
        "Action:freeze-frame",
        "Action:insert-freeze-frame",
        "Clip:reverse",
        "Clip:attributes",
        "Clip:sequence",
    ];
    let never: Vec<&str> = must_change.iter().copied().filter(|k| by_kind.get(*k).is_none_or(|e| e.0 == 0)).collect();
    assert!(never.is_empty(), "these never changed the project: {never:?}");
    for k in ["Action:undo", "Action:redo", "Action:select-forward", "Select", "Seek"] {
        assert!(by_kind.get(k).is_some_and(|e| e.0 + e.1 > 0), "{k} was never accepted");
    }
    assert!(accepted > steps as u32 / 4, "most commands should land ({accepted} of {steps})");
    assert!(!app.doc.project().clips.is_empty());
}
