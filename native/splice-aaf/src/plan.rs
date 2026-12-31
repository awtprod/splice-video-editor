//! From a cut to an audio turnover plan: mono tracks of sample-exact clip placements
//! (`interchange/aaf/plan.py`).
//!
//! Every sound a clip plays becomes one clip per source channel on a mono track, the way Pro Tools,
//! Fairlight and Nuendo take an AAF from picture editorial: a stereo source is two mono tracks
//! (`A1 L`, `A1 R`), a 5.1 source six. Times are samples at the session rate, counted from the
//! export's first frame: a frame edge `f` is sample `floor(f · rate / fps + ½)`, so butted clips
//! stay butted at 29.97 too, where a frame is not a whole number of samples.
//!
//! Clip level, clip keyframes, track level and track volume automation multiply into one clip-gain
//! envelope. Fades are dissolves to silence (Mono Audio Dissolve transitions against Filler, as
//! Media Composer and Premiere write them), or part of the envelope when asked or when they cannot
//! be transitions. Splice crossfades between butted clips become AAF transitions. Pan shared by a
//! whole track is the track's pan; pan that changes from clip to clip stays on the clips.

use serde_json::{Map, Value as Json};

use crate::cut::{Cut, Event, InterchangeError, Kind, refuse};
use crate::media::{base_name, suffix_is_wav};
use crate::q::Q;

pub const SAMPLE_RATES: [i64; 2] = [48000, 96000];
/// +12 dB; Splice itself stops at 200 % (+6 dB) per stage.
pub const MAX_LEVEL: f64 = 4.0;
/// The clip-gain envelope follows Splice's own level to within this (dB), above -60 dB.
pub const ENVELOPE_TOLERANCE_DB: f64 = 0.02;
pub const MAX_ENVELOPE_POINTS: usize = 2000;
/// SMPTE 320M Assignment B: six-channel sound is numbered 1-6 (L R C LFE Ls Rs), AS-01 7.8.
const SURROUND_TRACK_NUMBERS: [i64; 6] = [1, 2, 3, 4, 5, 6];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FadeMode {
    Transition,
    Gain,
    /// Hidden legacy mode: SourceClip FadeInLength/FadeOutLength.
    Clip,
}

impl FadeMode {
    pub fn parse(text: &str) -> Option<FadeMode> {
        match text {
            "transition" => Some(FadeMode::Transition),
            "gain" => Some(FadeMode::Gain),
            "clip" => Some(FadeMode::Clip),
            _ => None,
        }
    }
}

fn layout_labels(channels: i64) -> Option<&'static [&'static str]> {
    match channels {
        1 => Some(&[""]),
        2 => Some(&["L", "R"]),
        6 => Some(&["L", "R", "C", "LFE", "Ls", "Rs"]),
        _ => None,
    }
}

/// One source sound: a source file and the audio streams a clip plays from it.
#[derive(Clone, Debug)]
pub struct Media {
    /// Index into the cut's sources.
    pub source: usize,
    /// `(audio stream index, channel count)`.
    pub streams: Vec<(i64, i64)>,
    /// The file's sample rate.
    pub rate: i64,
    pub name: String,
    pub wav: bool,
}

impl Media {
    pub fn channels(&self) -> i64 {
        self.streams.iter().map(|s| s.1).sum()
    }

    /// `(audio stream index, channel within the stream)` of channel `number` (0-based).
    pub fn channel(&self, mut number: i64) -> Option<(i64, i64)> {
        for &(stream, count) in &self.streams {
            if number < count {
                return Some((stream, number));
            }
            number -= count;
        }
        None
    }

    pub fn label(&self, number: i64) -> String {
        match layout_labels(self.channels()) {
            Some(labels) => labels.get(number as usize).copied().unwrap_or("").to_string(),
            None => (number + 1).to_string(),
        }
    }

    /// The source's length in samples at `rate`, when known.
    pub fn samples(&self, cut: &Cut, rate: i64) -> Option<i64> {
        let duration = cut.sources[self.source].duration;
        (duration > Q::ZERO).then(|| duration.mul(Q::int(rate)).floor() as i64)
    }
}

