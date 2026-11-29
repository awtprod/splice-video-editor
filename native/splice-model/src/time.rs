//! Exact time.
//!
//! The reference application stores time as float seconds. Here every time is an exact whole
//! number of **ticks**, `1 / 70_560_000` of a second ([`TICKS_PER_SECOND`]).
//!
//! Why ticks rather than a reduced `num/den` per value: 70,560,000 = 2⁸·3²·5⁴·7² is the least
//! common multiple of every denominator Splice needs, so each of these is a whole number of ticks:
//!
//! | Grid | One step in ticks |
//! |---|---|
//! | 23.976 fps (24000/1001) | 2,942,940 |
//! | 24 / 25 / 30 fps | 2,940,000 / 2,822,400 / 2,352,000 |
//! | 29.97 fps (30000/1001) | 2,354,352 |
//! | 47.952 / 48 / 50 fps | 1,471,470 / 1,470,000 / 1,411,200 |
//! | 59.94 fps (60000/1001) | 1,177,176 |
//! | 60 / 100 / 120 fps | 1,176,000 / 705,600 / 588,000 |
//! | 44.1 / 48 / 96 kHz samples | 1,600 / 1,470 / 735 |
//! | 1 ms (SRT captions) | 70,560 |
//!
//! A single integer gives exact addition and comparison, a total order, hashing and a fixed size,
//! and it cannot grow the way an unreduced rational does when edits combine values with
//! different denominators (a fit-to-fill speed, then a 29.97 trim, then a 44.1 kHz sync). `i64`
//! ticks reach about 4,100 years, far past the reference's 24-hour timeline and one-week source
//! limits. The few values that are not exact by nature (a source position after a 37 % speed
//! change, a speed-ramp integral) are rounded to the nearest tick, 14 ns, explicitly and in one
//! place ([`Time::mul_f64`]).
//!
//! Rates whose frame is not a whole number of ticks (none of the standard ones) still work:
//! [`FrameRate::is_tick_exact`] reports them and frame positions round to the nearest tick.

use std::fmt;
use std::ops::{Add, AddAssign, Neg, Sub, SubAssign};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Ticks in one second: the least common multiple of every frame and sample grid Splice uses.
pub const TICKS_PER_SECOND: i64 = 70_560_000;

