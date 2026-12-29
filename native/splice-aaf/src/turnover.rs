//! The two AAF deliveries (`interchange/aaf/__init__.py`) and their report:
//!
//! * [`linked`]: an AAF whose clips point at the original camera and sound files;
//! * [`consolidated`]: one mono BWF per channel per used region, with handles and the original
//!   source time in `bext`, and an AAF that points at those WAVs (what most mixers ask for).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value as Json};

use crate::bwf::{self, WavHeader};
use crate::consolidate::{self, ChannelSource, Hooks};
use crate::cut::{CutOptions, InterchangeError, build_cut, refuse};
use crate::flatten;
use crate::ids::Uuid;
use crate::media::Resolver;
use crate::plan::{self, FadeMode, Plan, PlanOptions};
use crate::q::Q;
use crate::writer::{self, Picture, Sources, Stamp};

pub const DEFAULT_HANDLE_SECONDS: i64 = 2;
pub const MAX_HANDLE_SECONDS: i64 = 60;

/// What an AAF turnover never carries, whatever the clip.
pub const GENERAL_LOSSES: [&str; 3] = [
    "Clip and track effects (EQ, compressor, gate, de-noise) and master-bus processing are not in the AAF; the mixer \
     rebuilds them, or deliver stems for reference.",
    "Speed changes, reverse and speed ramps are not carried for sound: such clips are written forward at normal speed \
     from their In point (listed per clip); render them to WAV first if they must play as edited.",
    "Clip and track names, original file names (as master clip comments) and source timecode are carried; Splice \
     markers, stems, 5.1 routing, mute and solo are not.",
];

/// What the reference's turnover report says each format was tested with.
pub const TESTED_IN: &str = "Verified with pyaaf2 1.7.1 and olefile 0.47 (independent readers, test suite only): mob \
     structure, clip timing to the sample, source timecode, handles, gain and fades. Not yet opened in Pro Tools, \
     Fairlight or Nuendo.";

/// Validated AAF options.
#[derive(Clone, Debug)]
pub struct AafOptions {
    pub sample_rate: i64,
    pub fades: FadeMode,
    pub handle_frames: Option<i64>,
}

/// `options.aaf` validated: `sampleRate` (48000/96000), `handleFrames`, `fades` ("transition",
/// "gain"; "clip" is a hidden legacy mode).
pub fn options_from(raw: Option<&Json>) -> Result<AafOptions, InterchangeError> {
    let empty = Map::new();
    let raw = raw.and_then(Json::as_object).unwrap_or(&empty);
    let rate = match raw.get("sampleRate") {
        None => 48000,
        Some(Json::Number(n)) if n.is_i64() && plan::SAMPLE_RATES.contains(&n.as_i64().unwrap_or(0)) => {
            n.as_i64().unwrap_or(0)
        }
        Some(Json::Number(n)) if n.as_f64().is_some_and(|f| f == 48000.0 || f == 96000.0) => {
            n.as_f64().unwrap_or(0.0) as i64
        }
        _ => return refuse("The AAF sample rate is 48000 or 96000 Hz"),
    };
    let fades = match raw.get("fades") {
        None => FadeMode::Transition,
        Some(Json::String(s)) => match FadeMode::parse(s) {
            Some(m) => m,
            None => {
                return refuse(
                    "AAF fades are \"transition\" (a dissolve to silence) or \"gain\" (in the clip-gain envelope)",
                );
            }
        },
        _ => {
            return refuse(
                "AAF fades are \"transition\" (a dissolve to silence) or \"gain\" (in the clip-gain envelope)",
            );
        }
    };
    let handle_frames = match raw.get("handleFrames") {
        None | Some(Json::Null) => None,
        Some(Json::Number(n)) if n.is_i64() && n.as_i64().unwrap_or(-1) >= 0 => n.as_i64(),
        _ => return refuse("AAF handles are a whole number of frames, 0 or more"),
    };
    Ok(AafOptions { sample_rate: rate, fades, handle_frames })
}

/// Everything an export needs beyond the project.
#[derive(Default)]
pub struct Export<'a> {
    /// The export options (`range`, `startTimecode`, `pathMap`, `aaf`, ...).
    pub options: Map<String, Json>,
    pub resolver: Resolver,
    /// The file's seed (random when `None`).
    pub seed: Option<Uuid>,
    pub when: Option<Stamp>,
    pub hooks: Hooks<'a>,
    pub picture: Option<Picture>,
}

