//! Channel layouts and the mapping rules between them.
//!
//! Channel order is SMPTE / FFmpeg's: stereo `L R`; 5.1 `L R C LFE Ls Rs`; 7.1
//! `L R C LFE Lb Rb Ls Rs` (FFmpeg's default 7.1 order).
//!
//! Rules (all stated here, nowhere else):
//!
//! - **A source to the clip's stereo** (`to_stereo`), as FFmpeg's default `aformat` downmix the
//!   reference relies on: mono is not upmixed (the mono pan law places it); stereo as is;
//!   5.1 `Lo = L + 0.7071·C + 0.7071·Ls`, `Ro = R + 0.7071·C + 0.7071·Rs`, LFE dropped, no
//!   normalization; 7.1 the same with both surround pairs at 0.7071; 3 to 5 channels and
//!   other counts take the first two channels (or the first, twice, for one).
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

/// A source frame of `channels` samples to the clip's mono-or-stereo signal: returns `(l, r)`
/// where a mono source gives `(x, x)` (callers that keep mono read `l`).
#[inline]
pub fn to_stereo(frame: &[f32]) -> (f32, f32) {
    match frame.len() {
        0 => (0.0, 0.0),
        1 => (frame[0], frame[0]),
        2 => (frame[0], frame[1]),
        6 => (
            frame[0] + ROUTE_GAIN * frame[2] + ROUTE_GAIN * frame[4],
            frame[1] + ROUTE_GAIN * frame[2] + ROUTE_GAIN * frame[5],
        ),
        8 => (
            frame[0] + ROUTE_GAIN * frame[2] + ROUTE_GAIN * frame[4] + ROUTE_GAIN * frame[6],
            frame[1] + ROUTE_GAIN * frame[2] + ROUTE_GAIN * frame[5] + ROUTE_GAIN * frame[7],
        ),
        _ => (frame[0], frame[1]),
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
