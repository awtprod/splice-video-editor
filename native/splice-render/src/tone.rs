//! The grade's tone and vibrance: blacks, shadows, highlights and whites, and a saturation that
//! goes to the weak colours first.
//!
//! **Where it stands.** On the picture as exposure and white balance leave it, before anything is
//! cut, so that what the file holds over white comes back when the highlights are turned down:
//!
//! * a source graded in light (a camera's log, PQ, HLG): right after those, before the roll-off
//!   ([`crate::HdrPrimaries::tone`]), on the light's 2.4-encoded value with reference white at 1;
//! * any other: first of the grade's stages ([`crate::GradeTables::tone`]). Exposure and white
//!   balance are gains on the signal there and come later, in a table that cuts, so the stage works
//!   on the signal *times* those gains and divides them out again ([`Tone::gains`]). Where a gain is
//!   under 1 that can be over 1, so the tables after it then reach further ([`Tone::fit`]). What they
//!   cut without a tone is cut here, before vibrance ([`Tone::most`]): none of it comes back.
//!   Over white after the gains is white, as with exposure: the wheels and curves come later and
//!   find nothing over it.
//!
//! **What it does.** Four curves one after the other, the same for each channel, as the grade's own
//! curves are. Every one of them rises everywhere at every setting, so no channel of a brighter
//! pixel can come out under the same channel of a darker one, and has no corner in its slope, so
//! there is no edge in a ramp. Each looks at one pixel only: there is nothing that could draw a
//! halo. None ends at 0 or 1: past its range it goes on in a straight line.
//!
//! Vibrance then scales a colour about its luma: a weak one by as much as all of it, a pure one not
//! at all, the hues of skin by [`SKIN_LEFT`] of the rest.

use crate::secondary::hue;

/// The tone stage at one set of control values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    /// What the signal is multiplied with later on (exposure and white balance; 1 when it was
    /// already).
    pub gains: [f32; 3],
    /// What the result is multiplied with, for the tables after it, which end at 1: over 1 it holds
    /// what the gains bring under it.
    pub fit: f32,
    /// Where the tables after it cut (before `fit`, after `gains` are divided out): vibrance finds
    /// nothing over it.
    pub most: f32,
    /// How far black is moved, as a part of white.
    pub blacks: f32,
    /// The natural logarithm of the deepest shadows' gain.
    pub shadows: f32,
    /// The natural logarithm of the brightest highlights' gain.
    pub highlights: f32,
    /// As `highlights`, nearer to white.
    pub whites: f32,
    /// How much a colour next to grey is strengthened: 1 doubles it.
    pub vibrance: f32,
}

/// Floats of a tone stage in a chain's table buffer.
pub(crate) const FLOATS: usize = 10;

/// [`Tone::most`] where nothing is cut: over any light there is.
pub const NO_END: f32 = 1e6;
/// The most vibrance strengthens the brightest channel, as a part of it: `t²(1 - t)` at most.
pub const MOST_VIBRANT: f64 = 4.0 / 27.0;

/// The blacks reach up to here.
const BLACKS_END: f32 = 0.4;
/// The shadows reach up to here.
const SHADOWS_END: f32 = 0.7;
/// Where the highlights begin and from where they are whole.
const HIGHLIGHTS: (f32, f32) = (0.2, 1.2);
const WHITES: (f32, f32) = (0.5, 1.1);
/// The most a control may be for its curve to rise everywhere (with room): a gain `exp(k · s(x))`
/// rises while `k` times the most of `x · s'(x)` stays under 1.
pub const MOST_BLACKS: f32 = 0.08;
pub const MOST_SHADOWS: f32 = 0.6;
/// Turned down, and turned up: less, for the picture ends at white in a Rec. 709 programme.
pub const MOST_HIGHLIGHTS: (f32, f32) = (0.35, 0.22);
pub const MOST_WHITES: f32 = 0.2;