const fn gcd(mut a: i128, mut b: i128) -> i128 {
    if a < 0 {
        a = -a;
    }
    if b < 0 {
        b = -b;
    }
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// Integer division rounding half away from zero (the way `Math.round` treats positive halves;
/// negative halves differ from JavaScript, which rounds them up, see [`round_half_up`]).
fn div_round(num: i128, den: i128) -> i128 {
    debug_assert!(den > 0);
    let q = num.div_euclid(den);
    let r = num.rem_euclid(den);
    if 2 * r >= den { q + 1 } else { q }
}

/// `Math.round` for `f64`: halves round towards positive infinity.
pub fn round_half_up(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// An exact time or duration in ticks (1/70,560,000 s). Signed: clip-local keyframe times and
/// differences can be negative.
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Time(i64);

impl Time {
    /// Zero seconds.
    pub const ZERO: Time = Time(0);
    /// One tick, the smallest representable step.
    pub const TICK: Time = Time(1);
    /// The largest time; stands in for the reference's `Infinity` in bounds.
    pub const MAX: Time = Time(i64::MAX / 4);
    /// The smallest time; stands in for `-Infinity` in bounds.
    pub const MIN: Time = Time(-(i64::MAX / 4));

    /// A time from a tick count.
    pub const fn from_ticks(ticks: i64) -> Time {
        Time(ticks)
    }
    /// The tick count.
    pub const fn ticks(self) -> i64 {
        self.0
    }
    /// Whole seconds.
    pub const fn from_secs(seconds: i64) -> Time {
        Time(seconds * TICKS_PER_SECOND)
    }
    /// `num/den` seconds when that is a whole number of ticks, else `None`.
    pub fn from_ratio(num: i64, den: i64) -> Option<Time> {
        if den == 0 {
            return None;
        }
        let n = num as i128 * TICKS_PER_SECOND as i128;
        let d = den as i128;
        if n % d != 0 {
            return None;
        }
        i64::try_from(n / d).ok().map(Time)
    }
    /// `num/den` seconds rounded to the nearest tick.
    pub fn from_ratio_round(num: i128, den: i128) -> Time {
        let (num, den) = if den < 0 { (-num, -den) } else { (num, den) };
        Time(div_round(num * TICKS_PER_SECOND as i128, den) as i64)
    }
    /// Float seconds rounded to the nearest tick; `None` for NaN or infinities.
    pub fn from_secs_f64(seconds: f64) -> Option<Time> {
        if !seconds.is_finite() {
            return None;
        }
        let ticks = (seconds * TICKS_PER_SECOND as f64).round();
        if ticks.abs() > (i64::MAX / 4) as f64 {
            return None;
        }
        Some(Time(ticks as i64))
    }
    /// The time as float seconds (exact to about 1e-15 relative).
    pub fn as_secs_f64(self) -> f64 {
        // Split to keep whole seconds exact before the division.
        let whole = self.0.div_euclid(TICKS_PER_SECOND);
        let rest = self.0.rem_euclid(TICKS_PER_SECOND);
        whole as f64 + rest as f64 / TICKS_PER_SECOND as f64
    }
    /// The time as reduced `(numerator, denominator)` seconds.
    pub fn as_ratio(self) -> (i64, i64) {
        let g = gcd(self.0 as i128, TICKS_PER_SECOND as i128).max(1);
        ((self.0 as i128 / g) as i64, (TICKS_PER_SECOND as i128 / g) as i64)
    }
    /// The time scaled by a float factor (a clip speed), rounded to the nearest tick.
    pub fn mul_f64(self, factor: f64) -> Time {
        Time((self.0 as f64 * factor).round() as i64)
    }
    /// The time divided by a float factor (a clip speed), rounded to the nearest tick.
    pub fn div_f64(self, factor: f64) -> Time {
        Time((self.0 as f64 / factor).round() as i64)
    }
    /// Multiply by an integer.
    pub const fn mul_int(self, factor: i64) -> Time {
        Time(self.0 * factor)
    }
    /// Absolute value.
    pub const fn abs(self) -> Time {
        Time(self.0.abs())
    }
    /// The larger of two times.
    pub fn max(self, other: Time) -> Time {
        if other > self { other } else { self }
    }
    /// The smaller of two times.
    pub fn min(self, other: Time) -> Time {
        if other < self { other } else { self }
    }
    /// Clamp between two bounds (`lo` wins when they cross, as `Math.max(lo, Math.min(hi, v))`).
    pub fn clamp_to(self, lo: Time, hi: Time) -> Time {
        lo.max(hi.min(self))
    }
    /// Whether this is an exact multiple of `step`.
    pub fn is_multiple_of(self, step: Time) -> bool {
        step.0 != 0 && self.0 % step.0 == 0
    }
    /// The number of samples at `rate` Hz when this is on that sample grid.
    pub fn to_samples(self, rate: u32) -> Option<i64> {
        let n = self.0 as i128 * rate as i128;
        (n % TICKS_PER_SECOND as i128 == 0).then(|| (n / TICKS_PER_SECOND as i128) as i64)
    }
    /// Sample `index` at `rate` Hz (exact for 44.1, 48 and 96 kHz and every rate dividing 70.56 MHz).
    pub fn from_samples(index: i64, rate: u32) -> Time {
        Time::from_ratio_round(index as i128, rate as i128)
    }
    /// The nearest sample position at `rate` Hz.
    pub fn snap_to_samples(self, rate: u32) -> Time {
        let samples = div_round(self.0 as i128 * rate as i128, TICKS_PER_SECOND as i128);
        Time::from_samples(samples as i64, rate)
    }
}

impl Add for Time {
    type Output = Time;
    fn add(self, rhs: Time) -> Time {
        Time(self.0 + rhs.0)
    }
}
impl Sub for Time {
    type Output = Time;
    fn sub(self, rhs: Time) -> Time {
        Time(self.0 - rhs.0)
    }
}
impl AddAssign for Time {
    fn add_assign(&mut self, rhs: Time) {
        self.0 += rhs.0;
    }
}
impl SubAssign for Time {
    fn sub_assign(&mut self, rhs: Time) {
        self.0 -= rhs.0;
    }
}
impl Neg for Time {
    type Output = Time;
    fn neg(self) -> Time {
        Time(-self.0)
    }
}

impl fmt::Display for Time {
    /// Reduced rational seconds: `"1001/24000"`, `"8"`, `"-1/25"`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (n, d) = self.as_ratio();
        if d == 1 { write!(f, "{n}") } else { write!(f, "{n}/{d}") }
    }
}
impl fmt::Debug for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Time({self} s)")
    }
}