#[derive(Clone, Debug)]
pub struct Clip {
    /// Index into the cut's events.
    pub event: usize,
    /// Index into [`Plan::media`].
    pub media: usize,
    /// Channel of the media (0-based).
    pub channel: i64,
    /// Session samples from the export's first frame.
    pub record: i64,
    pub length: i64,
    /// Session samples from the source file's first sample.
    pub source: i64,
    pub name: String,
    pub fade_in: i64,
    pub fade_out: i64,
    /// `[(sample offset in the clip, linear level)]`.
    pub envelope: Vec<(i64, f64)>,
    /// `[(sample offset, 0 left .. 1 right)]`, mono sources only.
    pub pan: Vec<(i64, f64)>,
    /// `(transition length, cut point)` with the clip before.
    pub crossfade: Option<(i64, i64)>,
    /// That crossfade is constant power (`sin`/`cos` legs) in Splice.
    pub power: bool,
}

#[derive(Clone, Debug)]
pub struct Track {
    /// 1-based, the AAF physical track number.
    pub number: i64,
    pub name: String,
    pub clips: Vec<Clip>,
    /// The track's constant pan (0 left .. 1 right) when every clip shares it.
    pub pan: Option<f64>,
}

pub struct Plan {
    pub cut: Cut,
    pub rate: i64,
    pub tracks: Vec<Track>,
    pub media: Vec<Media>,
    /// Session samples of the exported range.
    pub length: i64,
    pub fade_mode: FadeMode,
}

impl Plan {
    /// Session sample at sequence frame `frame` (a whole or fractional frame count).
    pub fn sample(&self, frame: Q) -> i64 {
        sample_at(frame, self.rate, self.cut.rate)
    }

    pub fn sample_i(&self, frame: i64) -> i64 {
        self.sample(Q::int(frame))
    }

    fn note(&mut self, message: impl Into<String>) {
        self.cut.report.add("AAF", message);
    }
}

pub fn sample_at(frame: Q, rate: i64, fps: Q) -> i64 {
    frame.mul(Q::int(rate)).div(fps).round_half_up() as i64
}

fn interp(points: &[(i64, f64)], at: i64, default: f64) -> f64 {
    if points.is_empty() {
        return default;
    }
    if at <= points[0].0 {
        return points[0].1;
    }
    for w in points.windows(2) {
        let ((t0, v0), (t1, v1)) = (w[0], w[1]);
        if at <= t1 {
            return if t1 == t0 { v1 } else { v0 + (v1 - v0) * (at - t0) as f64 / (t1 - t0) as f64 };
        }
    }
    points[points.len() - 1].1
}

fn track_mix(cut: &Cut, track: i64) -> Map<String, Json> {
    cut.track_mix.get(&track.to_string()).and_then(Json::as_object).cloned().unwrap_or_default()
}

/// Automation keys `[{time, value}]` as `(session sample from the export's first frame, value)`.
fn keys(points: Option<&Json>, offset_seconds: Q, rate: i64) -> Vec<(i64, f64)> {
    let mut out = Vec::new();
    for p in points.and_then(Json::as_array).into_iter().flatten() {
        let Some(p) = p.as_object() else { continue };
        let num = |v: Option<&Json>| -> Option<f64> {
            match v? {
                Json::Number(n) => n.as_f64(),
                Json::String(s) => s.trim().parse().ok(),
                Json::Bool(b) => Some(*b as i32 as f64),
                _ => None,
            }
        };
        let (Some(time), Some(value)) = (num(p.get("time")), num(p.get("value"))) else { continue };
        if time.is_finite() && value.is_finite() {
            out.push((Q::from_f64(time).sub(offset_seconds).mul(Q::int(rate)).round_half_up() as i64, value));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)));
    out
}

fn mix_f(mix: &Map<String, Json>, key: &str, default: f64) -> Option<f64> {
    match mix.get(key) {
        None => Some(default),
        Some(Json::Number(n)) => n.as_f64(),
        Some(Json::String(s)) => s.trim().parse().ok(),
        Some(Json::Bool(b)) => Some(*b as i32 as f64),
        _ => None,
    }
}

/// Options of the plan.
pub struct PlanOptions {
    pub sample_rate: i64,
    pub fade_mode: FadeMode,
}

