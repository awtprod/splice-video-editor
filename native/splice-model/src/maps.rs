//! Masks made from the picture: `depth` (the part of it that is so far away) and `subject` (what
//! the user clicked on). They are worked out once for a media file and kept on the disk
//! (`splice_engine::maps`); the project has only which one it is ([`MapRef`]) and what to take of
//! it. They are valid wherever a mask is: in a clip's masks and as a correction's window.
//!
//! They lie on the clip's own picture, so they go where it goes: through stabilisation, the lens
//! correction, the transform, a split, a trim and a copy. They have no place of their own.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::js::{array, boolean, finite, get, has, integer, plain_object, string};
use crate::schema::{Clip, ClipKind, Extra, Keyframes, Mask, Project};

/// The shape of a mask that takes the part of the picture that is so far away.
pub const DEPTH: &str = "depth";
/// The shape of a mask that takes what the user clicked on.
pub const SUBJECT: &str = "subject";
/// Clicks on one subject at most.
pub const MAX_CLICKS: usize = 200;
/// Different maps on one clip at most.
pub const MAX_MAPS: usize = 4;
/// Things clicked on that one mask takes, at most.
pub const MAX_OBJECTS: u8 = 8;
/// The latest time (seconds).
const LATEST: f64 = 48.0 * 3600.0;

/// What a depth mask has besides feather, expansion and opacity: (name, low, high). All of them
/// can be keyframed.
pub const FIELDS: [(&str, f64, f64); 3] = [("near", 0.0, 100.0), ("far", 0.0, 100.0), ("softness", 0.0, 100.0)];

/// Where a mask is, which one that is made from the picture has not.
const PLACE: [&str; 5] = ["x", "y", "width", "height", "rotation"];

/// Whether a mask of `shape` has the value `field` (of those that a mask can have).
pub fn has_field(shape: &str, field: &str) -> bool {
    match (FIELDS.iter().any(|f| f.0 == field), PLACE.contains(&field)) {
        (true, _) => shape == DEPTH,
        (_, true) => !is_shape(shape),
        _ => true,
    }
}

/// Whether the keyframes `name` can be of a clip with `masks`: not of a value that its mask has not.
pub fn has_key(masks: &[Mask], name: &str) -> bool {
    let of = name.strip_prefix("mask.").and_then(|r| r.split_once('.'));
    of.and_then(|(n, f)| Some((masks.get(n.parse::<usize>().ok()?)?, f))).is_none_or(|(m, f)| has_field(&m.shape, f))
}

