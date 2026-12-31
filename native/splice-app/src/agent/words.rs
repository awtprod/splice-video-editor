//! The model's words as the panel shows them: the little Markdown models write (bold, code,
//! lists, headings, tables) as it is meant, and moments on the timeline to click on.

use std::ops::Range;

use egui::text::{LayoutJob, TextFormat};
use egui::{FontId, Label, RichText, TextStyle, Ui};
use splice_model::{Time, ValidProject};

use crate::theme;

/// A piece of a line.
#[derive(Clone, Debug, PartialEq)]
enum Bit {
    Plain(String),
    Strong(String),
    Code(String),
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Gap,
    Text(Vec<Bit>),
    Head(Vec<Bit>),
    /// An item of a list: how deep it is, and its number or dot.
    Item(usize, String, Vec<Bit>),
    Code(String),
}

fn rows(text: &str) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let mut code: Option<String> = None;
    for line in text.trim().lines() {
        let line = line.trim_end();
        let t = line.trim_start();
        if t.starts_with("```") {
            match code.take() {
                Some(c) => out.push(Row::Code(c)),
                None => code = Some(String::new()),
            }
            continue;
        }
        if let Some(c) = &mut code {
            if !c.is_empty() {
                c.push('\n');
            }
            c.push_str(line);
            continue;
        }
        let deep = (line.len() - t.len()) / 2;
        let head = t.trim_start_matches('#').strip_prefix(' ').filter(|_| t.starts_with('#'));
        let dot = ["- ", "* ", "• ", "+ "].iter().find_map(|m| t.strip_prefix(m));
        let number = t.split_once([' ', '\t']).filter(|(n, _)| {
            let n = n.strip_suffix(['.', ')']).unwrap_or("");
            (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit())
        });
        out.push(if t.is_empty() {
            // (One gap is enough.)
            if out.last() == Some(&Row::Gap) {
                continue;
            }
            Row::Gap
        } else if t.len() > 2 && (t.bytes().all(|b| b == b'-') || t.bytes().all(|b| b == b'*')) {
            continue;
        } else if let Some(t) = head {
            Row::Head(bits(t))
        } else if let Some(t) = dot {
            Row::Item(deep.min(4), "•".into(), bits(t))
        } else if let Some((n, t)) = number {
            Row::Item(deep.min(4), n.into(), bits(t))
        } else if let Some(cells) = t.strip_prefix('|') {
            if t.bytes().all(|b| b"|-: ".contains(&b)) {
                continue;
            }
            let cells: Vec<&str> = cells.trim_end_matches('|').split('|').map(str::trim).collect();
            Row::Text(bits(&cells.join("  ·  ")))
        } else {
            Row::Text(bits(t))
        });
    }
    // (One that is still being written.)
    out.extend(code.map(Row::Code));
    out
}

/// A line's pieces. A mark without its partner is a letter like any other.
fn bits(line: &str) -> Vec<Bit> {
    let mut out: Vec<Bit> = Vec::new();
    let plain = |out: &mut Vec<Bit>, t: &str| match out.last_mut() {
        _ if t.is_empty() => {}
        Some(Bit::Plain(p)) => p.push_str(t),
        _ => out.push(Bit::Plain(t.into())),
    };
    let mut rest = line;
    while let Some(i) = rest.find(['*', '`']) {
        plain(&mut out, &rest[..i]);
        rest = &rest[i..];
        let mark = if rest.starts_with('`') {
            "`"
        } else if rest.starts_with("**") {
            "**"
        } else {
            "*"
        };
        let inside = &rest[mark.len()..];
        let end = inside.find(mark).filter(|e| *e > 0);
        // (2 * 3 * 4 is no emphasis.)
        let tight = |t: &str| !t.starts_with(' ') && !t.ends_with(' ');
        match end.map(|e| (&inside[..e], &inside[e + mark.len()..])).filter(|(t, _)| mark == "`" || tight(t)) {
            Some((t, after)) => {
                match mark {
                    "`" => out.push(Bit::Code(t.into())),
                    // (File names are often both.)
                    "**" => out.extend(bits(t).into_iter().map(|b| match b {
                        Bit::Plain(t) => Bit::Strong(t),
                        other => other,
                    })),
                    _ => plain(&mut out, t),
                }
                rest = after;
            }
            None => {
                plain(&mut out, mark);
                rest = inside;
            }
        }
    }
    plain(&mut out, rest);
    out
}