/// The audio turnover plan of `cut` (nested and multicam sound already flattened), `notes` from
/// flattening first.
pub fn build(mut cut: Cut, options: &PlanOptions, notes: Vec<String>) -> Result<Plan, InterchangeError> {
    if !SAMPLE_RATES.contains(&options.sample_rate) {
        return refuse("The AAF session sample rate is 48 kHz or 96 kHz");
    }
    for n in notes {
        cut.report.add("AAF", n);
    }
    let rate = options.sample_rate;
    let length = sample_at(Q::int(cut.frames), rate, cut.rate);
    let origin = Q::int(cut.range_start).div(cut.rate);
    let mut plan = Plan { cut, rate, tracks: Vec::new(), media: Vec::new(), length, fade_mode: options.fade_mode };
    struct Info {
        record: i64,
        length: i64,
        source: i64,
        media: usize,
        channels: Vec<i64>,
    }
    let mut infos: Vec<Option<Info>> = (0..plan.cut.events.len()).map(|_| None).collect();
    // groups: ((picture?, number), [event index]) in first-seen order
    let mut groups: Vec<((bool, i64), Vec<usize>)> = Vec::new();
    let mut exact_noted = false;
    for ei in 0..plan.cut.events.len() {
        let event = plan.cut.events[ei].clone();
        let sound = event.kind == Kind::Audio || (event.kind == Kind::Video && event.embedded_audio);
        let Some(si) = event.source else { continue };
        if !sound || plan.cut.sources[si].still {
            continue;
        }
        let label = plan.cut.label(&event);
        if event.kind == Kind::Audio && !plan.cut.sources[si].has_audio {
            plan.note(format!("{label}: its source has no sound; not in the AAF."));
            continue;
        }
        if !event.enabled {
            plan.note(format!("{label}: disabled in Splice, so it is left out of the AAF."));
            continue;
        }
        let (media, channels) = channels_of(&mut plan, &event, rate);
        if channels.is_empty() {
            continue;
        }
        if event.speed != Q::ONE || event.reverse {
            let mut what = Vec::new();
            if event.speed != Q::ONE {
                what.push(format!("speed {}x", crate::media::py_g(event.speed.to_f64())));
            }
            if event.reverse {
                what.push("reverse".to_string());
            }
            plan.note(format!(
                "{label}: {} is not carried by AAF sound; the clip is written forward at normal speed from its In \
                 point. Render it to a WAV and place that if it must play as edited.",
                what.join(" and ")
            ));
        }
        let group = if event.kind == Kind::Audio { (false, -event.track) } else { (true, event.track) };
        match groups.iter_mut().find(|(g, _)| *g == group) {
            Some((_, list)) => list.push(ei),
            None => groups.push((group, vec![ei])),
        }
        let record = plan.sample_i(event.record_in);
        let mut length = plan.sample_i(event.record_out()) - record;
        let exact = event.sound_in.unwrap_or(event.source_in);
        if exact != event.source_in && !exact_noted {
            exact_noted = true;
            plan.note(
                "Sound starts at each clip's exact In point, to the sample: the frame snapping listed above for the \
                 timeline formats does not apply to the AAF.",
            );
        }
        let source = exact.mul(Q::int(rate)).round_half_up() as i64;
        let available = plan.media[media].samples(&plan.cut, rate);
        if let Some(available) = available
            && source + length > available
        {
            let short = source + length - source.max(available);
            plan.note(format!(
                "{label}: the clip runs {:.3} s past the end of its source; the AAF clip stops where the source \
                     ends (silence after it).",
                short as f64 / rate as f64
            ));
            length = (available - source).max(0);
        }
        if length <= 0 {
            plan.note(format!("{label}: no source sound under the clip; not in the AAF."));
            if let Some((_, list)) = groups.iter_mut().find(|(g, _)| *g == group) {
                list.pop();
            }
            continue;
        }
        infos[ei] = Some(Info { record, length, source, media, channels });
    }
    groups.sort_by_key(|((picture, number), _)| (*picture, *number));
    let mut numbered: Vec<(String, Vec<Clip>, Option<i64>)> = Vec::new();
    for ((picture, number), entries) in &groups {
        if entries.is_empty() {
            continue;
        }
        let width = entries.iter().map(|&e| infos[e].as_ref().map_or(0, |i| i.channels.len())).max().unwrap_or(0);
        let first_event = &plan.cut.events[entries[0]];
        let mix = track_mix(&plan.cut, first_event.track);
        let stem = mix.get("stem").filter(|v| crate::media::truthy(v)).map(|v| match v {
            Json::String(s) => s.trim().to_string(),
            other => other.to_string(),
        });
        let mut base = if !picture {
            if *number == 64 { "MC sound".to_string() } else { format!("A{number}") }
        } else {
            format!("V{number} sound")
        };
        if let Some(stem) = stem.filter(|s| !s.is_empty()) {
            base = format!("{base} {stem}");
        }
        for lane in 0..width {
            let mut clips = Vec::new();
            for &e in entries {
                let info = infos[e].as_ref().expect("grouped events have info");
                if lane >= info.channels.len() {
                    continue;
                }
                let event = &plan.cut.events[e];
                let media = &plan.media[info.media];
                clips.push(Clip {
                    event: e,
                    media: info.media,
                    channel: info.channels[lane],
                    record: info.record,
                    length: info.length,
                    source: info.source,
                    name: if event.name.is_empty() { media.name.clone() } else { event.name.clone() },
                    fade_in: 0,
                    fade_out: 0,
                    envelope: Vec::new(),
                    pan: Vec::new(),
                    crossfade: None,
                    power: false,
                });
            }
            let channel_label = if width > 1 {
                let mut labels: Vec<String> = Vec::new();
                for &e in entries {
                    let ch = &infos[e].as_ref().expect("info").channels;
                    if lane < ch.len() {
                        let l = match layout_labels(ch.len() as i64) {
                            Some(labels) => labels[lane].to_string(),
                            None => (lane + 1).to_string(),
                        };
                        if !labels.contains(&l) {
                            labels.push(l);
                        }
                    }
                }
                if labels.len() == 1 { labels.remove(0) } else { (lane + 1).to_string() }
            } else {
                String::new()
            };
            let surround =
                width == 6 && entries.iter().all(|&e| infos[e].as_ref().is_some_and(|i| i.channels.len() == 6));
            clips.sort_by_key(|c| c.record);
            numbered.push((
                format!("{base} {channel_label}").trim().to_string(),
                clips,
                surround.then(|| SURROUND_TRACK_NUMBERS[lane]),
            ));
        }
    }
    for (index, (name, clips, surround)) in numbered.into_iter().enumerate() {
        let mut track = Track { number: surround.unwrap_or(index as i64 + 1), name, clips, pan: None };
        crossfades(&mut plan, &mut track);
        for position in 0..track.clips.len() {
            let tail = track.clips.get(position + 1).and_then(|c| c.crossfade.map(|(length, _)| (length, c.power)));
            let mut clip = track.clips[position].clone();
            let event = &plan.cut.events[clip.event];
            let beside = track.clips.get(position + 1).filter(|c| c.record == clip.record + clip.length);
            if event.goes_out
                && tail.is_none()
                && !beside.is_some_and(|c| {
                    let next = &plan.cut.events[c.event];
                    next.transition.is_some() && next.nested_in == event.nested_in
                })
            {
                let label = plan.cut.label(event);
                plan.note(format!(
                    "{label}: its sound fades out with the transition of the clip after it, which has no sound there \
                     to cross with; the sound is exported as a cut."
                ));
            }
            levels(&mut plan, &mut clip, origin, tail);
            track.clips[position] = clip;
        }
        track_pan(&mut plan, &mut track);
        plan.tracks.push(track);
    }
    track_notes(&mut plan);
    Ok(plan)
}

