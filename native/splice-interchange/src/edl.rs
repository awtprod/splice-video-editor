//! CMX3600 edit decision lists: one list per picture track, optional sound lists, and an
//! importer (the reference's `interchange/edl.py`).
//!
//! An EDL is one track of events with source and record timecode, all counted at the list's
//! rate. Reels are at most eight characters of `A-Z 0-9 _` (an altered name is mapped in a
//! `* REEL` comment inside the first event that uses it); source timecode is counted at the
//! list's rate from the source's start label; a dissolve is the CMX pair (a zero-length cut on
//! the outgoing reel, then the `D` event); a speed change is an `M2` line; sequence markers are
//! Avid `* LOC:` locators on the first picture list.

use std::collections::{HashMap, HashSet};

use num_bigint::BigInt;
use num_traits::{One, Signed, ToPrimitive, Zero};
use serde_json::{Map, Value};

use crate::budget::Budget;
use crate::cut::{Cut, Event, InterchangeError, Marker, Report, Result};
use crate::media::{self, MediaRoots, Prober, Source};
use crate::project::{self, StartFrames, Timeline};
use crate::py::{self, get, jf};
use crate::ratio::{self, Q, q};
use crate::timecode::{self, is_drop_rate};

#[path = "pystr.rs"]
pub(crate) mod pystr;

use pystr::{is_digit, is_space};

const FORMAT: &str = "EDL";
/// The refusal when no list would hold an event.
pub const NOTHING_TO_LIST: &str = "The timeline has no clips an EDL can list";
const MAX_EDL_BYTES: usize = 10 * 1024 * 1024;
const MAX_EVENTS: usize = 20_000;

/// Splice marker colour -> Avid locator colour (the nearest of its eight).
fn to_locator(color: &str) -> &'static str {
    match color {
        "green" => "GREEN",
        "purple" => "MAGENTA",
        "orange" | "yellow" => "YELLOW",
        "white" => "WHITE",
        "blue" => "BLUE",
        "cyan" => "CYAN",
        _ => "RED",
    }
}

/// Avid locator colour -> Splice marker colour.
fn from_locator(color: &str) -> Option<&'static str> {
    Some(match color {
        "RED" | "PINK" => "red",
        "GREEN" => "green",
        "BLUE" => "blue",
        "CYAN" => "cyan",
        "MAGENTA" | "PURPLE" => "purple",
        "YELLOW" => "yellow",
        "WHITE" | "BLACK" => "white",
        "ORANGE" => "orange",
        _ => return None,
    })
}

fn err(message: String) -> InterchangeError {
    InterchangeError(message)
}

/// `cut.label(event)`, failing as the reference does when the record timecode passes 24 hours.
pub(crate) fn label(cut: &Cut, event: &Event) -> Result<String> {
    let track = format!("{}{}", if event.track < 0 { 'A' } else { 'V' }, event.track.unsigned_abs());
    let name = if event.name.is_empty() { "Clip" } else { &event.name };
    Ok(format!("{name} ({track} at {})", cut.timecode(event.record_in)?))
}

/// `media.path_from_url`.
pub(crate) fn path_from_url(value: &str) -> std::result::Result<String, String> {
    media::path_from_url(value)
}

fn rate_truthy(rate: &Option<Q>) -> Option<&Q> {
    rate.as_ref().filter(|r| !r.is_zero())
}

fn text_truthy(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|s| !s.is_empty())
}

/// `Path(name).stem` (Python 3.14: the stem must hold a character other than a dot).
fn stem(name: &str) -> &str {
    if let Some(at) = name.rfind('.') {
        let stem = &name[..at];
        if !stem.trim_start_matches('.').is_empty() {
            return stem;
        }
    }
    name
}

/// Reel per source id, and the mapping comment for each altered reel.
/// Reels written for the sources, their `* REEL` mapping comments, and a report line for each
/// source whose own reel name had to change.
type ReelNames = (HashMap<String, String>, HashMap<String, String>, Vec<String>);

fn reel_names(cut: &Cut) -> ReelNames {
    let mut sources: Vec<&Source> = cut.used_sources().into_iter().filter_map(|i| cut.sources.get(i)).collect();
    sources.sort_by(|a, b| {
        let ka = text_truthy(&a.reel).unwrap_or(&a.name);
        let kb = text_truthy(&b.reel).unwrap_or(&b.name);
        ka.cmp(kb).then_with(|| a.id.cmp(&b.id))
    });
    let mut reels = HashMap::new();
    let mut used: HashSet<String> = HashSet::new();
    let mut comments = HashMap::new();
    let mut notes = Vec::new();
    for source in sources {
        let original = match text_truthy(&source.reel) {
            Some(reel) => reel.to_string(),
            None => {
                let whole = text_truthy(&source.path).unwrap_or(&source.name);
                let named = stem(&media::base_name(whole)).to_string();
                if named.is_empty() { source.name.clone() } else { named }
            }
        };
        let mut underscored = String::new();
        let mut in_run = false;
        for c in pystr::upper(&original).chars() {
            if is_space(c) || c == '-' || c == '.' {
                if !in_run {
                    underscored.push('_');
                }
                in_run = true;
            } else {
                underscored.push(c);
                in_run = false;
            }
        }
        let mut clean: String =
            underscored.chars().filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_').collect();
        if clean.is_empty() {
            clean = "AX".into();
        }
        let mut candidate: String = clean.chars().take(8).collect();
        let mut counter = 1u64;
        while used.contains(&candidate) || candidate == "BL" || candidate == "AX" {
            candidate = format!("{}{counter:03}", clean.chars().take(5).collect::<String>());
            counter += 1;
        }
        used.insert(candidate.clone());
        reels.insert(source.id.clone(), candidate.clone());
        if candidate != original {
            let shown = match text_truthy(&source.path) {
                Some(path) => media::base_name(path),
                None => source.name.clone(),
            };
            match text_truthy(&source.reel) {
                // a reel the source names itself is an identifier a conform needs: the comment
                // keeps it whole (the reference writes only the file name) and the report says so
                Some(reel) => {
                    let whole: String = reel.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect();
                    comments.insert(candidate.clone(), format!("* REEL {candidate} = {shown} (reel {whole})"));
                    notes.push(format!(
                        "Source {}: its reel {whole} is written as {candidate} (a CMX3600 reel is at most eight characters of \
                         A-Z, 0-9 and _); the * REEL comment of its first event names the whole reel.",
                        source.name
                    ));
                }
                None => {
                    comments.insert(candidate.clone(), format!("* REEL {candidate} = {shown}"));
                }
            }
        }
    }
    (reels, comments, notes)
}

