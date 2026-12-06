//! Splice's adjustments on Premiere effect components, read side (`premiere_effects.read`,
//! `read_extended`).

use serde_json::{Map, Value as Json, json};

use super::flatbuf;
use super::model::{Component, TrackItem, View, secs};
use super::params::{Param, Value, not_number};
use crate::py;
use crate::{Error, Result};

/// Lumetri layer names Splice writes for brightness.
pub const BRIGHTNESS_LAYERS: [&str; 2] = ["Splice Brightness", "Splice HDR Brightness"];

/// A number the reference keeps as int (its fallback) or float (a stored value).
#[derive(Debug, Clone, Copy)]
pub enum N {
    /// Python int.
    I(i64),
    /// Python float.
    F(f64),
}

impl N {
    /// As f64.
    pub fn f(self) -> f64 {
        match self {
            N::I(i) => i as f64,
            N::F(f) => f,
        }
    }

    /// As JSON.
    pub fn json(self) -> Json {
        match self {
            N::I(i) => py::int(i),
            N::F(f) => py::num(f),
        }
    }

    /// `int + N`.
    pub fn add_int(self, a: i64) -> N {
        match self {
            N::I(i) => N::I(i + a),
            N::F(f) => N::F(f + a as f64),
        }
    }
}

impl View<'_> {
    /// A component by match name.
    pub fn component<'c>(&self, clip: &'c TrackItem, name: &str) -> Option<&'c Component> {
        clip.components.iter().find(|c| self.match_name(c) == name)
    }

    /// A component parameter by display name.
    pub fn parameter(&self, comp: Option<&Component>, name: &str) -> Option<usize> {
        comp?.params.iter().copied().find(|&p| self.param_name(p) == name)
    }

    /// A parameter view.
    pub fn param(&self, p: usize) -> Param<'_> {
        Param { e: self.obj(p), doc: self.doc }
    }

    /// `_value`: a finite stored number, else the fallback.
    pub fn value(&self, comp: Option<&Component>, name: &str, fallback: N) -> Result<N> {
        let Some(p) = self.parameter(comp, name) else { return Ok(fallback) };
        match self.param(p).value()? {
            Some(v) => match v.number() {
                Some(f) if f.is_finite() => Ok(match v {
                    Value::Bool(b) => N::I(b as i64),
                    _ => N::F(f),
                }),
                _ => Ok(fallback),
            },
            None => Ok(fallback),
        }
    }

    fn is_audio_item(&self, clip: &TrackItem) -> bool {
        self.obj(clip.elem).tag == "AudioClipTrackItem"
    }

    /// `_read_keys`.
    pub fn read_keys(&self, param: Option<usize>, clip: &TrackItem, convert: &dyn Fn(f64) -> f64) -> Result<Vec<Json>> {
        let Some(p) = param else { return Ok(vec![]) };
        let param = self.param(p);
        if !param.is_time_varying() {
            return Ok(vec![]);
        }
        let audio = self.is_audio_item(clip);
        let base = if audio { secs(self.source_ticks(clip, "InPoint")?) } else { secs(self.start(clip)?) };
        let rate = if audio { self.speed(clip)? } else { 1.0 };
        let duration = secs(self.end(clip)? - self.start(clip)?);
        let mut points = Vec::new();
        let mut times = Vec::new();
        for key in param.keys()? {
            let v = param.value_at_key(key)?.and_then(|v| v.number()).ok_or_else(|| not_number(param.name()))?;
            let t = py::round((secs(key) - base) / rate, 5);
            times.push(t);
            points.push(json!({"time": py::num(t), "value": py::num(py::round(convert(v), 5))}));
        }
        if times.iter().any(|&t| t < -0.001 || t > duration + 0.001) {
            return Ok(vec![]);
        }
        Ok(points)
    }

    /// The Lumetri layer and the Splice brightness layer.
    pub fn lumetri_layers<'c>(&self, clip: &'c TrackItem) -> (Option<&'c Component>, Option<&'c Component>) {
        let mut lumetri = None;
        let mut brightness = None;
        for c in &clip.components {
            if self.match_name(c) != "AE.ADBE Lumetri" {
                continue;
            }
            let instance = self.obj(c.elem).find_text("Component/InstanceName");
            if instance.is_some_and(|n| BRIGHTNESS_LAYERS.contains(&n)) {
                if brightness.is_none() {
                    brightness = Some(c);
                }
            } else if lumetri.is_none() {
                lumetri = Some(c);
            }
        }
        (lumetri, brightness)
    }

    /// The clip's `Internal Volume…` component.
    pub fn volume_component<'c>(&self, clip: &'c TrackItem) -> Option<&'c Component> {
        clip.components.iter().find(|c| self.match_name(c).starts_with("Internal Volume"))
    }

    /// `premiere_effects.read`: the colour adjustments and the static volume.
    pub fn read_effects(&self, clip: &TrackItem) -> Result<(Map<String, Json>, Json)> {
        let (lumetri, layer) = self.lumetri_layers(clip);
        let volume = self.volume_component(clip);
        let exposure = self.value(layer, "Exposure", N::I(0))?.f();
        let brightness = py::round(100.0 * 2f64.powf(exposure / 2.4), 5);
        let mut color = Map::new();
        color.insert("brightness".into(), if brightness <= 0.01 { py::int(0) } else { py::num(brightness) });
        color.insert("exposure".into(), self.value(lumetri, "Exposure", N::I(0))?.json());
        color.insert("contrast".into(), self.value(lumetri, "Contrast", N::I(0))?.add_int(100).json());
        color.insert("saturation".into(), self.value(lumetri, "Saturation", N::I(100))?.json());
        color.insert("temperature".into(), self.value(lumetri, "Temperature", N::I(0))?.json());
        color.insert("tint".into(), self.value(lumetri, "Tint", N::I(0))?.json());
        // Python's round() keeps an int an int: the default level 1 gives the int 100.
        let volume = match self.value(volume, "Level", N::I(1))? {
            N::I(i) => py::int(100 * i),
            N::F(f) => py::num(py::round(100.0 * f, 5)),
        };
        Ok((color, volume))
    }

    /// `premiere_effects.read_extended`.
    pub fn read_extended(&self, clip: &TrackItem) -> Result<Map<String, Json>> {
        let mut result = Map::new();
        if let Some(text) = self.component(clip, "AE.ADBE Text") {
            let position = self.point(self.parameter(Some(text), "Position"))?;
            let source = self.parameter(Some(text), "Source Text");
            let payload = source.and_then(|p| self.param(p).payload()).filter(|p| !p.is_empty());
            let (fill, stroke, stroke_width) = match &payload {
                Some(p) => (
                    flatbuf::read_style_color(p, 2)?,
                    flatbuf::read_style_color(p, 4)?,
                    flatbuf::read_style_float(p, 6)?,
                ),
                None => (None, None, None),
            };
            let source = source.ok_or_else(|| Error::invalid("Premiere title has no Source Text parameter"))?;
            let family =
                self.param(source).font_family()?.filter(|f| !f.is_empty()).unwrap_or_else(|| "DM Sans".into());
            let scale = self.value(Some(text), "Scale", N::I(100))?.f();
            let mut style = Map::new();
            style.insert("x".into(), py::num(py::round(position[0] * 100.0, 4)));
            style.insert("y".into(), py::num(py::round(position[1] * 100.0, 4)));
            style.insert("fontFamily".into(), Json::from(family));
            style.insert("fontSize".into(), py::num(py::round(scale * 0.08, 4)));
            style.insert("color".into(), Json::from(fill.map(py::hex_color).unwrap_or_else(|| "#ffffff".into())));
            style.insert(
                "strokeColor".into(),
                Json::from(stroke.map(py::hex_color).unwrap_or_else(|| "#000000".into())),
            );
            style.insert(
                "strokeWidth".into(),
                match stroke_width {
                    Some(w) if w != 0.0 => py::num(py::round(w, 4)),
                    _ => py::int(0),
                },
            );
            if let Some(p) = self.param(source).payload().filter(|p| !p.is_empty())
                && let Some(align) = flatbuf::title_alignment(&p)?
            {
                style.insert("align".into(), Json::from(align));
            }
            result.insert("titleStyle".into(), Json::Object(style));
        }
        if let Some(motion) = self.component(clip, "AE.ADBE Motion") {
            let position = self.point(self.parameter(Some(motion), "Position"))?;
            let mut t = Map::new();
            t.insert("x".into(), py::num(py::round((position[0] - 0.5) * 100.0, 4)));
            t.insert("y".into(), py::num(py::round((position[1] - 0.5) * 100.0, 4)));
            t.insert("scale".into(), self.value(Some(motion), "Scale", N::I(100))?.json());
            t.insert("rotation".into(), self.value(Some(motion), "Rotation", N::I(0))?.json());
            result.insert("transform".into(), Json::Object(t));
            for (key, name) in [("scale", "Scale"), ("rotation", "Rotation")] {
                let points = self.read_keys(self.parameter(Some(motion), name), clip, &|v| v)?;
                if !points.is_empty() {
                    keyframes(&mut result).insert(key.into(), Json::Array(points));
                }
            }
        }
        let opacity = self.component(clip, "AE.ADBE Opacity");
        if let Some(param) = self.parameter(opacity, "Opacity") {
            result.insert("opacity".into(), self.value(opacity, "Opacity", N::I(100))?.json());
            let points = self.read_keys(Some(param), clip, &|v| v)?;
            if !points.is_empty() {
                keyframes(&mut result).insert("opacity".into(), Json::Array(points));
            }
        }
        let volume = self.volume_component(clip);
        let Some(level) = self.parameter(volume, "Level") else { return Ok(result) };
        let lp = self.param(level);
        if !lp.is_time_varying() {
            return Ok(result);
        }
        let mut keys = Vec::new();
        for t in lp.keys()? {
            keys.push((secs(t), lp.value_at_key(t)?));
        }
        let in_point = secs(self.source_ticks(clip, "InPoint")?);
        let speed = self.speed(clip)?;
        let duration = secs(self.end(clip)? - self.start(clip)?);
        let source_end = in_point + duration * speed;
        if keys.is_empty() || keys.iter().any(|(t, _)| *t < in_point - 0.001 || *t > source_end + 0.001) {
            result.insert("nativeVolumeOutsideTrim".into(), Json::Bool(true));
            return Ok(result);
        }
        let numeric: Option<Vec<(f64, f64)>> =
            keys.iter().map(|(t, v)| v.as_ref().and_then(Value::number).map(|v| (*t, v))).collect();
        if let Some(keys) = numeric.as_ref().filter(|k| (2..=4).contains(&k.len())) {
            let (start, end) = (in_point, source_end);
            let (first, last) = (keys[0], keys[keys.len() - 1]);
            if (first.0 - start).abs() < 0.05 && (last.0 - end).abs() < 0.05 {
                let peak = keys.iter().map(|k| k.1).fold(f64::NEG_INFINITY, f64::max);
                let close = |a: f64, b: f64| (a - b).abs() < 0.00001;
                let n = keys.len();
                let fade_in = (n == 3 || n == 4) && close(first.1, 0.0) && close(keys[1].1, peak);
                let fade_out = (n == 3 || n == 4) && close(last.1, 0.0) && close(keys[n - 2].1, peak);
                if (fade_in || fade_out)
                    && (!fade_in || fade_out || close(last.1, peak))
                    && (!fade_out || fade_in || close(first.1, peak))
                    && keys[1..n - 1].iter().all(|k| close(k.1, peak))
                {
                    result.insert("volume".into(), py::num(py::round(100.0 * peak, 4)));
                    result.insert(
                        "fadeIn".into(),
                        if fade_in { py::num(py::round((keys[1].0 - start) / speed, 4)) } else { py::int(0) },
                    );
                    result.insert(
                        "fadeOut".into(),
                        if fade_out { py::num(py::round((end - keys[n - 2].0) / speed, 4)) } else { py::int(0) },
                    );
                    return Ok(result);
                }
            }
        }
        let points = self.read_keys(Some(level), clip, &|v| v * 100.0)?;
        keyframes(&mut result).insert("volume".into(), Json::Array(points));
        let values: Vec<f64> = keys
            .iter()
            .map(|(_, v)| v.as_ref().and_then(Value::number).ok_or_else(|| not_number("volume")))
            .collect::<Result<_>>()?;
        let peak = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        result.insert("volume".into(), py::num(py::round(100.0 * peak, 4)));
        Ok(result)
    }

    fn point(&self, param: Option<usize>) -> Result<[f64; 2]> {
        match param.map(|p| self.param(p).value()).transpose()?.flatten() {
            Some(Value::List(v)) => {
                if v.len() < 2 {
                    return Err(Error::invalid("Premiere position value has fewer than two coordinates"));
                }
                Ok([v[0], v[1]])
            }
            _ => Ok([0.5, 0.5]),
        }
    }
}

fn keyframes(result: &mut Map<String, Json>) -> &mut Map<String, Json> {
    let entry = result.entry("keyframes").or_insert_with(|| Json::Object(Map::new()));
    match entry {
        Json::Object(m) => m,
        _ => unreachable!("keyframes is always an object"),
    }
}
