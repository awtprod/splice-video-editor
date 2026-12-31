//! SMPTE timecode: drop-frame (DF) and non-drop (NDF) labels, typed entry, sequence start
//! timecodes and the 24-hour wrap.
//!
//! Ported from `engine.js` (`labelCount`, `frameOfLabel`, `framesToTimecode`, `typedFields`,
//! `fieldsToFrames`, `normalizeTimecodeSettings`) and `interchange/timecode.py`
//! (`timecode_frames`, `frames_timecode`). Frame counts are integers throughout; nothing here
//! uses floats. Error messages are the reference's, word for word.
//!
//! Drop-frame timecode exists only at 29.97 and 59.94 fps. It skips labels `;00` and `;01`
//! (`;00`-`;03` at 59.94) at the start of every minute except each tenth, so an hour of labels is
//! 107,892 frames at 29.97.

use std::fmt;

use crate::time::{FrameRate, Time};

/// Seconds in a day: timecode runs from 00:00:00:00 to 23:59:59:xx.
pub const DAY_SECONDS: i64 = 86_400;

/// Why a timecode was refused. The message is the reference's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimecodeError(pub String);
impl fmt::Display for TimecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for TimecodeError {}

fn err<T>(message: impl Into<String>) -> Result<T, TimecodeError> {
    Err(TimecodeError(message.into()))
}

/// Labels skipped at the start of each dropping minute: 2 at 29.97, 4 at 59.94.
fn dropped_per_minute(rate: FrameRate) -> i64 {
    rate.nominal() as i64 / 15
}

/// The position of frame `frames`'s label in an unbroken count of nominal-rate labels. With
/// drop-frame the count runs ahead of the frame number (`labelCount`).
pub fn label_count(frames: i64, rate: FrameRate, drop_frame: bool) -> i64 {
    let nominal = rate.nominal() as i64;
    let mut count = frames.max(0);
    if drop_frame {
        let dropped = nominal / 15;
        let per_ten = nominal * 600 - dropped * 9;
        let per_minute = nominal * 60 - dropped;
        let tens = count / per_ten;
        let rest = count % per_ten;
        let added = dropped * 9 * tens + if rest > dropped { dropped * ((rest - dropped) / per_minute) } else { 0 };
        count = count.saturating_add(added);
    }
    count
}

/// The frame that carries label count `count`; a label drop-frame skips gives the next frame
/// that exists (`frameOfLabel`).
pub fn frame_of_label(count: i64, rate: FrameRate, drop_frame: bool) -> i64 {
    if !drop_frame {
        return count;
    }
    let nominal = rate.nominal() as i64;
    let dropped = nominal / 15;
    let total_minutes = count / (nominal * 60);
    let within = count % (nominal * 60);
    let skipped = if total_minutes % 10 != 0 && within < dropped { dropped - within } else { 0 };
    count + skipped - dropped * (total_minutes - total_minutes / 10)
}

/// Hours, minutes, seconds and frames of a frame's label. Hours are not wrapped.
pub fn fields(frames: i64, rate: FrameRate, drop_frame: bool) -> [i64; 4] {
    let nominal = rate.nominal() as i64;
    let count = label_count(frames, rate, drop_frame);
    let whole = count / nominal;
    [whole / 3600, whole / 60 % 60, whole % 60, count % nominal]
}

/// The label of frame `frames` counted from 00:00:00:00: `HH:MM:SS:FF`, or `HH:MM:SS;FF` for
/// drop-frame (`framesToTimecode`). Negative frames show as 00:00:00:00, as in the reference.
pub fn format(frames: i64, rate: FrameRate, drop_frame: bool) -> String {
    let f = fields(frames, rate, drop_frame);
    format!("{:02}:{:02}:{:02}{}{:02}", f[0], f[1], f[2], if drop_frame { ';' } else { ':' }, f[3])
}

/// Frames in 24 hours of labels: 2,073,600 at 23.976 or 24, 2,589,408 at 29.97 DF.
pub fn day_frames(rate: FrameRate, drop_frame: bool) -> i64 {
    let nominal = rate.nominal() as i64;
    let labels = nominal * DAY_SECONDS;
    if drop_frame { labels - dropped_per_minute(rate) * (24 * 60 - 24 * 6) } else { labels }
}

