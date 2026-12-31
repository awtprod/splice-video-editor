//! Splice's adjustments written onto Premiere components (`premiere_effects.apply` and
//! `apply_extended`), attaching Lumetri, Motion, Opacity and Volume from the same Adobe-saved
//! templates the reference uses (`vendor/splice-effects`).

use std::io::Read;

use serde_json::{Map, Value as Json};

use super::effects::N;
use super::model::{self, Component, TrackItem, View, secs, ticks_of};
use super::params::Value;
use super::params_write::{StaticValue, set_linear_keyframes, set_value};
use super::save::Parts;
use crate::py;
use crate::xml::{self, Element, Limits};
use crate::{Error, Result};

const BRIGHTNESS_NAME: &str = "Splice Brightness";

fn template(name: &str) -> &'static [u8] {
    match name {
        "lumetri" => include_bytes!("../../../../vendor/splice-effects/lumetri.xml.gz"),
        "motion" => include_bytes!("../../../../vendor/splice-effects/motion.xml.gz"),
        "opacity" => include_bytes!("../../../../vendor/splice-effects/opacity.xml.gz"),
        _ => include_bytes!("../../../../vendor/splice-effects/volume.xml.gz"),
    }
}

fn num(v: Option<&Json>, default: f64) -> Result<f64> {
    py::float_of(v, default).ok_or_else(|| Error::invalid("could not convert value to float"))
}

fn view<'a>(p: &'a Parts) -> View<'a> {
    View { doc: p.doc, g: p.g }
}

/// The current graph copy of a clip (components may have been attached).
fn current(p: &Parts, elem: usize) -> TrackItem {
    let s = &p.g.sequences[p.seq];
    s.video
        .iter()
        .chain(&s.audio)
        .flat_map(|t| &t.clips)
        .find(|c| c.elem == elem)
        .cloned()
        .expect("the clip is on the sequence")
}

fn is_audio(p: &Parts, clip: &TrackItem) -> bool {
    p.doc.root.children[clip.elem].tag == "AudioClipTrackItem"
}

fn param_of(p: &Parts, comp: Option<&Component>, name: &str) -> Option<usize> {
    view(p).parameter(comp, name)
}

fn time_varying(p: &Parts, param: usize) -> bool {
    view(p).param(param).is_time_varying()
}