const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
/// Hues of skin, in turns from red: the middle, how far from it all of them are spared, and over how
/// much more that fades.
const SKIN: (f32, f32, f32) = (0.07, 0.036, 0.056);
/// What is left of vibrance on skin.
const SKIN_LEFT: f32 = 0.3;

/// 0 up to 0, 1 from 1 on, with no step in its slope nor in that one's.
fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

impl Tone {
    /// Changes nothing (a chain has none then).
    pub const NEUTRAL: Tone = Tone {
        gains: [1.0; 3],
        fit: 1.0,
        most: NO_END,
        blacks: 0.0,
        shadows: 0.0,
        highlights: 0.0,
        whites: 0.0,
        vibrance: 0.0,
    };

    pub fn is_neutral(&self) -> bool {
        Tone { gains: [1.0; 3], fit: 1.0, most: NO_END, ..*self } == Tone::NEUTRAL
    }

    /// The four curves on one channel.
    pub fn curve(&self, x: f32) -> f32 {
        let x = x + self.blacks * (1.0 - ease(x / BLACKS_END));
        let x = x * (self.shadows * (1.0 - ease(x / SHADOWS_END))).exp();
        let up = |x: f32, (from, to): (f32, f32)| ease((x - from) / (to - from));
        let x = x * (self.highlights * up(x, HIGHLIGHTS)).exp();
        x * (self.whites * up(x, WHITES)).exp()
    }

    /// One pixel, on the CPU, as the shader does it.
    pub fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        let v = [0, 1, 2].map(|c| self.curve(rgb[c] * self.gains[c]).min(self.most * self.gains[c]));
        let v = self.vibrant(v);
        [0, 1, 2].map(|c| v[c] / self.gains[c] * self.fit)
    }

    fn vibrant(&self, v: [f32; 3]) -> [f32; 3] {
        let p = v.map(|x| x.max(0.0));
        let high = p[0].max(p[1]).max(p[2]);
        let d = high - v[0].min(v[1]).min(v[2]);
        if self.vibrance == 0.0 || high <= 0.0 || d <= 0.0 {
            return v;
        }
        // (A colour outside the primaries has a channel under 0: it is as strong as can be.)
        let weak = (1.0 - d / high).max(0.0);
        let away = (hue(p, high, high - p[0].min(p[1]).min(p[2])) - SKIN.0).abs();
        let away = away.min(1.0 - away);
        let left = SKIN_LEFT + (1.0 - SKIN_LEFT) * ease((away - SKIN.1) / SKIN.2);
        let k = 1.0 + self.vibrance * weak * weak * left;
        let y = LUMA[0] * v[0] + LUMA[1] * v[1] + LUMA[2] * v[2];
        v.map(|x| y + (x - y) * k)
    }

    pub(crate) fn floats(&self) -> [f32; FLOATS] {
        let g = self.gains;
        [g[0], g[1], g[2], self.blacks, self.shadows, self.highlights, self.whites, self.vibrance, self.fit, self.most]
    }
}

/// `grade_hue(p, high, d)`, shared with [`crate::hue_curves`].
pub(crate) const HUE_FN: &str = r#"
fn grade_hue(p: vec3<f32>, high: f32, d: f32) -> f32 {
    var h = 0.0;
    if (high == p.r) { h = (p.g - p.b) / d; }
    else if (high == p.g) { h = 2.0 + (p.b - p.r) / d; }
    else { h = 4.0 + (p.r - p.g) / d; }
    h = h / 6.0;
    return select(h, h + 1.0, h < 0.0);
}
"#;