/// Why a time or rate string did not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseTimeError(pub String);
impl fmt::Display for ParseTimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ParseTimeError {}

fn parse_ratio(text: &str) -> Result<(i64, i64), ParseTimeError> {
    let bad = || ParseTimeError(format!("{text:?} is not a rational such as 1001/24000"));
    let (n, d) = match text.split_once('/') {
        Some((n, d)) => (n.trim(), d.trim()),
        None => (text.trim(), "1"),
    };
    let n: i64 = n.parse().map_err(|_| bad())?;
    let d: i64 = d.parse().map_err(|_| bad())?;
    if d <= 0 {
        return Err(bad());
    }
    Ok((n, d))
}

impl FromStr for Time {
    type Err = ParseTimeError;
    fn from_str(text: &str) -> Result<Time, ParseTimeError> {
        let (n, d) = parse_ratio(text)?;
        Time::from_ratio(n, d).ok_or_else(|| ParseTimeError(format!("{text} s is not a whole number of ticks")))
    }
}

impl Serialize for Time {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}
impl<'de> Deserialize<'de> for Time {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Time, D::Error> {
        let text = String::deserialize(d)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// A frame rate as an exact rational number of frames per second.
#[derive(Copy, Clone, PartialEq, Eq, Hash)]
pub struct FrameRate {
    num: u32,
    den: u32,
}

/// The rates the interchange code knows (`interchange/timecode.py` STANDARD_RATES).
pub const STANDARD_RATES: [FrameRate; 10] = [
    FrameRate::new_unchecked(24000, 1001),
    FrameRate::new_unchecked(24, 1),
    FrameRate::new_unchecked(25, 1),
    FrameRate::new_unchecked(30000, 1001),
    FrameRate::new_unchecked(30, 1),
    FrameRate::new_unchecked(48000, 1001),
    FrameRate::new_unchecked(48, 1),
    FrameRate::new_unchecked(50, 1),
    FrameRate::new_unchecked(60000, 1001),
    FrameRate::new_unchecked(60, 1),
];

impl FrameRate {
    /// 23.976 fps.
    pub const FPS_23_976: FrameRate = FrameRate::new_unchecked(24000, 1001);
    /// 29.97 fps.
    pub const FPS_29_97: FrameRate = FrameRate::new_unchecked(30000, 1001);
    /// 59.94 fps.
    pub const FPS_59_94: FrameRate = FrameRate::new_unchecked(60000, 1001);