struct Writer<'a> {
    cut: &'a Cut,
    report: &'a mut Report,
    reels: HashMap<String, String>,
    reel_comments: HashMap<String, String>,
}

fn moved(event: &Event) -> bool {
    [("x", 0.0), ("y", 0.0), ("scale", 100.0), ("rotation", 0.0)]
        .iter()
        .any(|(k, d)| (event.transform.get(k) - d).abs() > 1e-9)
}

impl<'a> Writer<'a> {
    fn note(&mut self, event: &Event, message: &str) -> Result<()> {
        let label = label(self.cut, event)?;
        self.report.add(FORMAT, format!("{label}: {message}"));
        Ok(())
    }

    fn rec(&self, frame: i64) -> Result<String> {
        self.cut.timecode(frame)
    }

    fn reel(&self, source: &Source) -> Result<String> {
        self.reels.get(&source.id).cloned().ok_or_else(|| err(format!("KeyError: {}", py::repr_str(&source.id))))
    }

    /// Drop-frame source timecode exists in the list only when the list itself is 29.97/59.94.
    fn source_drop(&self, source: &Source) -> bool {
        source.drop && source.tc_frames.is_some() && is_drop_rate(&self.cut.rate)
    }

    /// The source's start timecode as a frame count at the list's rate.
    fn start_frames(&self, source: &Source) -> Result<BigInt> {
        if let (Some(frames), Some(tc_rate)) = (source.tc_frames, rate_truthy(&source.tc_rate)) {
            let converted = timecode::convert_label(
                frames,
                tc_rate,
                source.drop && is_drop_rate(tc_rate),
                &self.cut.rate,
                self.source_drop(source),
            )?;
            return Ok(BigInt::from(converted));
        }
        Ok(ratio::round_half_even(&(&source.start * &self.cut.rate)))
    }

    fn src_frames(&self, source: &Source, seconds: &Q) -> Result<BigInt> {
        Ok(self.start_frames(source)? + ratio::round_half_even(&(seconds * &self.cut.rate)))
    }

    fn src(&self, source: &Source, seconds: &Q) -> Result<String> {
        let frames = self.src_frames(source, seconds)?;
        Ok(timecode::frames_timecode_big(&frames, &self.cut.rate, self.source_drop(source))?)
    }