fn channels_of(plan: &mut Plan, event: &Event, rate_hint: i64) -> (usize, Vec<i64>) {
    let si = event.source.expect("sound events have a source");
    let source = plan.cut.sources[si].clone();
    let mut streams: Vec<(i64, i64)> = source.audio_streams.iter().copied().filter(|s| s.1 > 0).collect();
    if streams.is_empty() {
        streams = vec![(0, if source.has_audio { 2 } else { 0 })];
    }
    if let Some(chosen) = event.audio_stream {
        let picked: Vec<(i64, i64)> = streams.iter().copied().filter(|s| s.0 == chosen).collect();
        streams = if picked.is_empty() { streams[..1].to_vec() } else { picked };
    }
    let index = match plan.media.iter().position(|m| m.source == si && m.streams == streams) {
        Some(i) => i,
        None => {
            let path = source.path.clone().unwrap_or_default();
            plan.media.push(Media {
                source: si,
                streams,
                rate: source.audio_rate.unwrap_or(rate_hint),
                name: source.name.clone(),
                wav: suffix_is_wav(&base_name(&path)),
            });
            plan.media.len() - 1
        }
    };
    let total = plan.media[index].channels();
    let mapping = event.channel_map.as_str();
    let channels = match mapping {
        "left" if total >= 2 => vec![0],
        "right" if total >= 2 => vec![1],
        "swap" if total == 2 => vec![1, 0],
        _ => {
            if mapping == "mono" && total >= 2 {
                let label = plan.cut.label(event);
                plan.note(format!(
                    "{label}: its mono fold-down is not carried; the AAF carries the {total} source channels."
                ));
            }
            (0..total).collect()
        }
    };
    (index, channels)
}

