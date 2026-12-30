//! Projects from before films stood upright. Splice up to 0.2.0-alpha.3 showed a phone's film as it lies
//! in the file, on its side: where its clips are, and what was drawn on them, belongs to that picture.
//! When such a project is opened its clips are marked ([`LAY`]), and so are the clicks of its magic masks. The mark
//! says nothing of the file itself, which nobody has looked at here: only of one that says that it is
//! to be turned does it mean something.

use serde_json::{Map, Value};

use crate::Project;
use crate::maps::Click;
use crate::schema::Clip;

/// On a clip and on a click: from such a project.
pub const LAY: &str = "lay";
/// What a project is saved with since then: the version that saved it, as in `writtenBy`. (An older Splice
/// keeps what it does not know and writes its own version beside it: then the two are not the same.)
pub(crate) const UPRIGHT: &str = "picturesUpright";

/// Whether the clip is from a project that showed films as they lie, and nobody has looked at it since.
pub fn lay(c: &Clip) -> bool {
    c.extra.get(LAY) == Some(&Value::Bool(true))
}

/// Whether a click is a place in the picture as it lies.
pub fn click_lay(c: &Click) -> bool {
    c.extra.get(LAY) == Some(&Value::Bool(true))
}

/// The user has looked at the clip: it is right as it stands.
pub fn looked_at(c: &mut Clip) {
    c.extra.shift_remove(LAY);
}

/// Whether a project has such a clip, nested sequences' too.
pub fn any(p: &Project) -> bool {
    p.clips.iter().any(|c| lay(c)) || p.media.iter().filter_map(|m| m.nested_project.as_deref()).any(any)
}

/// The user has looked at them all.
pub fn all_looked_at(p: &mut Project) {
    for i in 0..p.clips.len() {
        if lay(&p.clips[i]) {
            looked_at(&mut p.clips.make_mut(i));
        }
    }
    for m in p.media.iter_mut().filter(|m| m.nested_project.as_deref().is_some_and(any)) {
        if let Some(nest) = std::sync::Arc::make_mut(m).nested_project.as_mut() {
            all_looked_at(nest);
        }
    }
}

/// Marks what a saved project has of this, if it was saved (by the version `written`) before that.
pub(crate) fn mark(project: &mut Map<String, Value>, written: Option<&Value>) {
    let since = project.shift_remove(UPRIGHT);
    if since.is_none() || since.as_ref() != written {
        mark_all(project);
    }
}

fn mark_all(project: &mut Map<String, Value>) {
    for c in project.get_mut("clips").and_then(Value::as_array_mut).into_iter().flatten() {
        let Some(c) = c.as_object_mut().filter(|c| c.get("type").is_some_and(|t| t == "video")) else { continue };
        c.insert(LAY.into(), true.into());
        let own = c.get_mut("effects").and_then(|e| e.get_mut("masks")).and_then(Value::as_array_mut);
        own.into_iter().flatten().for_each(mark_clicks);
        let windows = c.get_mut("color").and_then(|g| g.get_mut("secondaries")).and_then(Value::as_array_mut);
        windows.into_iter().flatten().filter_map(|s| s.get_mut("window")).for_each(mark_clicks);
    }
    for m in project.get_mut("media").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(nest) = m.get_mut("nestedProject").and_then(Value::as_object_mut) {
            mark_all(nest);
        }
    }
}

fn mark_clicks(mask: &mut Value) {
    let clicks = mask.get_mut("clicks").and_then(Value::as_array_mut).into_iter().flatten();
    clicks.filter_map(Value::as_object_mut).for_each(|c| _ = c.insert(LAY.into(), true.into()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrate::{open_any, save_native};
    use serde_json::json;

    fn project() -> Value {
        let click = json!({"time": 0, "x": 10, "y": 20, "keep": true, "object": 0});
        let clip = |id: &str| {
            json!({"id": id, "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
                "effects": {"masks": [{"shape": "subject", "clicks": [click]}]},
                "color": {"secondaries": [{"id": 1, "correction": {"blur": 3},
                    "window": {"shape": "subject", "clicks": [click]}}]}})
        };
        let media = json!({"id": "m", "name": "m", "src": "/m.mov", "type": "video", "duration": 4});
        let of = |clip: Value, media: Vec<Value>| json!({"name": "p", "width": 64, "height": 36, "fps": 25, "media": media, "clips": [clip]});
        let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 1,
            "nestedProject": of(clip("inner"), vec![media.clone()])});
        of(clip("c"), vec![media, nest])
    }

    /// Clips and clicks that are marked, here and in the nest.
    fn marked(p: &Project) -> [usize; 2] {
        let nest = p.media.iter().find_map(|m| m.nested_project.as_deref()).map_or([0; 2], marked);
        let clicks = p.clips.iter().flat_map(|c| crate::maps::masks(c)).filter_map(|m| m.clicks.as_ref()).flatten();
        [nest[0] + p.clips.iter().filter(|c| lay(c)).count(), nest[1] + clicks.filter(|c| click_lay(c)).count()]
    }

    fn opened(text: &str) -> Project {
        open_any(text).unwrap().project
    }

    #[test]
    fn a_project_saved_before_films_stood_is_marked_and_one_saved_since_is_not() {
        // (The reference application showed films upright.)
        let p = opened(&project().to_string());
        assert_eq!(marked(&p), [0, 0]);
        let now = save_native(&p);
        let again = opened(&now);
        assert_eq!((marked(&again), again.extra.contains_key(UPRIGHT)), ([0, 0], false));
        // As 0.2.0-alpha.3 saves it, and as it does one that a newer Splice saved: it keeps what it does not know.
        for since in [None, Some("0.2.0-alpha.99")] {
            let mut old: Value = serde_json::from_str(&now).unwrap();
            old["writtenBy"] = "0.2.0-alpha.3".into();
            old.as_object_mut().unwrap().shift_remove(UPRIGHT);
            old.as_object_mut().unwrap().extend(since.map(|v| (UPRIGHT.to_string(), v.into())));
            let mut old = opened(&old.to_string());
            assert_eq!(marked(&old), [2, 4], "{since:?}");
            // That stays until somebody has looked: a click is of the picture that lay for good.
            assert_eq!(marked(&opened(&save_native(&old))), [2, 4]);
            all_looked_at(&mut old);
            assert_eq!((marked(&old), any(&old)), ([0, 4], false));
        }
    }

    #[test]
    fn a_clip_that_shows_another_film_has_nothing_of_it() {
        let mut p = opened(&project().to_string());
        p.media.push(std::sync::Arc::new(crate::schema::Media {
            id: "o".into(),
            src: "/o.mov".into(),
            ..(*p.media[0]).clone()
        }));
        let mut was = (*p.clips[0]).clone();
        was.extra.insert(LAY.into(), true.into());
        let mut now = Clip { media_id: Some("o".into()), ..was.clone() };
        crate::maps::let_go(&p, &was, &mut now);
        assert!(!lay(&now) && lay(&was));
    }
}