    fn source_of(&self, event: &Event) -> Result<&'a Source> {
        let cut: &'a Cut = self.cut;
        cut.source(event).ok_or_else(|| err("'NoneType' object has no attribute 'id'".into()))
    }

    #[allow(clippy::too_many_arguments)]
    fn line(
        number: i64,
        reel: &str,
        channel: &str,
        kind: &str,
        duration: &str,
        src_in: &str,
        src_out: &str,
        rec_in: &str,
        rec_out: &str,
    ) -> String {
        format!(
            "{number:03}  {} {} {} {} {src_in} {src_out} {rec_in} {rec_out}",
            pystr::ljust(reel, 8),
            pystr::ljust(channel, 5),
            pystr::ljust(kind, 4),
            pystr::rjust(duration, 3)
        )
    }

    fn locator_line(&self, marker: &Marker) -> Result<String> {
        let name = marker.name.replace('\n', " ");
        Ok(format!(
            "* LOC: {} {} {}",
            self.rec(marker.frame)?,
            pystr::ljust(to_locator(&marker.color), 7),
            pystr::take(&name, 60)
        ))
    }

    fn write(&mut self, events: &[&Event], title: &str, sound: bool, markers: bool) -> Result<String> {
        let cut = self.cut;
        let rate = &cut.rate;
        let fcm = |drop: bool| format!("FCM: {}", if drop { "DROP FRAME" } else { "NON-DROP FRAME" });
        let mut lines = vec![format!("TITLE: {}", pystr::take(title, 70)), fcm(cut.drop), String::new()];
        let mut mode = cut.drop;
        let mut mapped: HashSet<String> = HashSet::new();
        let mut ordered: Vec<&Event> = events.to_vec();
        ordered.sort_by_key(|e| e.record_in);
        let mut by_end: HashMap<i64, &Event> = HashMap::new();
        for e in &ordered {
            if e.enabled {
                by_end.insert(e.record_out(), e);
            }
        }
        let mut trims: HashMap<String, i64> = HashMap::new();
        for event in &ordered {
            if let Some(tr) = &event.transition
                && event.enabled
                && tr.before != 0
                && let Some(prev) = by_end.get(&event.record_in)
            {
                trims.insert(prev.id.clone(), tr.before.min(prev.frames - 1));
            }
        }
        let mut number: i64 = 0;
        let mut locators: Vec<&Marker> = Vec::new();
        if markers {
            locators.extend(cut.markers.iter());
            locators.extend(cut.events.iter().flat_map(|e| e.markers.iter()));
            locators.sort_by_key(|m| m.frame);
        }
        let mut next_locator = 0usize;
        fn frame_mode(lines: &mut Vec<String>, mode: &mut bool, drop: bool) {
            if drop != *mode {
                lines.push(format!("FCM: {}", if drop { "DROP FRAME" } else { "NON-DROP FRAME" }));
                *mode = drop;
            }
        }
        for event in ordered.iter().copied() {
            if !event.enabled {
                self.note(event, "disabled; CMX3600 has no disabled events, so it was left out of the EDL.")?;
                continue;
            }
            let source = self.source_of(event)?;
            let reel = self.reel(source)?;
            let channel = if sound { if source.channels() >= 2 { "AA" } else { "A" } } else { "V" };
            number += 1;
            let visible_end = event.record_out() - trims.get(&event.id).copied().unwrap_or(0);
            let mut first = event.record_in;
            let mut head = Q::zero();
            let mut kind = "C".to_string();
            let mut dur = String::new();
            let outgoing = if event.transition.is_some() { by_end.get(&event.record_in).copied() } else { None };
            if let Some(tr) = &event.transition {
                first = event.record_in - tr.before;
                head = q(tr.before) / rate * &event.speed;
                let (from_reel, tc) = if let Some(out) = outgoing {
                    let out_source = self.source_of(out)?;
                    let out_src =
                        &out.source_in + q(out.frames - trims.get(&out.id).copied().unwrap_or(0)) / rate * &out.speed;
                    let from_reel = self.reel(out_source)?;
                    frame_mode(&mut lines, &mut mode, self.source_drop(out_source));
                    (from_reel, self.src(out_source, &out_src)?)
                } else {
                    frame_mode(&mut lines, &mut mode, cut.drop);
                    let tc = timecode::frames_timecode(0, rate, cut.drop)?;
                    if number == 1 && first > 0 {
                        // black up to a fade-in that opens the list: readers refuse a list whose
                        // first item is a transition
                        let to = timecode::frames_timecode(first, rate, cut.drop)?;
                        lines.push(Self::line(
                            number,
                            "BL",
                            channel,
                            "C",
                            "",
                            &tc,
                            &to,
                            &self.rec(0)?,
                            &self.rec(first)?,
                        ));
                        number += 1;
                    } else if number == 1 {
                        self.note(
                            event,
                            "the list opens with a dissolve from black at its first frame; some EDL readers (OpenTimelineIO \
                             cmx_3600) refuse a list that starts with a transition.",
                        )?;
                    }
                    ("BL".to_string(), tc)
                };
                lines.push(Self::line(
                    number,
                    &from_reel,
                    channel,
                    "C",
                    "",
                    &tc,
                    &tc,
                    &self.rec(first)?,
                    &self.rec(first)?,
                ));
                kind = if tr.kind != "wipe" { "D".into() } else { "W001".into() };
                dur = format!("{:03}", tr.frames);
                if tr.kind == "fade" {
                    self.note(event, "dip to black written as a dissolve.")?;
                }
                if event.reverse {
                    self.note(event, "a transition on a reversed clip uses the source frames after its out point in the EDL; check the handle.")?;
                }
            }
            let mut start_seconds = if event.reverse { event.source_in.clone() } else { &event.source_in - &head };
            if event.reverse {
                start_seconds =
                    &event.source_in + q(event.frames - (visible_end - event.record_in)) / rate * &event.speed;
            }
            if start_seconds < Q::zero() {
                start_seconds = Q::zero();
            }
            let used = ratio::round_half_even(&(q(visible_end - first) * &event.speed));
            let first_src = self.src_frames(source, &start_seconds)?;
            let drop = self.source_drop(source);
            frame_mode(&mut lines, &mut mode, drop);
            let src_in = timecode::frames_timecode_big(&first_src, rate, drop)?;
            let src_out = timecode::frames_timecode_big(&(&first_src + used), rate, drop)?;
            lines.push(Self::line(
                number,
                &reel,
                channel,
                &kind,
                &dur,
                &src_in,
                &src_out,
                &self.rec(first)?,
                &self.rec(visible_end)?,
            ));
            if !event.speed.is_one() || event.reverse {
                let fps = ratio::to_f64(&(&event.speed * rate)) * if event.reverse { -1.0 } else { 1.0 };
                let text = if (fps * 10.0 - (fps * 10.0).round_ties_even()).abs() < 1e-6 {
                    format!("{fps:05.1}")
                } else {
                    format!("{fps:.3}")
                };
                lines.push(format!(
                    "M2   {}       {}                {}",
                    pystr::ljust(&reel, 8),
                    pystr::rjust(&text, 6),
                    src_in.replace(';', ":")
                ));
            }
            if let Some(comment) = self.reel_comments.get(&reel)
                && !mapped.contains(&reel)
            {
                lines.push(comment.clone());
                mapped.insert(reel.clone());
            }
            match outgoing {
                Some(out) if event.transition.is_some() => {
                    lines.push(format!("* FROM CLIP NAME: {}", out.name));
                    lines.push(format!("* TO CLIP NAME: {}", event.name));
                }
                _ => lines.push(format!("* FROM CLIP NAME: {}", event.name)),
            }
            if let Some(path) = text_truthy(&source.path) {
                lines.push(format!("* SOURCE FILE: {path}"));
            }
            while next_locator < locators.len() && locators[next_locator].frame < visible_end {
                lines.push(self.locator_line(locators[next_locator])?);
                next_locator += 1;
            }
            self.report_effects(event, sound, &start_seconds)?;
        }
        for marker in &locators[next_locator..] {
            lines.push(self.locator_line(marker)?);
        }
        if number > 999 {
            self.report
                .add(FORMAT, format!("{title}: {number} events exceed CMX3600's 999; event numbers use four digits."));
        }
        Ok(lines.join("\n") + "\n")
    }

    fn report_effects(&mut self, event: &Event, sound: bool, start_seconds: &Q) -> Result<()> {
        if sound {
            if event.volume != 100.0 || event.fade_in != 0 || event.fade_out != 0 || event.keys("volume").is_some() {
                self.note(event, "clip gain, fades and volume keyframes are not carried by an EDL.")?;
            }
        } else if moved(event)
            || event.opacity != 100.0
            || ["x", "y", "scale", "rotation", "opacity"].iter().any(|k| event.keys(k).is_some())
        {
            self.note(event, "transform, opacity and their keyframes are not carried by an EDL.")?;
        }
        let cut = self.cut;
        if let Some(source) = cut.source(event) {
            if let Some(source_rate) = rate_truthy(&source.rate)
                && *source_rate != cut.rate
            {
                let exact = start_seconds * &cut.rate;
                let mut message = format!(
                    "source runs at {} fps; its source timecode is counted at the list's {} fps from its start label",
                    py::fixed(ratio::to_f64(source_rate), 3),
                    py::fixed(ratio::to_f64(&cut.rate), 3)
                );
                if !exact.denom().is_one() {
                    let off = (&exact - ratio::qi(&ratio::round_half_even(&exact))).abs() / &cut.rate * source_rate;
                    message += &format!(
                        ", so its in point is rounded to the nearest list frame ({} source frames)",
                        py::fixed(ratio::to_f64(&off), 2)
                    );
                }
                self.note(event, &(message + "."))?;
            }
            if source.drop && source.tc_frames.is_some() && !is_drop_rate(&cut.rate) {
                self.note(event, "its drop-frame source timecode is written as non-drop at the list's rate.")?;
            }
        }
        Ok(())
    }
}