fn crossfades(plan: &mut Plan, track: &mut Track) {
    let mut previous: Option<usize> = None;
    for i in 0..track.clips.len() {
        let event = plan.cut.events[track.clips[i].event].clone();
        if let Some(t) = event.transition.as_ref().filter(|t| matches!(t.kind.as_str(), "dissolve" | "fade" | "wipe")) {
            let begin = event.record_in - t.before;
            let length = plan.sample_i(begin + t.frames) - plan.sample_i(begin);
            let cut_point = track.clips[i].record - plan.sample_i(begin);
            let available = previous.and_then(|p| plan.media[track.clips[p].media].samples(&plan.cut, plan.rate));
            let butted =
                previous.is_some_and(|p| track.clips[p].record + track.clips[p].length == track.clips[i].record);
            // (A nested sequence placed twice in a row: its first sound comes in by itself.)
            let butted =
                butted && previous.is_some_and(|p| plan.cut.events[track.clips[p].event].nested_in == event.nested_in);
            // The clip before must hold this transition and the one into it (AAF 1.1: a segment is at
            // least as long as its adjacent transitions together).
            let crowded = butted && {
                let p = &track.clips[previous.expect("butted has a previous clip")];
                p.crossfade.is_some_and(|(into, _)| into > p.length - cut_point)
            };
            let fits = butted && !crowded && {
                let p = &track.clips[previous.expect("butted has a previous clip")];
                let c = &track.clips[i];
                (0..=length).contains(&cut_point)
                    && c.source - cut_point >= 0
                    && available.is_none_or(|a| p.source + p.length + (length - cut_point) <= a)
                    && length <= c.length + cut_point
                    && length <= p.length + (length - cut_point)
            };
            if butted && t.kind == "fade" {
                let label = plan.cut.label(&event);
                plan.note(format!(
                    "{label}: its sound dips out and in again; the AAF has no such sound transition, so the sound is \
                     exported as a cut."
                ));
            } else if fits {
                let p = previous.expect("fits implies previous");
                track.clips[p].length += length - cut_point;
                let c = &mut track.clips[i];
                c.record -= cut_point;
                c.source -= cut_point;
                c.length += cut_point;
                c.crossfade = Some((length, cut_point));
                c.power = t.power;
                if t.power {
                    let label = plan.cut.label(&event);
                    plan.note(format!(
                        "{label}: its constant-power crossfade is written as clip gain under the AAF's linear dissolve \
                         (AS-01 dissolves are linear), so it plays at Splice's level; a DAW that replaces AAF crossfades \
                         with its own curve plays it up to 3 dB lower at the middle."
                    ));
                }
            } else if crowded {
                let label = plan.cut.label(&event);
                plan.note(format!(
                    "{label}: the clip before it is too short for this crossfade beside its own; written as a cut."
                ));
            } else if !butted {
                let inside = (length - cut_point).max(0);
                let c = &mut track.clips[i];
                c.fade_in = c.fade_in.max(inside.min(c.length));
                let label = plan.cut.label(&event);
                plan.note(format!(
                    "{label}: its sound transition follows silence and is written as a {:.3} s fade-in.",
                    inside as f64 / plan.rate as f64
                ));
            } else {
                let label = plan.cut.label(&event);
                plan.note(format!(
                    "{label}: its crossfade needs source sound beyond the clips' media; written as a cut."
                ));
            }
        }
        previous = Some(i);
    }
}

