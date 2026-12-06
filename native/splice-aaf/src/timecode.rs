//! Exact frame rates and SMPTE timecode as the reference's interchange computes them
//! (`interchange/timecode.py`): standard rates snapped within 0.1 %, drop-frame at 29.97 and
//! 59.94 only, labels below 24 hours. Messages are the reference's.

use crate::q::Q;

const STANDARD: [(i128, i128); 10] =
    [(24000, 1001), (24, 1), (25, 1), (30000, 1001), (30, 1), (48000, 1001), (48, 1), (50, 1), (60000, 1001), (60, 1)];
const DAY_SECONDS: i128 = 86400;

pub fn is_drop_rate(rate: Q) -> bool {
    rate == Q::new(30000, 1001) || rate == Q::new(60000, 1001)
}

/// A rate from JSON: `"24000/1001"`, `"23.976"` or a number; `None` when absent or not in (0, 1000].
pub fn parse_rate(value: &serde_json::Value) -> Option<Q> {
    let rate = match value {
        serde_json::Value::Number(n) => Q::from_f64(n.as_f64()?),
        serde_json::Value::String(s) => parse_rate_text(s)?,
        _ => return None,
    };
    (rate > Q::ZERO && rate <= Q::int(1000)).then_some(rate)
}

pub fn parse_rate_text(text: &str) -> Option<Q> {
    let text = text.trim();
    if text.is_empty() || text.len() > 32 {
        return None;
    }
    let rate = if let Some((n, d)) = text.split_once('/') {
        let n: i128 = n.trim().parse().ok()?;
        let d: i128 = d.trim().parse().ok()?;
        if d == 0 {
            return None;
        }
        Q::new(n, d)
    } else {
        let v: f64 = text.parse().ok()?;
        if !v.is_finite() {
            return None;
        }
        // Fraction("23.976") is the decimal itself
        Q::from_f64(v)
    };
    (rate > Q::ZERO && rate <= Q::int(1000)).then_some(rate)
}

pub fn snap(rate: Q) -> Option<Q> {
    let nearest = STANDARD
        .iter()
        .map(|&(n, d)| Q::new(n, d))
        .min_by(|a, b| rate.sub(*a).abs().cmp(&rate.sub(*b).abs()))
        .expect("standard rates");
    (rate.sub(nearest).abs() <= nearest.mul(Q::new(1, 1000))).then_some(nearest)
}

pub fn snap_rate(value: &serde_json::Value) -> Option<Q> {
    parse_rate(value).and_then(snap)
}

/// A timeline rate: a standard rate, or a whole number of frames per second (1-120).
pub fn sequence_rate(value: &serde_json::Value) -> Result<Q, String> {
    if let Some(s) = snap_rate(value) {
        return Ok(s);
    }
    if let Some(rate) = parse_rate(value) {
        let whole = rate.round_half_even();
        if rate.sub(Q::new(whole, 1)).abs() < Q::new(1, 10000) && (1..=120).contains(&whole) {
            return Ok(Q::new(whole, 1));
        }
    }
    Err(format!("Timeline rate {} is not a standard or whole frame rate", python_repr(value)))
}

fn python_repr(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => format!("'{s}'"),
        serde_json::Value::Null => "None".into(),
        other => other.to_string(),
    }
}

pub fn rate_text(rate: Q) -> String {
    if rate.denom() == 1 { rate.numer().to_string() } else { format!("{}/{}", rate.numer(), rate.denom()) }
}

/// Whole frames per timecode second: 24 for 23.976, 30 for 29.97.
pub fn nominal(rate: Q) -> i64 {
    rate.round_half_even().max(1) as i64
}

struct Label {
    hours: i64,
    minutes: i64,
    seconds: i64,
    frames: i64,
    drop_separator: bool,
}