/// The cut (nested and multicam sound flattened) and its turnover plan.
pub fn build_plan(project: &Json, export: &Export) -> Result<(Plan, AafOptions), InterchangeError> {
    let aaf = options_from(export.options.get("aaf"))?;
    let p = project.as_object();
    if !p.is_some_and(|p| p.get("media").is_some_and(Json::is_array) && p.get("clips").is_some_and(Json::is_array)) {
        return refuse("Invalid project");
    }
    let mut notes = Vec::new();
    let mut flat = project.clone();
    flatten::sounds_as_heard(&mut flat, 0);
    if flatten::needs_flattening(&flat) {
        flat = flatten::flatten(&flat, &mut notes)?;
    }
    let cut = build_cut(&flat, &CutOptions::from_json(&export.options), &export.resolver)?;
    let plan = plan::build(cut, &PlanOptions { sample_rate: aaf.sample_rate, fade_mode: aaf.fades }, notes)?;
    Ok((plan, aaf))
}

fn wav_headers(plan: &Plan) -> Vec<Option<WavHeader>> {
    plan.media
        .iter()
        .map(|m| {
            let local = plan.cut.sources[m.source].local.as_ref()?;
            if !m.wav || !local.is_file() {
                return None;
            }
            bwf::read_header(local).ok()
        })
        .collect()
}

fn marker_loss(plan: &Plan) -> Option<String> {
    let cut = &plan.cut;
    let sequence = &cut.markers;
    let clip: Vec<&crate::cut::Marker> = cut.events.iter().flat_map(|e| e.markers.iter()).collect();
    if sequence.is_empty() && clip.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if !sequence.is_empty() {
        parts.push(format!("{} sequence marker{}", sequence.len(), if sequence.len() == 1 { "" } else { "s" }));
    }
    if !clip.is_empty() {
        parts.push(format!("{} clip marker{}", clip.len(), if clip.len() == 1 { "" } else { "s" }));
    }
    let names: Vec<&str> =
        sequence.iter().map(|m| m.name.as_str()).chain(clip.iter().map(|m| m.name.as_str())).collect();
    let mut shown = names
        .iter()
        .take(8)
        .map(|n| format!("\"{}\"", n.chars().take(60).collect::<String>()))
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > 8 {
        shown += &format!(" and {} more", names.len() - 8);
    }
    Some(format!(
        "Markers: {} ({shown}) {} not in the AAF. Send an EDL (locators) or FCP 7 XML with it to pass them on.",
        parts.join(" and "),
        if names.len() == 1 { "is" } else { "are" }
    ))
}

fn report(plan: &mut Plan, linked: bool, headers: &[Option<WavHeader>], extra: &[String]) {
    for line in GENERAL_LOSSES {
        plan.cut.report.add("AAF", line);
    }
    if linked {
        let mut others: Vec<String> = plan
            .media
            .iter()
            .enumerate()
            .filter(|(i, _)| headers.get(*i).is_none_or(Option::is_none))
            .map(|(_, m)| m.name.clone())
            .collect();
        others.sort();
        others.dedup();
        if !others.is_empty() {
            let mut shown = others.iter().take(8).cloned().collect::<Vec<_>>().join(", ");
            if others.len() > 8 {
                shown += &format!(" and {} more", others.len() - 8);
            }
            plan.cut.report.add(
                "AAF",
                format!(
                    "Linked AAF: {shown} {} readable WAV file(s) on this machine; Pro Tools links WAV/AIFF sound only, \
                     so export a consolidated AAF for camera files.",
                    if others.len() == 1 { "is not a" } else { "are not" }
                ),
            );
        }
    }
    if let Some(m) = marker_loss(plan) {
        plan.cut.report.add("AAF", m);
    }
    for line in extra {
        plan.cut.report.add("AAF", line.clone());
    }
}