/// `[(at, level(at))]` at `marks` and wherever else a straight line between two points would stray
/// more than [`ENVELOPE_TOLERANCE_DB`] from `level`.
fn refined(level: &dyn Fn(i64) -> f64, marks: &[i64]) -> Vec<(i64, f64)> {
    let mut points = marks.to_vec();
    points.sort();
    points.dedup();
    let mut out = vec![(points[0], level(points[0]))];
    fn close(line: f64, truth: f64) -> bool {
        if (line - truth).abs() <= 1e-4 {
            return true;
        }
        line > 0.0 && truth > 0.0 && (20.0 * (line / truth).log10()).abs() <= ENVELOPE_TOLERANCE_DB
    }
    fn fill(level: &dyn Fn(i64) -> f64, out: &mut Vec<(i64, f64)>, a: i64, va: f64, b: i64, vb: f64, depth: u32) {
        if b - a >= 4 && depth < 16 && out.len() < MAX_ENVELOPE_POINTS {
            let probes = [a + (b - a) / 4, a + (b - a) * 2 / 4, a + (b - a) * 3 / 4];
            let all_close = probes.iter().all(|&t| close(va + (vb - va) * (t - a) as f64 / (b - a) as f64, level(t)));
            if !all_close {
                let mid = probes[1];
                let vm = level(mid);
                fill(level, out, a, va, mid, vm, depth + 1);
                fill(level, out, mid, vm, b, vb, depth + 1);
                return;
            }
        }
        out.push((b, vb));
    }
    for w in points.windows(2) {
        let va = out.last().expect("one point").1;
        let vb = level(w[1]);
        fill(level, &mut out, w[0], va, w[1], vb, 0);
    }
    out
}

/// The clip-gain envelope (clip level and keys × track level and automation), fades and pan.
/// The factor that turns the linear leg of an AAF dissolve (AS-01 12.19: the incoming clip at
/// `x`, the outgoing at `1 − x`) into Splice's constant-power leg (`sin(πx/2)`, `cos(πx/2)`):
/// clip gain under the transition, so `gain × linear leg = power leg`. Finite at the ends (π/2).
pub fn power_compensation(incoming: bool, x: f64) -> f64 {
    let half_pi = std::f64::consts::FRAC_PI_2;
    if incoming {
        if x <= 0.0 { half_pi } else { (half_pi * x).sin() / x }
    } else if x >= 1.0 {
        half_pi
    } else {
        (half_pi * x).cos() / (1.0 - x)
    }
}

