//! Exact frame rates, SMPTE timecode and FCPXML rational time (the reference's
//! `interchange/timecode.py`), with no float arithmetic.
//!
//! Camera files report averaged rates such as `2953125/98536`; they snap to the standard rate
//! within 0.1 % ([`snap_rate`]) and are written as exact rationals (one 23.976 frame is
//! `1001/24000s`). Drop-frame timecode exists only at 29.97 and 59.94.

use num_bigint::BigInt;
use num_traits::{One, Signed, ToPrimitive, Zero};
use serde_json::Value;

use crate::py;
use crate::ratio::{self, Q, q, qr};

/// The standard rates, in the reference's order (ties in [`snap_rate`] go to the first).
pub fn standard_rates() -> [Q; 10] {
    [qr(24000, 1001), q(24), q(25), qr(30000, 1001), q(30), qr(48000, 1001), q(48), q(50), qr(60000, 1001), q(60)]
}

/// 29.97 or 59.94: the only rates with drop-frame timecode.
pub fn is_drop_rate(rate: &Q) -> bool {
    *rate == qr(30000, 1001) || *rate == qr(60000, 1001)
}

/// Timecode labels stop at 24 hours.
pub const DAY_SECONDS: i64 = 86400;

/// `parse_rate` of a JSON value: `"24000/1001"`, `"23.976"` or a number; `None` when absent,
/// not positive or above 1,000. A float is read at its exact binary value, as `Fraction(float)`.
pub fn parse_rate(value: &Value) -> Option<Q> {
    let rate = match value {
        Value::Null | Value::Bool(_) => return None,
        Value::String(s) => parse_rate_text(s)?,
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                q(i)
            } else if let Some(u) = n.as_u64() {
                ratio::qi(&BigInt::from(u))
            } else {
                exact_f64(n.as_f64()?)?
            }
        }
        _ => return None,
    };
    in_range(rate)
}

/// `parse_rate` of a rational.
pub fn parse_rate_q(rate: &Q) -> Option<Q> {
    in_range(rate.clone())
}

fn in_range(rate: Q) -> Option<Q> {
    if rate > Q::zero() && rate <= q(1000) { Some(rate) } else { None }
}

fn parse_rate_text(text: &str) -> Option<Q> {
    let text = py::strip(text);
    if text.is_empty() || text.chars().count() > 32 {
        return None;
    }
    if let Some((num, den)) = text.split_once('/') {
        let num = py_int(num)?;
        let den = py_int(den)?;
        if den.is_zero() {
            return None;
        }
        return Some(Q::new(num, den));
    }
    fraction_text(text)
}

/// Python's `int(str)`: whitespace around, a sign, digits with single underscores.
pub fn py_int(text: &str) -> Option<BigInt> {
    let text = py::ascii_digits(py::strip(text));
    let text = text.as_str();
    let (negative, body) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return None;
    }
    let digits: String = body.chars().filter(|c| *c != '_').collect();
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || digits.len() > 4300 {
        return None;
    }
    let value: BigInt = digits.parse().ok()?;
    Some(if negative { -value } else { value })
}

/// `Fraction(str)` for a decimal (`23.976`, `1e3`, `.5`).
fn fraction_text(text: &str) -> Option<Q> {
    let cleaned: String = py::ascii_digits(text).chars().filter(|c| *c != '_').collect();
    ratio::parse_decimal(&cleaned)
}

/// `Fraction(float)`: the float's exact binary value.
pub fn exact_f64(x: f64) -> Option<Q> {
    if !x.is_finite() {
        return None;
    }
    if x == 0.0 {
        return Some(Q::zero());
    }
    let bits = x.to_bits();
    let negative = bits >> 63 == 1;
    let exponent = ((bits >> 52) & 0x7ff) as i64;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, exp) = if exponent == 0 { (fraction, -1074) } else { (fraction | (1u64 << 52), exponent - 1075) };
    let mut value = ratio::qi(&BigInt::from(mantissa));
    if exp >= 0 {
        value *= ratio::qi(&(BigInt::one() << exp as usize));
    } else {
        value /= ratio::qi(&(BigInt::one() << (-exp) as usize));
    }
    Some(if negative { -value } else { value })
}