fn attach(
    p: &mut Parts,
    clip_elem: usize,
    name: &str,
    instance: Option<&str>,
    before: Option<usize>,
) -> Result<Component> {
    let mut gz = flate2::read::GzDecoder::new(template(name));
    let mut text = Vec::new();
    gz.read_to_end(&mut text).map_err(|e| Error::invalid(format!("effect template {name} is damaged: {e}")))?;
    let mut tpl = xml::parse(&text, Limits::default())?.root;
    if name == "opacity" {
        for obj in tpl.children.iter_mut() {
            if obj.find_text("Name") == Some("Opacity") {
                obj.remove_named("Keyframes");
                obj.remove_named("IsTimeVarying");
            }
        }
    }
    let chain_ref = p.doc.root.children[clip_elem]
        .find("ClipTrackItem/ComponentOwner/Components")
        .cloned()
        .ok_or_else(|| Error::invalid("clip has no component chain"))?;
    let chain_i = p.doc.resolve_index(&chain_ref)?;
    let existing: Vec<i64> = {
        let chain = &p.doc.root.children[chain_i];
        let mut v = Vec::new();
        if let Some(holder) = chain.find("ComponentChain/Components") {
            for r in holder.children_named("Component") {
                if let Ok(c) = p.doc.resolve(r) {
                    for id in c.find_all(".//Component/ID") {
                        if let Ok(n) = id.text_str().parse::<i64>()
                            && id.text_str().bytes().all(|b| b.is_ascii_digit())
                        {
                            v.push(n);
                        }
                    }
                }
            }
        }
        v
    };
    {
        let chain = &mut p.doc.root.children[chain_i];
        if chain.find("ComponentChain").is_none() {
            let mut c = Element::new("ComponentChain");
            c.set("Version", "3");
            chain.children.push(c);
        }
        let core = chain.find_mut("ComponentChain").expect("made");
        if core.find("Components").is_none() {
            let mut h = Element::new("Components");
            h.set("Version", "1");
            core.children.push(h);
        }
        let flags: &[&str] = match name {
            "motion" => &["DefaultMotionComponentID", "DefaultMotion"],
            "opacity" => &["DefaultOpacityComponentID", "DefaultOpacity"],
            "volume" => &["DefaultVolumeComponentID", "DefaultVolume"],
            _ => &[],
        };
        for f in flags {
            if let Some(i) = chain.children.iter().position(|c| c.tag == *f) {
                chain.children.remove(i);
            }
        }
    }
    let root_old = tpl.get("root").unwrap_or("").to_string();
    let mut mapping: Vec<(String, String)> = Vec::new();
    let mut positions = Vec::new();
    for obj in std::mem::take(&mut tpl.children) {
        let old = obj.get("ObjectID").unwrap_or("").to_string();
        let new = p.doc.add_object(obj)?;
        positions.push(p.doc.index_of_id(&new).expect("added"));
        mapping.push((old, new));
    }
    for &i in &positions {
        p.doc.root.children[i].for_each_mut(&mut |e| {
            if let Some(r) = e.get("ObjectRef").map(str::to_string)
                && let Some((_, new)) = mapping.iter().find(|(o, _)| *o == r)
            {
                e.set("ObjectRef", new);
            }
        });
    }
    let root_id = mapping
        .iter()
        .find(|(o, _)| *o == root_old)
        .map(|(_, n)| n.clone())
        .ok_or_else(|| Error::invalid("effect template has no root"))?;
    let root_i = p.doc.index_of_id(&root_id).expect("added");
    let component_id = match name {
        "motion" => "1".to_string(),
        "opacity" => "2".to_string(),
        "volume" => "1".to_string(),
        _ => (existing.iter().copied().chain([2]).max().unwrap_or(2) + 1).to_string(),
    };
    {
        let el = &mut p.doc.root.children[root_i];
        let at = el
            .locate("Component/ID")
            .or_else(|| el.locate("AudioComponent/Component/ID"))
            .ok_or_else(|| Error::invalid("effect template has no component id"))?;
        el.at_mut(&at).text = Some(component_id);
        if let Some(instance) = instance {
            let c = el.find_mut("Component").ok_or_else(|| Error::invalid("effect template has no component"))?;
            c.children.push(Element::leaf("InstanceName", instance));
        }
    }
    let before_id = before.and_then(|b| p.doc.root.children[b].get("ObjectID").map(str::to_string));
    {
        let holder = p.doc.root.children[chain_i].find_mut("ComponentChain/Components").expect("made");
        let mut r = Element::new("Component");
        r.attrs = vec![("Index".into(), holder.children.len().to_string()), ("ObjectRef".into(), root_id.clone())];
        holder.children.push(r);
        if let Some(b) = before_id
            && let Some(at) = holder.children.iter().position(|n| n.get("ObjectRef") == Some(b.as_str()))
        {
            let r = holder.children.pop().expect("pushed");
            holder.children.insert(at, r);
            for (n, node) in holder.children.iter_mut().enumerate() {
                node.set("Index", &n.to_string());
            }
        }
    }
    let params: Vec<usize> = p.doc.root.children[root_i]
        .find_all(".//Params/Param")
        .into_iter()
        .filter_map(|r| p.doc.resolve_index(r).ok())
        .collect();
    let comp = Component { elem: root_i, params, subs: vec![] };
    let seq = p.seq;
    let s = &mut p.g.sequences[seq];
    for t in s.video.iter_mut().chain(s.audio.iter_mut()) {
        for c in t.clips.iter_mut().filter(|c| c.elem == clip_elem) {
            c.components.push(comp.clone());
        }
    }
    if name == "motion"
        && let Some(scale) = param_of(p, Some(&comp), "Scale")
    {
        set_value(&mut p.doc.root.children[scale], StaticValue::Num(100.0))?;
    }
    Ok(comp)
}

fn set_color_parameter(p: &mut Parts, comp: &Component, name: &str, value: f64) -> Result<()> {
    let param = param_of(p, Some(comp), name)
        .ok_or_else(|| Error::invalid(format!("Premiere Lumetri has no {name} parameter")))?;
    if time_varying(p, param) {
        return Err(Error::invalid("An existing Premiere Lumetri animation needs manual review before replacing it."));
    }
    set_value(&mut p.doc.root.children[param], StaticValue::Num(value))
}