    const fn new_unchecked(num: u32, den: u32) -> FrameRate {
        FrameRate { num, den }
    }
    /// `num/den` frames per second, reduced; `None` unless both are positive.
    pub fn new(num: u32, den: u32) -> Option<FrameRate> {
        if num == 0 || den == 0 {
            return None;
        }
        let g = gcd(num as i128, den as i128) as u32;
        Some(FrameRate { num: num / g, den: den / g })
    }
    /// Whole frames per second.
    pub fn whole(fps: u32) -> Option<FrameRate> {
        FrameRate::new(fps, 1)
    }
    /// The exact rate a stored float fps means: a standard rate within 0.1 % (29.97 and
    /// 29.97002997 both mean 30000/1001, as in `interchange/timecode.py` snap_rate), a whole
    /// number when within 1e-4 of one, otherwise the nearest thousandth (`12.5` is 25/2).
    pub fn from_fps(fps: f64) -> Option<FrameRate> {
        if !fps.is_finite() || fps <= 0.0 || fps > 1000.0 {
            return None;
        }
        let nearest = STANDARD_RATES
            .iter()
            .copied()
            .min_by(|a, b| (a.as_f64() - fps).abs().total_cmp(&(b.as_f64() - fps).abs()))
            .expect("rates");
        if (nearest.as_f64() - fps).abs() <= nearest.as_f64() / 1000.0 {
            return Some(nearest);
        }
        if (fps - fps.round()).abs() < 1e-4 {
            return FrameRate::new(fps.round() as u32, 1);
        }
        FrameRate::new((fps * 1000.0).round() as u32, 1000)
    }
    /// Numerator (frames).
    pub const fn num(self) -> u32 {
        self.num
    }
    /// Denominator (seconds).
    pub const fn den(self) -> u32 {
        self.den
    }
    /// The rate as a float.
    pub fn as_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }
    /// Timecode frames per second: 24 at 23.976, 30 at 29.97.
    pub fn nominal(self) -> u32 {
        (self.as_f64().round() as u32).max(1)
    }
    /// Drop-frame timecode exists only at 29.97 and 59.94.
    pub fn is_drop_frame_rate(self) -> bool {
        self == FrameRate::FPS_29_97 || self == FrameRate::FPS_59_94
    }
    /// Whether one frame is a whole number of ticks (true for every standard rate).
    pub fn is_tick_exact(self) -> bool {
        (TICKS_PER_SECOND as i128 * self.den as i128) % self.num as i128 == 0
    }
    /// The duration of one frame.
    pub fn frame(self) -> Time {
        self.frames(1)
    }
    /// The time of frame `index` (index × den / num seconds).
    pub fn frames(self, index: i64) -> Time {
        Time::from_ratio_round(index as i128 * self.den as i128, self.num as i128)
    }
    /// The nearest frame index to a time (halves round up, as `Math.round`).
    pub fn frame_round(self, t: Time) -> i64 {
        div_round(t.ticks() as i128 * self.num as i128, TICKS_PER_SECOND as i128 * self.den as i128) as i64
    }
    /// The frame a time falls in.
    pub fn frame_floor(self, t: Time) -> i64 {
        (t.ticks() as i128 * self.num as i128).div_euclid(TICKS_PER_SECOND as i128 * self.den as i128) as i64
    }
    /// The first frame at or after a time.
    pub fn frame_ceil(self, t: Time) -> i64 {
        let d = TICKS_PER_SECOND as i128 * self.den as i128;
        let n = t.ticks() as i128 * self.num as i128;
        (n.div_euclid(d) + if n.rem_euclid(d) != 0 { 1 } else { 0 }) as i64
    }
    /// The nearest frame boundary to a time (the reference's `snap`).
    pub fn snap(self, t: Time) -> Time {
        self.frames(self.frame_round(t))
    }
    /// Whether a time is on this rate's frame grid.
    pub fn is_on_grid(self, t: Time) -> bool {
        self.frames(self.frame_round(t)) == t
    }
}

impl fmt::Display for FrameRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den == 1 { write!(f, "{}", self.num) } else { write!(f, "{}/{}", self.num, self.den) }
    }
}
impl fmt::Debug for FrameRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FrameRate({self})")
    }
}
impl FromStr for FrameRate {
    type Err = ParseTimeError;
    fn from_str(text: &str) -> Result<FrameRate, ParseTimeError> {
        let (n, d) = parse_ratio(text)?;
        let bad = || ParseTimeError(format!("{text:?} is not a positive frame rate"));
        FrameRate::new(u32::try_from(n).map_err(|_| bad())?, u32::try_from(d).map_err(|_| bad())?).ok_or_else(bad)
    }
}
impl Serialize for FrameRate {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}
impl<'de> Deserialize<'de> for FrameRate {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<FrameRate, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_frames_and_samples_are_whole_ticks() {
        for rate in STANDARD_RATES {
            assert!(rate.is_tick_exact(), "{rate}");
            // 24 hours of frames land exactly.
            let day = rate.frames(rate.frame_round(Time::from_secs(86_400)));
            assert_eq!(rate.frame_round(day), rate.frame_round(Time::from_secs(86_400)));
        }
        for hz in [44_100, 48_000, 96_000] {
            assert_eq!(TICKS_PER_SECOND % hz as i64, 0);
            assert_eq!(Time::from_samples(hz as i64, hz), Time::from_secs(1));
            assert_eq!(Time::from_samples(12_345, hz).to_samples(hz), Some(12_345));
        }
    }

