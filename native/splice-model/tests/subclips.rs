//! Subclips made, changed and trimmed past (`edit::subclips`).

use serde_json::{Value, json};
use splice_model::edit::ops::{Ctx, PlaceMode, Placement, place_source, trim_edge};
use splice_model::edit::subclips::{
    Subclip, SubclipPatch, add_subclip, change_subclip, flattened, free_clip, next_name,
};
use splice_model::edit::{Edge, Ids, resolve};
use splice_model::migrate::{ImportOptions, import_reference, open_native, save_native};
use splice_model::{Time, ValidProject};

fn open(media: Value, clips: Value) -> ValidProject {
    let v = json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "bins": ["Day 1"], "media": media, "clips": clips});
    import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

fn base() -> ValidProject {
    open(
        json!([{"id": "m", "name": "Interview", "src": "/clips/interview.mov", "type": "video", "duration": 60, "fps": 25,
                "audioChannels": 2, "bin": "Day 1", "timecode": "10:00:00:00"},
               {"id": "s", "name": "Logo", "src": "/clips/logo.png", "type": "video", "duration": 5, "still": true}]),
        json!([]),
    )
}

const CTX: Ctx<'static> = Ctx { time: Time::ZERO, selected: None, linking: true, block: None };

fn t(s: f64) -> Time {
    Time::from_secs_f64(s).unwrap()
}

fn sub(of: &str, from: f64, to: f64) -> Subclip {
    Subclip { of: of.into(), range: (t(from), t(to)), name: None, bin: None, restricted: true }
}

fn made(p: &ValidProject, id: &str, s: &Subclip) -> ValidProject {
    add_subclip(p, id.into(), s, CTX).expect("made").expect("changed")
}

fn placed(p: &ValidProject, media: &str) -> ValidProject {
    let how = Placement { mode: PlaceMode::Append, track: Some(1), audio_track: Some(-1), marks: None, at: None };
    let next = place_source(p, media, &how, CTX, &mut Ids::counter("new-")).expect("placed").expect("changed");
    assert_eq!(&open_native(&save_native(&next)).expect("reopens"), next.project());
    next
}

/// The frame of the file a clip begins on.
fn first(p: &ValidProject, n: usize) -> (String, Time) {
    let c = p.clips.get(n).expect("a clip");
    let r = resolve(p, c);
    (r.item.expect("a file").id.to_string(), c.source_in + r.in_shift)
}

#[test]
fn a_subclip_is_a_part_of_the_file_with_the_references_name_and_limits() {
    let p = made(&base(), "x", &sub("m", 10.0, 14.0));
    let m = p.media_by_id("x").unwrap();
    assert_eq!((m.name.as_str(), m.duration, m.subclip_limits), ("Interview Subclip 1", t(4.0), Some(true)));
    assert_eq!((m.subclip_in, m.subclip_out), (Some(t(10.0)), Some(t(14.0))));
    assert_eq!((m.bin.as_deref(), m.src.as_str()), (Some("Day 1"), "/clips/interview.mov"));
    assert_eq!(m.extra["timecode"], "10:00:10:00");
    assert_eq!(next_name(&p, "Interview"), "Interview Subclip 2");
    // One of a subclip hangs on the file itself.
    let p = made(&p, "y", &sub("x", 1.0, 2.0));
    let m = p.media_by_id("y").unwrap();
    assert_eq!((m.parent_media_id.as_deref(), m.subclip_in), (Some("m"), Some(t(11.0))));
    assert_eq!(m.extra["timecode"], "10:00:11:00");
    assert_eq!(&open_native(&save_native(&p)).expect("reopens"), p.project());
}

#[test]
fn what_cannot_be_a_subclip_is_refused() {
    let p = base();
    for (s, why) in [
        (sub("s", 0.0, 1.0), "any length"),
        (sub("m", 5.0, 5.0), "after its start"),
        (sub("m", 61.0, 70.0), "after its start"),
        (sub("m", 5.0, 5.01), "one frame"),
        (sub("gone", 0.0, 1.0), "unavailable"),
        (Subclip { bin: Some(Some("Nowhere".into())), ..sub("m", 0.0, 1.0) }, "no bin"),
    ] {
        let e = add_subclip(&p, "x".into(), &s, CTX).expect_err(why);
        assert!(e.message.contains(why), "{}", e.message);
    }
}