/// The words before a number that make it a place and no length.
const PLACES: [&str; 18] = [
    "at", "from", "until", "till", "around", "near", "after", "before", "between", "by", "ab", "bei", "von", "bis",
    "um", "nach", "vor", "zwischen",
];

struct Number {
    at: Range<usize>,
    value: f64,
    /// It is written with a unit, or it is a clock's.
    unit: bool,
    clock: bool,
}

/// The moments a text names, those that are on the timeline: 1:04.2, 0:01:04, a timecode as the
/// ruler has it, "at 12.4 s", "from 3 to 5 s".
fn moments(text: &str, p: &ValidProject) -> Vec<(Range<usize>, Time)> {
    let end = p.timeline_end().as_secs_f64();
    let b = text.as_bytes();
    let mut numbers: Vec<Number> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let from = i;
        while i < b.len() && (b[i].is_ascii_digit() || b":;.,".contains(&b[i])) {
            i += 1;
        }
        let word = text[from..i].trim_end_matches([':', ';', '.', ',']);
        let at = from..from + word.len();
        // (C0012 and 4K are no times.)
        let whole = (text[..from].chars().next_back()).is_none_or(|c| !c.is_alphanumeric() && !"_-/.:×#".contains(c))
            || text[..from].ends_with('-') && numbers.last().is_some_and(|n| n.at.end + 1 == from);
        let colons = word.matches([':', ';']).count();
        let after = &text[at.end..];
        if !whole || after.starts_with(|c: char| c.is_alphanumeric() && c != 's') {
            continue;
        }
        let number = match colons {
            0 => word.replace(',', ".").parse().ok().map(|value| {
                let unit = after.trim_start_matches([' ', '\u{a0}']);
                let letters: String = unit.chars().take_while(|c| c.is_alphabetic()).collect();
                let unit = ["s", "sec", "secs", "second", "seconds", "sek", "sekunde", "sekunden"];
                Number { at, value, unit: unit.contains(&letters.to_lowercase().as_str()), clock: false }
            }),
            3 => {
                let t = p.timecode().parse_position(word, Time::ZERO).ok();
                t.map(|t| Number { at, value: t.as_secs_f64(), unit: true, clock: true })
            }
            // (9:16 is a picture's shape.)
            1 | 2 if word != "9:16" && word != "16:9" => clock(word).map(|mut value| {
                let start = p.frame_rate.frames(p.timecode().start).as_secs_f64();
                if value > end && colons == 2 {
                    value -= start;
                }
                Number { at, value, unit: true, clock: true }
            }),
            _ => None,
        };
        numbers.extend(number);
    }
    let joined = |a: &Number, b: &Number| {
        let t = text[a.at.end..b.at.start].trim().trim_start_matches("seconds").trim_start_matches('s').trim();
        ["to", "-", "–", "—", "until", "and", "bis", "und"].contains(&t)
    };
    let (mut out, mut last) = (Vec::new(), false);
    for (i, n) in numbers.iter().enumerate() {
        let before = text[..n.at.start].split_whitespace().next_back().unwrap_or("").to_lowercase();
        let unit = n.unit || numbers.get(i + 1).is_some_and(|next| joined(n, next) && next.unit);
        let place =
            n.clock || PLACES.contains(&before.trim_start_matches('(')) || last && i > 0 && joined(&numbers[i - 1], n);
        last = unit && place;
        if last && (0.0..=end).contains(&n.value) && end > 0.0 {
            out.extend(
                Time::from_secs_f64(n.value).map(|t| (n.at.clone(), p.frame_rate.frames(p.frame_rate.frame_round(t)))),
            );
        }
    }
    out
}

