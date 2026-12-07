//! Opening projects made by the reference (Electron) application so they keep their look.
//!
//! The reference reads every source whose stream carries no matrix tag as BT.601 (unless the
//! media item's `colorMatrix` says otherwise), and maps sources tagged SMPTE 240M or FCC to
//! BT.601 as well on its grade path (`color_grade.py` `source_matrix`). This engine's own default for untagged
//! sources is the industry convention (BT.709 from 720 lines, BT.601 below; see
//! `docs/native/architecture.md`, "Untagged colour"). So when a reference project is opened or
//! converted, [`apply_reference_colour_rule`] writes the reference's reading into the project:
//!
//! * an untagged Y'CbCr source with no `colorMatrix` gets `colorMatrix: "bt601"` (which the
//!   engine applies to what the stream leaves untagged, as the reference does);
//! * a source tagged 240M or FCC gets `colorMatrixOverride: "bt601"`, which replaces the tag
//!   where the clip is graded (the reference's grade path; ungraded, FFmpeg reads the tag);
//! * an R'G'B' movie (QuickTime Animation, an R'G'B' screen recording) with no `colorTransfer`
//!   gets `colorTransfer: "bt709"`: the reference reads its code values as the Rec. 709 signal,
//!   where the engine would guess sRGB below 720 lines (a 128 grey read as 115). A transfer the
//!   stream tags still wins; picture files are read the reference's way by the compositor.
//!
//! Projects in the native format are left alone: new projects use the engine's defaults. The
//! rule needs each source's tags, so it takes a probe ([`probe_colour`] opens the file and
//! decodes its first picture). `splice convert`, and every `splice` command that opens a
//! reference project, go through [`open_project`]; the application should too.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use splice_media::Matrix;
use splice_model::ModelError;
use splice_model::schema::{Media, MediaKind, Project};

/// What the rule needs to know about a source's first picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbedColour {
    /// Y'CbCr samples (an RGB still has no matrix to choose).
    pub ycbcr: bool,
    /// The matrix the stream tags, `None` when it tags none.
    pub tagged: Option<Matrix>,
}

/// What the rule did.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct ColourRuleReport {
    /// Untagged sources given `colorMatrix: "bt601"`.
    pub untagged_bt601: Vec<String>,
    /// 240M- or FCC-tagged sources given `colorMatrixOverride: "bt601"`.
    pub forced_bt601: Vec<String>,
    /// R'G'B' movies given `colorTransfer: "bt709"` (applied only where the stream tags none).
    pub rgb_bt709: Vec<String>,
    /// Sources that could not be probed (missing, unreadable), with why: the engine's default
    /// applies to them until the project is opened again with the file present.
    pub unprobed: Vec<(String, String)>,
}

/// The forced matrix written for 240M/FCC sources.
pub const MATRIX_OVERRIDE_FIELD: &str = "colorMatrixOverride";

/// Opens a source and reads its first picture's colour tags.
pub fn probe_colour(path: &Path) -> Result<ProbedColour, String> {
    let options = splice_media::VideoOptions::default();
    let mut d = splice_media::VideoDecoder::open(path, &options).map_err(|e| e.to_string())?;
    let frame = loop {
        match d.next_frame() {
            Ok(Some(f)) => break f,
            Ok(None) => return Err("no picture".into()),
            Err(e) if !e.is_fatal() => continue,
            Err(e) => return Err(e.to_string()),
        }
    };
    let ycbcr = frame.layout.family == splice_media::Family::Yuv;
    let tagged = (!frame.color.guessed.matrix).then_some(frame.color.matrix);
    Ok(ProbedColour { ycbcr, tagged })
}

fn decide(media: &Media, probed: ProbedColour) -> Option<(&'static str, &'static str)> {
    if !probed.ycbcr {
        let movie = !crate::plan::is_still(media);
        return (movie && !media.extra.contains_key("colorTransfer")).then_some(("colorTransfer", "bt709"));
    }
    match probed.tagged {
        None if media.color_matrix.is_none() => Some(("colorMatrix", "bt601")),
        Some(Matrix::Smpte240m | Matrix::Fcc) => Some((MATRIX_OVERRIDE_FIELD, "bt601")),
        _ => None,
    }
}

/// Applies the reference's colour reading to every picture source of `project` (and of its
/// nested sequences). `probe` gives a media item's tags; `Ok(None)` skips it (no file to read).
pub fn apply_reference_colour_rule(
    project: &mut Project,
    probe: &mut dyn FnMut(&Media) -> Result<Option<ProbedColour>, String>,
) -> ColourRuleReport {
    let mut report = ColourRuleReport::default();
    apply(project, probe, &mut report);
    report
}