/// The standard rate nearest `rate` within 0.1 %, else `None`.
pub fn snap_rate(rate: Option<Q>) -> Option<Q> {
    let rate = rate?;
    let rates = standard_rates();
    let mut best: Option<&Q> = None;
    for standard in &rates {
        if best.is_none_or(|b| (&rate - standard).abs() < (&rate - b).abs()) {
            best = Some(standard);
        }
    }
    let nearest = best?.clone();
    if (&rate - &nearest).abs() <= &nearest * qr(1, 1000) { Some(nearest) } else { None }
}

/// `snap_rate(value)` of a JSON value.
pub fn snap_value(value: &Value) -> Option<Q> {
    snap_rate(parse_rate(value))
}

/// A timeline rate: a standard rate, or a whole number of frames per second (1-120).
pub fn sequence_rate(value: &Value) -> Result<Q, String> {
    if let Some(rate) = snap_value(value) {
        return Ok(rate);
    }
    if let Some(rate) = parse_rate(value) {
        let whole = ratio::round_half_even(&rate);
        if (&rate - ratio::qi(&whole)).abs() < qr(1, 10000) && whole >= BigInt::one() && whole <= BigInt::from(120) {
            return Ok(ratio::qi(&whole));
        }
    }
    Err(format!("Timeline rate {} is not a standard or whole frame rate", py::repr_value(value)))
}

/// `24000/1001`, or `25` for a whole rate.
pub fn rate_text(rate: &Q) -> String {
    ratio::text(rate)
}

/// Whole frames per timecode second: 24 for 23.976, 30 for 29.97.
pub fn nominal(rate: &Q) -> Result<i64, String> {
    let value = ratio::round_half_even(rate);
    if value < BigInt::one() {
        return Err(format!("{} fps rounds to no frames a second", ratio::text(rate)));
    }
    Ok(value.to_i64().unwrap_or(i64::MAX))
}

struct Label {
    hours: i64,
    minutes: i64,
    seconds: i64,
    separator: char,
    frame: i64,
}

fn match_label(text: &str) -> Option<Label> {
    let text = py::strip(text);
    let b = text.as_bytes();
    if !(b.len() == 11 || b.len() == 12) || !text.is_ascii() {
        return None;
    }
    let two = |i: usize| -> Option<i64> {
        if b[i].is_ascii_digit() && b[i + 1].is_ascii_digit() {
            Some(((b[i] - b'0') * 10 + (b[i + 1] - b'0')) as i64)
        } else {
            None
        }
    };
    if b[2] != b':' || b[5] != b':' || !matches!(b[8], b':' | b';' | b'.' | b',') {
        return None;
    }
    let frame_digits = &text[9..];
    if !frame_digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(Label {
        hours: two(0)?,
        minutes: two(3)?,
        seconds: two(6)?,
        separator: b[8] as char,
        frame: frame_digits.parse().ok()?,
    })
}

/// `HH:MM:SS;FF` (or `.`/`,`) is drop-frame.
pub fn is_drop_frame(text: &str) -> bool {
    match_label(text).is_some_and(|l| l.separator != ':')
}

/// A SMPTE label as a frame count from 00:00:00:00 at `rate`; `drop` forces a reading.
pub fn timecode_frames(text: &str, rate: &Q, drop: Option<bool>) -> Result<i64, String> {
    let label = match_label(text).ok_or_else(|| format!("{} is not a HH:MM:SS:FF timecode", py::repr_str(text)))?;
    let per_second = nominal(rate)?;
    for (value, limit, unit) in [
        (label.hours, 24, "hour"),
        (label.minutes, 60, "minute"),
        (label.seconds, 60, "second"),
        (label.frame, per_second, "frame"),
    ] {
        if value >= limit {
            return Err(format!("{} has {unit} {value}; the limit is {}", py::repr_str(text), limit - 1));
        }
    }
    let count = ((label.hours * 60 + label.minutes) * 60 + label.seconds) * per_second + label.frame;
    let dropped = drop.unwrap_or(label.separator != ':');
    if !dropped {
        return Ok(count);
    }
    if !is_drop_rate(rate) {
        return Err(format!("{} is drop-frame, which exists only at 29.97 and 59.94 fps", py::repr_str(text)));
    }
    let skip = per_second / 15;
    if label.seconds == 0 && label.frame < skip && label.minutes % 10 != 0 {
        return Err(format!("{} names a frame number drop-frame timecode skips", py::repr_str(text)));
    }
    let total_minutes = label.hours * 60 + label.minutes;
    Ok(count - skip * (total_minutes - total_minutes / 10))
}

