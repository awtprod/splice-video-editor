//! A clip's camera RAW settings: `rawSettings` of the clip over what the file recorded
//! (`rawDefaults` of its media item), and the edits of them.
//!
//! What a clip stores is what differs from its file: a value it does not name is the camera's. The
//! reference writes all of them and reads both the same.

use serde_json::Value;

use crate::ids::MediaId;
use crate::schema::{Clip, ClipKind, Media, RawSettings};

/// The field, beside the reference's, that says whether Splice turns the developed picture from the
/// curve and colour space it was asked for in into the sequence's (as an input colour does): `true`
/// or `false` in a clip's settings or in what an import wrote for the file. Absent, the engine does
/// what it did before there was a choice (Blackmagic's Film Gen 5 only).
pub const TRANSFORM: &str = "spliceTransform";

/// Where an item keeps the proxy attached to it. It names two files: `of`, the item's original when it
/// was attached, and `path`, the film.
pub const ATTACHED: &str = "spliceAttachedProxy";

/// ISO's range (`raw-inspector.js`), and what a file that records none has.
pub const ISO: (f64, f64, f64) = (50.0, 102_400.0, 800.0);
/// Exposure's.
pub const EXPOSURE: (f64, f64, f64) = (-4.0, 4.0, 0.0);
/// The white balance's.
pub const KELVIN: (f64, f64, f64) = (2000.0, 15_000.0, 5600.0);
/// The tint's.
pub const TINT: (f64, f64, f64) = (-100.0, 100.0, 0.0);

/// One change of a clip's settings.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// The camera's own look, or this clip's values (which begin as the camera's).
    ByClip(bool),
    /// ISO.
    Iso(f64),
    /// Exposure, stops.
    Exposure(f64),
    /// White balance, kelvin.
    Kelvin(f64),
    /// Tint.
    Tint(f64),
    /// A white balance picked from the picture: temperature and tint.
    Neutral(f64, f64),
    /// The colour space it is developed into.
    ColorSpace(String),
    /// The curve it is developed into.
    Gamma(String),
    /// A pair, where the decoder has only certain ones.
    Colour(String, String),
    /// Highlight recovery.
    HighlightRecovery(bool),
    /// How finely the monitor develops: not a part of the look.
    Debayer(String),
    /// Whether the picture is turned into the sequence's colours ([`TRANSFORM`]).
    Transform(bool),
    /// Everything back to the camera's.
    Reset,
}

/// Whether an item is a camera RAW original.
pub fn is_raw(m: &Media) -> bool {
    m.raw == Some(true) && m.kind == crate::schema::MediaKind::Video
}

/// The item whose file a clip shows: of a multicam clip its angle's, of a subclip its original.
/// `find`: an item by its id.
pub fn shown<'a>(c: &Clip, find: impl Fn(&MediaId) -> Option<&'a Media>) -> Option<&'a Media> {
    let mut m = find(c.media_id.as_ref()?)?;
    if let Some(mc) = &m.multicam {
        let last = mc.angles.len().checked_sub(1)?;
        m = find(&mc.angles[c.multicam_angle.map_or(0, |i| i as usize).min(last)].media_id)?;
    }
    for _ in 0..64 {
        let Some(parent) = m.parent_media_id.as_ref().and_then(&find) else { break };
        m = parent;
    }
    Some(m)
}

/// The camera RAW original a clip shows (`None`: it is another kind of clip).
pub fn of_clip<'a>(c: &Clip, find: impl Fn(&MediaId) -> Option<&'a Media>) -> Option<&'a Media> {
    (c.kind == ClipKind::Video).then(|| shown(c, find)).flatten().filter(|m| is_raw(m))
}

/// What the file recorded, as far as it did.
pub fn recorded(m: &Media) -> RawSettings {
    let mut r: RawSettings =
        m.extra.get("rawDefaults").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
    let sane = |v: Option<f64>, (low, high, _): (f64, f64, f64)| v.filter(|v| (low..=high).contains(v));
    r.iso = sane(r.iso, ISO);
    r.exposure = sane(r.exposure, EXPOSURE);
    r.kelvin = sane(r.kelvin, KELVIN);
    r.tint = sane(r.tint, TINT);
    r
}

