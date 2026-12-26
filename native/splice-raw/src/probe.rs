//! What a RAW file says about itself (the reference's `probe_raw` for CinemaDNG and the
//! ARRIRAW frame header; for the other vendor formats the format and its decoder's state:
//! their container metadata — R3D headers, `.RMD` and `.sidecar` looks, QuickTime timecode —
//! is read at import by the reference's ingest, whose media record the engine uses).

use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::bridge::{self, Bridge};
use crate::sequence::Sequence;
use crate::settings::RawFormat;
use crate::vendor::{self, Tool};
use crate::{Error, Result};

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Probe {
    pub raw_format: String,
    pub raw_format_label: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// `num/den`.
    pub rate: Option<String>,
    pub frame_count: Option<u64>,
    pub still: bool,
    pub timecode: Option<String>,
    pub drop_frame: bool,
    pub reel: Option<String>,
    pub camera: Option<String>,
    /// What the file recorded (the clip's settings default to these).
    pub raw_defaults: serde_json::Value,
    /// Fields Splice had to fill in.
    pub raw_estimated: Vec<String>,
    pub raw_decoder_available: bool,
    pub raw_decoder: Option<String>,
    pub raw_decoder_message: Option<String>,
    pub raw_audio_path: Option<String>,
    pub raw_metadata: serde_json::Value,
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Probes a RAW file (`format`: detected by the caller for `.mxf`).
pub fn probe(path: &Path, format: Option<RawFormat>) -> Result<Probe> {
    probe_until(path, format, &AtomicBool::new(false))
}

/// [`probe`], given up when `cancel` is set (the project it is for was closed).
pub fn probe_until(path: &Path, format: Option<RawFormat>, cancel: &AtomicBool) -> Result<Probe> {
    let format = format
        .or_else(|| vendor::detect(path))
        .ok_or_else(|| Error::Unsupported(format!("{} is not a camera RAW file", name_of(path))))?;
    match format {
        RawFormat::Cinemadng => probe_dng(path),
        RawFormat::Arriraw
            if matches!(
                path.extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref(),
                Some("ari" | "arx")
            ) =>
        {
            probe_ari(path)
        }
        f => {
            let mut p = Probe {
                raw_format: f.id().into(),
                raw_format_label: vendor::format_label(f).into(),
                ..Default::default()
            };
            let bridge = decoder_state(&mut p, f, &name_of(path));
            p.still = f == RawFormat::StillRaw;
            if let Some(b) = bridge {
                ask_bridge(&mut p, b, path, cancel);
            }
            Ok(p)
        }
    }
}

/// What the vendor's library reads from a clip: its size, rate, length, timecode and camera, and the
/// values it was filmed (or, with a `.sidecar`, last graded) with.
fn ask_bridge(p: &mut Probe, b: Bridge, path: &Path, cancel: &AtomicBool) {
    match bridge::pool().info(&bridge::Clip::of(b, path), cancel) {
        Ok((c, library)) => {
            let (num, den) = bridge::fraction(c.rate);
            p.width = Some(c.width);
            p.height = Some(c.height);
            p.rate = Some(format!("{num}/{den}"));
            p.frame_count = Some(c.frames);
            // A semicolon before the frames is a drop-frame count, as everywhere.
            p.drop_frame = c.timecode.as_ref().is_some_and(|t| t.contains(';'));
            p.timecode = c.timecode;
            p.camera = c.camera;
            let mut d = serde_json::Map::new();
            for (k, v) in [
                ("iso", c.iso.map(serde_json::Value::from)),
                ("kelvin", c.kelvin.map(Into::into)),
                ("tint", c.tint.map(Into::into)),
                ("exposure", c.exposure.map(Into::into)),
            ] {
                if let Some(v) = v {
                    d.insert(k.into(), v);
                }
            }
            p.raw_defaults = d.into();
            p.raw_metadata = serde_json::json!({ "library": library.version, "sidecar": c.sidecar });
        }
        // The clip comes in all the same; the monitor says the same words where its picture would be.
        Err(e) => {
            p.raw_decoder_available = false;
            p.raw_decoder_message = Some(format!("{}: {e}", name_of(path)));
        }
    }
}

/// Fills in the decoder, and gives the bridge if that is what decodes it.
fn decoder_state(p: &mut Probe, f: RawFormat, name: &str) -> Option<Bridge> {
    if f == RawFormat::ProresRaw {
        p.raw_decoder_available = true;
        p.raw_decoder = Some("FFmpeg prores_raw".into());
        return None;
    }
    let r = vendor::resolve(vendor::backend_for(f).id);
    p.raw_decoder_available = r.available;
    p.raw_decoder = r.path.as_deref().map(|x| match Tool::of(x) {
        Tool::Contract => x.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        t => t.name().to_owned(),
    });
    if !r.available {
        p.raw_decoder_message = Some(vendor::missing_message(&r, f, name));
    }
    let bridge = r.bridge();
    if bridge.is_some() {
        let version = r.version.filter(|v| !v.is_empty()).unwrap_or_else(|| "(version unknown)".into());
        p.raw_decoder = Some(format!("Blackmagic RAW library {version}"));
    }
    bridge
}

fn probe_dng(path: &Path) -> Result<Probe> {
    let seq = Sequence::detect(path)?;
    let (_, meta) = crate::dng::read(seq.first_frame())?;
    let mut p = Probe {
        raw_format: "cinemadng".into(),
        raw_format_label: format!("CinemaDNG {}-bit", meta.bits_per_sample),
        width: Some(meta.width),
        height: Some(meta.height),
        rate: meta.fps.map(|(n, d)| format!("{n}/{d}")),
        frame_count: seq.is_sequence.then_some(seq.frames.len() as u64),
        still: !seq.is_sequence,
        timecode: meta.timecode.clone(),
        drop_frame: meta.drop_frame,
        reel: meta.reel.clone().or_else(|| (!seq.prefix.is_empty()).then(|| seq.prefix.chars().take(16).collect())),
        camera: meta.camera_known.then(|| meta.camera.clone()),
        raw_audio_path: seq.audio_path.as_ref().map(|a| a.display().to_string()),
        ..Default::default()
    };
    let mut defaults = serde_json::Map::new();
    if let Some(iso) = meta.iso {
        defaults.insert("iso".into(), iso.into());
    }
    if meta.white_balance_known {
        defaults.insert("kelvin".into(), meta.kelvin.into());
        defaults.insert("tint".into(), meta.tint.into());
    }
    p.raw_defaults = defaults.into();
    let mut est = Vec::new();
    if meta.fps.is_none() {
        est.push("fps");
        p.rate = Some("24/1".into());
    }
    if meta.timecode.is_none() {
        est.push("timecode");
    }
    if meta.iso.is_none() {
        est.push("iso");
    }
    if !meta.white_balance_known {
        est.extend(["kelvin", "tint"]);
    }
    if !meta.camera_known {
        est.push("camera");
    }
    p.raw_estimated = est.into_iter().map(String::from).collect();
    if meta.builtin_decodable {
        p.raw_decoder_available = true;
        p.raw_decoder = Some(format!(
            "Built-in CinemaDNG ({}-bit {}{})",
            meta.bits_per_sample,
            meta.cfa_name,
            if meta.compression == 7 { ", lossless JPEG" } else { "" }
        ));
    } else {
        decoder_state(&mut p, RawFormat::StillRaw, &name_of(path));
        if !p.raw_decoder_available {
            p.raw_decoder_message = Some(vendor::missing_decoder_message(RawFormat::StillRaw, &name_of(path)));
        }
    }
    p.raw_metadata = serde_json::json!({
        "bitDepth": meta.bits_per_sample,
        "bayerPattern": meta.cfa_name,
        "isSequence": seq.is_sequence,
        "compressed": meta.compressed,
        "compression": meta.compression,
        "missingFrames": seq.missing_frames,
        "missingFrameRanges": seq.missing_frame_ranges,
        "audioWarning": seq.audio_warning,
        "linearizationTable": meta.linearized,
        "opcodeListsIgnored": meta.opcode_lists,
        "reelSource": if meta.reel.is_some() { "ReelName tag" } else { "file name" },
    });
    Ok(p)
}

fn probe_ari(path: &Path) -> Result<Probe> {
    let name = name_of(path);
    let size = std::fs::metadata(path).map_err(|e| Error::Io(path.to_path_buf(), e.kind()))?.len();
    if size < 732 {
        return Err(Error::Malformed(format!("{name} is truncated (not a valid ARRIRAW frame)")));
    }
    let mut head = vec![0u8; 4096.min(size as usize)];
    {
        use std::io::Read;
        let mut f = std::fs::File::open(path).map_err(|e| Error::Io(path.to_path_buf(), e.kind()))?;
        f.read_exact(&mut head).map_err(|e| Error::Io(path.to_path_buf(), e.kind()))?;
    }
    if &head[..4] != b"ARRI" {
        return Err(Error::Malformed(format!("{name} is not an ARRIRAW frame (missing ARRI magic)")));
    }
    let w = u32::from_le_bytes(head[20..24].try_into().unwrap_or_default());
    let h = u32::from_le_bytes(head[24..28].try_into().unwrap_or_default());
    let model: String = head[668..732]
        .split(|&b| b == 0)
        .next()
        .unwrap_or(&[])
        .iter()
        .map(|&b| b as char)
        .filter(|c| !c.is_control())
        .collect();
    let seq = Sequence::detect(path)?;
    let mut p = Probe {
        raw_format: "arriraw".into(),
        raw_format_label: "ARRIRAW".into(),
        width: (16..=16384).contains(&w).then_some(w),
        height: (16..=16384).contains(&h).then_some(h),
        frame_count: seq.is_sequence.then_some(seq.frames.len() as u64),
        still: !seq.is_sequence,
        camera: Some(model.trim().to_owned()).filter(|m| !m.is_empty()),
        reel: (!seq.prefix.is_empty()).then(|| seq.prefix.chars().take(16).collect()),
        raw_audio_path: seq.audio_path.as_ref().map(|a| a.display().to_string()),
        rate: Some("24/1".into()),
        raw_estimated: vec!["fps".into(), "timecode".into(), "iso".into(), "kelvin".into(), "tint".into()],
        raw_metadata: serde_json::json!({ "isSequence": seq.is_sequence }),
        ..Default::default()
    };
    decoder_state(&mut p, RawFormat::Arriraw, &name);
    Ok(p)
}