/// `tone(v, at)`: the stage whose floats begin at `at` of the table buffer.
pub(crate) fn wgsl() -> String {
    let (h, w, s) = (HIGHLIGHTS, WHITES, SKIN);
    let [kr, kg, kb] = LUMA;
    format!(
        r#"
fn tone_ease(x: vec3<f32>) -> vec3<f32> {{
    let t = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
}}
fn tone(v: vec3<f32>, at: u32) -> vec3<f32> {{
    let gains = tv(at);
    let one = vec3<f32>(1.0);
    var x = v * gains;
    x = x + tb[at + 3u] * (one - tone_ease(x / {BLACKS_END:?}));
    x = x * exp(tb[at + 4u] * (one - tone_ease(x / {SHADOWS_END:?})));
    x = x * exp(tb[at + 5u] * tone_ease((x - vec3<f32>({h0:?})) / {h1:?}));
    x = x * exp(tb[at + 6u] * tone_ease((x - vec3<f32>({w0:?})) / {w1:?}));
    x = min(x, gains * tb[at + 9u]);
    let vibrance = tb[at + 7u];
    let p = max(x, vec3<f32>(0.0));
    let high = max(max(p.r, p.g), p.b);
    let d = high - min(min(x.r, x.g), x.b);
    if (vibrance != 0.0 && high > 0.0 && d > 0.0) {{
        let weak = max(1.0 - d / high, 0.0);
        let far = abs(grade_hue(p, high, high - min(min(p.r, p.g), p.b)) - {s0:?});
        let left = {SKIN_LEFT:?} + {rest:?} * tone_ease(vec3<f32>((min(far, 1.0 - far) - {s1:?}) / {s2:?})).x;
        let y = dot(x, vec3<f32>({kr:?}, {kg:?}, {kb:?}));
        x = vec3<f32>(y) + (x - vec3<f32>(y)) * (1.0 + vibrance * weak * weak * left);
    }}
    return x / gains * tb[at + 8u];
}}
"#,
        h0 = h.0,
        h1 = h.1 - h.0,
        w0 = w.0,
        w1 = w.1 - w.0,
        s0 = s.0,
        s1 = s.1,
        s2 = s.2,
        rest = 1.0 - SKIN_LEFT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every mix of the four curves at their ends and in the middle.
    fn settings() -> impl Iterator<Item = Tone> {
        let three = [-1.0f32, 0.0, 1.0];
        three.into_iter().flat_map(move |b| {
            three.into_iter().flat_map(move |s| {
                three.into_iter().flat_map(move |h| {
                    three.into_iter().map(move |w| Tone {
                        blacks: b * MOST_BLACKS,
                        shadows: s * MOST_SHADOWS,
                        highlights: h * if h < 0.0 { MOST_HIGHLIGHTS.0 } else { MOST_HIGHLIGHTS.1 },
                        whites: w * MOST_WHITES,
                        ..Tone::NEUTRAL
                    })
                })
            })
        })
    }

    #[test]
    fn every_setting_rises_everywhere_and_has_no_corner() {
        const STEP: f32 = 1.0 / 512.0;
        for t in settings() {
            // From under black to five times white (a PQ picture's 10,000 cd/m²).
            let v: Vec<f32> = (-128..2560).map(|i| t.curve(i as f32 * STEP)).collect();
            let slope: Vec<f32> = v.windows(2).map(|w| (w[1] - w[0]) / STEP).collect();
            let least = slope.iter().copied().fold(f32::MAX, f32::min);
            assert!(least > 0.1, "{t:?}: slope {least}");
            let turn = slope.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
            assert!(turn < 0.05, "{t:?}: a corner of {turn}");
        }
    }

    #[test]
    fn each_control_moves_its_own_end() {
        let of = |f: &dyn Fn(&mut Tone)| {
            let mut t = Tone::NEUTRAL;
            f(&mut t);
            [0.05, 0.2, 0.5, 0.8, 1.0].map(|x| t.curve(x) - x)
        };
        let up = |d: [f32; 5]| d.iter().all(|v| *v >= 0.0);
        let b = of(&|t| t.blacks = MOST_BLACKS);
        assert!(up(b) && b[0] > 0.06 && b[2..] == [0.0; 3], "{b:?}");
        let s = of(&|t| t.shadows = MOST_SHADOWS);
        assert!(up(s) && s[1] > 0.12 && s[1] > 2.0 * s[2] && s[3..] == [0.0; 2], "{s:?}");
        let h = of(&|t| t.highlights = -MOST_HIGHLIGHTS.0);
        assert!(h[..2] == [0.0; 2] && h[3] < -0.15 && h[4] < -0.25, "{h:?}");
        let w = of(&|t| t.whites = -MOST_WHITES);
        assert!(w[..3] == [0.0; 3] && w[4] < -0.15 && w[3].abs() < w[4].abs() / 1.5, "{w:?}");
        assert_eq!(Tone::NEUTRAL.curve(0.3), 0.3);
    }

    #[test]
    fn what_is_over_white_comes_back_and_nothing_ends() {
        let t = Tone { highlights: -MOST_HIGHLIGHTS.0, whites: -MOST_WHITES, ..Tone::NEUTRAL };
        // The brightest a limited-range file holds (code 254: 1.09) is under white again.
        assert!(t.curve(1.09) < 0.8 && t.curve(1.09) > t.curve(1.0) + 0.02);
        // Light far over it stays apart.
        assert!(t.curve(5.0) > t.curve(4.0) + 0.4, "{} {}", t.curve(4.0), t.curve(5.0));
        let t = Tone { shadows: MOST_SHADOWS, ..Tone::NEUTRAL };
        assert!(t.curve(-0.05) < -0.05, "values under black go on");
    }

    #[test]
    fn vibrance_is_for_weak_colours_and_spares_skin() {
        let t = Tone { vibrance: 1.0, ..Tone::NEUTRAL };
        let chroma = |v: [f32; 3]| v[0].max(v[1]).max(v[2]) - v[0].min(v[1]).min(v[2]);
        let much = |v: [f32; 3]| chroma(t.apply(v)) / chroma(v);
        let (weak, strong) = (much([0.4, 0.45, 0.5]), much([0.05, 0.1, 0.8]));
        assert!(weak > 1.6 && strong < 1.05, "{weak} {strong}");
        // As weak, in the colour of skin.
        let skin = much([0.5, 0.45, 0.4]);
        assert!(skin < 1.0 + (weak - 1.0) * 0.6, "{skin} {weak}");
        let skin = much([0.72, 0.52, 0.42]);
        assert!((1.02..1.15).contains(&skin), "{skin}");
        // Grey stays, luma stays, and it goes down too.
        assert_eq!(t.apply([0.3; 3]), [0.3; 3]);
        let y = |v: [f32; 3]| (0..3).map(|c| LUMA[c] * v[c]).sum::<f32>();
        assert!((y(t.apply([0.3, 0.6, 0.5])) - y([0.3, 0.6, 0.5])).abs() < 1e-6);
        let less = Tone { vibrance: -0.9, ..Tone::NEUTRAL };
        assert!(chroma(less.apply([0.4, 0.45, 0.5])) < 0.045);
        // No colour is turned over: more of it before is more of it after.
        let mut last = -1.0;
        for i in 0..=100 {
            let c = chroma(less.apply([0.8 - 0.008 * i as f32, 0.8, 0.8]));
            assert!(c > last, "{i}: {c} {last}");
            last = c;
        }
    }

    #[test]
    fn it_works_on_the_exposed_picture() {
        let t = Tone { shadows: MOST_SHADOWS, highlights: -0.2, ..Tone::NEUTRAL };
        let gains = [2.4, 2.0, 1.5];
        let v = [0.1, 0.3, 0.45];
        let here = Tone { gains, ..t }.apply(v);
        let there = t.apply([0, 1, 2].map(|c| v[c] * gains[c]));
        for c in 0..3 {
            assert!((here[c] * gains[c] - there[c]).abs() < 1e-6);
        }
    }
}