#[test]
fn trims_stop_at_a_restricted_subclips_edges_and_go_past_a_free_ones() {
    let p = placed(&made(&base(), "x", &sub("m", 10.0, 14.0)), "x");
    assert_eq!(first(&p, 0), ("m".into(), t(10.0)));
    let id = p.clips.get(0).unwrap().id.clone();
    let longer = trim_edge(&p, &id, Edge::End, t(6.0), false, CTX);
    let end = longer.ok().flatten().map_or(t(4.0), |p| p.clip(&id).unwrap().end());
    assert_eq!(end, t(4.0), "no frame past the subclip's end");

    let p = placed(&made(&base(), "x", &Subclip { restricted: false, ..sub("m", 10.0, 14.0) }), "x");
    assert_eq!(first(&p, 0), ("m".into(), t(10.0)));
    let c = p.clips.get(0).unwrap().clone();
    assert_eq!((c.title.as_deref(), c.duration), (Some("Interview Subclip 1"), t(4.0)));
    let p = trim_edge(&p, &c.id, Edge::End, t(6.0), false, CTX).unwrap().unwrap();
    assert_eq!(p.clip(&c.id).unwrap().end(), t(6.0));

    // A clip of a restricted one is freed on its own, with its sound.
    let p = placed(&made(&base(), "x", &sub("m", 10.0, 14.0)), "x");
    let id = p.clips.get(0).unwrap().id.clone();
    let p = free_clip(&p, &id, CTX).unwrap().unwrap();
    assert!(p.clips.iter().all(|c| c.media_id.as_deref() == Some("m") && c.source_in == t(10.0)));
    assert_eq!(p.clips.iter().count(), 2);
    assert!(free_clip(&p, &id, CTX).unwrap_err().message.contains("not of a subclip"));
}

#[test]
fn changed_edges_leave_the_timelines_frames_alone() {
    let p = placed(&made(&base(), "x", &sub("m", 10.0, 14.0)), "x");
    let edges = |from, to| SubclipPatch { range: Some((t(from), t(to))), ..Default::default() };
    let wider = change_subclip(&p, "x", &edges(8.0, 20.0), CTX).unwrap().unwrap();
    assert_eq!((first(&wider, 0), first(&wider, 1)), (("m".into(), t(10.0)), ("m".into(), t(10.0))));
    assert_eq!(wider.media_by_id("x").unwrap().duration, t(12.0));
    let id = p.clips.get(0).unwrap().id.clone();
    let on = trim_edge(&wider, &id, Edge::End, t(6.0), false, CTX).unwrap().unwrap();
    assert_eq!(on.clip(&id).unwrap().end(), t(6.0), "the new edges are the limit");

    let e = change_subclip(&p, "x", &edges(11.0, 14.0), CTX).unwrap_err();
    assert!(e.message.contains("outside these edges"), "{}", e.message);
    // Let go, it can.
    let free = SubclipPatch { restricted: Some(false), ..edges(11.0, 14.0) };
    let p = change_subclip(&p, "x", &free, CTX).unwrap().unwrap();
    assert_eq!(first(&p, 0), ("m".into(), t(10.0)));
    assert_eq!(p.clips.get(0).unwrap().media_id.as_deref(), Some("m"));
    let m = p.media_by_id("x").unwrap();
    assert_eq!((m.subclip_in, m.subclip_limits), (Some(t(11.0)), Some(false)));
    let same = SubclipPatch { name: Some(m.name.clone()), ..Default::default() };
    assert!(change_subclip(&p, "x", &same, CTX).unwrap().is_none());
    assert!(change_subclip(&p, "m", &same, CTX).unwrap_err().message.contains("not a subclip"));
}

/// Whose film a clip shows has an answer, and the same whatever else is in the project, also where an angle
/// of a multicam clip is a subclip of that clip itself.
#[test]
fn an_angle_that_is_a_subclip_of_its_own_clip_leads_nowhere() {
    let film = |id: &str, more: Value| {
        let mut m =
            json!({"id": id, "name": id, "src": format!("/{id}.mov"), "type": "video", "duration": 60, "fps": 25});
        m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        m
    };
    let mut media = vec![
        film("cam", json!({"multicam": {"angles": [{"mediaId": "sub"}]}})),
        film("sub", json!({"parentMediaId": "cam", "subclipIn": 0})),
    ];
    for more in ["m", "n"] {
        let clip =
            json!({"id": "k", "mediaId": "cam", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0});
        let p = open(json!(media), json!([clip]));
        let of = splice_model::track::footage(&p, p.clip("k").unwrap());
        assert_eq!(of.as_deref(), Some("/sub.mov"), "{} items", media.len());
        media.push(film(more, json!({})));
    }
}

#[test]
fn for_a_format_without_subclips_the_clips_are_of_the_original() {
    let p = placed(&made(&base(), "x", &sub("m", 10.0, 14.0)), "x");
    let (flat, n) = flattened(&p);
    assert_eq!((n, first(&flat, 0)), (1, ("m".into(), t(10.0))));
    assert!(flat.media_by_id("x").is_none());
    assert_eq!(flat.clips.get(0).unwrap().title.as_deref(), Some(""), "that writer takes no names");
    // One placed from a subclip that does not stop trims is of the original already, with a name.
    let loose = Subclip { restricted: false, ..sub("m", 10.0, 14.0) };
    let p = placed(&made(&base(), "x", &loose), "x");
    assert_eq!(p.clips.get(0).unwrap().title.as_deref(), Some("Interview Subclip 1"));
    let (flat, _) = flattened(&p);
    assert_eq!((first(&flat, 0), flat.clips.get(0).unwrap().title.as_deref()), (("m".into(), t(10.0)), Some("")));
    assert_eq!(flattened(&flat).1, 0);
}