/// The SMPTE label of frame `frames` from 00:00:00:00 (refuses negative counts and labels at
/// or past 24 hours).
pub fn frames_timecode(frames: i64, rate: &Q, drop: bool) -> Result<String, String> {
    if frames < 0 {
        return Err(format!("frame {frames} is before 00:00:00:00"));
    }
    let per_second = nominal(rate)?;
    if drop && !is_drop_rate(rate) {
        return Err("drop-frame exists only at 29.97 and 59.94 fps".into());
    }
    if frames > i64::MAX / 4 {
        return Err("timecode passes 23:59:59:xx".into());
    }
    let mut frames = frames;
    let mut separator = ':';
    if drop {
        let skip = per_second / 15;
        let block = 600 * per_second - 9 * skip;
        let (tens, rest) = (frames.div_euclid(block), frames.rem_euclid(block));
        frames += 9 * skip * tens;
        if rest > skip {
            frames += skip * ((rest - skip) / (60 * per_second - skip));
        }
        separator = ';';
    }
    let (seconds, frame) = (frames / per_second, frames % per_second);
    if seconds >= DAY_SECONDS {
        return Err("timecode passes 23:59:59:xx".into());
    }
    Ok(format!("{:02}:{:02}:{:02}{separator}{frame:02}", seconds / 3600, seconds / 60 % 60, seconds % 60))
}

/// [`frames_timecode`] of a big frame count.
pub fn frames_timecode_big(frames: &BigInt, rate: &Q, drop: bool) -> Result<String, String> {
    if frames.is_negative() {
        return Err(format!("frame {frames} is before 00:00:00:00"));
    }
    match frames.to_i64() {
        Some(f) => frames_timecode(f, rate, drop),
        None => {
            nominal(rate)?;
            if drop && !is_drop_rate(rate) {
                return Err("drop-frame exists only at 29.97 and 59.94 fps".into());
            }
            Err("timecode passes 23:59:59:xx".into())
        }
    }
}

/// Nearest whole frame (halves to even) for float seconds, read as `Fraction(repr(x))`.
pub fn seconds_frames(seconds: f64, rate: &Q) -> BigInt {
    let value = ratio::from_repr(seconds).unwrap_or_default();
    ratio::round_half_even(&(value * rate))
}

/// Nearest whole frame (halves to even) for exact seconds.
pub fn seconds_frames_q(seconds: &Q, rate: &Q) -> BigInt {
    ratio::round_half_even(&(seconds * rate))
}

/// An exact FCPXML time: on `rate`'s grid over the frame duration's denominator
/// (`24024/24000s`), whole seconds as `Ns`. Negative times are refused.
pub fn fcpxml_time(seconds: &Q, rate: Option<&Q>) -> Result<String, String> {
    if seconds.is_negative() {
        return Err(format!("FCPXML time {} is negative", ratio::text(seconds)));
    }
    if seconds.denom().is_one() {
        return Ok(format!("{}s", seconds.numer()));
    }
    if let Some(rate) = rate {
        let step = Q::one() / rate;
        let frames = seconds / &step;
        if frames.denom().is_one() {
            return Ok(format!("{}/{}s", frames.numer() * step.numer(), step.denom()));
        }
    }
    Ok(format!("{}/{}s", seconds.numer(), seconds.denom()))
}

