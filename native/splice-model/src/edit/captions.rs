//! Captions as the reference edits them (`captions.js`): timed text on the sequence's caption
//! track, added at the playhead (two seconds of "Caption"), its text, start and length edited,
//! removed, imported from SubRip, and written out as SubRip (the panel's Export SRT) or as a
//! SubRip or WebVTT file beside an export (`render_movie.py` `_caption_text`). Cues are on a
//! millisecond grid, not the frame grid.

use serde_json::Value;

use super::ops::{Ctx, Outcome, ensure_unblocked};
use super::{Ids, commit};
use crate::error::{Code, Result, fail};
use crate::schema::{Caption, Extra};
use crate::time::Time;
use crate::valid::ValidProject;
use crate::validate::text_length;

/// A new caption's length, seconds.
pub const CAPTION_SECONDS: f64 = 2.0;
/// A new caption's text.
pub const CAPTION_TEXT: &str = "Caption";
/// The longest caption text, in UTF-16 units (the panel's `maxLength`).
pub const CAPTION_TEXT_LIMIT: usize = 4000;
/// The latest a caption may end, seconds (a day).
pub const CAPTION_END_LIMIT: f64 = 86_400.0;
/// The most cues one SubRip file may hold.
pub const SRT_CUE_LIMIT: usize = 10_000;
/// The largest SubRip file read, bytes.
pub const SRT_FILE_LIMIT: u64 = 4 * 1024 * 1024;

fn caption(id: String, text: String, start: Time, duration: Time) -> Caption {
    let mut extra = Extra::new();
    extra.insert("track".into(), Value::from(0));
    Caption { id: Some(id), text, start, duration, extra }
}

fn secs(t: f64) -> Result<Time> {
    match Time::from_secs_f64(t) {
        Some(t) => Ok(t),
        None => fail(Code::InvalidCaptions, "Invalid caption time."),
    }
}

/// The captions in start order.
pub fn ordered(p: &ValidProject) -> Vec<&Caption> {
    let mut v: Vec<&Caption> = p.captions.iter().flatten().collect();
    v.sort_by_key(|c| c.start);
    v
}

/// A new caption, `id`, at `at`: two seconds of "Caption". One edit.
pub fn add_caption(p: &ValidProject, id: String, at: Time, ctx: Ctx) -> Outcome {
    ensure_unblocked(&ctx)?;
    let start = at.max(Time::ZERO);
    ends_in_a_day(start, secs(CAPTION_SECONDS)?)?;
    let mut next = p.to_project();
    next.captions.get_or_insert_with(Vec::new).push(caption(id, CAPTION_TEXT.into(), start, secs(CAPTION_SECONDS)?));
    commit(p, next, ctx)
}

/// A change to a caption (`None`: unchanged).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptionPatch {
    /// The text (blank is refused).
    pub text: Option<String>,
    /// The start on the timeline.
    pub start: Option<Time>,
    /// The length.
    pub duration: Option<Time>,
}

fn ends_in_a_day(start: Time, duration: Time) -> Result<()> {
    if start.as_secs_f64() + duration.as_secs_f64() > CAPTION_END_LIMIT {
        return fail(Code::InvalidCaptions, "A caption ends within a day of the start.");
    }
    Ok(())
}