/// Makes a parameter static again: its keys go and `value` is written.
fn clear_keys(p: &mut Parts, param: usize, shown: usize, value: f64) -> Result<()> {
    // Only a curve Splice read in full can be called "taken off" by the user.
    if view(p).param(param).keys()?.len() != shown {
        return Err(Error::invalid(
            "Splice could only show part of an animation on this clip, so it cannot tell what was taken off. Change it in Premiere instead.",
        ));
    }
    let e = &mut p.doc.root.children[param];
    e.remove_named("Keyframes");
    e.remove_named("IsTimeVarying");
    set_value(e, StaticValue::Num(value))
}

/// What the user took off a clip. `original` is what Splice read from the clip when it opened
/// (`read_extended`); a fade or keyframes that read back then and are missing from `item` now were
/// removed, so they go from the Premiere clip and the static value is written. Animation Splice
/// could not read is not in `original` and is left exactly as it is.
pub fn take_off(mut p: Parts, clip: &TrackItem, original: &Map<String, Json>, item: &Map<String, Json>) -> Result<()> {
    let empty = Map::new();
    let automation = match item.get("keyframes") {
        Some(Json::Object(m)) => m,
        _ => &empty,
    };
    let was = |k: &str| -> usize {
        original.get("keyframes").and_then(|o| o.get(k)).and_then(Json::as_array).map_or(0, Vec::len)
    };
    let transform = item.get("transform").and_then(Json::as_object).cloned().unwrap_or_default();
    let clip = current(&p, clip.elem);
    for (key, name, neutral) in [("scale", "Scale", 100.0), ("rotation", "Rotation", 0.0)] {
        if was(key) == 0 || py::truthy(automation.get(key)) {
            continue;
        }
        let motion = view(&p).component(&clip, "AE.ADBE Motion").cloned();
        let Some(param) = param_of(&p, motion.as_ref(), name).filter(|&q| time_varying(&p, q)) else { continue };
        clear_keys(&mut p, param, was(key), num(transform.get(key), neutral)?)?;
    }
    if was("opacity") > 0 && !py::truthy(automation.get("opacity")) {
        let opacity = num(item.get("opacity"), 100.0)?;
        if !opacity.is_finite() || !(0.0..=100.0).contains(&opacity) {
            return Err(Error::invalid("Invalid clip opacity"));
        }
        let component = view(&p).component(&clip, "AE.ADBE Opacity").cloned();
        if let Some(param) = param_of(&p, component.as_ref(), "Opacity").filter(|&q| time_varying(&p, q)) {
            clear_keys(&mut p, param, was("opacity"), opacity)?;
        }
    }
    // The sound envelope: a fade, or gain keys, and neither is left.
    let faded = py::truthy(original.get("fadeIn")) || py::truthy(original.get("fadeOut"));
    if (faded || was("volume") > 0)
        && !py::truthy(automation.get("volume"))
        && num(item.get("fadeIn"), 0.0)? == 0.0
        && num(item.get("fadeOut"), 0.0)? == 0.0
    {
        let volume = num(item.get("volume"), 100.0)?;
        if !volume.is_finite() || !(0.0..=200.0).contains(&volume) {
            return Err(Error::invalid("Invalid clip volume"));
        }
        let comp = view(&p).volume_component(&clip).cloned();
        if let Some(level) = param_of(&p, comp.as_ref(), "Level").filter(|&q| time_varying(&p, q)) {
            // A fade is read from the whole curve, so every key of it was shown.
            let shown = if faded { view(&p).param(level).keys()?.len() } else { was("volume") };
            clear_keys(&mut p, level, shown, volume / 100.0)?;
        }
    }
    Ok(())
}