/// m:ss or h:mm:ss, perhaps with parts of a second.
fn clock(word: &str) -> Option<f64> {
    let mut parts = word.split(':').rev();
    let seconds = parts.next()?;
    let whole = seconds.split('.').next()?;
    let ok = whole.len() == 2 && !seconds.contains([';', ',']);
    let mut t = seconds.parse::<f64>().ok().filter(|s| ok && *s < 60.0)?;
    let mut unit = 60.0;
    for part in parts {
        t += part.parse::<u32>().ok().filter(|_| part.len() <= 3)? as f64 * unit;
        unit *= 60.0;
    }
    Some(t)
}

/// Draws an answer; the moment in it that was clicked.
pub fn show(ui: &mut Ui, text: &str, p: &ValidProject) -> Option<Time> {
    ui.scope(|ui| draw(ui, text, p)).inner
}

fn draw(ui: &mut Ui, text: &str, p: &ValidProject) -> Option<Time> {
    let mut to = None;
    ui.spacing_mut().item_spacing.y = 5.0;
    // (Rows as high as their words: all of it on one line of writing.)
    ui.spacing_mut().interact_size.y = 0.0;
    for (i, row) in rows(text).iter().enumerate() {
        ui.push_id(i, |ui| match row {
            Row::Gap => ui.add_space(4.0),
            Row::Text(b) => line(ui, b, false, p, &mut to),
            Row::Head(b) => {
                ui.add_space(if i > 0 { 4.0 } else { 0.0 });
                line(ui, b, true, p, &mut to);
            }
            Row::Item(deep, mark, b) => {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    ui.add_space(4.0 + 12.0 * *deep as f32);
                    ui.label(RichText::new(mark).color(theme::MUTED));
                    ui.vertical(|ui| line(ui, b, false, p, &mut to));
                });
            }
            Row::Code(c) => {
                egui::Frame::new().fill(theme::PANEL2).corner_radius(4).inner_margin(6).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(Label::new(RichText::new(c).monospace().color(theme::TEXT)).wrap());
                });
            }
        });
    }
    to
}