/// Edits caption `id`: blank text, a start before zero, a length under a frame or an end past a
/// day is refused (the panel keeps the old value). One edit.
pub fn update_caption(p: &ValidProject, id: &str, patch: &CaptionPatch, ctx: Ctx) -> Outcome {
    let Some(i) = p.captions.iter().flatten().position(|c| c.id.as_deref() == Some(id)) else { return Ok(None) };
    if let Some(t) = &patch.text {
        if t.trim().is_empty() {
            return fail(Code::InvalidCaptions, "A caption needs some text.");
        }
        if text_length(t) > CAPTION_TEXT_LIMIT {
            return fail(Code::InvalidCaptions, format!("A caption has at most {CAPTION_TEXT_LIMIT} characters."));
        }
    }
    let frame = p.frame_rate.frames(1);
    if patch.start.is_some_and(|s| s < Time::ZERO || s.as_secs_f64() > CAPTION_END_LIMIT) {
        return fail(Code::InvalidCaptions, "Start a caption between zero and a day in.");
    }
    if patch.duration.is_some_and(|d| d < frame || d.as_secs_f64() > CAPTION_END_LIMIT) {
        return fail(Code::InvalidCaptions, "A caption lasts a frame at least.");
    }
    if patch.start.is_some() || patch.duration.is_some() {
        let was = &p.captions.as_ref().expect("found above")[i];
        ends_in_a_day(patch.start.unwrap_or(was.start), patch.duration.unwrap_or(was.duration))?;
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let c = &mut next.captions.as_mut().expect("found above")[i];
    if let Some(t) = &patch.text {
        c.text = t.replace('\r', "");
    }
    if let Some(s) = patch.start {
        c.start = s;
    }
    if let Some(d) = patch.duration {
        c.duration = d;
    }
    commit(p, next, ctx)
}

/// Removes caption `id`. One edit.
pub fn remove_caption(p: &ValidProject, id: &str, ctx: Ctx) -> Outcome {
    if !p.captions.iter().flatten().any(|c| c.id.as_deref() == Some(id)) {
        return Ok(None);
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    if let Some(list) = next.captions.as_mut() {
        list.retain(|c| c.id.as_deref() != Some(id));
    }
    commit(p, next, ctx)
}

/// Adds imported `cues` after the sequence's own. One edit.
pub fn import_captions(p: &ValidProject, cues: Vec<Caption>, ctx: Ctx) -> Outcome {
    if cues.is_empty() {
        return Ok(None);
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    next.captions.get_or_insert_with(Vec::new).extend(cues);
    commit(p, next, ctx)
}

/// Adds a caption for each line (its start, end and text), and with `replace` takes those away that
/// are shown between the first and the last of them. One edit.
pub fn write_captions(
    p: &ValidProject,
    lines: &[(Time, Time, String)],
    replace: bool,
    ctx: Ctx,
    ids: &mut Ids,
) -> Outcome {
    let (Some(from), Some(to)) = (lines.iter().map(|l| l.0).min(), lines.iter().map(|l| l.1).max()) else {
        return Ok(None);
    };
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let all = next.captions.get_or_insert_with(Vec::new);
    if replace {
        all.retain(|c| c.start >= to || c.start + c.duration <= from);
    }
    for (from, to, text) in lines {
        ends_in_a_day(*from, *to - *from)?;
        all.push(caption(ids.fresh(), text.clone(), *from, *to - *from));
    }
    commit(p, next, ctx)
}

/// A SubRip time (`timecode`): `hh:mm:ss,mmm`, rounded to the millisecond, never negative.
pub fn srt_timecode(t: Time) -> String {
    stamp(t.as_secs_f64(), ',')
}

fn stamp(seconds: f64, separator: char) -> String {
    let ms = (seconds.max(0.0) * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02}{separator}{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// A SubRip time read (`seconds`): `hh:mm:ss,mmm` (two digits of hours at least; `.` also
/// separates the milliseconds).
fn srt_seconds(t: &str) -> Option<f64> {
    let t = t.trim();
    let (hms, ms) = t.split_once([',', '.'])?;
    let parts: Vec<&str> = hms.split(':').collect();
    let digits = |s: &str, n: Option<usize>| {
        !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) && n.is_none_or(|n| s.len() == n)
    };
    if parts.len() != 3
        || !digits(parts[0], None)
        || parts[0].len() < 2
        || !digits(parts[1], Some(2))
        || !digits(parts[2], Some(2))
        || !digits(ms, Some(3))
    {
        return None;
    }
    let (h, m, s, f): (f64, f64, f64, f64) =
        (parts[0].parse().ok()?, parts[1].parse().ok()?, parts[2].parse().ok()?, ms.parse().ok()?);
    (m < 60.0 && s < 60.0).then_some(h * 3600.0 + m * 60.0 + s + f / 1000.0)
}

/// Reads a SubRip file (`parse`): blocks apart by a blank line, each an optional number, a
/// `start --> end` line and its text. A bad time, blank or over-long text, an end not after the
/// start or past a day, or more than [`SRT_CUE_LIMIT`] cues is refused with the cue's number.
/// Each cue gets an id from `fresh`.
pub fn parse_srt(text: &str, mut fresh: impl FnMut() -> String) -> Result<Vec<Caption>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim();
    // Blocks are split at a newline, any spaces or tabs, and another newline.
    let mut blocks: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in text.split('\n') {
        if line.chars().all(|c| c == ' ' || c == '\t') && !current.is_empty() {
            blocks.push(current.join("\n"));
            current.clear();
        } else {
            current.push(line);
        }
    }
    blocks.push(current.join("\n"));
    if blocks.len() > SRT_CUE_LIMIT {
        return fail(Code::InvalidCaptions, "This subtitle file exceeds 10,000 cues.");
    }
    let mut out = Vec::with_capacity(blocks.len());
    for (i, block) in blocks.iter().enumerate() {
        let mut lines: Vec<&str> = block.split('\n').collect();
        let numbered = lines[0].trim();
        if !numbered.is_empty() && numbered.chars().all(|c| c.is_ascii_digit()) {
            lines.remove(0);
        }
        let timing = if lines.is_empty() { "" } else { lines.remove(0) };
        let times: Vec<&str> = timing.split("-->").map(str::trim).collect();
        if times.len() != 2 {
            return fail(Code::InvalidCaptions, format!("Invalid timing in caption {}", i + 1));
        }
        // Some tools put picture coordinates after the end time (`X1:63 X2:223 ...`): the end is the
        // first word.
        let end_word = times[1].split_whitespace().next().unwrap_or("");
        let (Some(start), Some(end)) = (srt_seconds(times[0]), srt_seconds(end_word)) else {
            return fail(Code::InvalidCaptions, format!("Invalid SRT timecode in caption {}", i + 1));
        };
        let value = lines.join("\n").trim().to_string();
        // (Characters, so more than the field takes where many are emoji: the file is not refused for
        // that, and a project holds them.)
        let long = value.chars().count() > CAPTION_TEXT_LIMIT;
        if value.is_empty() || long || end <= start || end > CAPTION_END_LIMIT {
            return fail(Code::InvalidCaptions, format!("Invalid text or duration in caption {}", i + 1));
        }
        out.push(caption(fresh(), value, secs(start)?, secs(end - start)?));
    }
    Ok(out)
}

/// The sequence's captions as SubRip (the panel's Export SRT): in start order, numbered from 1.
pub fn to_srt(p: &ValidProject) -> String {
    ordered(p)
        .iter()
        .enumerate()
        .map(|(i, c)| {
            // A blank line would end the cue, so the text goes without them (as WebVTT's does).
            let text =
                c.text.replace('\r', "").split('\n').filter(|l| !l.trim().is_empty()).collect::<Vec<_>>().join("\n");
            format!("{}\n{} --> {}\n{}\n", i + 1, srt_timecode(c.start), srt_timecode(c.start + c.duration), text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A caption file beside an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptionFile {
    /// SubRip (`.srt`).
    Srt,
    /// WebVTT (`.vtt`).
    Vtt,
}

impl CaptionFile {
    /// The file name extension.
    pub fn extension(self) -> &'static str {
        match self {
            CaptionFile::Srt => "srt",
            CaptionFile::Vtt => "vtt",
        }
    }
}

/// The captions within `from`..`to`, cut to it and timed from `from`, in start order (the
/// export's cues).
pub fn cues_in(p: &ValidProject, from: Time, to: Time) -> Vec<(f64, f64, String)> {
    let mut v: Vec<(f64, f64, String)> = p
        .captions
        .iter()
        .flatten()
        .filter_map(|c| {
            let (begin, end) = (c.start.max(from), (c.start + c.duration).min(to));
            (end > begin).then(|| ((begin - from).as_secs_f64(), (end - from).as_secs_f64(), c.text.clone()))
        })
        .collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v
}

/// SubRip or WebVTT text for `cues` (`_caption_text`). Blank lines are dropped (a blank line would
/// end the cue; the reference leaves them in SubRip); both turn `-->` in the text into an arrow.
pub fn sidecar_text(cues: &[(f64, f64, String)], kind: CaptionFile) -> String {
    match kind {
        CaptionFile::Vtt => {
            let clean = |t: &str| {
                t.replace('\r', "")
                    .replace("-->", "→")
                    .trim()
                    .split('\n')
                    .filter(|l| !l.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let body: String = cues
                .iter()
                .enumerate()
                .map(|(i, (a, b, t))| format!("{}\n{} --> {}\n{}\n\n", i + 1, stamp(*a, '.'), stamp(*b, '.'), clean(t)))
                .collect();
            format!("WEBVTT\n\n{body}")
        }
        CaptionFile::Srt => cues
            .iter()
            .enumerate()
            .map(|(i, (a, b, t))| {
                let text = t.replace('\r', " ").replace("-->", "→");
                let text = text.split('\n').filter(|l| !l.trim().is_empty()).collect::<Vec<_>>().join("\n");
                format!("{}\n{} --> {}\n{}\n\n", i + 1, stamp(*a, ','), stamp(*b, ','), text.trim())
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subrip_is_read_as_the_reference_reads_it() {
        let mut n = 0;
        let mut ids = || {
            n += 1;
            format!("c{n}")
        };
        let text = "\u{feff}1\r\n00:00:01,000 --> 00:00:02,500\r\nHello\r\nthere\r\n \r\n00:00:03.000-->00:00:04,000\nSecond\n";
        let cues = parse_srt(text, &mut ids).unwrap();
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "Hello\nthere");
        assert_eq!(cues[0].start, Time::from_secs(1));
        assert!((cues[0].duration.as_secs_f64() - 1.5).abs() < 1e-9);
        assert_eq!(cues[1].text, "Second");
        assert_eq!(cues[1].start, Time::from_secs(3));
        assert_eq!(cues[0].extra.get("track"), Some(&Value::from(0)));
        for bad in [
            "1\n00:00:01,000 -> 00:00:02,000\nx",
            "1\n00:61:01,000 --> 00:62:02,000\nx",
            "1\n0:00:01,000 --> 0:00:02,000\nx",
            "1\n00:00:02,000 --> 00:00:01,000\nx",
            "1\n00:00:01,000 --> 00:00:02,000\n   ",
            "1\n00:00:01,000 --> 25:00:00,000\nx",
        ] {
            assert!(parse_srt(bad, &mut ids).is_err(), "refused: {bad:?}");
        }
    }

    #[test]
    fn tags_and_codes_stay_in_the_text() {
        let file = "1\n00:00:01,000 --> 00:00:02,000\n<i>Hello</i> <font color=\"#ff0000\">you</font>\n{\\an8}up\n";
        let cues = parse_srt(file, || "a".into()).unwrap();
        assert_eq!(cues[0].text, "<i>Hello</i> <font color=\"#ff0000\">you</font>\n{\\an8}up");
        let out = [(1.0, 2.0, cues[0].text.clone())];
        for kind in [CaptionFile::Srt, CaptionFile::Vtt] {
            assert!(sidecar_text(&out, kind).contains(&cues[0].text), "{kind:?}");
        }
    }

    #[test]
    fn sidecars_are_written_as_the_reference_writes_them_but_for_blank_lines() {
        let cues = vec![(0.5, 1.25, "a --> b".to_string()), (2.0, 3.0, "one\n\ntwo".to_string())];
        assert_eq!(
            sidecar_text(&cues, CaptionFile::Srt),
            "1\n00:00:00,500 --> 00:00:01,250\na → b\n\n2\n00:00:02,000 --> 00:00:03,000\none\ntwo\n\n"
        );
        assert_eq!(
            sidecar_text(&cues, CaptionFile::Vtt),
            "WEBVTT\n\n1\n00:00:00.500 --> 00:00:01.250\na → b\n\n2\n00:00:02.000 --> 00:00:03.000\none\ntwo\n\n"
        );
        assert_eq!(srt_timecode(Time::from_secs(3723)), "01:02:03,000");
    }

    /// A blank line ends a cue, so Export SRT leaves them out and the file reads back as written.
    #[test]
    fn exported_subrip_with_a_blank_line_in_a_caption_reads_back() {
        let ctx = Ctx { time: Time::ZERO, selected: None, linking: true, block: None };
        let v = serde_json::json!({"name": "t", "width": 1920, "height": 1080, "fps": 25, "media": [], "clips": []});
        let p = crate::migrate::import_reference(&v, Default::default()).unwrap().valid().unwrap();
        let p = add_caption(&p, "c".into(), Time::ZERO, ctx).unwrap().unwrap();
        let patch = CaptionPatch { text: Some("one\n \ntwo".into()), ..Default::default() };
        let p = update_caption(&p, "c", &patch, ctx).unwrap().unwrap();
        let file = to_srt(&p);
        assert_eq!(file, "1\n00:00:00,000 --> 00:00:02,000\none\ntwo\n");
        let back = parse_srt(&file, || "b".into()).unwrap();
        assert_eq!((back.len(), back[0].text.as_str()), (1, "one\ntwo"));
    }

    #[test]
    fn coordinates_after_the_end_time_are_ignored() {
        let file = "1\n00:00:01,000 --> 00:00:02,000 X1:63 X2:223 Y1:10 Y2:20\nHi\n";
        let cues = parse_srt(file, || "a".into()).unwrap();
        assert_eq!((cues[0].text.as_str(), cues[0].start), ("Hi", Time::from_secs(1)));
        assert!((cues[0].duration.as_secs_f64() - 1.0).abs() < 1e-9);
    }
}