/// `frames` wrapped into one day of timecode (a start past 23:59:59 continues from 00:00:00).
pub fn wrap_day(frames: i64, rate: FrameRate, drop_frame: bool) -> i64 {
    frames.rem_euclid(day_frames(rate, drop_frame))
}

/// The label of frame `frames`, wrapped at 24 hours.
pub fn format_wrapped(frames: i64, rate: FrameRate, drop_frame: bool) -> String {
    format(wrap_day(frames, rate, drop_frame), rate, drop_frame)
}

/// The reference's label text for typed fields (`framesToLabel`).
fn fields_label(fields: [i64; 4], drop_frame: bool) -> String {
    format!("{:02}:{:02}:{:02}{}{:02}", fields[0], fields[1], fields[2], if drop_frame { ';' } else { ':' }, fields[3])
}

fn all_pairs(parts: &[&str]) -> bool {
    parts.iter().all(|p| (1..=2).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Typed timecode as fields from hours down to frames; only the fields typed are returned
/// (`typedFields`). With `:` or `;` the text is split into fields (`.` separates too). Without
/// them, digits fill pairs from the right and each `.` stands for `00`: `"2."` is 2 seconds,
/// `"1.."` is 1 minute and `"1000"` is 10 seconds.
pub fn typed_fields(text: &str) -> Result<Vec<i64>, TimecodeError> {
    const SUCH_AS: &str = "Type a timecode such as 01:00:10:00.";
    let value: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if value.is_empty() || !value.chars().all(|c| c.is_ascii_digit() || matches!(c, ':' | ';' | '.')) {
        return err(SUCH_AS);
    }
    let dotted: Vec<&str> = value.split('.').collect();
    let parts: Vec<String> = if value.contains([':', ';']) {
        value.split([':', ';', '.']).map(str::to_owned).collect()
    } else if value.replace('.', "00").len() > 8 && dotted.len() <= 4 && all_pairs(&dotted) {
        dotted.iter().map(|s| s.to_string()).collect()
    } else {
        let digits = value.replace('.', "00");
        if digits.len() > 8 {
            return err("Type at most eight digits: hours, minutes, seconds and frames.");
        }
        let mut parts = Vec::new();
        let bytes = digits.as_bytes();
        let mut end = bytes.len();
        while end > 0 {
            let start = end.saturating_sub(2);
            parts.insert(0, digits[start..end].to_owned());
            end = start;
        }
        parts
    };
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    if parts.len() > 4 || !all_pairs(&refs) {
        return err(SUCH_AS);
    }
    Ok(parts.iter().map(|p| p.parse().expect("digits")).collect())
}

/// Typed fields padded on the left with zeros to `[hours, minutes, seconds, frames]`.
pub fn timecode_fields(text: &str) -> Result<[i64; 4], TimecodeError> {
    let typed = typed_fields(text)?;
    let mut out = [0; 4];
    out[4 - typed.len()..].copy_from_slice(&typed);
    Ok(out)
}

/// JavaScript's `Number(fps.toFixed(3))` as text: `29.97`, `25`, `23.976`.
fn rate_label(fps: f64) -> String {
    let fixed = format!("{fps:.3}");
    let trimmed = fixed.trim_end_matches('0').trim_end_matches('.');
    trimmed.to_owned()
}

/// The frame count of `[hours, minutes, seconds, frames]` (`fieldsToFrames`). Refuses fields out
/// of range and labels drop-frame skips, with the reference's messages.
pub fn fields_to_frames(fields: [i64; 4], rate: FrameRate, drop_frame: bool) -> Result<i64, TimecodeError> {
    let [hours, minutes, seconds, frames] = fields;
    let nominal = rate.nominal() as i64;
    if frames >= nominal || minutes > 59 || seconds > 59 || hours > 23 {
        return err(format!("That timecode is out of range for {} fps.", rate_label(rate.as_f64())));
    }
    let dropped = nominal / 15;
    if drop_frame && seconds == 0 && frames < dropped && minutes % 10 != 0 {
        return err(format!(
            "{} does not exist in drop-frame timecode; that minute starts at {}.",
            fields_label(fields, true),
            fields_label([hours, minutes, 0, dropped], true)
        ));
    }
    let total_minutes = hours * 60 + minutes;
    let mut count = (total_minutes * 60 + seconds) * nominal + frames;
    if drop_frame {
        count -= dropped * (total_minutes - total_minutes / 10);
    }
    Ok(count)
}

/// Typed timecode text as a frame count (`timecodeToFrames`).
pub fn parse(text: &str, rate: FrameRate, drop_frame: bool) -> Result<i64, TimecodeError> {
    fields_to_frames(timecode_fields(text)?, rate, drop_frame)
}

/// A typed duration (`Editor.parseDuration`), as whole frames: a plain number is frames (`"12"`,
/// `"12f"`, `"12 frames"`), anything with `:` or `;` a duration timecode (`"1:05"` is one second
/// and five frames). Hours are not limited.
pub fn parse_duration(text: &str, rate: FrameRate) -> Result<i64, TimecodeError> {
    let value = text.trim().to_lowercase();
    let digits: String = value.chars().take_while(char::is_ascii_digit).collect();
    let rest = value[digits.len()..].trim_start();
    if (1..=7).contains(&digits.len()) && ["", "f", "fr", "frame", "frames"].contains(&rest) {
        return Ok(digits.parse().expect("digits"));
    }
    if !value.contains([':', ';']) {
        return err("Type a duration in frames (12) or as timecode (00:00:01:05).");
    }
    let [hours, minutes, seconds, frames] = timecode_fields(&value)?;
    let nominal = rate.nominal() as i64;
    if frames >= nominal || minutes > 59 || seconds > 59 {
        return err(format!("That duration is out of range for {} fps.", rate_label(rate.as_f64())));
    }
    Ok(((hours * 60 + minutes) * 60 + seconds) * nominal + frames)
}

/// A strict `HH:MM:SS:FF` label as interchange files write it (`interchange/timecode.py`
/// `timecode_frames`): `;`, `.` or `,` before the frames means drop-frame unless `drop` forces
/// one reading.
pub fn parse_smpte(text: &str, rate: FrameRate, drop: Option<bool>) -> Result<i64, TimecodeError> {
    let t = text.trim();
    let b = t.as_bytes();
    let shape = (b.len() == 11 || b.len() == 12)
        && b[2] == b':'
        && b[5] == b':'
        && matches!(b[8], b':' | b';' | b'.' | b',')
        && [0, 1, 3, 4, 6, 7].iter().all(|&i| b[i].is_ascii_digit())
        && b[9..].iter().all(u8::is_ascii_digit);
    if !shape {
        return err(format!("{text:?} is not a HH:MM:SS:FF timecode"));
    }
    let num = |r: std::ops::Range<usize>| t[r].parse::<i64>().expect("digits");
    let (hours, minutes, seconds, frame) = (num(0..2), num(3..5), num(6..8), num(9..b.len()));
    let per_second = rate.nominal() as i64;
    for (value, limit, unit) in
        [(hours, 24, "hour"), (minutes, 60, "minute"), (seconds, 60, "second"), (frame, per_second, "frame")]
    {
        if value >= limit {
            return err(format!("{text:?} has {unit} {value}; the limit is {}", limit - 1));
        }
    }
    let count = ((hours * 60 + minutes) * 60 + seconds) * per_second + frame;
    let dropped = drop.unwrap_or(b[8] != b':');
    if !dropped {
        return Ok(count);
    }
    if !rate.is_drop_frame_rate() {
        return err(format!("{text:?} is drop-frame, which exists only at 29.97 and 59.94 fps"));
    }
    let skip = per_second / 15;
    if seconds == 0 && frame < skip && minutes % 10 != 0 {
        return err(format!("{text:?} names a frame number drop-frame timecode skips"));
    }
    let total = hours * 60 + minutes;
    Ok(count - skip * (total - total / 10))
}

/// The strict inverse of [`parse_smpte`] (`frames_timecode`): refuses negative counts and labels
/// at or past 24 hours.
pub fn format_smpte(frames: i64, rate: FrameRate, drop: bool) -> Result<String, TimecodeError> {
    if frames < 0 {
        return err(format!("frame {frames} is before 00:00:00:00"));
    }
    if drop && !rate.is_drop_frame_rate() {
        return err("drop-frame exists only at 29.97 and 59.94 fps");
    }
    let f = fields(frames, rate, drop);
    if f[0] >= 24 {
        return err("timecode passes 23:59:59:xx");
    }
    Ok(format(frames, rate, drop))
}

/// The default start of a new sequence: 01:00:00:00 (107,892 frames at 29.97 DF).
pub fn default_start(rate: FrameRate, drop_frame: bool) -> i64 {
    parse("01:00:00:00", rate, drop_frame).expect("01:00:00:00 exists at every rate")
}

/// The timecode settings of a sequence: its start (a frame count at the sequence rate) and
/// whether its labels are drop-frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequenceTimecode {
    /// The sequence rate.
    pub rate: FrameRate,
    /// Frames from 00:00:00:00 to the sequence's first frame.
    pub start: i64,
    /// Drop-frame labels (only ever true at 29.97 and 59.94).
    pub drop_frame: bool,
}

impl SequenceTimecode {
    /// The label of a sequence time (`Editor.sequenceTimecode`): the start plus the nearest frame.
    pub fn label(&self, t: Time) -> String {
        format(self.rate.frame_round(t) + self.start, self.rate, self.drop_frame)
    }
    /// The label of a sequence time, wrapped at 24 hours.
    pub fn label_wrapped(&self, t: Time) -> String {
        format_wrapped(self.rate.frame_round(t) + self.start, self.rate, self.drop_frame)
    }
    /// A typed position (`Editor.parseSequenceTimecode`): `+`/`-` moves relative to `base`
    /// (the playhead); an absolute entry with fewer than four fields replaces the playhead's
    /// label from the right. Returns a time on the frame grid.
    pub fn parse_position(&self, text: &str, base: Time) -> Result<Time, TimecodeError> {
        let value = text.trim();
        if let Some(sign) = value.chars().next().filter(|c| *c == '+' || *c == '-') {
            let [h, m, s, f] = timecode_fields(&value[1..])?;
            let offset = ((h * 60 + m) * 60 + s) * self.rate.nominal() as i64 + f;
            let relative = if sign == '-' { -offset } else { offset };
            return Ok(self.rate.frames(self.rate.frame_round(base) + relative));
        }
        let typed = typed_fields(value)?;
        let current = fields(self.rate.frame_round(base) + self.start, self.rate, self.drop_frame);
        let mut all = [0; 4];
        all[..4 - typed.len()].copy_from_slice(&current[..4 - typed.len()]);
        all[4 - typed.len()..].copy_from_slice(&typed);
        let frames = fields_to_frames(all, self.rate, self.drop_frame)? - self.start;
        if frames < 0 {
            return err("That timecode is before the sequence start.");
        }
        Ok(self.rate.frames(frames))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R2997: FrameRate = FrameRate::FPS_29_97;
    const R5994: FrameRate = FrameRate::FPS_59_94;

    #[test]
    fn drop_frame_labels() {
        assert_eq!(format(1799, R2997, true), "00:00:59;29");
        assert_eq!(format(1800, R2997, true), "00:01:00;02");
        assert_eq!(format(17982, R2997, true), "00:10:00;00");
        assert_eq!(format(107_892, R2997, true), "01:00:00;00");
        assert_eq!(format(3600, R5994, true), "00:01:00;04");
        assert_eq!(format(1800, R2997, false), "00:01:00:00");
        assert_eq!(default_start(R2997, true), 107_892);
        assert_eq!(default_start(FrameRate::whole(24).unwrap(), false), 86_400);
    }

    #[test]
    fn every_drop_frame_label_round_trips_for_a_day() {
        for rate in [R2997, R5994] {
            let day = day_frames(rate, true);
            for frame in (0..day).step_by(997).chain(day - 3..day) {
                let label = format(frame, rate, true);
                assert_eq!(parse(&label, rate, true).unwrap(), frame, "{label}");
                assert_eq!(parse_smpte(&label, rate, None).unwrap(), frame, "{label}");
                assert_eq!(frame_of_label(label_count(frame, rate, true), rate, true), frame);
            }
            assert_eq!(format(day - 1, rate, true), format!("23:59:59;{}", rate.nominal() - 1));
            assert_eq!(format_wrapped(day, rate, true), "00:00:00;00");
            assert!(format_smpte(day, rate, true).is_err());
        }
        assert_eq!(day_frames(R2997, true), 2_589_408);
    }

    #[test]
    fn skipped_labels_are_refused_with_the_reference_message() {
        assert_eq!(
            parse("00:01:00;00", R2997, true).unwrap_err().0,
            "00:01:00;00 does not exist in drop-frame timecode; that minute starts at 00:01:00;02."
        );
        assert!(parse("00:10:00;00", R2997, true).is_ok());
        assert_eq!(parse("00:00:00:30", R2997, false).unwrap_err().0, "That timecode is out of range for 29.97 fps.");
        assert_eq!(
            parse("00:00:00:24", FrameRate::FPS_23_976, false).unwrap_err().0,
            "That timecode is out of range for 23.976 fps."
        );
    }

    #[test]
    fn typed_entry() {
        assert_eq!(typed_fields("2.").unwrap(), vec![2, 0]);
        assert_eq!(typed_fields("1..").unwrap(), vec![1, 0, 0]);
        assert_eq!(typed_fields("1000").unwrap(), vec![10, 0]);
        assert_eq!(typed_fields("01.00.01.00").unwrap(), vec![1, 0, 1, 0]);
        assert_eq!(typed_fields("1:2;3.4").unwrap(), vec![1, 2, 3, 4]);
        assert!(typed_fields("x").is_err());
        assert_eq!(
            typed_fields("123456789").unwrap_err().0,
            "Type at most eight digits: hours, minutes, seconds and frames."
        );
        let tc = SequenceTimecode { rate: FrameRate::whole(25).unwrap(), start: 90_000, drop_frame: false };
        let base = tc.rate.frames(5 * 25 + 12);
        assert_eq!(tc.label(base), "01:00:05:12");
        assert_eq!(tc.parse_position("1000", base).unwrap(), tc.rate.frames(250));
        assert_eq!(tc.parse_position("2.", base).unwrap(), tc.rate.frames(50));
        assert_eq!(tc.parse_position("+10", base).unwrap(), tc.rate.frames(5 * 25 + 22));
        assert_eq!(
            tc.parse_position("00:59:00:00", base).unwrap_err().0,
            "That timecode is before the sequence start."
        );
    }

    #[test]
    fn typed_durations() {
        let r = FrameRate::whole(25).unwrap();
        assert_eq!(parse_duration("12", r).unwrap(), 12);
        assert_eq!(parse_duration(" 12 Frames ", r).unwrap(), 12);
        assert_eq!(parse_duration("1:05", r).unwrap(), 30);
        assert_eq!(parse_duration("00:00:01:05", r).unwrap(), 30);
        assert_eq!(
            parse_duration("1.5", r).unwrap_err().0,
            "Type a duration in frames (12) or as timecode (00:00:01:05)."
        );
        assert_eq!(parse_duration("0:25", r).unwrap_err().0, "That duration is out of range for 25 fps.");
    }

    #[test]
    fn strict_interchange_labels() {
        assert_eq!(parse_smpte("01:00:00:00", FrameRate::FPS_23_976, None).unwrap(), 86_400);
        assert!(parse_smpte("01:00:00;00", FrameRate::whole(25).unwrap(), None).is_err());
        assert_eq!(
            parse_smpte("00:00:00:25", FrameRate::whole(25).unwrap(), None).unwrap_err().0,
            "\"00:00:00:25\" has frame 25; the limit is 24"
        );
        assert_eq!(format_smpte(86_400, FrameRate::FPS_23_976, false).unwrap(), "01:00:00:00");
    }
}