/// `premiere_effects.apply`. A colour or volume that is as it was in `opened` (the clip as Splice read
/// it) is not written: nobody changed it, and what Premiere has may be something Splice did not read.
pub fn apply(
    mut p: Parts,
    clip: &TrackItem,
    color: &Map<String, Json>,
    volume: f64,
    opened: Option<&Map<String, Json>>,
) -> Result<()> {
    let clip = current(&p, clip.elem);
    let (cur, old_volume) = view(&p).read_effects(&clip)?;
    let get = |k: &str, d: f64| -> Result<f64> { num(color.get(k).or(None), d) };
    let mut same = Vec::new();
    for (k, d) in [
        ("exposure", 0.0),
        ("brightness", 100.0),
        ("contrast", 100.0),
        ("saturation", 100.0),
        ("temperature", 0.0),
        ("tint", 0.0),
    ] {
        let Some(opened) = opened else { break };
        if num(opened.get("color").and_then(|c| c.get(k)), d)? == get(k, d)? {
            same.push(k);
        }
    }
    let changed = |k: &str| !same.contains(&k);
    let exposure = get("exposure", 0.0)?;
    if !exposure.is_finite() || !(-4.0..=4.0).contains(&exposure) {
        return Err(Error::invalid("Invalid exposure"));
    }
    if p.doc.root.children[clip.elem].tag == "VideoClipTrackItem" {
        let v = view(&p);
        let (lumetri, layer) = v.lumetri_layers(&clip);
        let (mut lumetri, layer) = (lumetri.cloned(), layer.cloned());
        let brightness = get("brightness", 100.0)?;
        if !brightness.is_finite() || brightness < 0.0 {
            return Err(Error::invalid("Invalid brightness"));
        }
        let current_brightness = cur.get("brightness").and_then(Json::as_f64).unwrap_or(0.0);
        if changed("brightness") && (brightness - current_brightness).abs() > 1e-5 {
            let layer = match layer {
                Some(l) => l,
                None => attach(&mut p, clip.elem, "lumetri", Some(BRIGHTNESS_NAME), lumetri.as_ref().map(|l| l.elem))?,
            };
            set_color_parameter(&mut p, &layer, "Exposure", 2.4 * (brightness.max(0.009) / 100.0).log2())?;
        }
        let values = [
            ("Exposure", exposure, 0.0),
            ("Contrast", get("contrast", 100.0)? - 100.0, 0.0),
            ("Saturation", get("saturation", 100.0)?, 100.0),
            ("Temperature", get("temperature", 0.0)?, 0.0),
            ("Tint", get("tint", 0.0)?, 0.0),
        ]
        .map(|(name, value, default)| (name, value, default, changed(&name.to_lowercase())));
        if lumetri.is_some() || values.iter().any(|(_, v, d, changed)| *changed && (v - d).abs() > 1e-5) {
            // (An effect that is only now put on has values of its own: all of them are written.)
            let new = lumetri.is_none();
            if new {
                lumetri = Some(attach(&mut p, clip.elem, "lumetri", None, None)?);
            }
            let l = lumetri.expect("set");
            for (name, value, default, _) in values.into_iter().filter(|(.., changed)| new || *changed) {
                let now = view(&p).value(Some(&l), name, N::F(default))?.f();
                if (now - value).abs() > 1e-5 {
                    set_color_parameter(&mut p, &l, name, value)?;
                }
            }
        }
    }
    let old_volume = old_volume.as_f64().unwrap_or(100.0);
    if opened.is_some_and(|o| num(o.get("volume"), 100.0).is_ok_and(|was| was == volume)) {
        return Ok(());
    }
    if p.doc.root.children[clip.elem].tag == "AudioClipTrackItem" && (volume - old_volume).abs() > 0.00001 {
        let clip = current(&p, clip.elem);
        let comp = match view(&p).volume_component(&clip).cloned() {
            Some(c) => c,
            None => attach(&mut p, clip.elem, "volume", None, None)?,
        };
        let level = param_of(&p, Some(&comp), "Level")
            .ok_or_else(|| Error::invalid("Premiere volume has no Level parameter"))?;
        if time_varying(&p, level) {
            let v = view(&p);
            let lp = v.param(level);
            let mut peak: Option<f64> = None;
            for k in lp.keys()? {
                let val = lp
                    .value_at_key(k)?
                    .and_then(|x| x.number())
                    .ok_or_else(|| Error::invalid("Premiere volume keyframe value is not a number"))?;
                peak = Some(peak.map_or(val, |p: f64| p.max(val)));
            }
            if (peak.unwrap_or(1.0) - volume / 100.0).abs() > 0.0001 {
                return Err(Error::invalid(
                    "Adjust this keyframed Premiere audio envelope in Premiere or save a Splice working copy.",
                ));
            }
        } else {
            set_value(&mut p.doc.root.children[level], StaticValue::Num(volume / 100.0))?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_scalar_keys(
    p: &mut Parts,
    param: usize,
    clip_elem: usize,
    points: &Json,
    decode: &dyn Fn(f64) -> f64,
    encode: &dyn Fn(f64) -> f64,
    low: f64,
    high: f64,
) -> Result<()> {
    let Some(points) = points.as_array().filter(|a| (1..=200).contains(&a.len())) else {
        return Err(Error::invalid("Invalid Premiere keyframe count"));
    };
    let clip = current(p, clip_elem);
    let v = view(p);
    let duration = secs(v.end(&clip)? - v.start(&clip)?);
    let mut prepared = Vec::new();
    for point in points {
        let Some(o) = point.as_object() else { return Err(Error::invalid("Invalid Premiere keyframe")) };
        let t = num(o.get("time"), f64::NAN)?;
        let val = num(o.get("value"), f64::NAN)?;
        if !t.is_finite() || !val.is_finite() || !(0.0..=duration + 0.001).contains(&t) || !(low..=high).contains(&val)
        {
            return Err(Error::invalid("Invalid Premiere keyframe time or value"));
        }
        prepared.push((py::round(t, 5), py::round(val, 5)));
    }
    let mut times: Vec<f64> = prepared.iter().map(|x| x.0).collect();
    times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if times.windows(2).any(|w| w[0] == w[1]) {
        return Err(Error::invalid("Duplicate Premiere keyframe time"));
    }
    let existing = v.read_keys(Some(param), &clip, decode)?;
    let wanted: Vec<Json> = prepared.iter().map(|(t, x)| serde_json::json!({"time": t, "value": x})).collect();
    if existing == wanted {
        return Ok(());
    }
    let audio = is_audio(p, &clip);
    let base = if audio { secs(v.source_ticks(&clip, "InPoint")?) } else { secs(v.start(&clip)?) };
    let rate = if audio { v.speed(&clip)? } else { 1.0 };
    let keys: Vec<(i64, f64)> =
        prepared.iter().map(|(t, x)| Ok((ticks_of(base + t * rate)?, encode(*x)))).collect::<Result<_>>()?;
    set_linear_keyframes(&mut p.doc.root.children[param], &keys)
}

/// `premiere_effects.apply_extended`.
pub fn apply_extended(mut p: Parts, clip: &TrackItem, item: &Map<String, Json>) -> Result<()> {
    let elem = clip.elem;
    let empty = Map::new();
    let automation = match item.get("keyframes") {
        None | Some(Json::Null) => &empty,
        Some(Json::Object(m)) => m,
        Some(_) => return Err(Error::invalid("Invalid transform keyframes")),
    };
    let has = |k: &str| py::truthy(automation.get(k));
    if has("x") || has("y") {
        return Err(Error::invalid(
            "Premiere export cannot preserve animated position yet. Save a Splice working copy to keep it.",
        ));
    }
    let style = item.get("titleStyle").and_then(Json::as_object).cloned().unwrap_or_default();
    let clip = current(&p, elem);
    if let Some(text) = view(&p).component(&clip, "AE.ADBE Text").cloned() {
        if let Some(pos) =
            param_of(&p, Some(&text), "Position").filter(|_| style.contains_key("x") || style.contains_key("y"))
        {
            let wanted = [num(style.get("x"), 50.0)? / 100.0, num(style.get("y"), 50.0)? / 100.0];
            let now = view(&p).param(pos).value()?;
            let differs = match &now {
                Some(Value::List(v)) => wanted.iter().zip(v).any(|(a, b)| (a - b).abs() > 0.00001),
                _ => true,
            };
            if differs {
                if time_varying(&p, pos) {
                    return Err(Error::invalid(
                        "An existing Premiere title position animation needs manual review before replacing it.",
                    ));
                }
                set_value(&mut p.doc.root.children[pos], StaticValue::Point(wanted[0], wanted[1]))?;
            }
        }
        if let Some(size) = param_of(&p, Some(&text), "Scale").filter(|_| style.contains_key("fontSize")) {
            let wanted = num(style.get("fontSize"), 0.0)? / 0.08;
            let now = view(&p).param(size).value()?.and_then(|v| v.number()).unwrap_or(0.0);
            if (wanted - now).abs() > 0.0001 {
                if time_varying(&p, size) {
                    return Err(Error::invalid(
                        "An existing Premiere title size animation needs manual review before replacing it.",
                    ));
                }
                set_value(&mut p.doc.root.children[size], StaticValue::Num(wanted))?;
            }
        }
        if let Some(source) = param_of(&p, Some(&text), "Source Text") {
            // The reference sets the family whenever the style names one (re-storing the payload
            // under a content-derived hash even when it is unchanged).
            if let Some(family) = style.get("fontFamily").filter(|f| py::truthy(Some(f))).and_then(Json::as_str) {
                let raw = view(&p)
                    .param(source)
                    .payload()
                    .ok_or_else(|| Error::invalid("parameter holds no text payload"))?;
                if raw.get(8..12) != Some(&super::flatbuf::TEXT_MAGIC[..]) {
                    return Err(Error::invalid(
                        "only FormattedTextData payloads are writable; this one is a Motion Graphics template control",
                    ));
                }
                let rewritten = super::flatbuf::write_font_family(&raw, family)?;
                write_payload(p.doc, source, &rewritten)?;
            }
            let mut payload = view(&p).param(source).payload().unwrap_or_default();
            let mut changed = false;
            if let Some(align) = style.get("align") {
                if payload.is_empty() {
                    return Err(Error::invalid("This Premiere title has no editable paragraph data."));
                }
                let aligned = super::flatbuf::write_title_alignment(&payload, align.as_str().unwrap_or(""))?;
                changed = aligned != payload;
                payload = aligned;
            }
            for (key, slot, default) in [("color", 2, "#ffffff"), ("strokeColor", 4, "#000000")] {
                let Some(value) = style.get(key).filter(|v| !v.is_null()) else { continue };
                let stored = if payload.is_empty() { None } else { super::flatbuf::read_style_color(&payload, slot)? };
                let text = match value {
                    Json::String(s) => s.clone(),
                    other => other.to_string(),
                };
                if text.to_lowercase() == default && stored.is_none() {
                    continue;
                }
                if stored.map(py::hex_color).as_deref() != Some(text.to_lowercase().as_str()) {
                    let what = if key == "color" { "text colour" } else { "outline colour" };
                    return Err(super::not_saved(&format!("A changed title {what}")));
                }
            }
            if style.contains_key("strokeWidth") {
                let width = num(style.get("strokeWidth"), 0.0)?;
                let prior = if payload.is_empty() { None } else { super::flatbuf::read_style_float(&payload, 6)? };
                if !width.is_finite() || !(0.0..=8.0).contains(&width) {
                    return Err(Error::invalid("Invalid title outline width"));
                }
                if (width != 0.0 || prior.is_some()) && prior.is_none_or(|p| (width - p).abs() > 0.0001) {
                    if super::flatbuf::text_run_count(&payload)? > 1 {
                        return Err(Error::invalid(
                            "Premiere export cannot change outlines on a title with multiple text styles. Save a Splice working copy to keep this edit.",
                        ));
                    }
                    payload = super::flatbuf::write_style_float(&payload, 6, width)?;
                    if width != 0.0 {
                        payload = super::flatbuf::write_style_flag(&payload, 5)?;
                    }
                    changed = true;
                }
            }
            if changed {
                write_payload(p.doc, source, &payload)?;
            }
        }
    }
    let transform = item.get("transform").and_then(Json::as_object).cloned().unwrap_or_default();
    if !transform.is_empty() {
        let clip = current(&p, elem);
        let mut motion = view(&p).component(&clip, "AE.ADBE Motion").cloned();
        let neutral = [("x", 0.0), ("y", 0.0), ("scale", 100.0), ("rotation", 0.0)];
        let mut non_neutral = false;
        for (k, d) in neutral {
            if num(transform.get(k), d)? != d {
                non_neutral = true;
            }
        }
        if motion.is_none() && (non_neutral || has("scale") || has("rotation")) {
            motion = Some(attach(&mut p, elem, "motion", None, None)?);
        }
        if let Some(m) = motion {
            if let Some(pos) = param_of(&p, Some(&m), "Position")
                .filter(|_| transform.contains_key("x") || transform.contains_key("y"))
            {
                let wanted = [0.5 + num(transform.get("x"), 0.0)? / 100.0, 0.5 + num(transform.get("y"), 0.0)? / 100.0];
                let differs = match view(&p).param(pos).value()? {
                    Some(Value::List(v)) => wanted.iter().zip(&v).any(|(a, b)| (a - b).abs() > 0.00001),
                    _ => true,
                };
                if differs {
                    if time_varying(&p, pos) {
                        return Err(Error::invalid(
                            "An existing Premiere Motion animation needs manual review before replacing it.",
                        ));
                    }
                    set_value(&mut p.doc.root.children[pos], StaticValue::Point(wanted[0], wanted[1]))?;
                }
            }
            for (key, name) in [("scale", "Scale"), ("rotation", "Rotation")] {
                let Some(param) = param_of(&p, Some(&m), name) else { continue };
                if !transform.contains_key(key) {
                    continue;
                }
                let wanted = num(transform.get(key), 0.0)?;
                let now = view(&p).param(param).value()?.and_then(|v| v.number()).unwrap_or(0.0);
                if (wanted - now).abs() > 0.0001 {
                    if time_varying(&p, param) {
                        return Err(Error::invalid(
                            "An existing Premiere Motion animation needs manual review before replacing it.",
                        ));
                    }
                    set_value(&mut p.doc.root.children[param], StaticValue::Num(wanted))?;
                }
            }
        }
    }
    for (key, name) in [("scale", "Scale"), ("rotation", "Rotation")] {
        if !has(key) {
            continue;
        }
        let clip = current(&p, elem);
        let motion = match view(&p).component(&clip, "AE.ADBE Motion").cloned() {
            Some(m) => m,
            None => attach(&mut p, elem, "motion", None, None)?,
        };
        let param = param_of(&p, Some(&motion), name)
            .ok_or_else(|| Error::invalid(format!("Premiere Motion has no {name} parameter")))?;
        let base = num(transform.get(key), if key == "scale" { 100.0 } else { 0.0 })?;
        let now = view(&p).param(param).value()?.and_then(|v| v.number()).unwrap_or(0.0);
        if !time_varying(&p, param) && (now - base).abs() > 0.0001 {
            set_value(&mut p.doc.root.children[param], StaticValue::Num(base))?;
        }
        let (low, high) = if key == "scale" { (10.0, 400.0) } else { (-180.0, 180.0) };
        apply_scalar_keys(&mut p, param, elem, &automation[key], &|v| v, &|v| v, low, high)?;
    }
    let opacity = num(item.get("opacity"), 100.0)?;
    if !opacity.is_finite() || !(0.0..=100.0).contains(&opacity) {
        return Err(Error::invalid("Invalid clip opacity"));
    }
    let clip = current(&p, elem);
    let component = view(&p).component(&clip, "AE.ADBE Opacity").cloned();
    if has("opacity") || opacity != 100.0 || (component.is_some() && item.contains_key("opacity")) {
        let component = match component {
            Some(c) => c,
            None => attach(&mut p, elem, "opacity", None, None)?,
        };
        let param = param_of(&p, Some(&component), "Opacity")
            .ok_or_else(|| Error::invalid("Premiere Opacity has no Opacity parameter"))?;
        let now = view(&p).param(param).value()?.and_then(|v| v.number()).unwrap_or(0.0);
        if has("opacity") {
            if !time_varying(&p, param) && (now - opacity).abs() > 0.0001 {
                set_value(&mut p.doc.root.children[param], StaticValue::Num(opacity))?;
            }
            apply_scalar_keys(&mut p, param, elem, &automation["opacity"], &|v| v, &|v| v, 0.0, 100.0)?;
        } else if automation.get("opacity").and_then(Json::as_array).is_some_and(Vec::is_empty)
            && time_varying(&p, param)
        {
            let e = &mut p.doc.root.children[param];
            e.remove_named("Keyframes");
            e.remove_named("IsTimeVarying");
            set_value(e, StaticValue::Num(opacity))?;
        } else if (now - opacity).abs() > 0.0001 {
            if time_varying(&p, param) {
                return Err(Error::invalid(
                    "An existing Premiere opacity animation needs manual review before replacing it.",
                ));
            }
            set_value(&mut p.doc.root.children[param], StaticValue::Num(opacity))?;
        }
    }
    if py::truthy(item.get("pan")) {
        return Err(Error::invalid(
            "Premiere export cannot preserve audio pan yet. Save a Splice working copy to keep this edit.",
        ));
    }
    let fade_in = num(item.get("fadeIn"), 0.0)?;
    let fade_out = num(item.get("fadeOut"), 0.0)?;
    if !fade_in.is_finite() || !fade_out.is_finite() || fade_in.min(fade_out) < 0.0 {
        return Err(Error::invalid("Invalid audio fade"));
    }
    let audio = p.doc.root.children[elem].tag == "AudioClipTrackItem";
    if has("volume") {
        if fade_in != 0.0 || fade_out != 0.0 {
            return Err(Error::invalid(
                "Premiere export cannot combine audio gain keyframes with clip fades. Save a Splice working copy to keep both.",
            ));
        }
        if !audio {
            return Err(Error::invalid(
                "Premiere export cannot preserve camera sound gain keyframes on a video-only clip.",
            ));
        }
        let clip = current(&p, elem);
        let comp = match view(&p).volume_component(&clip).cloned() {
            Some(c) => c,
            None => attach(&mut p, elem, "volume", None, None)?,
        };
        let level = param_of(&p, Some(&comp), "Level")
            .ok_or_else(|| Error::invalid("Premiere volume has no Level parameter"))?;
        apply_scalar_keys(&mut p, level, elem, &automation["volume"], &|v| v * 100.0, &|v| v / 100.0, 0.0, 200.0)?;
    }
    if fade_in != 0.0 || fade_out != 0.0 {
        if !audio {
            return Err(Error::invalid("Premiere export cannot preserve camera sound fades on a video-only clip."));
        }
        let clip = current(&p, elem);
        let comp = match view(&p).volume_component(&clip).cloned() {
            Some(c) => c,
            None => attach(&mut p, elem, "volume", None, None)?,
        };
        let level = param_of(&p, Some(&comp), "Level")
            .ok_or_else(|| Error::invalid("Premiere volume has no Level parameter"))?;
        if time_varying(&p, level) {
            let clip = current(&p, elem);
            let original = view(&p).read_extended(&clip)?;
            if !(py::truthy(original.get("fadeIn")) || py::truthy(original.get("fadeOut"))) {
                return Err(Error::invalid(
                    "An existing Premiere audio envelope needs manual review before replacing it.",
                ));
            }
        }
        let clip = current(&p, elem);
        let v = view(&p);
        let duration = secs(v.end(&clip)? - v.start(&clip)?);
        let (head, tail) = (fade_in.min(duration), fade_out.min(duration));
        let volume = num(item.get("volume"), 100.0)?;
        let mut points: Vec<f64> = vec![0.0, duration];
        if head + tail > duration {
            points.push(duration * head / (head + tail));
        } else {
            points.push(head);
            points.push(duration - tail);
        }
        points.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        points.dedup();
        let keys: Vec<Json> = points
            .iter()
            .map(|&t| {
                let a = if head != 0.0 { t / head } else { 1.0 };
                let b = if tail != 0.0 { (duration - t) / tail } else { 1.0 };
                serde_json::json!({"time": t, "value": volume * 1f64.min(a).min(b)})
            })
            .collect();
        apply_scalar_keys(&mut p, level, elem, &Json::Array(keys), &|v| v * 100.0, &|v| v / 100.0, 0.0, 200.0)?;
    }
    let _ = model::TICKS_PER_SECOND;
    Ok(())
}

/// `write_payload_element`: store a rewritten payload on a parameter's `StartKeyframeValue`
/// under a fresh content-derived hash (refused when it is the stored copy others reference).
pub fn write_payload(doc: &mut super::document::Document, param: usize, payload: &[u8]) -> Result<()> {
    use base64::Engine;
    let element = doc.root.children[param]
        .find("StartKeyframeValue")
        .ok_or_else(|| Error::invalid("parameter holds no text payload"))?;
    let old = element.get("BinaryHash").map(str::to_string);
    if let Some(old) = old.filter(|_| !element.text_str().trim().is_empty()) {
        let referenced = doc
            .root
            .iter()
            .into_iter()
            .filter(|e| e.get("BinaryHash") == Some(old.as_str()) && e.text_str().trim().is_empty())
            .count();
        if referenced > 0 {
            return Err(Error::invalid(
                "this element carries the stored payload others reference; rewriting it is not supported yet",
            ));
        }
    }
    let e = doc.root.children[param].find_mut("StartKeyframeValue").expect("found");
    e.set("BinaryHash", &super::flatbuf::payload_hash(payload));
    e.text = Some(format!("{}\n\t\t", base64::engine::general_purpose::STANDARD.encode(payload)));
    doc.reset_payloads();
    Ok(())
}