/// Whether the clip's own values are in use.
pub fn by_clip(s: Option<&RawSettings>) -> bool {
    s.is_some_and(|s| s.decode_using.as_deref() == Some("clip"))
}

fn transform(s: &RawSettings) -> Option<bool> {
    s.extra.get(TRANSFORM).and_then(Value::as_bool)
}

/// What clip or file say of [`TRANSFORM`] (the clip first).
pub fn transform_of(c: Option<&Clip>, m: &Media) -> Option<bool> {
    let own = c.and_then(|c| c.raw_settings.as_ref()).and_then(transform);
    own.or_else(|| m.extra.get("rawDefaults")?.get(TRANSFORM)?.as_bool())
}

/// The clip's settings to change: its own, or (while it has the camera's look) none but how it is
/// shown: the camera's values are what they begin with.
fn begun(c: &Clip) -> RawSettings {
    let s = c.raw_settings.clone().unwrap_or_default();
    if by_clip(Some(&s)) {
        return s;
    }
    RawSettings { iso: None, exposure: None, kelvin: None, tint: None, highlight_recovery: None, ..s }
}

/// Makes `change` to clip `c`, which shows `m`: touching a value makes the clip's own values those
/// in use. Out of range is the nearest in range.
pub fn change(c: &mut Clip, m: &Media, change: &Change) {
    let mut s = begun(c);
    let own = |s: &mut RawSettings| s.decode_using = Some("clip".into());
    // (To so many a unit; a value that is the file's but for that is the file's.)
    let r = recorded(m);
    let within = |v: f64, (low, high, none): (f64, f64, f64), steps: f64, file: Option<f64>| {
        let near = |v: f64| (v * steps).round() / steps;
        let (v, file) = (near(v.clamp(low, high)), file.unwrap_or(none));
        if v == near(file) { file } else { v }
    };
    let picked = |s: &mut RawSettings, on: bool| {
        s.extra.insert(TRANSFORM.into(), on.into());
    };
    match change {
        Change::Reset => {
            c.raw_settings = None;
            return;
        }
        Change::ByClip(true) => own(&mut s),
        // The look goes back to the camera's; how it is shown stays.
        Change::ByClip(false) => {
            let mut kept = RawSettings { debayer: s.debayer, debayer_quality: s.debayer_quality, ..Default::default() };
            kept.extra = s.extra;
            kept.extra.remove(TRANSFORM);
            s = kept;
        }
        Change::Iso(v) => {
            own(&mut s);
            s.iso = Some(within(*v, ISO, 1.0, r.iso));
        }
        Change::Exposure(v) => {
            own(&mut s);
            s.exposure = Some(within(*v, EXPOSURE, 100.0, r.exposure));
        }
        Change::Kelvin(v) => {
            own(&mut s);
            s.kelvin = Some(within(*v, KELVIN, 1.0, r.kelvin));
        }
        Change::Tint(v) => {
            own(&mut s);
            s.tint = Some(within(*v, TINT, 10.0, r.tint));
        }
        Change::Neutral(k, t) => {
            own(&mut s);
            s.kelvin = Some(within(*k, KELVIN, 1.0, r.kelvin));
            s.tint = Some(within(*t, TINT, 10.0, r.tint));
        }
        // What is picked here comes out right: it is turned into the sequence's colours, unless
        // that was switched off.
        Change::ColorSpace(_) | Change::Gamma(_) | Change::Colour(..) => {
            own(&mut s);
            if transform_of(Some(c), m).is_none() {
                picked(&mut s, true);
            }
            match change {
                Change::ColorSpace(v) => s.color_space = Some(v.clone()),
                Change::Gamma(v) => s.gamma = Some(v.clone()),
                Change::Colour(space, gamma) => {
                    (s.color_space, s.gamma) = (Some(space.clone()), Some(gamma.clone()));
                }
                _ => {}
            }
        }
        Change::HighlightRecovery(on) => {
            own(&mut s);
            s.highlight_recovery = Some(*on);
        }
        Change::Debayer(v) => {
            (s.debayer, s.debayer_quality) = (Some(v.clone()), None);
        }
        Change::Transform(on) => picked(&mut s, *on),
    }
    c.raw_settings = tidy(s, m);
}

