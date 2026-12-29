//! The ways from one clip to the next that are no plain mix and no moving straight edge
//! ([`crate::sweep`]): irises, a clock and a wipe by a picture, with a soft edge and a border; a
//! dissolve of light, a light leak, a blur, a zoom and a whip pan; and how a transition gathers and
//! loses speed.

use splice_media::Time;
use splice_model::schema::{Clip, Transition};
use splice_model::transition::{TransitionStyle, has_edge};
use splice_model::{ClipId, Project};
use splice_render::passage::{Field, FieldEdge, LightMix, Smear};

use crate::plan::{Content, LayerPlan, Pick, TransformValues};

/// What a transition does with its two sides.
#[derive(Clone, Debug, PartialEq)]
pub struct Passage {
    pub kind: Kind,
    /// The picture a wipe goes by, drawn over the whole frame.
    pub map: Option<LayerPlan>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Edge(FieldEdge),
    Light(LightMix),
    /// Out of focus in the middle: its standard deviation there, frame heights.
    Blur {
        most: f64,
    },
    /// Into the one and out of the other: how large they are in the middle.
    Zoom {
        most: f64,
    },
    /// From one to the other, both side by side; the smear is that of a shutter open for so many
    /// frames.
    Whip {
        way: [f64; 2],
        shutter: f64,
    },
}

/// The way it goes by name.
fn way(direction: &str) -> [f64; 2] {
    match direction {
        "left" => [-1.0, 0.0],
        "down" => [0.0, 1.0],
        "up" => [0.0, -1.0],
        _ => [1.0, 0.0],
    }
}

/// How far a transition is at `p` of its time.
pub fn eased(style: Option<&TransitionStyle>, p: f64) -> f64 {
    let p = p.clamp(0.0, 1.0);
    match style.and_then(|s| s.ease.as_deref()) {
        Some("in") => p * p,
        Some("out") => 1.0 - (1.0 - p) * (1.0 - p),
        Some("inOut") => p * p * (3.0 - 2.0 * p),
        _ => p,
    }
}

/// How far a pan has gone at `p`: it starts and lands softly and is fast between.
fn panned(p: f64) -> f64 {
    let p = p.clamp(0.0, 1.0);
    p * p * p * (p * (p * 6.0 - 15.0) + 10.0)
}

impl Passage {
    /// The one that clip `c` comes in by at `progress` (eased; `None`: a mix, or an edge of
    /// [`crate::sweep`]).
    pub(crate) fn of(p: &Project, c: &Clip, progress: f64) -> Option<Passage> {
        let s = c.transition_style.as_ref()?;
        let kind = Kind::of(&c.transition_kind(), s, progress)?;
        let by_map = matches!(kind, Kind::Edge(FieldEdge { field: Field::Map, .. }));
        let map = by_map.then(|| map_layer(p, c, s)).flatten();
        Some(Passage { kind, map })
    }

    /// Whether it moves or smears its two sides, which are then drawn by themselves, or takes what
    /// is below them along.
    pub(crate) fn alone(&self) -> bool {
        matches!(self.kind, Kind::Blur { .. } | Kind::Zoom { .. } | Kind::Whip { .. })
    }
}

impl Kind {
    /// What a transition of a type and a look does at `progress` (`None`: a mix, or an edge of
    /// [`crate::sweep`]).
    pub fn of(kind: &Transition, style: &TransitionStyle, progress: f64) -> Option<Kind> {
        let s = style.clone().tidy(kind)?;
        let codes = s.color().map(|c| f64::from(c) / 255.0);
        let (own, way, much) = (s.motion.as_deref(), way(s.direction()), s.amount() / 100.0);
        let light = |light| Kind::Light(LightMix { progress, way, colour: codes, light });
        Some(match (kind, own) {
            (Transition::Dissolve, Some("film")) => light(0.0),
            (Transition::Dissolve, Some("leak")) => light(2.0 * much),
            (Transition::Dissolve, Some("blur")) => Kind::Blur { most: 0.08 * much },
            (Transition::Dissolve, Some("zoom")) => Kind::Zoom { most: 1.0 + 6.0 * much },
            (Transition::Dissolve, Some("whip")) => Kind::Whip { way, shutter: 2.0 * much },
            (Transition::Wipe, _) if has_edge(s.motion()) && (own.is_some() || s.border.is_some()) => {
                let field = match own {
                    Some("iris") => Field::Iris,
                    Some("box") => Field::Box,
                    Some("clock") => Field::Clock,
                    Some("luma") => Field::Map,
                    _ => Field::Straight(way),
                };
                let back = matches!(s.direction(), "in" | "anticlockwise" | "light");
                let [softness, border] = [s.softness, s.border].map(|v| v.unwrap_or(0.0) / 100.0);
                Kind::Edge(FieldEdge { field, back, progress, softness, border, colour: codes })
            }
            _ => return None,
        })
    }
}

