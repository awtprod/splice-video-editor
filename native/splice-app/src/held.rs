//! What a held control changes when the clip changes under it.
//!
//! A slider or a handle that is dragged shows the clip's effects as they were at the press with the
//! drag on them, and lets go with one edit. What arrived meanwhile (a measured noise, an undo by the
//! keyboard) is not the hand's to take back: only what the drag changed is taken from it, and of that
//! nothing that has been taken away meanwhile (a mask, its keys, the whole effect).

use serde_json::Value;

use crate::effects::ClipFx;

thread_local! {
    static MERGES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many times this thread has merged (long lists of keys take a while: tests see that it is
/// done when something came in, not on every frame).
pub fn merges_on_this_thread() -> u64 {
    MERGES.with(std::cell::Cell::get)
}

/// `now` with what `mine` changed of `from`.
pub fn changed_on(from: &ClipFx, mine: &ClipFx, now: &ClipFx) -> ClipFx {
    if from == now {
        return mine.clone();
    }
    MERGES.with(|m| m.set(m.get() + 1));
    let read = |fx: &ClipFx| serde_json::to_value(fx).ok();
    let (Some(from), Some(own), Some(now)) = (read(from), read(mine), read(now)) else { return mine.clone() };
    let both = merged(Some(&from), Some(&own), Some(&now));
    both.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_else(|| mine.clone())
}

fn merged(from: Option<&Value>, mine: Option<&Value>, now: Option<&Value>) -> Option<Value> {
    if mine == from {
        return now.cloned();
    }
    if now == from {
        return mine.cloned();
    }
    match (mine, now) {
        (Some(Value::Object(m)), Some(Value::Object(n))) => {
            let from = from.and_then(Value::as_object);
            // (In the order they are in now, then what is new.)
            let names = n.keys().chain(m.keys().filter(|k| !n.contains_key(*k)));
            let of = |k: &String| Some((k.clone(), merged(from.and_then(|f| f.get(k)), m.get(k), n.get(k))?));
            Some(Value::Object(names.filter_map(of).collect()))
        }
        // (Item by item, where none came or went; else which is which is not known.)
        (Some(Value::Array(m)), Some(Value::Array(n))) => {
            let same = m.len() == n.len() && from.and_then(Value::as_array).is_some_and(|f| f.len() == m.len());
            let of = |(i, (m, n))| merged(from?.get(i), Some(m), Some(n));
            Some(if same { m.iter().zip(n).enumerate().filter_map(of).collect() } else { Value::Array(n.clone()) })
        }
        (_, None | Some(Value::Null)) if matches!(from, Some(Value::Object(_) | Value::Array(_))) => now.cloned(),
        _ => mine.cloned(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn fx(v: Value) -> ClipFx {
        serde_json::from_value(v).unwrap()
    }

    /// Whatever came in between, a control changes what was dragged and nothing else.
    #[test]
    fn only_what_was_dragged_is_changed() {
        let noise = json!({"luma": 2.0, "lumaGrain": 45.0, "color": 1.0, "colorGrain": 40.0, "levels": [1.0, 1.0, 1.0, 1.0, 1.0]});
        let mask = |x: f64, feather: f64| json!({"shape": "ellipse", "x": x, "feather": feather});
        let from = fx(json!({
            "effects": {"masks": [mask(10.0, 1.0), mask(20.0, 2.0)]},
            "denoise": {},
            "keyframes": {"mask.0.x": [{"time": "0", "value": 1.0}]}}));
        let mine = fx(json!({
            "effects": {"masks": [mask(10.0, 1.0), mask(20.0, 9.0)]},
            "finish": {"blur": {"amount": 3.0}},
            "denoise": {"luma": 60.0},
            "keyframes": {"mask.0.x": [{"time": "0", "value": 5.0}]}}));
        let now = fx(json!({
            "effects": {"masks": [mask(15.0, 1.0), mask(25.0, 2.0)], "bypass": true},
            "finish": {"grain": {"amount": 7.0}},
            "denoise": {"noise": noise},
            "keyframes": {"mask.0.x": [{"time": "0", "value": 1.0}], "crop.left": [{"time": "0", "value": 4.0}]}}));
        let both = fx(json!({
            "effects": {"masks": [mask(15.0, 1.0), mask(25.0, 9.0)], "bypass": true},
            "finish": {"blur": {"amount": 3.0}, "grain": {"amount": 7.0}},
            "denoise": {"luma": 60.0, "noise": noise},
            "keyframes": {"mask.0.x": [{"time": "0", "value": 5.0}], "crop.left": [{"time": "0", "value": 4.0}]}}));
        assert_eq!(changed_on(&from, &mine, &now), both);
        // Nothing came: what the drag made, as it is.
        assert_eq!(changed_on(&from, &mine, &from), mine);
        // Taken away by the hand; and what was taken away meanwhile stays away.
        let none = ClipFx { denoise: None, ..mine.clone() };
        assert_eq!(changed_on(&mine, &none, &mine).denoise, None);
        let fewer = fx(json!({"effects": {"masks": [mask(10.0, 1.0)]}}));
        let left = changed_on(&from, &mine, &fewer);
        assert_eq!((&left.effects, &left.denoise, &left.keyframes), (&fewer.effects, &None, &None));
        assert!(left.finish == mine.finish, "what is new in the hand stays");
    }
}