/// Which map a mask reads.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MapRef {
    /// Its name in the store: 32 hex digits, of the file, the model and the settings.
    pub id: String,
    /// The part of the file it was asked for, seconds. (The map itself knows which frames it has.)
    pub source: [f64; 2],
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A place in the picture where the user said what belongs to a subject, or does not.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Click {
    /// The time in the file, microseconds.
    pub time: i64,
    /// Percent of the file's picture, from the left.
    pub x: f64,
    /// Percent of the file's picture, from the top.
    pub y: f64,
    /// It belongs to it (`false`: it does not).
    pub keep: bool,
    /// Which thing it is, from 0 (a mask can take several).
    pub object: u8,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

impl Mask {
    /// Whether it is made from the picture.
    pub fn is_map(&self) -> bool {
        is_shape(&self.shape)
    }
}

/// Whether `shape` is one that is made from the picture.
pub fn is_shape(shape: &str) -> bool {
    shape == DEPTH || shape == SUBJECT
}

/// Every mask of a clip that is made from its picture and switched on (its own, and the windows of
/// its corrections, a bypassed grade's too).
pub fn masks(c: &Clip) -> impl Iterator<Item = &Mask> {
    let own = c.effects.iter().filter(|e| e.bypass != Some(true)).filter_map(|e| e.masks.as_ref()).flatten();
    let windows = crate::secondary::list(c).iter().filter(|s| s.is_on()).filter_map(|s| s.window.as_ref());
    own.filter(|m| m.enabled != Some(false)).chain(windows).filter(|m| m.is_map())
}

/// Whether a clip has a picture of its own to make a mask from. (An adjustment clip has what is below
/// it, and a title is only drawn.)
pub fn has_picture(p: &Project, c: &Clip) -> bool {
    c.kind == ClipKind::Video && p.media_of(c).is_none_or(|m| m.adjustment != Some(true))
}

/// Takes the masks that are made from the picture off a clip that has none, and the corrections with
/// such a window: without it they would be on all of what is seen. How many they were.
pub fn take_off(c: &mut Clip) -> usize {
    let mut taken = 0;
    while let Some((effects, n)) = c.effects.as_mut().and_then(|e| {
        let n = e.masks.as_ref()?.iter().position(Mask::is_map)?;
        Some((e, n))
    }) {
        if let Some(masks) = effects.masks.as_mut() {
            masks.remove(n);
        }
        effects.masks.take_if(|m| m.is_empty());
        drop_keys(&mut c.keyframes, n);
        taken += 1;
    }
    c.effects.take_if(|e| *e == Default::default());
    let of_map = |s: &crate::secondary::Secondary| s.window.as_ref().is_some_and(Mask::is_map).then_some(s.id);
    for id in crate::secondary::list(c).iter().filter_map(of_map).collect::<Vec<_>>() {
        crate::secondary::remove(c, id);
        taken += 1;
    }
    taken
}

/// Mask `n` of a clip's own is gone: so are its keyframes, and those of the masks after it get their
/// new places.
pub fn drop_keys(keys: &mut Option<Keyframes>, n: usize) {
    let Some(k) = keys.as_mut() else { return };
    for (name, list) in std::mem::take(k) {
        let of = name.strip_prefix("mask.").and_then(|r| r.split_once('.'));
        match of.and_then(|(i, field)| Some((i.parse::<usize>().ok()?, field))) {
            Some((i, _)) if i == n => {}
            Some((i, field)) if i > n => _ = k.insert(format!("mask.{}.{field}", i - 1), list),
            _ => _ = k.insert(name, list),
        }
    }
    keys.take_if(|k| k.is_empty());
}

/// Takes the maps and the clicks off a clip that shows another file's picture now than `was` did: a click
/// is a place in one film.
pub(crate) fn let_go(p: &Project, was: &Clip, now: &mut Clip) {
    if crate::track::footage(p, was) == crate::track::footage(p, now) {
        return;
    }
    // (Another angle is of the same cameras: what was drawn on the clip stays, and is asked about.)
    if was.media_id != now.media_id {
        crate::upright::looked_at(now);
    }
    let own = now.effects.iter_mut().filter_map(|e| e.masks.as_mut()).flatten();
    let windows = now.color.iter_mut().filter_map(|c| c.secondaries.as_mut()).flatten();
    let windows = windows.filter_map(|s| s.window.as_mut());
    own.chain(windows).for_each(|m| (m.map, m.clicks) = (None, None));
}

/// The subject masks of a clip nothing was clicked on for, of its own and of its corrections.
pub fn unclicked(c: &Clip) -> usize {
    masks(c).filter(|m| m.shape == SUBJECT && m.clicks.as_ref().is_none_or(Vec::is_empty)).count()
}

/// What an exchange report says of a clip's masks made from its picture, after the clip's name
/// (`None`: it has none). `clip` in the reference's form.
pub fn not_carried(clip: &Value) -> Option<String> {
    let own = get(clip, "effects").and_then(|e| array(get(e, "masks"))).into_iter().flatten();
    let secondaries = get(clip, "color").and_then(|c| array(get(c, "secondaries"))).into_iter().flatten();
    let windows = secondaries.filter_map(|s| get(s, "window"));
    let of = |wanted: &str, l: &[&Value]| l.iter().any(|m| string(get(m, "shape")) == Some(wanted));
    let all: Vec<&Value> = own.chain(windows).collect();
    let what = match (of(DEPTH, &all), of(SUBJECT, &all)) {
        (true, true) => "depth and subject masks",
        (true, false) => "depth masks",
        (false, true) => "subject masks",
        _ => return None,
    };
    Some(format!("its {what} are worked out by Splice and are not carried: export a movie of the part they show."))
}

type Msg = Result<(), String>;

fn hex(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Checks what a mask of shape `shape` has of this (`n`: which mask, for the messages).
pub(crate) fn validate(mask: &Value, shape: &str, n: &str) -> Msg {
    if !is_shape(shape) {
        let own = ["map", "near", "far", "softness", "clicks"].into_iter().find(|f| has(mask, f));
        return match own {
            Some(f) => Err(format!("Mask{n} is a {shape}: only a depth or subject mask has {f}")),
            None => Ok(()),
        };
    }
    let place = PLACE.into_iter().chain(["points", "track", "follow"]).find(|f| has(mask, f));
    if let Some(f) = place {
        return Err(format!("Mask{n} is a {shape} mask, which is where the picture says: it has no {f}"));
    }
    let foreign: &[&str] = if shape == DEPTH { &["clicks"] } else { &["near", "far", "softness"] };
    if let Some(f) = foreign.iter().find(|f| has(mask, f)) {
        return Err(format!("Mask{n} is a {shape} mask: it has no {f}"));
    }
    for (name, low, high) in FIELDS {
        if has(mask, name) && !finite(get(mask, name)).is_some_and(|v| v >= low && v <= high) {
            return Err(format!("Mask{n}: {name} is {low} to {high}"));
        }
    }
    if let Some(map) = get(mask, "map") {
        let id = plain_object(Some(map)).and_then(|_| string(get(map, "id")));
        let range = array(get(map, "source")).filter(|s| s.len() == 2);
        let range = range.and_then(|s| Some([finite(s.first())?, finite(s.get(1))?]));
        if !id.is_some_and(hex) || !range.is_some_and(|[a, b]| a >= -LATEST && a <= b && b <= LATEST) {
            return Err(format!("Mask{n}: its map is damaged. Remove the mask and make it again"));
        }
    }
    if let Some(clicks) = get(mask, "clicks") {
        let Some(list) = array(Some(clicks)).filter(|l| l.len() <= MAX_CLICKS) else {
            return Err(format!("Mask{n}: a subject has at most {MAX_CLICKS} clicks"));
        };
        for c in list {
            let within = |f: &str, high: f64| finite(get(c, f)).is_some_and(|v| (0.0..=high).contains(&v));
            let time = integer(get(c, "time")).is_some() && within("time", LATEST * 1e6);
            let object = integer(get(c, "object")).is_some() && within("object", f64::from(MAX_OBJECTS - 1));
            if !time || !within("x", 100.0) || !within("y", 100.0) || boolean(get(c, "keep")).is_none() || !object {
                return Err(format!(
                    "Mask{n}: a click has a time in the file, x and y from 0 to 100, keep (true or false) and an \
                     object from 0 to {}",
                    MAX_OBJECTS - 1
                ));
            }
        }
    }
    Ok(())
}

/// Checks what a clip (in the reference's form) that shows `item` has of this: that it has a picture to
/// make a mask from, that it does not read more maps than are drawn, and that no value is keyframed
/// that the mask or window has not.
pub(crate) fn validate_clip<V: std::ops::Deref<Target = Value>>(clip: &Value, item: impl FnOnce() -> Option<V>) -> Msg {
    let list = |of: &str, name: &str| get(clip, of).and_then(|e| array(get(e, name))).map_or(&[][..], Vec::as_slice);
    let (own, secondaries) = (list("effects", "masks"), list("color", "secondaries"));
    let shape = |m: &Value| string(get(m, "shape")).unwrap_or_default().to_string();
    let all = || own.iter().chain(secondaries.iter().filter_map(|s| get(s, "window")));
    // (The item is asked for only then: it can hold a LUT.)
    if let Some(m) = all().find(|m| is_shape(&shape(m)))
        && let title = string(get(clip, "type")) == Some("title")
        && (title || boolean(item().as_deref().and_then(|i| get(i, "adjustment"))) == Some(true))
    {
        let what = if title { "A title" } else { "An adjustment clip" };
        return Err(format!(
            "{what} has no picture of its own to make a {} mask from: put the mask on the clip below it",
            shape(m)
        ));
    }
    let keys = |v: Option<&Value>| plain_object(v).into_iter().flatten().map(|(k, _)| k.clone()).collect::<Vec<_>>();
    let of_masks = keys(get(clip, "keyframes")).into_iter().filter_map(|k| {
        let (n, field) = k.strip_prefix("mask.")?.split_once('.')?;
        Some((shape(own.get(n.parse::<usize>().ok()?)?), field.to_string()))
    });
    let of_windows = keys(get(clip, "color").and_then(|c| get(c, "secondaryKeyframes"))).into_iter().filter_map(|k| {
        let (id, field) = crate::secondary::parse_key(&k)?;
        let s = secondaries.iter().find(|s| integer(get(s, "id")) == Some(f64::from(id)))?;
        Some((shape(get(s, "window")?), field.strip_prefix("window.")?.to_string()))
    });
    if let Some((shape, field)) = of_masks.chain(of_windows).find(|(shape, field)| !has_field(shape, field)) {
        return Err(format!("The {shape} mask has no {field} to put keyframes on"));
    }
    let mut ids: Vec<&str> = all().filter_map(|m| string(get(get(m, "map")?, "id"))).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() > MAX_MAPS {
        return Err(format!("A clip reads at most {MAX_MAPS} different depth and subject maps: remove one"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn project(clip: Value) -> Value {
        let mut c = json!({"id": "c", "type": "video", "mediaId": "m", "track": 1, "start": 0, "duration": 2, "in": 0});
        c.as_object_mut().unwrap().extend(clip.as_object().unwrap().clone());
        let adjustment = json!({"id": "a", "name": "a", "src": "", "type": "video", "duration": 4, "adjustment": true});
        json!({"name": "t", "width": 64, "height": 64, "fps": 25, "clips": [c],
            "media": [{"id": "m", "name": "m", "src": "/m.mov", "type": "video", "duration": 4}, adjustment]})
    }

    fn opens(clip: Value) -> Result<Clip, String> {
        let p = project(clip);
        crate::validate::project(&p).map_err(|e| e.to_string())?;
        let p = crate::migrate::open_any(&p.to_string()).map_err(|e| e.to_string())?.project;
        Ok((*p.clips[0]).clone())
    }

    fn mask(m: Value) -> Result<Clip, String> {
        opens(json!({"effects": {"masks": [m]}}))
    }

    fn depth() -> Value {
        json!({"shape": "depth", "map": {"id": ID, "source": [0.0, 2.0]}, "near": 10, "far": 40.5, "softness": 5,
            "feather": 3, "expansion": -2, "opacity": 90, "invert": true})
    }

    fn subject() -> Value {
        json!({"shape": "subject", "map": {"id": ID, "source": [0.0, 2.0]},
            "clicks": [{"time": 40000, "x": 50.5, "y": 20, "keep": true, "object": 0}]})
    }

    fn with(mut m: Value, field: &str, value: Value) -> Value {
        m[field] = value;
        m
    }

    #[test]
    fn both_shapes_are_kept_as_masks_and_as_windows() {
        for m in [depth(), subject()] {
            let window = json!([{"id": 1, "window": m, "correction": {"blur": 3}}]);
            let c = opens(json!({"effects": {"masks": [m]}, "color": {"secondaries": window}})).unwrap();
            assert_eq!(masks(&c).count(), 2);
            assert!(masks(&c).all(|k| serde_json::to_value(k).unwrap() == json_of(&m)), "{m}");
            // And back in the reference's form it is the same.
            let out = c.clone();
            assert_eq!(serde_json::from_value::<Mask>(json_of(&m)).unwrap(), *masks(&out).next().unwrap());
        }
    }

    /// `m` with its numbers as the model writes them.
    fn json_of(m: &Value) -> Value {
        serde_json::to_value(serde_json::from_value::<Mask>(m.clone()).unwrap()).unwrap()
    }

    #[test]
    fn what_a_map_mask_cannot_have_is_refused_with_a_reason() {
        for f in ["x", "y", "width", "height", "rotation"] {
            for m in [depth(), subject()] {
                let e = mask(with(m, f, json!(50))).unwrap_err();
                assert!(e.contains(&format!("it has no {f}")), "{e}");
            }
        }
        assert!(mask(with(depth(), "points", json!([[0, 0], [1, 0], [1, 1]]))).is_err());
        // Where the picture says is no place that could go along with a track.
        let follow = json!({"clip": "c", "mask": 0, "home": [0.5, 0.5, 1, 0]});
        assert!(mask(with(json!({"shape": "ellipse"}), "follow", follow.clone())).is_ok());
        for m in [depth(), subject()] {
            let e = mask(with(m, "follow", follow.clone())).unwrap_err();
            assert!(e.contains("it has no follow"), "{e}");
        }
        let too_far = mask(with(depth(), "far", json!(101))).unwrap_err();
        assert!(too_far.contains("far is 0 to 100"), "{too_far}");
        assert!(mask(with(depth(), "clicks", json!([]))).unwrap_err().contains("it has no clicks"));
        assert!(mask(with(subject(), "near", json!(1))).unwrap_err().contains("it has no near"));
        assert!(mask(json!({"shape": "ellipse", "near": 1})).unwrap_err().contains("only a depth or subject mask"));
        for id in ["", "../../x", "0123456789ABCDEF0123456789ABCDEF"] {
            assert!(mask(with(depth(), "map", json!({"id": id, "source": [0, 1]}))).is_err(), "{id}");
        }
        assert!(mask(with(depth(), "map", json!({"id": ID, "source": [2, 1]}))).is_err());
        let click = |c: Value| mask(with(subject(), "clicks", json!([c])));
        assert!(click(json!({"time": 1, "x": 101, "y": 1, "keep": true, "object": 0})).is_err());
        assert!(click(json!({"time": 1, "x": 1, "y": 1, "object": 0})).is_err());
        let many = vec![subject()["clicks"][0].clone(); MAX_CLICKS + 1];
        assert!(mask(with(subject(), "clicks", json!(many))).unwrap_err().contains("at most 200 clicks"));
        // One that is not made yet is a mask all the same.
        assert!(mask(json!({"shape": "depth"})).is_ok());
    }

    #[test]
    fn a_clip_reads_four_maps() {
        let m = |n: usize| with(depth(), "map", json!({"id": format!("{n:032x}"), "source": [0, 1]}));
        let of = |n: usize| opens(json!({"effects": {"masks": (0..n).map(m).collect::<Vec<_>>()}}));
        assert!(of(4).is_ok());
        assert!(of(5).unwrap_err().contains("at most 4 different"));
        // The same one as often as there are masks.
        assert!(opens(json!({"effects": {"masks": vec![m(1); 8]}})).is_ok());
    }

    #[test]
    fn a_depth_mask_is_keyframed() {
        let keys = |f: &str, v: f64| {
            opens(json!({"effects": {"masks": [depth()]},
                "keyframes": {format!("mask.0.{f}"): [{"time": 0, "value": v}]}}))
        };
        for f in ["near", "far", "softness", "feather", "opacity"] {
            assert!(keys(f, 30.0).is_ok(), "{f}");
            assert!(keys(f, 101.0).is_err(), "{f}");
        }
        let c = opens(json!({"color": {"secondaries": [{"id": 2, "window": depth()}],
            "secondaryKeyframes": {"secondary.2.window.far": [{"time": 0, "value": 30}]}}}))
        .unwrap();
        assert!(c.keyframes.unwrap().contains_key("secondary.2.window.far"));
    }

    #[test]
    fn only_what_a_mask_has_is_keyframed() {
        let key = |m: &Value, f: &str| {
            let points = json!([{"time": 0, "value": 30}]);
            let own = opens(json!({"effects": {"masks": [m]}, "keyframes": {format!("mask.0.{f}"): points}}));
            let window = opens(json!({"color": {"secondaries": [{"id": 2, "window": m}],
                "secondaryKeyframes": {format!("secondary.2.window.{f}"): points}}}));
            assert_eq!(own.is_ok(), window.is_ok(), "{f}: {own:?} and {window:?}");
            own.err()
        };
        let ellipse = json!({"shape": "ellipse"});
        for f in ["x", "y", "width", "height", "rotation"] {
            assert_eq!(key(&ellipse, f), None);
            for m in [depth(), subject()] {
                assert!(key(&m, f).unwrap().contains(&format!("mask has no {f} to put keyframes on")), "{f} of {m}");
            }
        }
        for f in ["near", "far", "softness"] {
            assert_eq!(key(&depth(), f), None);
            assert!(
                key(&ellipse, f).unwrap().contains("The ellipse mask has no") && key(&subject(), f).is_some(),
                "{f}"
            );
        }
        // A window that gets another shape loses those of the values it has no more.
        let keys: serde_json::Map<_, _> = ["x", "feather"]
            .map(|f| (format!("secondary.2.window.{f}"), json!([{"time": 0, "value": 30}])))
            .into_iter()
            .collect();
        let of = json!({"color": {"secondaries": [{"id": 2, "window": ellipse, "correction": {"exposure": 1}}],
            "secondaryKeyframes": keys}});
        let mut c = opens(of).unwrap();
        crate::secondary::find_mut(&mut c, 2).unwrap().window.as_mut().unwrap().shape = DEPTH.into();
        crate::secondary::prune(&mut c);
        assert_eq!(c.keyframes.unwrap().keys().collect::<Vec<_>>(), ["secondary.2.window.feather"]);
        let depth = [serde_json::from_value::<Mask>(depth()).unwrap()];
        assert_eq!(
            ["mask.0.x", "mask.0.far", "mask.1.x", "crop.left"].map(|k| has_key(&depth, k)),
            [false, true, true, true]
        );
    }

    #[test]
    fn an_adjustment_clip_has_no_picture_to_make_a_mask_from() {
        for m in [depth(), subject()] {
            for of in [
                json!({"mediaId": "a", "effects": {"masks": [m]}}),
                json!({"mediaId": "a", "color": {"secondaries": [{"id": 1, "window": m, "correction": {"blur": 3}}]}}),
            ] {
                let e = opens(of).unwrap_err();
                assert!(e.contains("An adjustment clip has no picture of its own"), "{e}");
            }
        }
        assert!(opens(json!({"mediaId": "a", "effects": {"masks": [{"shape": "ellipse"}]}})).is_ok());
    }

    #[test]
    fn the_exchange_report_names_what_is_there() {
        assert_eq!(not_carried(&json!({"effects": {"masks": [{"shape": "ellipse"}]}})), None);
        let both = json!({"effects": {"masks": [depth()]}, "color": {"secondaries": [{"id": 1, "window": subject()}]}});
        assert!(not_carried(&both).unwrap().starts_with("its depth and subject masks"));
    }
}
