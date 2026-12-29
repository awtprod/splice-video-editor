//! A sequence played by another one is the picture it is by itself: compared by the pixels.

use serde_json::json;
use splice_engine::plan::{SequenceId, Strictness};
use splice_engine::{Engine, nest::multicam_at};
use splice_model::{Project, Time};
use splice_render::{Compositor, Gpu, read_texture};

/// A sequence of `inner`'s size with these clips of a nest `n` of it (and `mc`, whose only angle that is).
fn of(inner: &Project, clips: serde_json::Value) -> Project {
    let none = json!({"name": "s", "width": 2, "height": 2, "fps": 24, "media": [], "clips": []});
    let long = inner.timeline_end().as_secs_f64();
    let p = json!({"name": "outer", "width": inner.width, "height": inner.height, "fps": 24, "media": [
            {"id": "n", "name": "n", "src": "", "type": "video", "duration": long, "nestedProject": none},
            {"id": "mc", "name": "mc", "src": "", "type": "video", "duration": long,
             "multicam": {"angles": [{"mediaId": "n"}]}}],
        "clips": clips});
    let mut p = splice_model::migrate::open_any(&p.to_string()).expect("the project opens").project;
    let mut media: Vec<_> = p.media.to_vec();
    std::sync::Arc::make_mut(&mut media[0]).nested_project = Some(Box::new(inner.clone()));
    p.media = media;
    p
}

fn clip(id: &str, media: &str, start: f64, long: f64) -> serde_json::Value {
    json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": start, "duration": long, "in": start})
}

/// `inner` as a nested sequence.
pub fn nest(inner: &Project) -> Project {
    of(inner, json!([clip("o", "n", 0.0, inner.timeline_end().as_secs_f64())]))
}

/// The ways a sequence of two seconds can be played by another that shows nothing else.
pub fn ways(inner: &Project) -> Vec<(&'static str, Project)> {
    let mut second = clip("q", "n", 1.0, 1.0);
    second.as_object_mut().unwrap().extend(
        json!({"transition": "dissolve", "transitionDuration": 0.5, "transitionBefore": 0.25})
            .as_object()
            .unwrap()
            .clone(),
    );
    let mut angle = clip("o", "mc", 0.0, 2.0);
    angle["multicamAngle"] = json!(0);
    vec![
        ("a nest", nest(inner)),
        ("a nest in a nest", nest(&nest(inner))),
        ("an angle that is a nest", of(inner, json!([angle]))),
        ("a dissolve from the nest to itself", of(inner, json!([clip("o", "n", 0.0, 1.0), second]))),
    ]
}

/// A frame's pixels, and what is said of it.
pub fn drawn(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64, strict: Strictness) -> (Vec<f32>, Vec<String>) {
    let (tex, _, r) = e.render_frame(gpu, p, frame, p.width, p.height, strict).expect("renders");
    (read_texture(gpu, &tex).expect("reads").2, r.notices.into_iter().map(|n| n.kind.text()).collect())
}

/// How far apart two pictures are, where they are the furthest.
pub fn apart(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
}

/// How far apart two pictures are at least that are not the same (which are at most 0.02).
const OTHER: f32 = 0.1;

/// `inner` is the same picture however it is played, on the monitor, in an export and among the angles; and
/// another one than `flat`, which is `inner` without what is to be seen.
#[track_caller]
pub fn is_the_same(e: &mut Engine, gpu: &Gpu, (inner, flat): (&Project, &Project), what: &str) {
    // (22 is in the dissolve.)
    for (frame, strict) in [(5, Strictness::Monitor), (22, Strictness::Export), (40, Strictness::Monitor)] {
        let (own, said) = drawn(e, gpu, inner, frame, strict);
        assert!(said.is_empty(), "{what}, frame {frame}: {said:?}");
        assert!(apart(&own, &drawn(e, gpu, flat, frame, strict).0) > OTHER, "{what}, frame {frame}: nothing to see");
        for (way, outer) in ways(inner) {
            let (got, said) = drawn(e, gpu, &outer, frame, strict);
            let by = apart(&own, &got);
            assert!(by < 0.02, "{what}, frame {frame} of {way}, {strict:?}: {by} apart");
            assert!(said.is_empty(), "{what}, frame {frame} of {way}: {said:?}");
        }
    }
    // The viewer of the angles: its first tile, against a grid of the same without it.
    let mut grid = |p: &Project| {
        let p = &ways(p)[2].1;
        let at = multicam_at(p, None, Time::from_secs(1)).expect("a multicam clip");
        let into = Compositor::target(gpu, 1280, 720).unwrap();
        let r = e.render_multicam(gpu, p, &SequenceId::Main, &at, false, &into).expect("draws");
        (read_texture(gpu, &into).unwrap().2, r.tiles[0].rect)
    };
    let (seen, rect) = grid(inner);
    assert!(apart(&seen, &grid(flat).0) > OTHER, "{what}: not among the angles");
    // Where its red is there and in the frame itself, in fractions.
    let middle = |px: &[f32], w: usize, [x, y, rw, rh]: [f64; 4]| {
        let (mut n, mut sx, mut sy) = (0.0, 0.0, 0.0);
        for (i, c) in px.as_chunks::<4>().0.iter().enumerate() {
            let (u, v) = (((i % w) as f64 + 0.5 - x) / rw, ((i / w) as f64 + 0.5 - y) / rh);
            if (0.02..0.98).contains(&u) && (0.02..0.98).contains(&v) {
                let red = f64::from((c[0] - c[1]).max(0.0));
                (n, sx, sy) = (n + red, sx + red * u, sy + red * v);
            }
        }
        [sx / n, sy / n]
    };
    let own = drawn(e, gpu, inner, 24, Strictness::Export).0;
    let whole = [0.0, 0.0, f64::from(inner.width), f64::from(inner.height)];
    let (a, b) = (middle(&own, inner.width as usize, whole), middle(&seen, 1280, rect));
    assert!((a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01, "{what}: {a:?}, among the angles {b:?}");
}
