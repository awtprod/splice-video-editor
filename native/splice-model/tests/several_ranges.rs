//! Many stretches taken out in one edit (`ops::remove_ranges`), and captions written in one
//! (`captions::write_captions`): what cutting by words is made of.

use serde_json::json;
use splice_model::Time;
use splice_model::edit::session::Editor;
use splice_model::edit::{captions, ops};
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::schema::{ClipKind, TrackKind, TrackRef};

/// Ten seconds of a picture and its linked sound, a music track, and three captions.
fn editor() -> Editor {
    let clip = |id: &str, media: &str, kind: &str, track: i32| {
        json!({"id": id, "mediaId": media, "type": kind, "track": track, "start": 0, "duration": 10, "in": 0,
            "linkId": if media == "m" { json!("l") } else { json!(null) }})
    };
    let v = json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "marks": {"in": 1, "out": 9},
        "media": [{"id": "m", "name": "A", "src": "/a.mov", "type": "video", "duration": 60},
                  {"id": "s", "name": "S", "src": "/s.wav", "type": "audio", "duration": 60}],
        "clips": [clip("v", "m", "video", 1), clip("a", "m", "audio", -1), clip("s", "s", "audio", -2)],
        "captions": [{"id": "c1", "start": 0, "duration": 2, "text": "one"},
                     {"id": "c2", "start": 2.2, "duration": 0.6, "text": "two"},
                     {"id": "c3", "start": 5, "duration": 2, "text": "three"}]});
    Editor::new(import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid"))
}

fn secs(s: f64) -> Time {
    Time::from_secs_f64(s).unwrap()
}

fn lengths(e: &Editor, kind: ClipKind, track: u16) -> Vec<(f64, f64, f64)> {
    let mut all: Vec<_> = e.project().clips.iter().filter(|c| c.kind == kind && c.track.index() == track).collect();
    all.sort_by_key(|c| c.start);
    all.iter().map(|c| (c.start.as_secs_f64(), c.duration.as_secs_f64(), c.source_in.as_secs_f64())).collect()
}

fn lines(e: &Editor) -> Vec<(f64, f64, String)> {
    let all = e.project().captions.iter().flatten();
    all.map(|c| (c.start.as_secs_f64(), c.duration.as_secs_f64(), c.text.clone())).collect()
}

#[test]
fn several_stretches_go_in_one_step_with_the_captions_and_the_marks_stay() {
    let mut e = editor();
    let before = e.project().clone();
    let ranges = [(secs(1.0), secs(1.4)), (secs(2.0), secs(3.0)), (secs(6.0), secs(6.4))];
    assert!(e.apply(|p, ctx, ids| ops::remove_ranges(p, &ranges, true, &[], ctx, ids)).unwrap());
    let left = [(0.0, 1.0, 0.0), (1.0, 0.6, 1.4), (1.6, 3.0, 3.0), (4.6, 3.6, 6.4)];
    for (kind, track) in [(ClipKind::Video, 1), (ClipKind::Audio, 1), (ClipKind::Audio, 2)] {
        assert_eq!(lengths(&e, kind.clone(), track), left, "{kind:?} {track}");
    }
    // What was said in what is gone goes, and the rest stays under its words.
    assert_eq!(lines(&e), [(0.0, 1.6, "one".into()), (3.6, 1.6, "three".into())]);
    assert!(before.marks.is_some() && e.project().marks == before.marks);
    assert_eq!(e.undo_depth(), 1);
    assert!(e.undo());
    assert_eq!(e.project().clips, before.clips);
    assert_eq!(e.project().captions, before.captions);
}

#[test]
fn a_gap_can_stay_and_a_locked_track_does() {
    let mut e = editor();
    let lock = ops::TrackPatch { locked: Some(true), ..Default::default() };
    assert!(
        e.apply(|p, ctx, _| ops::set_track_state(
            p,
            TrackRef::new(TrackKind::Audio, 2).unwrap(),
            &ClipKind::Audio,
            lock,
            ctx
        ))
        .unwrap()
    );
    let ranges = [(secs(1.0), secs(2.0)), (secs(3.0), secs(4.0))];
    assert!(e.apply(|p, ctx, ids| ops::remove_ranges(p, &ranges, false, &[], ctx, ids)).unwrap());
    assert_eq!(lengths(&e, ClipKind::Video, 1), [(0.0, 1.0, 0.0), (2.0, 1.0, 2.0), (4.0, 6.0, 4.0)]);
    assert_eq!(lengths(&e, ClipKind::Audio, 2), [(0.0, 10.0, 0.0)]);
    assert_eq!(lines(&e).len(), 3);
}