/// `tail`: the crossfade with the next clip, `(length, constant power)`.
fn levels(plan: &mut Plan, clip: &mut Clip, origin: Q, tail: Option<(i64, bool)>) {
    let tail_crossfade = tail.is_some();
    let event = plan.cut.events[clip.event].clone();
    let rate = plan.rate;
    let fade_in = if event.fade_in != 0 {
        plan.sample_i(event.record_in + event.fade_in) - plan.sample_i(event.record_in)
    } else {
        0
    };
    let fade_out = if event.fade_out != 0 {
        plan.sample_i(event.record_out()) - plan.sample_i(event.record_out() - event.fade_out)
    } else {
        0
    };
    clip.fade_in = clip.fade_in.max(fade_in.min(clip.length));
    clip.fade_out = fade_out.min(clip.length);
    let clip_keys: Vec<(i64, f64)> = event
        .keyframes
        .get("volume")
        .map(|ks| {
            ks.iter()
                .map(|&(frame, value)| (plan.sample_i(event.record_in + frame) - clip.record, value / 100.0))
                .collect()
        })
        .unwrap_or_default();
    let mix = track_mix(&plan.cut, event.track);
    let mix_keys = mix.get("keyframes").and_then(Json::as_object);
    let track_points: Vec<(i64, f64)> = keys(mix_keys.and_then(|k| k.get("volume")), origin, rate)
        .into_iter()
        .map(|(position, value)| (position - clip.record, value / 100.0))
        .collect();
    let track_gain = mix_f(&mix, "gain", 100.0).map(|g| g.clamp(0.0, 200.0) / 100.0).unwrap_or(1.0);
    let (mut gain_in, mut gain_out) = (0, 0);
    match plan.fade_mode {
        FadeMode::Gain => {
            gain_in = clip.fade_in;
            gain_out = clip.fade_out;
        }
        FadeMode::Transition => {
            let mut reasons = Vec::new();
            if clip.fade_in != 0 && clip.crossfade.is_some() {
                gain_in = clip.fade_in;
                reasons.push("its fade-in starts under a crossfade");
            }
            if clip.fade_out != 0 && tail_crossfade {
                gain_out = clip.fade_out;
                reasons.push("its fade-out ends under a crossfade");
            }
            if (clip.fade_in - gain_in) + (clip.fade_out - gain_out) > clip.length {
                gain_in = clip.fade_in;
                gain_out = clip.fade_out;
                reasons.push("its fade-in and fade-out overlap");
            }
            // A crossfade at one end and a fade at the other must fit in the clip together too.
            let head = clip.crossfade.map_or(clip.fade_in - gain_in, |(length, _)| length);
            let end = tail.map_or(clip.fade_out - gain_out, |(length, _)| length);
            if head + end > clip.length {
                gain_in = clip.fade_in;
                gain_out = clip.fade_out;
                reasons.push("its crossfade and a fade overlap");
            }
            if !reasons.is_empty() {
                let label = plan.cut.label(&event);
                plan.note(format!(
                    "{label}: {}, so the fade is written into the clip gain (breakpoints) instead of as a transition.",
                    reasons.join(" and ")
                ));
            }
        }
        FadeMode::Clip => {}
    }
    let length = clip.length;
    let first = plan.sample_i(event.record_in) - clip.record;
    let last = plan.sample_i(event.record_out()) - clip.record;
    let volume = event.volume / 100.0;
    let head_power = clip.crossfade;
    let clip_power = clip.power;
    let level = |at: i64| -> f64 {
        let value = interp(&clip_keys, at, volume) * interp(&track_points, at, track_gain);
        let mut ramp = 1.0f64;
        if gain_in != 0 && at < first + gain_in {
            ramp = ramp.min((at - first).max(0) as f64 / gain_in as f64);
        }
        if gain_out != 0 && at > last - gain_out {
            ramp = ramp.min((last - at).max(0) as f64 / gain_out as f64);
        }
        let mut power = 1.0f64;
        if let (Some((len, _)), true) = (head_power, clip_power)
            && at < len
        {
            power *= power_compensation(true, at as f64 / len as f64);
        }
        if let Some((len, true)) = tail {
            let start = length - len;
            if at > start {
                power *= power_compensation(false, (at - start) as f64 / len as f64);
            }
        }
        (value * ramp * power).clamp(0.0, MAX_LEVEL)
    };
    let mut marks = vec![0, length];
    marks.extend(clip_keys.iter().map(|k| k.0).filter(|t| 0 < *t && *t < length));
    marks.extend(track_points.iter().map(|k| k.0).filter(|t| 0 < *t && *t < length));
    if gain_in != 0 {
        marks.extend([first, first + gain_in].into_iter().filter(|t| 0 < *t && *t < length));
    }
    if gain_out != 0 {
        marks.extend([last - gain_out, last].into_iter().filter(|t| 0 < *t && *t < length));
    }
    if gain_in != 0 && gain_out != 0 && gain_in + gain_out > last - first {
        let crossing = first + (gain_in * (last - first)).div_euclid(gain_in + gain_out);
        marks.extend([crossing, crossing + 1].into_iter().filter(|t| 0 < *t && *t < length));
    }
    if let (Some((len, _)), true) = (clip.crossfade, clip.power) {
        marks.extend([len].into_iter().filter(|t| 0 < *t && *t < length));
    }
    if let Some((len, true)) = tail {
        marks.extend([length - len].into_iter().filter(|t| 0 < *t && *t < length));
    }
    clip.envelope = refined(&level, &marks);
    if gain_in != 0 {
        clip.fade_in = 0;
    }
    if gain_out != 0 {
        clip.fade_out = 0;
    }
    // pan: mono sources only (a stereo or 5.1 source arrives as hard-assigned mono tracks)
    if plan.media[clip.media].channels() == 1 || matches!(event.channel_map.as_str(), "left" | "right") {
        let track_pan = mix_f(&mix, "pan", 0.0).unwrap_or(0.0);
        let pan_keys = keys(mix_keys.and_then(|k| k.get("pan")), origin, rate);
        let mut points: Vec<i64> = vec![0, clip.length];
        points.extend(pan_keys.iter().map(|k| k.0 - clip.record).filter(|t| 0 < *t && *t < clip.length));
        points.sort();
        points.dedup();
        let local: Vec<(i64, f64)> = pan_keys.iter().map(|&(t, v)| (t - clip.record, v)).collect();
        let values: Vec<(i64, f64)> = points
            .iter()
            .map(|&at| {
                let p = (event.pan + interp(&local, at, track_pan)).clamp(-100.0, 100.0);
                (at, ((p + 100.0) / 200.0).clamp(0.0, 1.0))
            })
            .collect();
        if values.iter().any(|(_, v)| (v - 0.5).abs() > 1e-9) {
            clip.pan = values;
            if event.pan != 0.0 && (track_pan != 0.0 || !pan_keys.is_empty()) {
                let label = plan.cut.label(&event);
                plan.note(format!("{label}: clip pan and track pan are added into one AAF pan."));
            }
        }
    }
}