    #[test]
    fn ntsc_is_exact_where_floats_drift() {
        let r = FrameRate::FPS_23_976;
        // 2,071,000 frames (just under 24 h) is exactly 2,071,000 × 1001 / 24000 s.
        let t = r.frames(2_071_000);
        assert_eq!(t.as_ratio(), (2_073_071, 24));
        assert_eq!(r.frame_round(t), 2_071_000);
        assert_eq!(r.frame(), Time::from_ratio(1001, 24000).unwrap());
        assert_eq!(FrameRate::FPS_29_97.frame().ticks(), 2_354_352);
        assert_eq!(FrameRate::FPS_59_94.frame().ticks(), 1_177_176);
    }

    #[test]
    fn rates_from_floats() {
        assert_eq!(FrameRate::from_fps(23.976), Some(FrameRate::FPS_23_976));
        assert_eq!(FrameRate::from_fps(29.97), Some(FrameRate::FPS_29_97));
        assert_eq!(FrameRate::from_fps(30000.0 / 1001.0), Some(FrameRate::FPS_29_97));
        assert_eq!(FrameRate::from_fps(25.0), FrameRate::whole(25));
        assert_eq!(FrameRate::from_fps(12.5), FrameRate::new(25, 2));
        assert_eq!(FrameRate::from_fps(0.0), None);
        assert_eq!(FrameRate::from_fps(f64::NAN), None);
    }

    #[test]
    fn text_round_trip() {
        let t = FrameRate::FPS_29_97.frames(7);
        assert_eq!(t.to_string(), "7007/30000");
        assert_eq!(t.to_string().parse::<Time>().unwrap(), t);
        assert_eq!("8".parse::<Time>().unwrap(), Time::from_secs(8));
        assert!("1/11".parse::<Time>().is_err());
        assert_eq!("24000/1001".parse::<FrameRate>().unwrap(), FrameRate::FPS_23_976);
    }

    #[test]
    fn snapping() {
        let r = FrameRate::whole(25).unwrap();
        assert_eq!(r.snap(Time::from_secs_f64(0.05).unwrap()), r.frames(1));
        assert_eq!(r.snap(Time::from_secs_f64(0.02).unwrap()), r.frames(1), "a half rounds up");
        assert_eq!(r.frame_floor(Time::from_secs_f64(0.079).unwrap()), 1);
        assert_eq!(r.frame_ceil(Time::from_secs_f64(0.041).unwrap()), 2);
        assert_eq!(Time::from_secs_f64(1.0 / 48_000.0).unwrap().snap_to_samples(48_000), Time::from_samples(1, 48_000));
    }
}
