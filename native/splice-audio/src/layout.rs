//! Channel layouts and the mapping rules between them.
//!
//! Channel order is SMPTE / FFmpeg's: stereo `L R`; 5.1 `L R C LFE Ls Rs`; 7.1
//! `L R C LFE Lb Rb Ls Rs` (FFmpeg's default 7.1 order).
//!
//! Rules (all stated here, nowhere else):
//!
//! - **A source to the clip's stereo** ([`SourceLayout::fold`]), by speaker, as FFmpeg's default
//!   `aformat` downmix the reference relies on (measured: `logs/ffmpeg-fold-oracle.log` of this
//!   slice): a one-channel source stays mono (the mono pan law places it); front left and right,
//!   and front left/right of centre, to their side at 1; centre to both sides at 0.7071; back
//!   and side surrounds to their side at 0.7071; back centre to both at 0.5; LFE dropped; no
//!   normalization. Any other speaker (top, wide, downmix pairs, ...) and layouts whose speakers
//!   are not known are refused with an error, never dropped.
//! - **A track into a 5.1 program** ([`Route`]): front `L R`; centre `C = 0.7071·(L+R)`; LFE
//!   `LFE = 0.7071·(L+R)`; surround `Ls Rs`.
//! - **5.1 to stereo** (delivery `5.1-downmix`, ITU-R BS.775 fold-down without LFE):
//!   `Lo = L + 0.7071·C + 0.7071·Ls`, `Ro = R + 0.7071·C + 0.7071·Rs`, no normalization.
//! - **Stereo to mono** (a mono program or device): `M = 0.7071·(L + R)`: a centred mono
//!   source (−3 dB each side by the pan law) comes back at unity. 5.1 to mono folds to stereo
//!   first.
//! - **A program onto a device** with a different channel count ([`DeviceMap`]): the program's
//!   channels go to the device's first channels in order when it has enough; a 5.1 program on a
//!   2-channel device is folded to stereo; a stereo program on a 1-channel device folds to mono;
//!   a mono program on a stereo device plays on both sides; extra device channels are silent.

/// −3 dB.
pub const MINUS_3DB: f32 = std::f32::consts::FRAC_1_SQRT_2;
/// The reference's printed value of −3 dB in its pan matrices (the literal, not √½).
#[allow(clippy::approx_constant)]
pub const ROUTE_GAIN: f32 = 0.70710678;

/// A program's channel layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Layout {
    Mono,
    Stereo,
    /// 5.1 in SMPTE order `L R C LFE Ls Rs`.
    Surround51,
}

impl Layout {
    pub fn channels(self) -> usize {
        match self {
            Layout::Mono => 1,
            Layout::Stereo => 2,
            Layout::Surround51 => 6,
        }
    }

    /// The layout for a channel count (1, 2 or 6).
    pub fn from_channels(n: usize) -> Option<Layout> {
        Some(match n {
            1 => Layout::Mono,
            2 => Layout::Stereo,
            6 => Layout::Surround51,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Layout::Mono => "mono",
            Layout::Stereo => "stereo",
            Layout::Surround51 => "5.1",
        }
    }
}

/// Where a track sits in a 5.1 program (`trackMix[n].route`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Route {
    #[default]
    Front,
    Center,
    Lfe,
    Surround,
}

impl Route {
    pub fn parse(s: &str) -> Option<Route> {
        Some(match s {
            "front" => Route::Front,
            "center" => Route::Center,
            "lfe" => Route::Lfe,
            "surround" => Route::Surround,
            _ => return None,
        })
    }

    /// Adds a stereo frame `(l, r)` into a 5.1 frame.
    #[inline]
    pub fn add(self, l: f32, r: f32, out: &mut [f32; 6]) {
        match self {
            Route::Front => {
                out[0] += l;
                out[1] += r;
            }
            Route::Center => out[2] += ROUTE_GAIN * l + ROUTE_GAIN * r,
            Route::Lfe => out[3] += ROUTE_GAIN * l + ROUTE_GAIN * r,
            Route::Surround => {
                out[4] += l;
                out[5] += r;
            }
        }
    }
}