fn conform_warnings(writer: &mut Writer<'_>) -> Result<()> {
    let cut = writer.cut;
    let mut seen: Vec<usize> = Vec::new();
    for event in &cut.events {
        if let Some(i) = event.source
            && event.kind != "title"
            && !seen.contains(&i)
        {
            seen.push(i);
        }
    }
    let mut sources: Vec<&Source> = seen.into_iter().filter_map(|i| cut.sources.get(i)).collect();
    sources.sort_by(|a, b| a.name.cmp(&b.name));
    let blind: Vec<&str> = sources
        .iter()
        .filter(|s| s.timecode_state != "embedded" && text_truthy(&s.reel).is_none())
        .map(|s| s.name.as_str())
        .collect();
    if !blind.is_empty() {
        let mut shown = blind.iter().take(12).copied().collect::<Vec<_>>().join(", ");
        if blind.len() > 12 {
            shown += &format!(" and {} more", blind.len() - 12);
        }
        writer.report.add(
            FORMAT,
            format!(
                "CONFORM WARNING: {shown} ha{} no embedded timecode and no reel name. DaVinci Resolve conforms an EDL by source \
                 timecode, so it cannot tell such sources apart and may link every event to one file. Hand these to Resolve \
                 as FCPXML or FCP 7 XML instead.",
                if blind.len() > 1 { "ve" } else { "s" }
            ),
        );
    }
    let mut spans: Vec<(&Source, BigInt, BigInt)> = Vec::new();
    for source in &sources {
        let start = writer.start_frames(source)?;
        let length = if source.duration.is_zero() {
            BigInt::one()
        } else {
            ratio::round_half_even(&(&source.duration * &cut.rate)).max(BigInt::one())
        };
        let end = &start + length;
        spans.push((source, start, end));
    }
    let mut clashes: Vec<String> = Vec::new();
    let mut count = 0usize;
    for (index, (a, a0, a1)) in spans.iter().enumerate() {
        for (b, b0, b1) in &spans[index + 1..] {
            let picture = (a.has_video && a.kind == "video", b.has_video && b.kind == "video");
            if picture.0 == picture.1 && a0 < b1 && b0 < a1 {
                count += 1;
                if clashes.len() < 12 {
                    let same = writer.reels.get(&a.id) == writer.reels.get(&b.id);
                    clashes.push(format!("{} and {}{}", a.name, b.name, if same { " (same reel too)" } else { "" }));
                }
            }
        }
    }
    if count > 0 {
        let mut shown = clashes.join("; ");
        if count > 12 {
            shown += &format!("; and {} more pairs", count - 12);
        }
        writer.report.add(
            FORMAT,
            format!(
                "CONFORM WARNING: these sources share source timecode, so a timecode-only conform (Resolve's default ignores \
                 reel names) can link one to the other: {shown}. Use FCPXML or FCP 7 XML, or turn on reel-name matching in \
                 the conform options."
            ),
        );
    }
    writer.report.add(
        FORMAT,
        "Premiere Pro shows its own \"EDL information\" and \"New Sequence\" dialogs when it imports an EDL; that is normal and \
         needs a click per file.",
    );
    Ok(())
}

/// `edl.write(cut, audio=...)`: `(suffix, text)` per list: one EDL per picture track, and with
/// `audio` one per sound track plus one for the sound embedded in each picture track.
pub fn write(cut: &mut Cut, audio: bool) -> Result<Vec<(String, String)>> {
    let mut report = std::mem::take(&mut cut.report);
    let result = write_with(cut, &mut report, audio);
    cut.report = report;
    result
}

fn write_with(cut: &Cut, report: &mut Report, audio: bool) -> Result<Vec<(String, String)>> {
    let (reels, reel_comments, reel_notes) = reel_names(cut);
    for note in reel_notes {
        report.add(FORMAT, note);
    }
    let mut writer = Writer { cut, report, reels, reel_comments };
    let mut files: Vec<(String, String)> = Vec::new();
    let mut pictures: Vec<i64> = cut.events.iter().filter(|e| e.kind == "video").map(|e| e.track).collect();
    pictures.sort_unstable();
    pictures.dedup();
    for event in &cut.events {
        if event.kind == "title" {
            let label = label(cut, event)?;
            writer.report.add(
                FORMAT,
                format!("{label}: titles are generated in Splice and have no source reel; not in the EDL."),
            );
        }
    }
    let first_picture = pictures.first().copied();
    let clip_markers = cut.events.iter().any(|e| !e.markers.is_empty());
    let any_markers = !cut.markers.is_empty() || clip_markers;
    if any_markers {
        writer.report.add(
            FORMAT,
            format!(
                "Markers are Avid locators in the first picture EDL: their position, name (60 characters) and colour (the \
                 nearest of the eight locator colours: purple is MAGENTA, orange is YELLOW). Notes and durations are not \
                 carried{}",
                if clip_markers { ", and clip markers become locators at their timeline position." } else { "." }
            ),
        );
    }
    for &track in &pictures {
        let events: Vec<&Event> = cut.events.iter().filter(|e| e.kind == "video" && e.track == track).collect();
        if !events.iter().any(|e| e.enabled) && !(Some(track) == first_picture && any_markers) {
            for event in &events {
                writer.note(event, "disabled; CMX3600 has no disabled events, so it was left out of the EDL.")?;
            }
            writer.report.add(FORMAT, format!("V{track} holds only disabled clips, so no EDL was written for it."));
            continue;
        }
        let text = writer.write(&events, &format!("{} V{track}", cut.name), false, Some(track) == first_picture)?;
        files.push((format!("V{track}"), text));
    }
    let any_sound = cut.events.iter().any(|e| e.kind == "audio" || e.embedded_audio);
    if audio {
        let mut tracks: Vec<i64> = cut.events.iter().filter(|e| e.kind == "audio").map(|e| -e.track).collect();
        tracks.sort_unstable();
        tracks.dedup();
        for track in tracks {
            let events: Vec<&Event> = cut.events.iter().filter(|e| e.kind == "audio" && e.track == -track).collect();
            let text = writer.write(&events, &format!("{} A{track}", cut.name), true, false)?;
            files.push((format!("A{track}"), text));
        }
        for &track in &pictures {
            let events: Vec<&Event> =
                cut.events.iter().filter(|e| e.kind == "video" && e.track == track && e.embedded_audio).collect();
            if !events.is_empty() {
                let text = writer.write(&events, &format!("{} V{track} camera sound", cut.name), true, false)?;
                files.push((format!("V{track}-sound"), text));
            }
        }
        if any_sound {
            writer.report.add(
                FORMAT,
                "Sound EDLs: DaVinci Resolve 21 refuses an EDL that holds only audio events (\"Ignoring audio event\", import \
                 fails); give Resolve the FCPXML or FCP 7 XML for sound. Avid, Pro Tools conform tools and Premiere read sound \
                 EDLs.",
            );
        }
    }
    if files.is_empty() {
        if first_picture.is_none() && !cut.markers.is_empty() {
            let text = writer.write(&[], &format!("{} V1", cut.name), false, true)?;
            files.push(("V1".into(), text));
        } else {
            return Err(NOTHING_TO_LIST.into());
        }
    } else if !audio && any_sound {
        writer.report.add(FORMAT, "Sound is not in the picture EDLs; choose the audio EDL option for sound lists.");
    }
    conform_warnings(&mut writer)?;
    Ok(files)
}

// -- import -------------------------------------------------------------------------------------

/// The spans of the whitespace-separated words of `line` (`\S+` runs).
fn words(line: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (at, c) in line.char_indices() {
        if is_space(c) {
            if let Some(s) = start.take() {
                spans.push((s, at));
            }
        } else if start.is_none() {
            start = Some(at);
        }
    }
    if let Some(s) = start {
        spans.push((s, line.len()));
    }
    spans
}

