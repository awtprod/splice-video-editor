//! Changing one fade of a clip whose fades run on a clock (`fadeClock`): after a camera cut both
//! pieces hold the whole clip's fades and the clock says where in them each piece plays. The
//! fade that is set belongs to the piece; the other one goes on sounding as it did.

use super::scale;
use crate::error::{Code, Result, fail};
use crate::schema::{Clip, Clock, Keyframe};
use crate::time::Time;

/// A clip's fades in its own time, forwards: the fade in's level is `(origin + t) / fade_in`,
/// the fade out's `(length - origin - t) / fade_out`, each held to 0-1 (none at a zero length).
struct Clocked {
    origin: Time,
    length: Time,
    fade_in: Time,
    fade_out: Time,
}

fn clocked(c: &Clip, clock: &Clock) -> Clocked {
    let fade = |t: Option<Time>| t.unwrap_or(Time::ZERO).clamp_to(Time::ZERO, clock.duration);
    let (fade_in, fade_out) = (fade(c.fade_in), fade(c.fade_out));
    if clock.rate == 1.0 {
        return Clocked { origin: clock.origin, length: clock.duration, fade_in, fade_out };
    }
    let s = 1.0 / clock.rate.abs();
    let length = scale(clock.duration, s);
    let origin = scale(clock.origin, s);
    if clock.rate > 0.0 {
        Clocked { origin, length, fade_in: scale(fade_in, s), fade_out: scale(fade_out, s) }
    } else {
        // Backwards, the fade out is the one heard first.
        Clocked { origin: length - origin, length, fade_in: scale(fade_out, s), fade_out: scale(fade_in, s) }
    }
}

/// `line(t) / fade` (0-1) over the clip as volume keys: the kept fade's level on a piece that
/// lies inside it, which no fade of the piece itself can hold.
fn as_volume_keys(c: &mut Clip, line: impl Fn(Time) -> Time, fade: Time) -> Result<()> {
    let keys = c.keyframes.get_or_insert_default();
    if keys.get("volume").is_some_and(|k| !k.is_empty()) {
        return fail(
            Code::Refused,
            "This clip's other fade runs on across a camera cut, and its volume is keyed: remove the volume keys first.",
        );
    }
    let gain = c.volume.unwrap_or(100.0);
    let level = |t: Time| line(t).as_secs_f64() / fade.as_secs_f64();
    let (first, last) = (level(Time::ZERO), level(c.duration));
    let mut times = vec![Time::ZERO, c.duration];
    // Where the line passes silence and full level.
    for edge in [0.0, 1.0] {
        let at = (edge - first) / (last - first);
        if at > 0.0 && at < 1.0 {
            times.push(scale(c.duration, at));
        }
    }
    times.sort();
    times.dedup();
    let points = times.into_iter().map(|time| Keyframe {
        time,
        value: gain * level(time).clamp(0.0, 1.0),
        interp: None,
        in_handle: None,
        out_handle: None,
        ease: None,
        extra: Default::default(),
    });
    keys.insert("volume".into(), points.collect());
    Ok(())
}

/// Sets the fade in, the fade out or both (zero: none), from the clip's own start and end.
pub(super) fn set_fades(c: &mut Clip, fade_in: Option<Time>, fade_out: Option<Time>) -> Result<()> {
    let some = |t: Time| (t != Time::ZERO).then_some(t);
    let clock = c.fade_clock.take();
    let (Some(clock), true) = (clock, fade_in.is_some() != fade_out.is_some()) else {
        if let Some(t) = fade_in {
            c.fade_in = some(t);
        }
        if let Some(t) = fade_out {
            c.fade_out = some(t);
        }
        return Ok(());
    };
    let was = clocked(c, &clock);
    let end = was.origin + c.duration;
    let (new_in, new_out, origin, length, kept);
    if let Some(t) = fade_out {
        // The fade in stays where it was, unless the clip starts after it.
        kept = if was.origin < was.fade_in { was.fade_in } else { Time::ZERO };
        (new_in, new_out, origin, length) = (kept, t, was.origin, if t == Time::ZERO { end.max(kept) } else { end });
    } else {
        let t = fade_in.expect("one of the two is set");
        // The fade out stays where it was, unless the clip ends before it.
        kept = if was.length - end < was.fade_out { was.fade_out } else { Time::ZERO };
        // With no fade in, the clock may start anywhere: where the whole fade out has room.
        let origin_ = if t == Time::ZERO { (kept - (was.length - was.origin)).max(Time::ZERO) } else { Time::ZERO };
        (new_in, new_out, origin, length) = (t, kept, origin_, was.length - was.origin + origin_);
    }
    (c.fade_in, c.fade_out) = (some(new_in), some(new_out));
    if kept == Time::ZERO {
        return Ok(());
    }
    if length >= new_in.max(new_out).max(Time::MILLISECOND) {
        // From the clip's start to its end the clip's own fades are the same thing.
        let own = origin == Time::ZERO && length == c.duration;
        c.fade_clock = (!own).then_some(Clock { origin, rate: 1.0, duration: length, extra: clock.extra });
    } else if fade_out.is_some() {
        c.fade_in = None;
        as_volume_keys(c, |t| was.origin + t, kept)?;
    } else {
        c.fade_out = None;
        as_volume_keys(c, |t| was.length - was.origin - t, kept)?;
    }
    Ok(())
}