fn parse_label(text: &str) -> Option<Label> {
    let t = text.trim().as_bytes();
    if !(t.len() == 11 || t.len() == 12) {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| -> Option<i64> {
        let s = std::str::from_utf8(t.get(r)?).ok()?;
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    };
    if t[2] != b':' || t[5] != b':' || !matches!(t[8], b':' | b';' | b'.' | b',') {
        return None;
    }
    Some(Label {
        hours: digits(0..2)?,
        minutes: digits(3..5)?,
        seconds: digits(6..8)?,
        frames: digits(9..t.len())?,
        drop_separator: t[8] != b':',
    })
}

pub fn is_drop_frame(text: &str) -> bool {
    parse_label(text).is_some_and(|l| l.drop_separator)
}

/// A SMPTE label as a frame count from 00:00:00:00 at `rate` (`drop` forces a reading).
pub fn timecode_frames(text: &str, rate: Q, drop: Option<bool>) -> Result<i64, String> {
    let Some(l) = parse_label(text) else { return Err(format!("'{text}' is not a HH:MM:SS:FF timecode")) };
    let per = nominal(rate);
    for (value, limit, unit) in
        [(l.hours, 24, "hour"), (l.minutes, 60, "minute"), (l.seconds, 60, "second"), (l.frames, per, "frame")]
    {
        if value >= limit {
            return Err(format!("'{text}' has {unit} {value}; the limit is {}", limit - 1));
        }
    }
    let count = ((l.hours * 60 + l.minutes) * 60 + l.seconds) * per + l.frames;
    if !drop.unwrap_or(l.drop_separator) {
        return Ok(count);
    }
    if !is_drop_rate(rate) {
        return Err(format!("'{text}' is drop-frame, which exists only at 29.97 and 59.94 fps"));
    }
    let skip = per / 15;
    if l.seconds == 0 && l.frames < skip && l.minutes % 10 != 0 {
        return Err(format!("'{text}' names a frame number drop-frame timecode skips"));
    }
    let total_minutes = l.hours * 60 + l.minutes;
    Ok(count - skip * (total_minutes - total_minutes / 10))
}

/// The SMPTE label of frame `frames` from 00:00:00:00 (the inverse of [`timecode_frames`]).
pub fn frames_timecode(frames: i64, rate: Q, drop: bool) -> Result<String, String> {
    if frames < 0 {
        return Err(format!("frame {frames} is before 00:00:00:00"));
    }
    let per = nominal(rate);
    let mut frames = frames;
    let mut separator = ':';
    if drop {
        if !is_drop_rate(rate) {
            return Err("drop-frame exists only at 29.97 and 59.94 fps".into());
        }
        let skip = per / 15;
        let (tens, rest) = (frames.div_euclid(600 * per - 9 * skip), frames.rem_euclid(600 * per - 9 * skip));
        frames += 9 * skip * tens;
        if rest > skip {
            frames += skip * ((rest - skip) / (60 * per - skip));
        }
        separator = ';';
    }
    let (seconds, frame) = (frames / per, frames % per);
    if seconds as i128 >= DAY_SECONDS {
        return Err("timecode passes 23:59:59:xx".into());
    }
    Ok(format!("{:02}:{:02}:{:02}{separator}{frame:02}", seconds / 3600, seconds / 60 % 60, seconds % 60))
}

/// Nearest whole frame (halves to even, as Python's `round`) for float seconds.
pub fn seconds_frames(seconds: f64, rate: Q) -> i64 {
    Q::from_f64(seconds).mul(rate).round_half_even() as i64
}

/// As [`seconds_frames`] for an exact time.
pub fn q_frames(seconds: Q, rate: Q) -> i64 {
    seconds.mul(rate).round_half_even() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        let df = Q::new(30000, 1001);
        assert_eq!(timecode_frames("01:00:00;00", df, None).unwrap(), 107892);
        assert_eq!(frames_timecode(107892, df, true).unwrap(), "01:00:00;00");
        assert_eq!(timecode_frames("10:00:00:00", Q::new(24000, 1001), None).unwrap(), 864000);
        assert!(timecode_frames("00:01:00;00", df, None).is_err());
        assert_eq!(timecode_frames("00:59:58;00", Q::new(60000, 1001), None).unwrap(), 215_664);
    }

    #[test]
    fn rates() {
        assert_eq!(sequence_rate(&serde_json::json!(23.976)).unwrap(), Q::new(24000, 1001));
        assert_eq!(sequence_rate(&serde_json::json!("24000/1001")).unwrap(), Q::new(24000, 1001));
        assert_eq!(sequence_rate(&serde_json::json!(12)).unwrap(), Q::int(12));
        assert!(sequence_rate(&serde_json::json!(12.5)).is_err());
        assert_eq!(seconds_frames(0.5, Q::int(25)), 12); // 12.5 -> 12 (half to even)
    }
}