fn all_digits(text: &str, low: usize, high: usize) -> bool {
    let n = text.chars().count();
    (low..=high).contains(&n) && text.chars().all(is_digit)
}

/// `\d{2}[:;.,]\d{2}[:;.,]\d{2}[:;.,]\d{2,3}` over the whole text.
fn is_tc(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    if !(chars.len() == 11 || chars.len() == 12) {
        return false;
    }
    chars
        .iter()
        .enumerate()
        .all(|(i, c)| if i == 2 || i == 5 || i == 8 { matches!(c, ':' | ';' | '.' | ',') } else { is_digit(*c) })
}

struct EventLine {
    number: String,
    reel: String,
    channel: String,
    kind: String,
    dur: Option<String>,
    tc: [String; 4],
}

/// The reference's `_EVENT` pattern.
fn match_event(line: &str) -> Option<EventLine> {
    let spans = words(line);
    let word = |i: usize| spans.get(i).map(|(a, b)| &line[*a..*b]);
    // the line is stripped, so the number starts it
    if spans.first()?.0 != 0 || !all_digits(word(0)?, 1, 6) {
        return None;
    }
    let (reel, channel, k) = (word(1)?, word(2)?, word(3)?);
    let simple = matches!(k, "C" | "D" | "K" | "KB" | "KO") || (k.starts_with('W') && all_digits(&k[1..], 3, 3));
    let (kind, next) = if k == "K" && matches!(word(4), Some("B" | "O")) {
        (line[spans[3].0..spans[4].1].replace(' ', ""), 5)
    } else if simple {
        (k.to_string(), 4)
    } else {
        return None;
    };
    let rest: Vec<&str> = (next..spans.len()).filter_map(word).collect();
    let (dur, tcs) = match rest.len() {
        5 if all_digits(rest[0], 1, 5) => (Some(rest[0].to_string()), &rest[1..]),
        4 => (None, &rest[..]),
        _ => return None,
    };
    if !tcs.iter().all(|t| is_tc(t)) {
        return None;
    }
    Some(EventLine {
        number: word(0)?.to_string(),
        reel: reel.into(),
        channel: channel.into(),
        kind,
        dur,
        tc: [tcs[0].into(), tcs[1].into(), tcs[2].into(), tcs[3].into()],
    })
}

/// The reference's `_M2` pattern: the speed text.
fn match_m2(line: &str) -> Option<String> {
    let spans = words(line);
    if spans.len() != 4 || spans[0] != (0, 2) || &line[0..2] != "M2" {
        return None;
    }
    let speed = &line[spans[2].0..spans[2].1];
    let body = speed.strip_prefix('-').unwrap_or(speed);
    let (whole, fraction) = match body.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (body, None),
    };
    let valid = !whole.is_empty()
        && whole.chars().all(is_digit)
        && fraction.is_none_or(|f| !f.is_empty() && f.chars().all(is_digit));
    if !valid || !is_tc(&line[spans[3].0..spans[3].1]) {
        return None;
    }
    Some(speed.to_string())
}

/// The reference's `_LOC` pattern: (timecode, word, rest).
fn match_loc(line: &str) -> Option<(String, String, String)> {
    let rest = line.strip_prefix('*')?;
    let rest = rest.trim_start_matches(is_space).strip_prefix("LOC:")?;
    let rest = rest.trim_start_matches(is_space);
    let chars: Vec<(usize, char)> = rest.char_indices().collect();
    if chars.len() < 11 {
        return None;
    }
    if !is_tc(&rest[..chars.get(11).map_or(rest.len(), |c| c.0)]) {
        return None;
    }
    let space_at = |i: usize| chars.get(i).is_some_and(|(_, c)| is_space(*c));
    let tc_len = if chars.get(11).is_some_and(|(_, c)| is_digit(*c)) && space_at(12) {
        12
    } else if space_at(11) {
        11
    } else {
        return None;
    };
    let tc = &rest[..chars[tc_len].0];
    let after = rest[tc.len()..].trim_start_matches(is_space);
    let word_end = after.find(is_space).unwrap_or(after.len());
    if word_end == 0 {
        return None;
    }
    let word = &after[..word_end];
    let tail = after[word_end..].trim_start_matches(is_space);
    Some((tc.to_string(), word.to_string(), tail.to_string()))
}

/// `re.match(r'REEL\s+(\S+)\s*=\s*(.+)$', body)`.
fn is_reel_comment(body: &str) -> bool {
    let Some(rest) = body.strip_prefix("REEL") else { return false };
    if !rest.starts_with(is_space) {
        return false;
    }
    let s = rest.trim_start_matches(is_space);
    let word_end = s.find(is_space).unwrap_or(s.len());
    if word_end == 0 {
        return false;
    }
    // '=' inside the word, after at least one character, with something after it
    for (at, c) in s[..word_end].char_indices() {
        if at > 0 && c == '=' && at + 1 < s.len() {
            return true;
        }
    }
    let after = s[word_end..].trim_start_matches(is_space);
    after.strip_prefix('=').is_some_and(|tail| !tail.is_empty())
}

/// (kind, audio track, has picture sound) for an EDL channel field.
fn channel(text: &str) -> Result<(Option<&'static str>, Option<BigInt>, bool)> {
    let upper = pystr::upper(text);
    if matches!(upper.as_str(), "V" | "VIDEO") {
        return Ok((Some("video"), None, false));
    }
    if matches!(upper.as_str(), "B" | "AA/V" | "A/V" | "A2/V" | "A1/V") {
        return Ok((Some("video"), None, true));
    }
    if let Some(digits) = upper.strip_prefix('A')
        && digits.chars().all(is_digit)
    {
        let n = if digits.is_empty() { BigInt::one() } else { pystr::int_digits(digits).map_err(err)? };
        return Ok((Some("audio"), Some(-n), false));
    }
    if matches!(upper.as_str(), "AA" | "A1A2" | "A12") {
        return Ok((Some("audio"), Some(BigInt::from(-1)), false));
    }
    if upper == "NONE" {
        return Ok((None, None, false));
    }
    Ok((Some("video"), None, false))
}

fn dimension(value: &Value) -> Result<i64> {
    let bad = || {
        err(format!("Frame size {} is not a whole number of pixels", py::repr_str(&py::take(&py::str_of(value), 20))))
    };
    let number: BigInt = match value {
        Value::Bool(b) => BigInt::from(*b as i64),
        Value::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => BigInt::from(i),
            (_, Some(u), _) => BigInt::from(u),
            (_, _, Some(f)) if f.is_finite() => ratio::trunc(&timecode::exact_f64(f).unwrap_or_default()),
            _ => return Err(bad()),
        },
        Value::String(s) => py::int_text(s).map_err(|_| bad())?,
        _ => return Err(bad()),
    };
    match number.to_i64() {
        Some(n) if (16..=16384).contains(&n) => Ok(n),
        _ => Err(err(format!("Frame size {number} is outside 16-16384 pixels"))),
    }
}