/// `(AAF bytes, plan)` for an AAF that links the original files.
pub fn linked(project: &Json, export: &Export) -> Result<(Vec<u8>, Plan), InterchangeError> {
    let (mut plan, _aaf) = build_plan(project, export)?;
    let headers = wav_headers(&plan);
    report(&mut plan, true, &headers, &[]);
    if plan.tracks.is_empty() {
        plan.cut.report.add("AAF", "The timeline has no enabled sound to put in the AAF.");
    }
    let data = writer::write(
        &plan,
        Sources::Linked { headers: &headers },
        export.picture.as_ref(),
        export.seed.unwrap_or_else(crate::ids::random_seed),
        export.when.unwrap_or_else(Stamp::now),
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(|e| InterchangeError(e.0))?;
    Ok((data, plan))
}

/// Consolidates with handles into `folder`: `media_folder`/ holds the BWFs, named by relative
/// URLs (`<media_folder>/<name>.wav`) the way an AAF and its media folder travel together. With
/// `aaf`, the AAF is written there too. Everything is staged and published as one step
/// ([`crate::staging`]): a failure leaves `folder` and `aaf` as they were, including the files
/// of an earlier turnover to the same place. Returns the AAF, the plan and the published WAVs.
pub fn consolidated(
    project: &Json,
    export: &Export,
    folder: &Path,
    media_folder: &str,
    aaf: Option<&Path>,
    source: &dyn ChannelSource,
) -> Result<(Vec<u8>, Plan, Vec<PathBuf>), InterchangeError> {
    let (mut plan, options) = build_plan(project, export)?;
    let rate = plan.cut.rate;
    let handles =
        options.handle_frames.unwrap_or_else(|| Q::int(DEFAULT_HANDLE_SECONDS).mul(rate).round_half_even() as i64);
    if Q::int(handles) > Q::int(MAX_HANDLE_SECONDS).mul(rate) {
        return refuse(format!("AAF handles are at most {MAX_HANDLE_SECONDS} s"));
    }
    let handle_samples = plan.sample_i(handles);
    let mut regions = consolidate::plan_regions(&plan, handle_samples)?;
    let mut staging = crate::staging::Staging::new(folder, media_folder).map_err(InterchangeError)?;
    staging.fail_publish_at = export.hooks.fail_publish_at;
    staging.crash_publish_at = export.hooks.crash_publish_at;
    staging.only_new = export.hooks.only_new.clone();
    let recovered = staging.leftovers.clone();
    let url_for = |name: &str| consolidate::relative_url(media_folder, name);
    let when = bwf::When::now();
    let mut files = consolidate::extract(&plan, &mut regions, &staging, &url_for, source, &export.hooks, when)?;
    let seconds = handles as f64 / rate.to_f64();
    let line = format!(
        "Consolidated with {handles} frames ({seconds:.2} s) of handles where the source has them: {} mono 24-bit \
         Broadcast WAV files at {} Hz in {media_folder}/, each with the original source time in its bext TimeReference.",
        files.len(),
        plan.rate
    );
    let mut extra = vec![line];
    extra.extend(recovered);
    report(&mut plan, false, &[], &extra);
    let data = writer::write(
        &plan,
        Sources::Consolidated { regions: &regions },
        export.picture.as_ref(),
        export.seed.unwrap_or_else(crate::ids::random_seed),
        export.when.unwrap_or_else(Stamp::now),
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(|e| InterchangeError(e.0))?;
    let wavs: Vec<PathBuf> = files.iter().map(|(_, published)| published.clone()).collect();
    if let Some(aaf) = aaf {
        let staged = staging.stage_bytes("turnover.aaf", &data).map_err(InterchangeError)?;
        // the AAF goes last: an earlier turnover's AAF is replaced only once all its media are
        files.push((staged, aaf.to_path_buf()));
    }
    export.hooks.before_publish.map_or(Ok(()), |ready| ready()).map_err(InterchangeError)?;
    staging.publish(&files).map_err(InterchangeError)?;
    Ok((data, plan, wavs))
}

/// The plain-text turnover report for an AAF delivery (`interchange/api.py` `report_text` with
/// the AAF format), `files` the names written.
pub fn report_text(plan: &Plan, files: &[String]) -> String {
    use crate::timecode::{frames_timecode, rate_text};
    let cut = &plan.cut;
    let report = &cut.report;
    let now = Stamp::now();
    let mut lines = vec![
        format!("Splice timeline turnover report: {}", cut.name),
        format!("Written {:04}-{:02}-{:02} {:02}:{:02} UTC", now.year, now.month, now.day, now.hour, now.minute),
        format!(
            "Frame rate {} ({:.3} fps), {} x {}, {} frame timecode",
            rate_text(cut.rate),
            cut.rate.to_f64(),
            cut.width,
            cut.height,
            if cut.drop { "drop" } else { "non-drop" }
        ),
        format!(
            "Range {} - {} ({} frames{})",
            frames_timecode(cut.tc_start, cut.rate, cut.drop).unwrap_or_default(),
            cut.timecode(cut.frames),
            cut.frames,
            if cut.range_start != 0 {
                format!(", starting {} frames into the Splice timeline", cut.range_start)
            } else {
                String::new()
            }
        ),
        {
            let mut sources: Vec<usize> = cut.events.iter().filter_map(|e| e.source).collect();
            sources.sort();
            sources.dedup();
            format!("Clips {}, sources {}, markers {}", cut.events.len(), sources.len(), cut.markers.len())
        },
        String::new(),
        "Files:".into(),
    ];
    lines.extend(files.iter().map(|f| format!("  {f}")));
    lines.push(String::new());
    lines.push("Media the timeline files reference:".into());
    let mut used: Vec<usize> = cut.events.iter().filter_map(|e| e.source).collect();
    used.sort();
    used.dedup();
    used.retain(|&i| !cut.sources[i].nested && !cut.sources[i].generator);
    used.sort_by_key(|&i| cut.sources[i].name.to_lowercase());
    if used.is_empty() {
        lines.push("  (no media)".into());
    }
    for &i in &used {
        let s = &cut.sources[i];
        let Some(path) = &s.path else {
            lines
                .push(format!("  - {}: no file referenced (offline in Splice); relink it before turning over", s.name));
            continue;
        };
        let place = match s.location {
            crate::media::Location::Managed => {
                "managed copy in Splice's media folder (an uploaded file, not the camera original); the receiving machine needs this file, so copy it with the turnover"
            }
            crate::media::Location::External => "path recorded in the project (not linked in Splice)",
            crate::media::Location::None => "none",
        };
        match (&s.original_path, s.path_rule) {
            (Some(original), Some(_)) => lines.push(format!("  - {}: {place} {original}, written as {path}", s.name)),
            _ => lines.push(format!("  - {}: {place} {path}", s.name)),
        }
    }
    if !cut.path_rules.is_empty() {
        lines.push(String::new());
        lines.push(
            "Path mapping (applied to every media path in the files above; where several rules match a path, the \
             longest \"from\" folder wins, whatever the order):"
                .into(),
        );
        for (index, (from, to)) in cut.path_rules.iter().enumerate() {
            let count = used.iter().filter(|&&i| cut.sources[i].path_rule == Some(index)).count();
            lines.push(format!(
                "  {}. {from} -> {to} ({count} source{})",
                index + 1,
                if count == 1 { "" } else { "s" }
            ));
        }
        let missed: Vec<String> = used
            .iter()
            .filter(|&&i| cut.sources[i].path.is_some() && cut.sources[i].path_rule.is_none())
            .map(|&i| cut.sources[i].name.clone())
            .collect();
        if !missed.is_empty() {
            let mut line = format!(
                "  Not under any mapping, written unchanged: {}",
                missed.iter().take(20).cloned().collect::<Vec<_>>().join(", ")
            );
            if missed.len() > 20 {
                line += &format!(" and {} more", missed.len() - 20);
            }
            lines.push(line);
        }
        lines.push(
            "  The receiving application will ask to locate media if the mapped paths do not exist there (Premiere \
             Pro: its Link Media dialog; Resolve: offline clips to relink)."
                .into(),
        );
    }
    lines.push(String::new());
    lines.push("Not carried by any format (all formats):".into());
    if report.general.is_empty() {
        lines.push("  (nothing)".into());
    }
    lines.extend(report.general.iter().map(|e| format!("  - {e}")));
    lines.push(String::new());
    lines.push("AAF for sound post (Pro Tools, Fairlight, Nuendo):".into());
    let entries = report.format("AAF");
    if entries.is_empty() {
        lines.push("  (everything above aside, nothing further)".into());
    }
    lines.extend(entries.iter().map(|e| format!("  - {e}")));
    lines.push("  Tested in other applications:".into());
    lines.push(format!("    {TESTED_IN}"));
    lines.join("\n") + "\n"
}