/// `N/Ds` or `Ns` as exact seconds; decimals and huge numbers are refused.
pub fn parse_fcpxml_time(value: &str) -> Result<Q, String> {
    let bad = || format!("{} is not an FCPXML rational time such as 1001/24000s", py::repr_str(value));
    let text = py::strip(value);
    let body = text.strip_suffix('s').ok_or_else(bad)?;
    let (negative, body) = match body.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, body),
    };
    let (num, den) = match body.split_once('/') {
        Some((n, d)) => (n, Some(d)),
        None => (body, None),
    };
    let valid_num = num == "0"
        || (!num.is_empty() && num.len() <= 19 && !num.starts_with('0') && num.bytes().all(|b| b.is_ascii_digit()));
    if !valid_num {
        return Err(bad());
    }
    let mut result = Q::from_integer(num.parse::<BigInt>().map_err(|_| bad())?);
    if let Some(den) = den {
        let valid =
            !den.is_empty() && den.len() <= 10 && !den.starts_with('0') && den.bytes().all(|b| b.is_ascii_digit());
        if !valid {
            return Err(bad());
        }
        result /= Q::from_integer(den.parse::<BigInt>().map_err(|_| bad())?);
    }
    Ok(if negative { -result } else { result })
}

/// Frame `frames` (a timecode at `from_rate`) as the same label read at `to_rate`: hours,
/// minutes and seconds kept, the frame digits scaled.
pub fn convert_label(frames: i64, from_rate: &Q, from_drop: bool, to_rate: &Q, to_drop: bool) -> Result<i64, String> {
    if from_rate == to_rate && from_drop == to_drop {
        return Ok(frames);
    }
    let label = frames_timecode(frames, from_rate, from_drop)?;
    let parts: Vec<i64> = label.split([':', ';']).map(|p| p.parse().unwrap_or(0)).collect();
    let (hours, minutes, seconds, frame) = (parts[0], parts[1], parts[2], parts[3]);
    let top = nominal(to_rate)?;
    let scaled = ratio::round_half_even(&qr(frame * top, nominal(from_rate)?)).to_i64().unwrap_or(0);
    let mut frame = (top - 1).min(scaled);
    if to_drop {
        let skip = top / 15;
        if seconds == 0 && frame < skip && minutes % 10 != 0 {
            frame = skip;
        }
    }
    let separator = if to_drop { ';' } else { ':' };
    timecode_frames(&format!("{hours:02}:{minutes:02}:{seconds:02}{separator}{frame:02}"), to_rate, Some(to_drop))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_frame_round_trips() {
        let df = qr(30000, 1001);
        for frames in [0, 1799, 1800, 17982, 17983, 107892, 2589407] {
            let label = frames_timecode(frames, &df, true).unwrap();
            assert_eq!(timecode_frames(&label, &df, None).unwrap(), frames, "{label}");
        }
        assert_eq!(frames_timecode(1800, &df, true).unwrap(), "00:01:00;02");
        assert!(timecode_frames("00:01:00;00", &df, None).is_err());
    }

    #[test]
    fn rates_snap() {
        assert_eq!(snap_value(&Value::String("2953125/98536".into())), Some(qr(30000, 1001)));
        assert_eq!(snap_value(&serde_json::json!(29.97)), Some(qr(30000, 1001)));
        assert_eq!(snap_value(&serde_json::json!(12.5)), None);
        assert_eq!(sequence_rate(&serde_json::json!(12)).unwrap(), q(12));
        assert!(sequence_rate(&serde_json::json!(12.5)).unwrap_err().contains("12.5"));
    }

    #[test]
    fn fcpxml_times() {
        let r = qr(24000, 1001);
        assert_eq!(fcpxml_time(&qr(1001, 24000), Some(&r)).unwrap(), "1001/24000s");
        assert_eq!(fcpxml_time(&qr(2002, 24000), Some(&r)).unwrap(), "2002/24000s");
        assert_eq!(fcpxml_time(&q(3600), Some(&r)).unwrap(), "3600s");
        assert_eq!(parse_fcpxml_time("1001/24000s").unwrap(), qr(1001, 24000));
        assert!(parse_fcpxml_time("0.5s").is_err());
        assert!(parse_fcpxml_time("01s").is_err());
    }
}