/// The picture of a wipe as a layer: as the file is, its size left to when it is known.
fn map_layer(p: &Project, c: &Clip, s: &TransitionStyle) -> Option<LayerPlan> {
    let item = p.media_by_id(s.picture.as_deref()?)?;
    let (root, _) = crate::plan::root_media(p, item).ok()?;
    if root.offline == Some(true) || root.nested_project.is_some() || root.native_generator.is_some() {
        return None;
    }
    let (media, path) = (root.id.clone(), root.path.clone());
    let content = if crate::plan::is_still(root) {
        Content::Still { media, path }
    } else {
        Content::Video { media, path, time: Time::ZERO, pick: Pick::First }
    };
    Some(LayerPlan {
        clip: ClipId::from(format!("{} by a picture", c.id)),
        track: c.track.index(),
        content,
        transform: TransformValues::IDENTITY,
        opacity: 1.0,
        gain: 1.0,
        dip: None,
        shift: [0.0; 2],
        crop: None,
        wipe: None,
        input: None,
        colour: None,
        secondaries: Vec::new(),
        tracks: Vec::new(),
        follows: Vec::new(),
        scene: None,
        pin: None,
        maps: Vec::new(),
        mode: splice_render::BlendMode::Normal,
        fx: None,
        finish: None,
        denoise: None,
    })
}

/// How the two sides are drawn at `progress`, the outgoing first: each in one step, or (a blur) in
/// two. `frame`: one frame's part of the transition; `aspect`: the frame's width over its height.
pub fn smears(kind: &Kind, progress: f64, frame: f64, aspect: f64) -> Option<[Vec<Smear>; 2]> {
    let still = Smear {
        scale: 1.0,
        shift: [0.0; 2],
        along: [0.0; 2],
        outward: 0.0,
        bell: false,
        edge_goes_on: true,
        weight: 1.0,
    };
    let over = |from: f64, to: f64| {
        let t = ((progress - from) / (to - from)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    match *kind {
        Kind::Blur { most } => {
            let sigma = most * (std::f64::consts::PI * progress).sin();
            let on = |weight: f64| {
                let across = Smear { along: [5.0 * sigma, 0.0], bell: true, ..still };
                let down = Smear { along: [0.0, 5.0 * sigma], bell: true, weight, ..still };
                vec![across, down]
            };
            let mixed = over(0.2, 0.8);
            Some([on(1.0 - mixed), on(mixed)])
        }
        Kind::Zoom { most } => {
            // How large each is: it grows ever faster up to the middle; what comes in, the other way.
            let size = |p: f64| most.powf((2.0 * p.clamp(0.0, 0.5)).powi(2));
            let on = |p: f64, weight: f64| {
                let smeared = (size(p + frame / 2.0) / size(p - frame / 2.0)).ln().abs();
                Smear { scale: size(p), outward: smeared, weight, ..still }
            };
            let mixed = over(0.4, 0.6);
            let small = |s: Smear| Smear { outward: s.outward.min(0.8), ..s };
            Some([vec![small(on(progress, 1.0 - mixed))], vec![small(on(1.0 - progress, mixed))]])
        }
        Kind::Whip { way, shutter } => {
            let half = shutter * frame / 2.0;
            let gone = panned(progress);
            let smeared = panned(progress + half) - panned(progress - half);
            let along = [way[0] * smeared * aspect, way[1] * smeared];
            let on = |by: f64| Smear { shift: way.map(|w| w * by), along, edge_goes_on: false, ..still };
            Some([vec![on(gone)], vec![on(gone - 1.0)]])
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ease_starts_and_ends_where_a_plain_one_does() {
        for ease in ["in", "out", "inOut"] {
            let s = TransitionStyle { ease: Some(ease.into()), ..Default::default() };
            assert_eq!((eased(Some(&s), 0.0), eased(Some(&s), 1.0)), (0.0, 1.0), "{ease}");
            let slow = [0.0, 0.9].map(|p| eased(Some(&s), p + 0.1) - eased(Some(&s), p) < 0.1);
            assert_eq!(slow, [ease != "out", ease != "in"], "{ease}");
        }
        assert_eq!(eased(None, 0.3), 0.3);
    }

    /// Whatever it does between, a transition begins with the one picture as it is and ends with the
    /// other.
    #[test]
    fn a_moving_one_begins_and_ends_at_rest() {
        for kind in [Kind::Blur { most: 0.05 }, Kind::Zoom { most: 4.0 }, Kind::Whip { way: [0.0, -1.0], shutter: 1.0 }]
        {
            for (p, full) in [(0.0, 0), (1.0, 1)] {
                let sides = smears(&kind, p, 0.05, 1.5).unwrap();
                let last = sides[full].last().unwrap();
                assert!((last.scale - 1.0).abs() < 1e-9 && last.weight == 1.0, "{kind:?} {last:?}");
                assert!(last.shift.iter().all(|s| s.abs() < 1e-9), "{kind:?} {last:?}");
                let other = sides[1 - full].last().unwrap();
                assert!(other.weight == 0.0 || other.shift.iter().any(|s| s.abs() == 1.0), "{kind:?} {other:?}");
            }
        }
    }
}
