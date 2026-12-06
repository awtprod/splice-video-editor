//! Writing component parameters (py-premiere `ComponentParam.value` and `set_keyframes`).

use crate::xml::Element;
use crate::{Error, Result};

const AUDIO_SCALAR: &str = "a714635e-a628-4b27-9d59-77eba47dbc1a";
const SCALAR_CLASSES: [&str; 3] =
    ["fe47129e-6c94-4fc0-95d5-c056a517aaf3", AUDIO_SCALAR, "a4ff2d6e-7ac2-44f8-9d52-17d9ca50e542"];
const BOOL_CLASS: &str = "cc12343e";
const POINT_CLASS: &str = "ca81d347";

fn f32_of(v: f64) -> Result<f64> {
    if !v.is_finite() || v.abs() > f32::MAX as f64 {
        return Err(Error::invalid(format!("value out of float32 range: {v}")));
    }
    Ok(v as f32 as f64)
}

/// Python `f"{x:.{p}g}"`.
pub fn fmt_g(x: f64, p: usize) -> String {
    if x == 0.0 {
        return "0".into();
    }
    let sci = format!("{:.*e}", p.saturating_sub(1), x);
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if exp < -4 || exp >= p as i32 {
        let m = if mant.contains('.') { mant.trim_end_matches('0').trim_end_matches('.') } else { mant };
        format!("{m}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    } else {
        let decimals = (p as i32 - 1 - exp).max(0) as usize;
        let s = format!("{x:.decimals$}");
        if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
    }
}

fn plain(f: f64, digits: usize) -> String {
    let exponent = f.abs().log10().floor() as i64;
    let decimals = (digits as i64 - 1 - exponent).max(0) as usize;
    let s = format!("{f:.decimals$}");
    let s = s.trim_end_matches('0');
    if s.ends_with('.') { format!("{s}0") } else { s.to_string() }
}

/// `_format_scalar`.
pub fn format_scalar(v: f64) -> Result<String> {
    let f = f32_of(v)?;
    if f == f.trunc() && f.abs() < 9.0e15 {
        return Ok(format!("{}.", f as i64));
    }
    let text = fmt_g(f, 12);
    if !text.contains('e') {
        return Ok(text);
    }
    Ok(plain(f, 12))
}

/// `_format_current_value`.
pub fn format_current(v: f64) -> Result<String> {
    let f = f32_of(v)?;
    if f == 0.0 {
        return Ok("0".into());
    }
    let text = fmt_g(f, 17);
    if !text.contains('e') {
        return Ok(text);
    }
    Ok(plain(f, 17))
}

fn tangent(v: f64) -> String {
    if v == v.trunc() && v.abs() < 9.0e15 { format!("{}", v as i64) } else { fmt_g(v, 17) }
}

/// A new static value for a parameter.
pub enum StaticValue {
    /// Scalar.
    Num(f64),
    /// Checkbox.
    Bool(bool),
    /// 2D point.
    Point(f64, f64),
}

/// `ComponentParam.value = ...`.
pub fn set_value(param: &mut Element, value: StaticValue) -> Result<()> {
    if param.find_text("IsTimeVarying") == Some("true") || !param.find_text("Keyframes").unwrap_or("").trim().is_empty()
    {
        return Err(Error::invalid("cannot set a static value on a keyframed parameter"));
    }
    let class = param.get("ClassID").unwrap_or("").to_string();
    let field = match (&value, class.as_str()) {
        (StaticValue::Num(v), c) if SCALAR_CLASSES.contains(&c) => format_scalar(*v)?,
        (StaticValue::Bool(b), c) if c.starts_with(BOOL_CLASS) => {
            if *b {
                "true".into()
            } else {
                "false".into()
            }
        }
        (StaticValue::Point(x, y), c) if c.starts_with(POINT_CLASS) => {
            format!("{}:{}", format_scalar(*x)?, format_scalar(*y)?)
        }
        _ => return Err(Error::invalid("value is only settable on scalar, boolean, point and color parameters")),
    };
    let Some(start) = param.find_mut("StartKeyframe").filter(|e| !e.text_str().is_empty()) else {
        return Err(Error::invalid("parameter has no stored value to set"));
    };
    let mut fields: Vec<String> = start.text_str().split(',').map(str::to_string).collect();
    if fields.len() < 2 {
        return Err(Error::invalid("parameter keyframe is malformed"));
    }
    fields[1] = field;
    start.text = Some(fields.join(","));
    if SCALAR_CLASSES.contains(&class.as_str())
        && let (StaticValue::Num(v), Some(current)) = (&value, param.find_mut("CurrentValue"))
    {
        current.text = Some(format_current(*v)?);
    }
    Ok(())
}

/// `set_keyframes` with linear interpolation (the only kind Splice writes): `(ticks, value)`.
pub fn set_linear_keyframes(param: &mut Element, keys: &[(i64, f64)]) -> Result<()> {
    let class = param.get("ClassID").unwrap_or("").to_string();
    if !SCALAR_CLASSES.contains(&class.as_str()) {
        return Err(Error::invalid("keyframes are only settable on scalar parameters"));
    }
    if keys.is_empty() {
        return Err(Error::invalid("at least one keyframe is required"));
    }
    let mut ordered: Vec<(i64, f64)> = keys.iter().map(|&(t, v)| Ok((t, f32_of(v)?))).collect::<Result<_>>()?;
    ordered.sort_by_key(|k| k.0);
    if ordered.windows(2).any(|w| w[0].0 == w[1].0) {
        return Err(Error::invalid("duplicate keyframe time"));
    }
    let tps = super::model::TICKS_PER_SECOND as f64;
    let mut entries = Vec::new();
    for (i, &(t, v)) in ordered.iter().enumerate() {
        let in_slope = if i > 0 { (v - ordered[i - 1].1) / ((t - ordered[i - 1].0) as f64 / tps) } else { 0.0 };
        let out_slope =
            if i + 1 < ordered.len() { (ordered[i + 1].1 - v) / ((ordered[i + 1].0 - t) as f64 / tps) } else { 0.0 };
        // Linear interpolation is 0 in Premiere's enum.
        entries.push(format!(
            "{t},{},0,0,{},{},{},{}",
            format_scalar(v)?,
            tangent(in_slope),
            tangent(1.0 / 6.0),
            tangent(out_slope),
            tangent(1.0 / 6.0)
        ));
    }
    let text = entries.join(";") + ";";
    if param.find("Keyframes").is_none() {
        if param.find("StartKeyframe").is_none() {
            return Err(Error::invalid("parameter has no stored value to keyframe"));
        }
        let has_flag = param.find("IsTimeVarying").is_some();
        if class == AUDIO_SCALAR {
            if has_flag {
                param.remove_named("IsTimeVarying");
            }
        } else if has_flag {
            if let Some(f) = param.find_mut("IsTimeVarying") {
                f.text = Some("true".into());
            }
        } else {
            let tags: Vec<String> = param.children.iter().map(|c| c.tag.clone()).collect();
            let anchor = ["ParameterControlType", "Name"]
                .iter()
                .find_map(|a| tags.iter().position(|t| t == a))
                .ok_or_else(|| Error::invalid("parameter has no anchor to create <IsTimeVarying>"))?;
            let before = tags
                .get(anchor + 1)
                .cloned()
                .ok_or_else(|| Error::invalid("parameter has no anchor to create <IsTimeVarying>"))?;
            param.insert_before(&before, Element::leaf("IsTimeVarying", "true"))?;
        }
        let anchor = param
            .children
            .iter()
            .position(|c| c.tag == "CurrentValue")
            .or_else(|| param.children.iter().position(|c| c.tag == "StartKeyframe"))
            .expect("checked above");
        let mut k = Element::leaf("Keyframes", "");
        k.tail = param.children[anchor].tail.clone();
        param.children.insert(anchor + 1, k);
    }
    if let Some(k) = param.find_mut("Keyframes") {
        k.text = Some(text);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_py_premiere() {
        assert_eq!(format_scalar(0.35).unwrap(), "0.34999999404");
        assert_eq!(format_current(0.35).unwrap(), "0.34999999403953552");
        assert_eq!(format_scalar(100.0).unwrap(), "100.");
        assert_eq!(format_scalar(0.45).unwrap(), "0.449999988079");
    }
}