struct EdlEvent {
    number: i64,
    reel: String,
    channel: String,
    kind: String,
    dur: i64,
    tc: [String; 4],
    comments: HashMap<String, String>,
    m2: Option<f64>,
    drop: bool,
}

struct MediaRecord {
    key: String,
    name: String,
    path: String,
    kind: &'static str,
    reel: String,
    rate: Q,
    start_frames: Option<BigInt>,
    known: bool,
    drop: bool,
    uses: Vec<i64>,
    duration: Option<f64>,
    label: Option<String>,
}

/// Local sources an import may still probe, and the prober that reads them.
struct Probing<'a> {
    left: i64,
    prober: &'a dyn Prober,
}

fn media_for(
    key: &str,
    name: &str,
    path: &str,
    reel: &str,
    kind: &'static str,
    rate: &Q,
    probing: &mut Probing<'_>,
) -> MediaRecord {
    let mut record = MediaRecord {
        key: key.into(),
        name: name.into(),
        path: path.into(),
        kind,
        reel: reel.into(),
        rate: rate.clone(),
        start_frames: None,
        known: false,
        drop: false,
        uses: Vec::new(),
        duration: None,
        label: None,
    };
    let head: String = path.chars().take(3).collect();
    let local = !path.is_empty() && media::is_absolute_path(path) && !path.starts_with("\\\\") && !head.contains(':');
    if !local {
        return record;
    }
    let file = std::path::Path::new(path);
    if !file.is_file() || probing.left <= 0 {
        return record;
    }
    probing.left -= 1;
    let Ok(probe) = probing.prober.probe(file, media::PROBE_TIMEOUT) else {
        return record;
    };
    record.kind = if probe.has_video { "video" } else { "audio" };
    record.rate = probe.rate.clone().filter(|r| !r.is_zero()).unwrap_or_else(|| rate.clone());
    record.duration = probe.duration.as_ref().filter(|d| !d.is_zero()).map(ratio::to_f64);
    record.known = true;
    if let Some(label) = probe.timecode.as_deref().filter(|t| !t.is_empty()) {
        let drop = timecode::is_drop_frame(label);
        let converted = timecode::timecode_frames(label, &record.rate, Some(drop))
            .and_then(|own| timecode::convert_label(own, &record.rate, drop, rate, drop && is_drop_rate(rate)));
        match converted {
            Ok(frames) => {
                record.start_frames = Some(BigInt::from(frames));
                record.label = Some(label.to_string());
                record.drop = drop;
            }
            Err(_) => record.known = false,
        }
    } else if let (Some(reference), Some(audio_rate)) = (probe.time_reference, probe.audio_rate.filter(|r| *r != 0))
        && !probe.has_video
    {
        record.start_frames = Some(ratio::round_half_even(&(Q::new(reference.into(), audio_rate.into()) * rate)));
    } else {
        record.start_frames = Some(BigInt::zero());
        record.label = Some("00:00:00:00".into());
    }
    record
}

/// A frame count as JSON, kept within ±2^62 (only the sign and "more than 64" matter to the
/// project builder for a track this large).
fn clamp_int(value: &BigInt) -> Value {
    Value::from(
        value.to_i64().unwrap_or(if value.is_negative() { i64::MIN } else { i64::MAX }).clamp(-(1 << 62), 1 << 62),
    )
}