fn line(ui: &mut Ui, bits: &[Bit], strong: bool, p: &ValidProject, to: &mut Option<Time>) {
    let font = TextStyle::Body.resolve(ui.style());
    let bright = ui.visuals().strong_text_color();
    let format = |b: &Bit| match b {
        Bit::Code(_) => TextFormat {
            font_id: FontId::monospace(font.size - 1.0),
            color: theme::TEXT,
            background: theme::PANEL2,
            ..Default::default()
        },
        Bit::Plain(_) if !strong => TextFormat::simple(font.clone(), theme::TEXT),
        _ => TextFormat::simple(font.clone(), bright),
    };
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let mut job = LayoutJob::default();
        let flush = |ui: &mut Ui, job: &mut LayoutJob| {
            if !job.text.is_empty() {
                ui.label(std::mem::take(job));
            }
        };
        for b in bits {
            let (Bit::Plain(t) | Bit::Strong(t) | Bit::Code(t)) = b;
            let mut done = 0;
            let found = if matches!(b, Bit::Code(_)) { Vec::new() } else { moments(t, p) };
            for (at, time) in found {
                job.append(&t[done..at.start], 0.0, format(b));
                flush(ui, &mut job);
                let color = theme::ACCENT;
                let underline = egui::Stroke::new(1.0, color);
                let link = TextFormat { underline, ..TextFormat::simple(font.clone(), color) };
                let r = ui
                    .link(LayoutJob::single_section(t[at.clone()].into(), link))
                    .on_hover_text(format!("Go to {}", p.timecode().label(time)));
                if r.clicked() {
                    *to = Some(time);
                }
                done = at.end;
            }
            job.append(&t[done..], 0.0, format(b));
        }
        flush(ui, &mut job);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(b: &[Bit]) -> String {
        b.iter().map(|(Bit::Plain(t) | Bit::Strong(t) | Bit::Code(t))| t.as_str()).collect()
    }

    #[test]
    fn markdown_is_read_as_it_is_meant() {
        let all = rows(
            "## Done\nThe **first** clip\n\n\n- a `x.mov`\n  1. b\n#1 is best\n---\n| a | b |\n|---|---|\n```\nx * y\n```",
        );
        let Row::Head(h) = &all[0] else { panic!("{all:?}") };
        assert_eq!(text(h), "Done");
        assert_eq!(
            all[1],
            Row::Text(vec![Bit::Plain("The ".into()), Bit::Strong("first".into()), Bit::Plain(" clip".into())])
        );
        assert_eq!(all[2], Row::Gap);
        let both = [Bit::Code("a.wav".into()), Bit::Strong(" and ".into()), Bit::Code("b.wav".into())];
        assert_eq!(bits("**`a.wav` and `b.wav`**"), both);
        assert_eq!(all[3], Row::Item(0, "•".into(), vec![Bit::Plain("a ".into()), Bit::Code("x.mov".into())]));
        assert_eq!(all[4], Row::Item(1, "1.".into(), vec![Bit::Plain("b".into())]));
        assert_eq!(all[5], Row::Text(vec![Bit::Plain("#1 is best".into())]));
        assert_eq!(all[6], Row::Text(vec![Bit::Plain("a  ·  b".into())]));
        assert_eq!((all[7].clone(), all.len()), (Row::Code("x * y".into()), 8));
        for same in ["2 * 3 * 4", "a ** b", "`", "file_name_x", "**"] {
            assert_eq!(text(&bits(same)), same);
        }
        assert_eq!(text(&bits("so *very* good")), "so very good");
        assert_eq!(rows("```\nhalf"), [Row::Code("half".into())]);
    }

    fn sequence(long: u32) -> ValidProject {
        let mut p = splice_model::Project::new("x", 640, 360, splice_model::FrameRate::new(25, 1).expect("a rate"));
        if long > 0 {
            let clip = serde_json::json!({ "id": "a", "type": "title", "title": "x", "track": 1, "start": "0",
                "duration": long.to_string(), "in": "0" });
            p.clips = vec![std::sync::Arc::new(serde_json::from_value(clip).expect("a clip"))].into_iter().collect();
        }
        ValidProject::check(p).expect("valid")
    }

    #[test]
    fn moments_on_the_timeline_are_found_and_lengths_are_not() {
        let p = sequence(700);
        let found = |t: &str| -> Vec<(String, f64)> {
            moments(t, &p).into_iter().map(|(r, at)| (t[r].to_string(), at.as_secs_f64())).collect()
        };
        let one = |t: &str, word: &str, at: f64| assert_eq!(found(t), [(word.to_string(), at)], "{t}");
        one("The cut at 1:04.2 is hard.", "1:04.2", 64.2);
        one("See 0:01:04.", "0:01:04", 64.0);
        one("At 01:00:02:05, a title", "01:00:02:05", 2.2);
        one("It is at 12.4 s now", "12.4", 12.4);
        one("bei 12,4 Sekunden", "12,4", 12.4);
        assert_eq!(found("from 3 to 5.5 s").len(), 2);
        assert_eq!(found("(1:02–1:05)").len(), 2);
        assert_eq!(found("between 3 s and 5 s").len(), 2);
        for none in [
            "It is 3 s long.",
            "cut 12 seconds of it",
            "a 9:16 picture",
            "4K at 25 fps",
            "C0012.mov",
            "at 900 s",
            "59:59",
            "at 3 clips",
            "at -14 LUFS",
        ] {
            assert_eq!(found(none), [], "{none}");
        }
        assert_eq!(moments("at 1 s", &sequence(0)), []);
    }
}