fn round9(v: f64) -> i64 {
    (v * 1e9).round() as i64
}

fn track_pan(plan: &mut Plan, track: &mut Track) {
    let mut values: Vec<Option<i64>> = Vec::new();
    for clip in &track.clips {
        let mut pans: Vec<i64> =
            if clip.pan.is_empty() { vec![round9(0.5)] } else { clip.pan.iter().map(|p| round9(p.1)).collect() };
        pans.sort();
        pans.dedup();
        let v = if pans.len() == 1 { Some(pans[0]) } else { None };
        if !values.contains(&v) {
            values.push(v);
        }
    }
    if !track.clips.iter().any(|c| !c.pan.is_empty()) {
        return;
    }
    if values.len() == 1 && values[0].is_some() {
        track.pan = Some(track.clips[0].pan[0].1);
        for clip in track.clips.iter_mut() {
            clip.pan.clear();
        }
        return;
    }
    plan.note(format!(
        "Track {}: its pan moves or differs from clip to clip, so it is written on each clip (AS-01 asks for track \
         pan; a DAW that reads only track pan centres these clips).",
        track.name
    ));
}

fn track_notes(plan: &mut Plan) {
    let mix = plan.cut.track_mix.clone();
    for (key, mix) in &mix {
        let Some(mix) = mix.as_object() else { continue };
        let numeric =
            key.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) && !key.trim_start_matches('-').is_empty();
        let name = match key.parse::<i64>() {
            Ok(n) if numeric && n < 0 => format!("A{}", n.abs()),
            _ => format!("V{key} sound"),
        };
        let keyframes = mix.get("keyframes").and_then(Json::as_object);
        let gain_changed = mix.get("gain").is_some_and(|g| g.as_f64() != Some(100.0));
        if keyframes.is_some_and(|k| k.get("volume").is_some_and(crate::media::truthy)) || gain_changed {
            plan.note(format!(
                "Track {name}: its level and volume automation are written into each clip's gain (AAF clip-gain \
                 breakpoints); the DAW track faders stay at 0 dB."
            ));
        }
        if mix.get("mute").is_some_and(crate::media::truthy) {
            plan.note(format!(
                "Track {name} is muted in Splice; its clips are in the AAF (mute the track in the DAW if wanted)."
            ));
        }
        if mix.get("solo").is_some_and(crate::media::truthy) {
            plan.note(format!("Track {name} is soloed in Splice; solo is not carried."));
        }
        if mix.get("pan").is_some_and(crate::media::truthy)
            || keyframes.is_some_and(|k| k.get("pan").is_some_and(crate::media::truthy))
        {
            plan.note(format!(
                "Track {name}: track pan is written as clip pan on mono sources only; stereo and 5.1 sources arrive \
                 as mono tracks hard-assigned to their channels."
            ));
        }
    }
    if plan.media.iter().any(|m| m.channels() == 2) {
        plan.note(
            "Stereo sources are written as two mono tracks (L and R); stereo balance (clip pan on a stereo source) is \
             not carried.",
        );
    }
    if plan.media.iter().any(|m| m.channels() == 6) {
        plan.note(
            "5.1 sources are written as six mono tracks (L R C LFE Ls Rs, SMPTE order); assign them to a 5.1 track in \
             the DAW.",
        );
    }
}