/// Speaker bits, FFmpeg's `AV_CH_*` values. A native-order layout lists its channels in
/// ascending bit order.
pub mod speaker {
    pub const FL: u64 = 0x1;
    pub const FR: u64 = 0x2;
    pub const FC: u64 = 0x4;
    pub const LFE: u64 = 0x8;
    pub const BL: u64 = 0x10;
    pub const BR: u64 = 0x20;
    pub const FLC: u64 = 0x40;
    pub const FRC: u64 = 0x80;
    pub const BC: u64 = 0x100;
    pub const SL: u64 = 0x200;
    pub const SR: u64 = 0x400;
    /// Every speaker the fold handles.
    pub const SUPPORTED: u64 = FL | FR | FC | LFE | BL | BR | FLC | FRC | BC | SL | SR;
}

/// A source's speakers: an FFmpeg channel mask, channels in ascending bit order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceLayout {
    pub mask: u64,
}

impl SourceLayout {
    pub const MONO: SourceLayout = SourceLayout { mask: speaker::FC };
    pub const STEREO: SourceLayout = SourceLayout { mask: speaker::FL | speaker::FR };
    /// 5.1 as Splice writes it (`L R C LFE Ls Rs`, back surrounds: FFmpeg's "5.1").
    pub const SURROUND_51: SourceLayout =
        SourceLayout { mask: speaker::FL | speaker::FR | speaker::FC | speaker::LFE | speaker::BL | speaker::BR };

    pub fn channels(&self) -> usize {
        self.mask.count_ones() as usize
    }

    /// The layout of a channel count when nothing says which speakers: mono, stereo, 5.1 and
    /// 7.1 only (others are refused rather than guessed).
    pub fn default_for(channels: usize) -> Option<SourceLayout> {
        use speaker::*;
        Some(match channels {
            1 => SourceLayout::MONO,
            2 => SourceLayout::STEREO,
            6 => SourceLayout::SURROUND_51,
            8 => SourceLayout { mask: FL | FR | FC | LFE | BL | BR | SL | SR },
            _ => return None,
        })
    }

    /// FFmpeg's layout for a channel count when a file names none (measured with FFmpeg 8:
    /// 3 channels are 2.1, 4 are 4.0, 5 are 5.0, 6 are 5.1, 7 are 6.1, 8 are 7.1).
    pub fn ffmpeg_default(channels: usize) -> Option<SourceLayout> {
        use speaker::*;
        let mask = match channels {
            1 => FC,
            2 => FL | FR,
            3 => FL | FR | LFE,
            4 => FL | FR | FC | BC,
            5 => FL | FR | FC | BL | BR,
            6 => FL | FR | FC | LFE | BL | BR,
            7 => FL | FR | FC | LFE | BC | SL | SR,
            8 => FL | FR | FC | LFE | BL | BR | SL | SR,
            _ => return None,
        };
        Some(SourceLayout { mask })
    }

    /// The fold to the clip's signal, or an error naming what cannot be mixed.
    pub fn fold(&self) -> Result<Fold, crate::Error> {
        use speaker::*;
        let unsupported = self.mask & !SUPPORTED;
        if self.mask == 0 || unsupported != 0 {
            return Err(crate::Error::Source(format!(
                "Sound with channel layout 0x{:x} cannot be mixed yet: only front, centre, LFE, back, side and back-centre speakers are",
                self.mask
            )));
        }
        if self.channels() == 1 {
            return Ok(Fold { mono: true, coeffs: vec![(1.0, 1.0)] });
        }
        let half = 0.5f32;
        let coeffs = (0..64)
            .map(|b| 1u64 << b)
            .filter(|bit| self.mask & bit != 0)
            .map(|bit| match bit {
                FL | FLC => (1.0, 0.0),
                FR | FRC => (0.0, 1.0),
                FC => (ROUTE_GAIN, ROUTE_GAIN),
                LFE => (0.0, 0.0),
                BL | SL => (ROUTE_GAIN, 0.0),
                BR | SR => (0.0, ROUTE_GAIN),
                _ => (half, half), // BC
            })
            .collect();
        Ok(Fold { mono: false, coeffs })
    }
}

/// How a source's frames become the clip's mono or stereo signal.
#[derive(Debug, Clone, PartialEq)]
pub struct Fold {
    /// One channel: kept mono.
    pub mono: bool,
    /// Per source channel, its gains into left and right.
    pub coeffs: Vec<(f32, f32)>,
}