/// `edl.read(data, options, budget)`: a CMX3600 EDL at `options.fps`.
pub fn read(
    data: &[u8],
    options: &Value,
    budget: &mut Budget,
    roots: &MediaRoots,
    prober: &dyn Prober,
) -> Result<Value> {
    let empty = Value::Object(Map::new());
    let options = if options.is_null() { &empty } else { options };
    if !options.is_object() {
        return Err("EDL import options must be an object".into());
    }
    if data.len() > MAX_EDL_BYTES {
        return Err("The EDL is larger than 10 MB".into());
    }
    let decoded = String::from_utf8_lossy(data);
    let text = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
    if text.contains('\0') {
        return Err("The EDL contains binary data".into());
    }
    let fps = if py::has(options, "fps") { get(options, "fps").clone() } else { Value::from(25) };
    let rate = timecode::sequence_rate(&fps).map_err(err)?;
    let width = if py::has(options, "width") { dimension(get(options, "width"))? } else { 1920 };
    let height = if py::has(options, "height") { dimension(get(options, "height"))? } else { 1080 };
    let drop_rate = is_drop_rate(&rate);
    let mut warnings: Vec<String> = Vec::new();
    let mut title: Option<String> = None;
    let (mut record_drop, mut source_drop, mut header_fcm) = (false, false, None::<bool>);
    let mut events: Vec<EdlEvent> = Vec::new();
    let mut markers: Vec<(String, String, Option<&'static str>)> = Vec::new();
    for (index, raw) in pystr::splitlines(text).into_iter().enumerate() {
        let number = index + 1;
        budget.tick(1)?;
        let line = pystr::strip(raw);
        if line.is_empty() {
            continue;
        }
        if events.len() > MAX_EVENTS {
            return Err(format!("The EDL has more than {MAX_EVENTS} events").into());
        }
        let upper = pystr::upper(line);
        if upper.starts_with("TITLE:") {
            title = Some(pystr::take(pystr::strip(pystr::skip(line, 6)), 120).to_string());
            continue;
        }
        if upper.starts_with("FCM:") {
            let drop = !upper.contains("NON") && upper.contains("DROP");
            if header_fcm.is_none() && events.is_empty() {
                header_fcm = Some(drop);
                record_drop = drop;
            }
            source_drop = drop;
            continue;
        }
        if let Some(found) = match_event(line) {
            events.push(EdlEvent {
                number: pystr::int_digits(&found.number).map_err(err)?.to_i64().unwrap_or(0),
                reel: found.reel,
                channel: found.channel,
                kind: found.kind,
                dur: match &found.dur {
                    Some(d) => pystr::int_digits(d).map_err(err)?.to_i64().unwrap_or(0),
                    None => 0,
                },
                tc: found.tc,
                comments: HashMap::new(),
                m2: None,
                drop: source_drop,
            });
            continue;
        }
        if let Some(speed) = match_m2(line)
            && let Some(current) = events.last_mut()
        {
            current.m2 = Some(py::float_text(&speed).map_err(err)?);
            continue;
        }
        if let Some((tc, word, rest)) = match_loc(line) {
            let color = pystr::upper(&word);
            let (name, color) = if from_locator(&color).is_some() {
                let rest = pystr::strip(&rest);
                (if rest.is_empty() { word.clone() } else { rest.to_string() }, from_locator(&color))
            } else {
                (pystr::strip(&format!("{word} {}", pystr::strip(&rest))).to_string(), None)
            };
            markers.push((tc, pystr::take(&name, 500).to_string(), color));
            continue;
        }
        if let Some(body) = line.strip_prefix('*') {
            let body = pystr::strip(body);
            let (key, value) = body.split_once(':').unwrap_or((body, ""));
            if is_reel_comment(body) {
                continue;
            }
            let key = pystr::upper(pystr::strip(key));
            if let Some(current) = events.last_mut()
                && matches!(key.as_str(), "FROM CLIP NAME" | "TO CLIP NAME" | "SOURCE FILE" | "CLIP NAME")
            {
                current.comments.insert(key, pystr::take(pystr::strip(value), 1000).to_string());
            }
            continue;
        }
        if ["SPLIT", "SWM", "AUD", "EFFECTS NAME"].iter().any(|p| upper.starts_with(p)) {
            let first = pystr::split(line).first().copied().unwrap_or("");
            warnings.push(format!("EDL line {number} ({first}) is not supported and was ignored."));
            continue;
        }
        warnings.push(format!("EDL line {number} could not be read and was ignored: {}", pystr::take(line, 60)));
    }
    if events.is_empty() {
        return Err("The EDL contains no events".into());
    }
    let frames = |label: &str, drop_default: bool| -> std::result::Result<i64, String> {
        timecode::timecode_frames(label, &rate, Some(timecode::is_drop_frame(label) || (drop_default && drop_rate)))
    };
    let header = (|| -> std::result::Result<(i64, Option<String>), String> {
        let mut first_record: Option<i64> = None;
        for event in &events {
            let f = frames(&event.tc[2], record_drop)?;
            first_record = Some(first_record.map_or(f, |m| m.min(f)));
        }
        let first_record = first_record.unwrap_or(0);
        let start = get(options, "startTimecode");
        if py::truthy(start) {
            let label = py::str_of(start);
            let tc_start = timecode::timecode_frames(
                &label,
                &rate,
                Some((timecode::is_drop_frame(&label) || record_drop) && drop_rate),
            )?;
            return Ok((tc_start, None));
        }
        let whole = ratio::round_half_even(&rate).to_i64().unwrap_or(0);
        let per_hour = whole * 3600 - if record_drop { (108 * whole).div_euclid(30) } else { 0 };
        if per_hour == 0 {
            return Err("integer division or modulo by zero".into());
        }
        let tc_start = first_record.div_euclid(per_hour) * per_hour;
        let shown_drop = record_drop && drop_rate;
        let warning = format!(
            "A CMX3600 EDL does not record its sequence start, so Splice started the timeline at {}, the whole hour at or \
             before the first event ({}). If the sequence started elsewhere, import again with its start timecode.",
            timecode::frames_timecode(tc_start, &rate, shown_drop)?,
            timecode::frames_timecode(first_record, &rate, shown_drop)?
        );
        Ok((tc_start, Some(warning)))
    })();
    let tc_start = match header {
        Ok((tc_start, warning)) => {
            warnings.extend(warning);
            tc_start
        }
        Err(error) => return Err(format!("Malformed timecode in the EDL: {error}").into()),
    };

    let mut clips: Vec<(Map<String, Value>, i64)> = Vec::new();
    let mut media: Vec<MediaRecord> = Vec::new();
    let mut media_index: HashMap<String, usize> = HashMap::new();
    let asked = get(options, "maxProbes");
    let probes: i64 = if !py::has(options, "maxProbes") {
        200
    } else {
        match asked {
            Value::Number(n) if py::is_int(asked) => match n.as_i64() {
                Some(a) if a >= 0 => a.min(200),
                Some(_) => 200,
                None => 200,
            },
            _ => 200,
        }
    };
    let mut probing = Probing { left: probes, prober };
    let mut index = 0;
    while index < events.len() {
        let event = &events[index];
        if let Some(partner) = events.get(index + 1)
            && partner.number == event.number
            && event.kind == "C"
            && partner.kind != "C"
            && event.tc[2] == event.tc[3]
        {
            index += 1;
            continue;
        }
        index += 1;
        let keyed = event.kind.starts_with('K');
        if keyed {
            warnings.push(format!("Event {}: keys are not supported; imported as a cut.", event.number));
        }
        let (kind, audio_track, picture_sound) = channel(&event.channel)?;
        let Some(kind) = kind else { continue };
        if matches!(pystr::upper(&event.reel).as_str(), "BL" | "BLK" | "BLACK") {
            continue;
        }
        let [src_in_label, src_out_label, rec_in_label, rec_out_label] = &event.tc;
        let (rec_in, rec_out) = match (frames(rec_in_label, record_drop), frames(rec_out_label, record_drop)) {
            (Ok(a), Ok(b)) => (a - tc_start, b - tc_start),
            (Err(e), _) | (_, Err(e)) => return Err(format!("Event {}: {e}", event.number).into()),
        };
        if rec_out <= rec_in {
            warnings.push(format!("Event {} has no record length and was skipped.", event.number));
            continue;
        }
        if rec_in < 0 {
            return Err(format!("Event {} starts before the sequence start timecode", event.number).into());
        }
        let comments = &event.comments;
        let mut path = String::new();
        if let Some(file) = comments.get("SOURCE FILE").filter(|s| !s.is_empty()) {
            match path_from_url(file) {
                Ok(p) => path = p,
                Err(error) => warnings.push(format!("Event {}: {error}", event.number)),
            }
        }
        let pick = |key: &str| comments.get(key).filter(|s| !s.is_empty()).cloned();
        let name = (if event.kind != "C" { pick("TO CLIP NAME") } else { None })
            .or_else(|| pick("FROM CLIP NAME"))
            .or_else(|| pick("CLIP NAME"))
            .unwrap_or_else(|| if !path.is_empty() { media::base_name(&path) } else { event.reel.clone() });
        let key = if path.is_empty() { name.clone() } else { path.clone() };
        let at = match media_index.get(&key) {
            Some(at) => *at,
            None => {
                media.push(media_for(&key, &name, &path, &event.reel, kind, &rate, &mut probing));
                media_index.insert(key.clone(), media.len() - 1);
                media.len() - 1
            }
        };
        let record = &mut media[at];
        if kind == "video" && !record.known {
            record.kind = "video";
        }
        let (source_in, source_out) = match (frames(src_in_label, event.drop), frames(src_out_label, event.drop)) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) | (_, Err(e)) => return Err(format!("Event {} source timecode: {e}", event.number).into()),
        };
        record.uses.push(source_in.min(source_out));
        let span = (source_out - source_in).abs();
        let record_frames = rec_out - rec_in;
        let speed = match event.m2 {
            Some(m2) if m2 != 0.0 => {
                let exact = ratio::from_repr(m2.abs()).ok_or_else(|| {
                    err(format!("Invalid literal for Fraction: {}", py::repr_str(&py::repr(m2.abs()))))
                })?;
                let rounded = py::round_to(ratio::to_f64(&(exact / &rate)), 4);
                ratio::limit_denominator(&timecode::exact_f64(rounded).unwrap_or_default(), 10000)
            }
            _ => {
                if span != 0 {
                    Q::new(span.into(), record_frames.into())
                } else {
                    q(1)
                }
            }
        };
        let reverse = event.m2.is_some_and(|m| m < 0.0);
        let mut clip = Map::new();
        clip.insert("kind".into(), Value::from(kind));
        clip.insert("media".into(), Value::from(key));
        clip.insert("name".into(), Value::from(name));
        clip.insert("start".into(), jf(ratio::to_f64(&(q(rec_in) / &rate))));
        clip.insert("duration".into(), jf(ratio::to_f64(&(q(record_frames) / &rate))));
        clip.insert("speed".into(), jf(ratio::to_f64(&speed)));
        clip.insert("reverse".into(), Value::from(reverse));
        let track = match (&audio_track, kind) {
            (Some(t), "audio") => clamp_int(t),
            _ => Value::from(1),
        };
        clip.insert("track".into(), track);
        clip.insert("embeddedAudio".into(), Value::from(picture_sound));
        if event.kind != "C" && !keyed {
            let mut transition = Map::new();
            transition.insert(
                "transition".into(),
                Value::from(if event.kind.starts_with('W') { "wipe" } else { "dissolve" }),
            );
            transition.insert("transitionDuration".into(), jf(ratio::to_f64(&(q(event.dur.max(1)) / &rate))));
            transition.insert("transitionBefore".into(), Value::from(0));
            clip.insert("transition".into(), Value::Object(transition));
        }
        clips.push((clip, source_in.min(source_out)));
    }
    for record in &mut media {
        if record.start_frames.is_none() {
            record.start_frames = Some(BigInt::from(record.uses.iter().copied().min().unwrap_or(0)));
            warnings.push(format!(
                "{}: its start timecode is unknown, so its first used frame was taken as the start of the file. After \
                 relinking, slip the clips if the picture is out of place.",
                record.name
            ));
        }
    }
    let mut out: Vec<Value> = Vec::new();
    for (mut clip, source_frame) in clips {
        let key = clip.get("media").and_then(Value::as_str).unwrap_or("");
        let start = media_index.get(key).and_then(|i| media[*i].start_frames.clone()).unwrap_or_default();
        let mut clip_in = ratio::to_f64(&(ratio::qi(&(BigInt::from(source_frame) - start)) / &rate));
        if clip_in < 0.0 {
            warnings.push(format!(
                "{}: its source timecode is before the file's start timecode; set to the first frame.",
                clip.get("name").and_then(Value::as_str).unwrap_or("")
            ));
            clip_in = 0.0;
        }
        clip.insert("in".into(), jf(clip_in));
        out.push(Value::Object(clip));
    }
    let mut marker_list: Vec<Value> = Vec::new();
    for (label, name, color) in markers {
        match frames(&label, record_drop) {
            Ok(f) => {
                let time = ratio::to_f64(&(q(f - tc_start) / &rate));
                let mut marker = Map::new();
                marker.insert("time".into(), jf(time));
                marker.insert("name".into(), Value::from(name));
                if let Some(color) = color {
                    marker.insert("color".into(), Value::from(color));
                }
                if time >= 0.0 {
                    marker_list.push(Value::Object(marker));
                }
            }
            Err(_) => warnings.push(format!("Locator \"{name}\" has malformed timecode and was skipped.")),
        }
    }
    let media_list: Vec<Value> = media
        .into_iter()
        .map(|record| {
            let mut item = Map::new();
            item.insert("key".into(), Value::from(record.key));
            item.insert("name".into(), Value::from(record.name));
            item.insert("path".into(), Value::from(record.path));
            item.insert("kind".into(), Value::from(record.kind));
            item.insert("reel".into(), Value::from(record.reel));
            item.insert("duration".into(), record.duration.map_or(Value::Null, jf));
            item.insert("rate".into(), Value::from(ratio::text(&record.rate)));
            if let Some(label) = record.label.filter(|l| !l.is_empty()) {
                item.insert("timecode".into(), Value::from(label));
                item.insert("dropFrame".into(), Value::from(record.drop));
            }
            Value::Object(item)
        })
        .collect();
    project::build_project(
        Timeline {
            name: title.filter(|t| !t.is_empty()).unwrap_or_else(|| "Imported EDL".into()),
            rate,
            width,
            height,
            media: media_list,
            clips: out,
            markers: marker_list,
            warnings,
            start_frames: Some(StartFrames::Frames(tc_start)),
            drop: Some(record_drop && drop_rate),
        },
        roots,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_lines_match_the_reference_pattern() {
        let e = match_event("001  AX       V     C        00:00:00:00 00:00:01:00 01:00:00:00 01:00:01:00").unwrap();
        assert_eq!(e.kind, "C");
        assert!(e.dur.is_none());
        let e = match_event("002  AX V K B 030 00:00:00:00 00:00:01:00 01:00:00:00 01:00:01:00").unwrap();
        assert_eq!(e.kind, "KB");
        assert_eq!(e.dur.as_deref(), Some("030"));
        assert!(match_event("002  AX V W01 00:00:00:00 00:00:01:00 01:00:00:00 01:00:01:00").is_none());
        assert!(match_event("1 AX V C 00:00:00:00 00:00:01:00 01:00:00:00").is_none());
        assert_eq!(match_m2("M2   AX       025.0                00:00:00:00").as_deref(), Some("025.0"));
        let (tc, word, rest) = match_loc("* LOC: 01:00:00:00 RED     a name ").unwrap();
        assert_eq!((tc.as_str(), word.as_str(), rest.as_str()), ("01:00:00:00", "RED", "a name "));
        assert!(is_reel_comment("REEL AX = a.mov"));
        assert!(is_reel_comment("REEL A=B"));
        assert!(!is_reel_comment("REEL A ="));
        assert_eq!(stem("a."), "a");
        assert_eq!(stem(".a"), ".a");
        assert_eq!(stem("..."), "...");
    }
}