/// `s` without what is the file's anyway (`None`: nothing is left).
fn tidy(mut s: RawSettings, m: &Media) -> Option<RawSettings> {
    let r = recorded(m);
    let own = by_clip(Some(&s));
    if !own {
        s.decode_using = None;
    }
    let drop = |v: &mut Option<f64>, file: Option<f64>, none: f64| {
        if *v == Some(file.unwrap_or(none)) {
            *v = None;
        }
    };
    drop(&mut s.iso, r.iso, ISO.2);
    drop(&mut s.exposure, r.exposure, EXPOSURE.2);
    drop(&mut s.kelvin, r.kelvin, KELVIN.2);
    drop(&mut s.tint, r.tint, TINT.2);
    if s.highlight_recovery == Some(r.highlight_recovery.unwrap_or(false)) {
        s.highlight_recovery = None;
    }
    if s.color_space.is_some() && s.color_space == r.color_space {
        s.color_space = None;
    }
    if s.gamma.is_some() && s.gamma == r.gamma {
        s.gamma = None;
    }
    let file = m.extra.get("rawDefaults").and_then(|d| d.get(TRANSFORM)).and_then(Value::as_bool);
    if transform(&s).is_some() && transform(&s) == file {
        s.extra.remove(TRANSFORM);
    }
    (s != RawSettings::default()).then_some(s)
}