impl Fold {
    /// `(l, r)` of one source frame (a mono source gives `(x, x)`).
    #[inline]
    pub fn apply(&self, frame: &[f32]) -> (f32, f32) {
        if self.mono {
            return (frame[0], frame[0]);
        }
        let (mut l, mut r) = (0f32, 0f32);
        for (x, (a, b)) in frame.iter().zip(&self.coeffs) {
            l += a * x;
            r += b * x;
        }
        (l, r)
    }
}

/// 5.1 to stereo (`DOWNMIX`).
#[inline]
pub fn downmix_51(f: &[f32]) -> (f32, f32) {
    (f[0] + ROUTE_GAIN * f[2] + ROUTE_GAIN * f[4], f[1] + ROUTE_GAIN * f[2] + ROUTE_GAIN * f[5])
}

/// Stereo to mono.
#[inline]
pub fn fold_mono(l: f32, r: f32) -> f32 {
    MINUS_3DB * (l + r)
}

/// How a program of one layout is written to a device's channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceMap {
    pub program: Layout,
    pub device_channels: usize,
}

impl DeviceMap {
    /// Writes one program frame into one device frame (`dev.len() == device_channels`).
    #[inline]
    pub fn map(&self, frame: &[f32], dev: &mut [f32]) {
        dev.fill(0.0);
        let p = self.program.channels();
        let d = dev.len();
        if d == 0 {
            return;
        }
        if d >= p && !(p == 1 && d >= 2) {
            dev[..p].copy_from_slice(&frame[..p]);
            return;
        }
        match (self.program, d) {
            (Layout::Mono, _) => {
                dev[0] = frame[0];
                dev[1] = frame[0];
            }
            (Layout::Surround51, 1) => {
                let (l, r) = downmix_51(frame);
                dev[0] = fold_mono(l, r);
            }
            (Layout::Surround51, _) => {
                let (l, r) = downmix_51(frame);
                dev[0] = l;
                dev[1] = r;
            }
            (Layout::Stereo, _) => dev[0] = fold_mono(frame[0], frame[1]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_centre_and_rears_as_ffmpeg_does() {
        use speaker::*;
        // 3.0 with only the centre at 0.25: 0.176777 a side (the reference's value).
        let f = SourceLayout { mask: FL | FR | FC }.fold().unwrap();
        let (l, r) = f.apply(&[0.0, 0.0, 0.25]);
        assert!((l - 0.176777).abs() < 1e-6 && (r - 0.176777).abs() < 1e-6, "{l} {r}");
        // Quad, rear left only.
        let f = SourceLayout { mask: FL | FR | BL | BR }.fold().unwrap();
        let (l, r) = f.apply(&[0.0, 0.0, 0.25, 0.0]);
        assert!((l - 0.176777).abs() < 1e-6 && r == 0.0, "{l} {r}");
        // 4.0: back centre at 0.5 to both.
        let f = SourceLayout { mask: FL | FR | FC | BC }.fold().unwrap();
        assert_eq!(f.apply(&[0.0, 0.0, 0.0, 1.0]), (0.5, 0.5));
    }

    #[test]
    fn refuses_layouts_it_cannot_fold() {
        assert!(SourceLayout { mask: 0 }.fold().is_err());
        assert!(SourceLayout { mask: 0x800 | 0x3 }.fold().is_err()); // top centre
        assert!(SourceLayout::default_for(9).is_none());
        assert!(SourceLayout::default_for(3).is_none());
    }

    #[test]
    fn centred_mono_round_trips_through_stereo_fold() {
        let (l, r) = (MINUS_3DB, MINUS_3DB);
        assert!((fold_mono(l, r) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn device_maps() {
        let mut dev = [9.0f32; 2];
        DeviceMap { program: Layout::Surround51, device_channels: 2 }.map(&[1.0, 0.0, 1.0, 1.0, 0.0, 0.0], &mut dev);
        assert!((dev[0] - (1.0 + ROUTE_GAIN)).abs() < 1e-6 && (dev[1] - ROUTE_GAIN).abs() < 1e-6);
        let mut dev = [9.0f32; 8];
        DeviceMap { program: Layout::Surround51, device_channels: 8 }.map(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], &mut dev);
        assert_eq!(dev, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 0.0, 0.0]);
        let mut dev = [9.0f32; 2];
        DeviceMap { program: Layout::Mono, device_channels: 2 }.map(&[0.5], &mut dev);
        assert_eq!(dev, [0.5, 0.5]);
    }
}