/// The same rule in both, and in ripple delete: a track without sync lock stays where it is.
#[test]
fn a_track_without_sync_lock_stays_put_when_gaps_are_closed() {
    let off = |e: &mut Editor, kind: ClipKind, track: TrackRef| {
        let patch = ops::TrackPatch { sync_locked: Some(false), ..Default::default() };
        assert!(e.apply(|p, ctx, _| ops::set_track_state(p, track, &kind, patch, ctx)).unwrap());
    };
    let music = TrackRef::audio(2).unwrap();
    let (mut a, mut b) = (editor(), editor());
    off(&mut a, ClipKind::Audio, music);
    off(&mut b, ClipKind::Audio, music);
    let range = [(secs(1.0), secs(9.0))];
    assert!(a.apply(|p, ctx, ids| ops::remove_ranges(p, &range, true, &[], ctx, ids)).unwrap());
    assert!(b.apply(|p, ctx, ids| ops::lift_range(p, true, ctx, ids)).unwrap());
    for e in [&a, &b] {
        assert_eq!(lengths(e, ClipKind::Video, 1), [(0.0, 1.0, 0.0), (1.0, 1.0, 9.0)]);
        assert_eq!(lengths(e, ClipKind::Audio, 2), [(0.0, 10.0, 0.0)]);
    }
    assert_eq!(lines(&a), lines(&b));
    // Unless the edit is about it, or it leaves a gap.
    let mut e = editor();
    off(&mut e, ClipKind::Audio, music);
    assert!(e.apply(|p, ctx, ids| ops::remove_ranges(p, &range, true, &[music], ctx, ids)).unwrap());
    assert_eq!(lengths(&e, ClipKind::Audio, 2).len(), 2);
    let mut e = editor();
    off(&mut e, ClipKind::Audio, music);
    assert!(e.apply(|p, ctx, ids| ops::lift_range(p, false, ctx, ids)).unwrap());
    assert_eq!(lengths(&e, ClipKind::Audio, 2).len(), 2);
    // With none that goes along it says so.
    let mut e = editor();
    for (k, t) in [
        (ClipKind::Video, TrackRef::video(1).unwrap()),
        (ClipKind::Audio, TrackRef::audio(1).unwrap()),
        (ClipKind::Audio, music),
    ] {
        off(&mut e, k, t);
    }
    let why = e.apply(|p, ctx, ids| ops::lift_range(p, true, ctx, ids)).unwrap_err();
    assert!(why.to_string().contains("sync lock"), "{why}");
}

#[test]
fn stretches_out_of_order_or_over_one_another_are_refused() {
    let mut e = editor();
    for ranges in [[(3.0, 4.0), (1.0, 2.0)], [(1.0, 2.0), (1.5, 3.0)], [(1.0, 1.0), (2.0, 3.0)]] {
        let ranges = ranges.map(|(a, b)| (secs(a), secs(b)));
        assert!(e.apply(|p, ctx, ids| ops::remove_ranges(p, &ranges, true, &[], ctx, ids)).is_err());
    }
    assert_eq!(e.undo_depth(), 0);
}

#[test]
fn captions_are_added_or_take_the_place_of_those_between() {
    let mut e = editor();
    let new = [(secs(2.1), secs(3.0), "a".to_string()), (secs(3.0), secs(4.9), "b".to_string())];
    assert!(e.apply(|p, ctx, ids| captions::write_captions(p, &new, false, ctx, ids)).unwrap());
    assert_eq!(lines(&e).len(), 5);
    assert!(e.undo());
    assert!(e.apply(|p, ctx, ids| captions::write_captions(p, &new, true, ctx, ids)).unwrap());
    let mut texts: Vec<_> = lines(&e).into_iter().map(|l| l.2).collect();
    texts.sort();
    assert_eq!(texts, ["a", "b", "one", "three"]);
    assert_eq!(e.undo_depth(), 1);
}