fn apply(
    project: &mut Project,
    probe: &mut dyn FnMut(&Media) -> Result<Option<ProbedColour>, String>,
    report: &mut ColourRuleReport,
) {
    for media in project.media.iter_mut() {
        if let Some(nested) = Arc::make_mut(media).nested_project.as_deref_mut() {
            apply(nested, probe, report);
            continue;
        }
        let m: &Media = media;
        if m.kind != MediaKind::Video
            || m.parent_media_id.is_some()
            || m.multicam.is_some()
            || m.native_generator.is_some()
            || m.adjustment == Some(true)
        {
            continue;
        }
        match probe(m) {
            Ok(Some(probed)) => {
                if let Some((field, value)) = decide(m, probed) {
                    let id = m.id.to_string();
                    let item = Arc::make_mut(media);
                    if field == "colorMatrix" {
                        item.color_matrix = Some(value.into());
                        report.untagged_bt601.push(id);
                    } else if field == "colorTransfer" {
                        item.extra.insert(field.into(), serde_json::Value::from(value));
                        report.rgb_bt709.push(id);
                    } else {
                        item.extra.insert(field.into(), serde_json::Value::from(value));
                        report.forced_bt601.push(id);
                    }
                }
            }
            Ok(None) => {}
            Err(why) => report.unprobed.push((m.id.to_string(), why)),
        }
    }
}

/// A project as opened: native as stored, or a reference project imported with its look kept.
pub struct Opened {
    pub imported: splice_model::migrate::Imported,
    /// The input was a reference (Electron) project.
    pub from_reference: bool,
    /// What [`apply_reference_colour_rule`] did (empty for native projects).
    pub colour: ColourRuleReport,
}

/// Opens a native or reference project; a reference project gets
/// [`apply_reference_colour_rule`] with [`probe_colour`] over the files `resolve` finds.
pub fn open_project(text: &str, resolve: &dyn Fn(&Media) -> Option<PathBuf>) -> Result<Opened, ModelError> {
    let from_reference =
        serde_json::from_str::<serde_json::Value>(text).ok().is_some_and(|v| v.get("schemaVersion").is_none());
    let mut imported = splice_model::migrate::open_any(text)?;
    let colour = if from_reference {
        apply_reference_colour_rule(&mut imported.project, &mut |m| match resolve(m) {
            Some(path) => probe_colour(&path).map(Some),
            None => Err("the file was not found".into()),
        })
    } else {
        ColourRuleReport::default()
    };
    Ok(Opened { imported, from_reference, colour })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_sets_bt601_where_the_reference_reads_it_and_nowhere_else() {
        let media = |id: &str, extra: &str| {
            format!(r#"{{"id": "{id}", "name": "{id}", "src": "/x/{id}.mov", "type": "video", "duration": 1{extra}}}"#)
        };
        let nested = r#"{"name": "n", "width": 64, "height": 36, "fps": 25,
            "media": [{"id": "inner", "name": "inner", "src": "/x/inner.mov", "type": "video", "duration": 1}], "clips": []}"#;
        let text = format!(
            r#"{{"name": "p", "width": 64, "height": 36, "fps": 25, "clips": [], "media": [{}, {}, {}, {}, {}, {}, {}, {}]}}"#,
            media("untagged", ""),
            media("tagged709", ""),
            media("smpte240", ""),
            media("explicit", r#", "colorMatrix": "bt709""#),
            media("rgb", ""),
            media("rgbstill", r#", "still": true"#),
            media("gone", ""),
            media("nest", &format!(r#", "nestedProject": {nested}"#)),
        );
        let mut p = splice_model::migrate::open_any(&text).unwrap().project;
        let report = apply_reference_colour_rule(&mut p, &mut |m: &Media| {
            let id: &str = &m.id;
            Ok(Some(match id {
                "tagged709" => ProbedColour { ycbcr: true, tagged: Some(Matrix::Bt709) },
                "smpte240" => ProbedColour { ycbcr: true, tagged: Some(Matrix::Smpte240m) },
                "rgb" | "rgbstill" => ProbedColour { ycbcr: false, tagged: None },
                "gone" => return Err("missing".into()),
                _ => ProbedColour { ycbcr: true, tagged: None },
            }))
        });
        let get = |p: &Project, id: &str| p.media_by_id(id).unwrap().clone();
        assert_eq!(get(&p, "untagged").color_matrix.as_deref(), Some("bt601"));
        assert_eq!(get(&p, "tagged709").color_matrix, None);
        assert_eq!(get(&p, "smpte240").extra.get(MATRIX_OVERRIDE_FIELD).and_then(|v| v.as_str()), Some("bt601"));
        assert_eq!(get(&p, "explicit").color_matrix.as_deref(), Some("bt709"));
        assert_eq!(get(&p, "rgb").color_matrix, None);
        // An R'G'B' movie is read as the Rec. 709 signal where its stream tags no transfer (a tag
        // still wins); a picture file is left to the compositor.
        assert_eq!(get(&p, "rgb").extra.get("colorTransfer").and_then(|v| v.as_str()), Some("bt709"));
        assert!(get(&p, "rgbstill").extra.keys().all(|k| !k.to_ascii_lowercase().contains("transfer")));
        assert_eq!(report.rgb_bt709, ["rgb"]);
        let inner = get(&p, "nest").nested_project.clone().unwrap();
        assert_eq!(inner.media_by_id("inner").unwrap().color_matrix.as_deref(), Some("bt601"));
        assert_eq!(report.untagged_bt601, ["untagged", "inner"]);
        assert_eq!(report.forced_bt601, ["smpte240"]);
        assert_eq!(report.unprobed, [("gone".to_string(), "missing".to_string())]);
    }
}