/// Gives clip `to`, which shows `m`, the look of `from`, which shows `of`. Of another format come
/// the values only: a colour space, a curve and how they are shown are the camera's.
pub fn paste(to: &mut Clip, m: &Media, from: &Clip, of: &Media) {
    let format = |m: &Media| m.extra.get("rawFormat").and_then(Value::as_str).map(str::to_owned);
    let same = format(m) == format(of);
    let theirs = begun(from);
    let mine = begun(to);
    let r = recorded(of);
    let mut s = RawSettings { extra: mine.extra.clone(), ..Default::default() };
    if by_clip(Some(&theirs)) {
        s.decode_using = Some("clip".into());
        s.iso = theirs.iso.or(r.iso).or(Some(ISO.2));
        s.exposure = theirs.exposure.or(r.exposure).or(Some(EXPOSURE.2));
        s.kelvin = theirs.kelvin.or(r.kelvin).or(Some(KELVIN.2));
        s.tint = theirs.tint.or(r.tint).or(Some(TINT.2));
        s.highlight_recovery = Some(theirs.highlight_recovery.or(r.highlight_recovery).unwrap_or(false));
    }
    let (look, quality) = (if same { &theirs } else { &mine }, if same { &theirs } else { &mine });
    s.color_space = look.color_space.clone();
    s.gamma = look.gamma.clone();
    (s.debayer, s.debayer_quality) = (quality.debayer.clone(), quality.debayer_quality.clone());
    if same {
        match transform_of(Some(from), of) {
            Some(on) => s.extra.insert(TRANSFORM.into(), on.into()),
            None => s.extra.remove(TRANSFORM),
        };
    }
    to.raw_settings = tidy(s, m);
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn media(format: &str, recorded: Value) -> Media {
        serde_json::from_value(json!({"id": "m", "name": "m", "src": "m", "type": "video", "duration": "1",
            "raw": true, "rawFormat": format, "rawDefaults": recorded}))
        .unwrap()
    }

    fn clip(settings: Value) -> Clip {
        serde_json::from_value(json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": "0",
            "duration": "1", "in": "0", "rawSettings": settings}))
        .unwrap()
    }

    fn of(c: &Clip) -> Value {
        serde_json::to_value(&c.raw_settings).unwrap()
    }

    #[test]
    fn a_touched_value_makes_the_look_the_clips_and_the_rest_stays_the_cameras() {
        let m = media("cinemadng", json!({"iso": 1600, "kelvin": 4300, "tint": 7}));
        let mut c = clip(Value::Null);
        change(&mut c, &m, &Change::Exposure(0.5));
        assert_eq!(of(&c), json!({"decodeUsing": "clip", "exposure": 0.5}));
        change(&mut c, &m, &Change::Kelvin(99_000.0));
        assert_eq!(of(&c), json!({"decodeUsing": "clip", "exposure": 0.5, "kelvin": 15000.0}));
        // The camera's own again; what was set is gone (as in the reference), the quality stays.
        change(&mut c, &m, &Change::Debayer("quarter".into()));
        change(&mut c, &m, &Change::ByClip(false));
        assert_eq!(of(&c), json!({"debayer": "quarter"}));
        // Values the reference left there while the camera's look is in use do not come back.
        let mut c = clip(json!({"decodeUsing": "camera", "iso": 200, "exposure": 3}));
        change(&mut c, &m, &Change::Tint(-5.0));
        assert_eq!(of(&c), json!({"decodeUsing": "clip", "tint": -5.0}));
        change(&mut c, &m, &Change::Reset);
        assert_eq!(of(&c), Value::Null);
        // The quality alone does not make the look the clip's; nor does how it is shown.
        change(&mut c, &m, &Change::Debayer("full".into()));
        change(&mut c, &m, &Change::Transform(false));
        assert_eq!(of(&c), json!({"debayer": "full", TRANSFORM: false}));
    }

    /// The library's exposure is a 32-bit number, 0.300000012: 0.3 typed, and a value taken back, is
    /// the file's.
    #[test]
    fn a_value_that_is_the_files_but_for_rounding_is_the_files() {
        let m = media("braw", json!({"iso": 800, "exposure": f64::from(0.3f32), "tint": 7.25, "kelvin": 5600.4}));
        for back in [
            Change::Exposure(0.3),
            Change::Exposure(f64::from(0.3f32)),
            Change::Tint(7.25),
            Change::Neutral(5600.0, 7.3),
        ] {
            let mut c = clip(json!({"decodeUsing": "clip", "iso": 400}));
            change(&mut c, &m, &back);
            assert_eq!(of(&c), json!({"decodeUsing": "clip", "iso": 400.0}), "{back:?}");
        }
        let mut c = clip(Value::Null);
        change(&mut c, &m, &Change::Exposure(0.31));
        assert_eq!(of(&c), json!({"decodeUsing": "clip", "exposure": 0.31}));
    }

    #[test]
    fn a_picked_curve_is_turned_into_the_sequences_unless_that_is_off() {
        let m = media("r3d", json!({}));
        let mut c = clip(Value::Null);
        change(&mut c, &m, &Change::Gamma("log3g10".into()));
        assert_eq!(transform_of(Some(&c), &m), Some(true));
        let mut c = clip(json!({TRANSFORM: false}));
        change(&mut c, &m, &Change::ColorSpace("rec709".into()));
        assert_eq!(transform_of(Some(&c), &m), Some(false));
        // What an import wrote for the file counts for every clip, and is not written again.
        let m = media("r3d", json!({TRANSFORM: true}));
        let mut c = clip(Value::Null);
        change(&mut c, &m, &Change::Gamma("linear".into()));
        assert_eq!(of(&c), json!({"decodeUsing": "clip", "gamma": "linear"}));
        assert_eq!(transform_of(Some(&c), &m), Some(true));
    }

    #[test]
    fn a_pasted_look_is_the_same_look_on_another_file() {
        let (a, b) = (media("braw", json!({"iso": 400, "kelvin": 3200})), media("braw", json!({"iso": 800})));
        let from = clip(json!({"decodeUsing": "clip", "exposure": 1.0, "gamma": "linear", "debayer": "full"}));
        let mut to = clip(json!({"decodeUsing": "clip", "tint": 40.0}));
        paste(&mut to, &b, &from, &a);
        assert_eq!(
            of(&to),
            json!({"decodeUsing": "clip", "iso": 400.0, "exposure": 1.0, "kelvin": 3200.0, "gamma": "linear", "debayer": "full"})
        );
        // Another camera's: the values, and its own colours.
        let red = media("r3d", json!({}));
        let mut to = clip(json!({"decodeUsing": "clip", "gamma": "rec709"}));
        paste(&mut to, &red, &from, &a);
        assert_eq!(
            of(&to),
            json!({"decodeUsing": "clip", "iso": 400.0, "exposure": 1.0, "kelvin": 3200.0, "gamma": "rec709"})
        );
        // One with the camera's look gives that.
        let mut to = clip(json!({"decodeUsing": "clip", "iso": 100}));
        paste(&mut to, &b, &clip(Value::Null), &a);
        assert_eq!(of(&to), Value::Null);
    }
}
