//! Wipes in every direction, with a soft edge, pushes and slides: where the edge between the two
//! sides of a transition is, and how far each side has moved; and the colour a dip goes through.
//!
//! The reference's own wipe (a hard edge to the right) is not here: it is a mask on the incoming
//! layer ([`crate::plan::Wipe`]), as it always was.

use splice_model::schema::Clip;
use splice_model::transition::TransitionStyle;
use splice_render::{Affine, EdgeMask};

/// The moving edge of a transition. The incoming side is behind it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sweep {
    /// The way it goes across the frame: one of (±1, 0) and (0, ±1).
    pub way: [f64; 2],
    /// How wide it is, a fraction of the frame's height.
    pub softness: f64,
    /// The outgoing side moves with it, and the incoming one.
    pub moves: [bool; 2],
}

impl Sweep {
    /// The one a wipe with a look is drawn with (`None`: the reference's plain wipe).
    pub(crate) fn of(style: Option<&TransitionStyle>) -> Option<Sweep> {
        let mut style = style?.clone().tidy(&splice_model::schema::Transition::Wipe)?;
        // (The others are [`crate::passage`]'s.)
        if style.border.is_some() || !["wipe", "push", "slide"].contains(&style.motion()) {
            return None;
        }
        // (An ease alone moves the plain one.)
        if style.ease.take().is_some() && style == TransitionStyle::default() {
            return None;
        }
        let way = match style.direction() {
            "left" => [-1.0, 0.0],
            "down" => [0.0, 1.0],
            "up" => [0.0, -1.0],
            _ => [1.0, 0.0],
        };
        let moves = match style.motion() {
            "push" => [true, true],
            "slide" => [false, true],
            _ => [false, false],
        };
        Some(Sweep { way, softness: style.softness.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0, moves })
    }

    /// How far the outgoing and the incoming layers have moved, in frames.
    pub(crate) fn shifts(&self, progress: f64) -> [[f64; 2]; 2] {
        let by = |on: bool, p: f64| if on { self.way.map(|w| w * p) } else { [0.0; 2] };
        [by(self.moves[0], progress), by(self.moves[1], progress - 1.0)]
    }

    /// The edge at `progress`, on an output where the frame (`w`×`h`) is placed by `out`.
    pub(crate) fn edge(&self, progress: f64, (w, h): (u32, u32), out: &Affine) -> EdgeMask {
        let along = usize::from(self.way[0] == 0.0);
        let far = out.apply(f64::from(w), f64::from(h));
        let near = out.apply(0.0, 0.0);
        let (from, to) = if along == 0 { (near.0, far.0) } else { (near.1, far.1) };
        let soft = self.softness * (far.1 - near.1);
        let length = to - from;
        // (A soft edge begins and ends outside the frame: the ends are the two pictures.)
        let gone = if soft > 0.0 { (length + soft) * progress - soft / 2.0 } else { (length * progress).round() };
        let forward = self.way[along] > 0.0;
        // Kept: what is less than `gone` from the side it starts at.
        let offset = if forward { from + gone } else { gone - to };
        EdgeMask { normal: self.way, offset, softness: soft }
    }
}

/// How far a layer has moved in whole output pixels: `shift` in frames, the frame placed by `out`.
pub(crate) fn moved(shift: [f64; 2], (w, h): (u32, u32), out: &Affine) -> Affine {
    Affine::translate((shift[0] * f64::from(w) * out.a).round(), (shift[1] * f64::from(h) * out.e).round())
}

/// The colour a clip's dip goes through (codes, 0..1).
fn colour(clip: &Clip) -> [f64; 3] {
    clip.transition_style.as_ref().map_or([0.0; 3], |s| s.color().map(|c| f64::from(c) / 255.0))
}

/// A clip's own dip and the one it goes out by (`next`'s), as how much of the picture each leaves:
/// what the picture is multiplied by (dips through black), or the colour and how much of it.
pub(crate) fn dip(clip: &Clip, own: f64, next: Option<&Clip>, out: f64) -> (f64, Option<([f64; 3], f64)>) {
    let (a, b) = (colour(clip), next.map_or([0.0; 3], colour));
    let left = own * out;
    let much = [1.0 - own, 1.0 - out];
    let sum = much[0] + much[1];
    let mixed: [f64; 3] = std::array::from_fn(|i| (a[i] * much[0] + b[i] * much[1]) / sum.max(1e-12));
    if sum <= 0.0 || mixed == [0.0; 3] { (left, None) } else { (1.0, Some((mixed, 1.0 - left))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sweep(direction: &str, softness: f64) -> Sweep {
        let style = TransitionStyle {
            motion: (softness == 0.0).then(|| "push".into()),
            direction: Some(direction.into()),
            softness: Some(softness),
            ..Default::default()
        };
        Sweep::of(Some(&style)).unwrap()
    }

    /// Whether the middle of pixel `at` is behind the edge.
    fn behind(e: &EdgeMask, at: (f64, f64)) -> f64 {
        let d = e.normal[0] * (at.0 + 0.5) + e.normal[1] * (at.1 + 0.5);
        if e.softness > 0.0 {
            ((e.offset - d) / e.softness + 0.5).clamp(0.0, 1.0)
        } else {
            f64::from(u8::from(d < e.offset))
        }
    }

    #[test]
    fn an_edge_covers_nothing_at_first_and_everything_at_last_whichever_way_it_goes() {
        let out = Affine::scale(0.5, 0.5).then(Affine::translate(7.0, 3.0));
        for way in ["right", "left", "down", "up"] {
            for soft in [0.0, 30.0] {
                let s = sweep(way, soft);
                for at in [(7.0, 3.0), (106.0, 3.0), (7.0, 52.0), (106.0, 52.0)] {
                    assert_eq!(behind(&s.edge(0.0, (200, 100), &out), at), 0.0, "{way} {soft} {at:?}");
                    assert_eq!(behind(&s.edge(1.0, (200, 100), &out), at), 1.0, "{way} {soft} {at:?}");
                }
                // A quarter of the way: the side it comes from is covered, the other is not.
                let e = s.edge(0.25, (200, 100), &out);
                let (first, last) = match way {
                    "right" => ((7.0, 20.0), (106.0, 20.0)),
                    "left" => ((106.0, 20.0), (7.0, 20.0)),
                    "down" => ((50.0, 3.0), (50.0, 52.0)),
                    _ => ((50.0, 52.0), (50.0, 3.0)),
                };
                assert_eq!((behind(&e, first), behind(&e, last)), (1.0, 0.0), "{way} {soft}");
            }
        }
    }

    #[test]
    fn what_is_pushed_moves_as_far_as_the_edge() {
        let out = Affine::scale(0.37, 0.37);
        for way in ["right", "left", "down", "up"] {
            let s = sweep(way, 0.0);
            for p in [0.1, 0.33, 0.5, 0.9] {
                let e = s.edge(p, (1920, 1080), &out);
                let m = moved(s.shifts(p)[0], (1920, 1080), &out);
                let (w, h) = (1920.0 * 0.37, 1080.0 * 0.37);
                let to = match way {
                    "right" => m.c - e.offset,
                    "down" => m.f - e.offset,
                    // (The edge's offset is counted from the far side here.)
                    "left" => -m.c - (e.offset + w),
                    _ => -m.f - (e.offset + h),
                };
                assert!(to.abs() < 1e-9, "{way} {p}: {to}");
            }
        }
    }
}
