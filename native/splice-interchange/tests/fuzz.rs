//! Mutation fuzzing of the four importers (the reference's `tests/interchange_fuzz.py`), as a
//! proptest: valid exported files (FCPXML, FCP 7 XML, an EDL, OTIO) are damaged with numeric
//! extremes, foreign encodings, truncation, deep nesting, deleted, duplicated and swapped spans,
//! byte noise, JSON type swaps and EDL line damage. Every import must return a project or a
//! refusal: no panic, no non-finite number in the project, and within a few seconds.
//!
//! Fixed seed and case count on every platform; `SPLICE_FUZZ_CASES` and `SPLICE_FUZZ_SEED` make
//! longer or other runs.

mod common;

use std::time::{Duration, Instant};

use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
use serde_json::Value;
use splice_interchange::api;

const EXTREMES: [&str; 30] = [
    "0",
    "-0",
    "-1",
    "1e-300",
    "-1e-300",
    "1e308",
    "1e309",
    "-1e308",
    "nan",
    "NaN",
    "inf",
    "-inf",
    "Infinity",
    "99999999999999999999999",
    "2147483648",
    "-2147483649",
    "0.0000001",
    "1/0",
    "0/0",
    "-5/0",
    "1e-300/1",
    "1/1e-300",
    "1/99999999999999999999",
    "3.3",
    "",
    " ",
    "x",
    "1e",
    "0x10",
    "١٢",
];
const ENCODINGS: [&str; 19] = [
    "nan",
    "x",
    "ebcdic",
    "utf-16",
    "utf-32",
    "UTF-16LE",
    "latin-1",
    "cp1252",
    "ascii",
    "shift_jis",
    "utf-7",
    "idna",
    "rot13",
    "base64",
    "hex",
    "zlib",
    "punycode",
    "unicode_escape",
    "",
];
const LINE_FIELDS: [&str; 18] = [
    "99:99:99:99",
    "00:00:00:00",
    "-1:00:00:00",
    "23:59:59;29",
    "1e308",
    "C",
    "D",
    "W001",
    "K",
    "B",
    "AA/V",
    "NONE",
    "999",
    "00:00:00:99",
    "M2",
    "-1.0",
    "0.0",
    "9999999.0",
];

/// A small deterministic generator driven by the proptest case.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() % n as u64) as usize }
    }
    fn chance(&mut self, p: f64) -> bool {
        (self.next() % 10_000) as f64 / 10_000.0 < p
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

fn char_boundary(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn numbers(text: &str, rng: &mut Rng) -> String {
    // spans of -?digits(.digits)?(e±digits)?(/digits)?s?
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = if i > 0 && bytes[i - 1] == b'-' { i - 1 } else { i };
            let mut j = i;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || matches!(bytes[j], b'.' | b'e' | b'E' | b'/' | b'+'))
            {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b's' {
                j += 1;
            }
            spans.push((start, j));
            i = j;
        } else {
            i += 1;
        }
    }
    if spans.is_empty() {
        return text.to_string();
    }
    let mut chosen: Vec<(usize, usize)> = (0..1 + rng.below(6)).map(|_| spans[rng.below(spans.len())]).collect();
    chosen.sort();
    chosen.dedup();
    let mut out = text.to_string();
    for (start, end) in chosen.into_iter().rev() {
        out.replace_range(start..end, rng.pick(&EXTREMES));
    }
    out
}

fn encoding(text: &str, rng: &mut Rng) -> String {
    let declaration = format!("<?xml version=\"1.0\" encoding=\"{}\"?>", rng.pick(&ENCODINGS));
    match text.strip_prefix("<?xml").and_then(|rest| rest.find("?>").map(|end| &rest[end + 2..])) {
        Some(rest) => declaration + rest,
        None => declaration + text,
    }
}

fn nest(text: &str, rng: &mut Rng, kind: &str) -> String {
    let depth = [70, 200, 2000, 20000][rng.below(4)];
    if kind == "otio" {
        if rng.chance(0.5) {
            return "[".repeat(depth) + text + &"]".repeat(depth);
        }
        return text.replacen(
            "\"children\": [",
            &("\"children\": [".to_string() + &"{\"OTIO_SCHEMA\": \"Stack.1\", \"children\": [".repeat(depth)),
            1,
        );
    }
    let tag = rng.pick(&["sequence", "clipitem", "spine", "asset-clip", "x"]);
    let marker = rng.pick(&["<spine>", "<track>", "<sequence", "<library", "<"]);
    let position = text.find(marker).unwrap_or(char_boundary(text, text.len() / 2));
    format!(
        "{}{}{}{}",
        &text[..position],
        format!("<{tag}>").repeat(depth),
        format!("</{tag}>").repeat(depth),
        &text[position..]
    )
}

fn spans(text: &str, rng: &mut Rng) -> String {
    if text.len() < 4 {
        return text.to_string();
    }
    let pair = |rng: &mut Rng| {
        let (x, y) = (char_boundary(text, rng.below(text.len())), char_boundary(text, rng.below(text.len())));
        (x.min(y), x.max(y))
    };
    let (a, b) = pair(rng);
    let choice = rng.below(10);
    if choice < 3 {
        return format!("{}{}", &text[..a], &text[b..]);
    }
    if choice < 6 {
        let times = 2 + rng.below(5);
        return format!("{}{}{}", &text[..b], text[a..b].repeat(times), &text[b..]);
    }
    let (c, d) = pair(rng);
    format!("{}{}{}", &text[..a], &text[c..d], &text[b..])
}

fn bytes(text: &str, rng: &mut Rng) -> String {
    let mut data = text.as_bytes().to_vec();
    for _ in 0..1 + rng.below(24) {
        if !data.is_empty() {
            let at = rng.below(data.len());
            data[at] = rng.below(256) as u8;
        }
    }
    String::from_utf8_lossy(&data).into_owned()
}

fn json_swap(text: &str, rng: &mut Rng) -> String {
    let Ok(mut document) = serde_json::from_str::<Value>(text) else { return text.to_string() };
    let replacements: Vec<Value> = vec![
        Value::Null,
        Value::Bool(true),
        Value::Bool(false),
        Value::from(0),
        Value::from(-1),
        Value::from(1e-300),
        Value::from(1e308),
        Value::from(-1e308),
        Value::from(u64::MAX),
        Value::from(""),
        Value::from("x"),
        serde_json::json!([]),
        serde_json::json!({}),
        serde_json::json!([null]),
        serde_json::json!({"OTIO_SCHEMA": "x"}),
        serde_json::json!({"OTIO_SCHEMA": "RationalTime.1", "rate": 1e-300, "value": 1}),
        serde_json::json!({"OTIO_SCHEMA": "RationalTime.1", "rate": 24, "value": 1e300}),
    ];
    fn count(v: &Value, depth: usize) -> usize {
        if depth > 40 {
            return 0;
        }
        match v {
            Value::Object(m) => m.values().map(|x| 1 + count(x, depth + 1)).sum(),
            Value::Array(a) => a.iter().map(|x| 1 + count(x, depth + 1)).sum(),
            _ => 0,
        }
    }
    fn replace(v: &mut Value, target: &mut usize, with: &Value, depth: usize) -> bool {
        if depth > 40 {
            return false;
        }
        let children: Vec<&mut Value> = match v {
            Value::Object(m) => m.values_mut().collect(),
            Value::Array(a) => a.iter_mut().collect(),
            _ => return false,
        };
        for child in children {
            if *target == 0 {
                *child = with.clone();
                return true;
            }
            *target -= 1;
            if replace(child, target, with, depth + 1) {
                return true;
            }
        }
        false
    }
    let nodes = count(&document, 0);
    for _ in 0..1 + rng.below(8) {
        if nodes == 0 {
            break;
        }
        let mut target = rng.below(nodes);
        let with = replacements[rng.below(replacements.len())].clone();
        replace(&mut document, &mut target, &with, 0);
    }
    serde_json::to_string(&document).unwrap_or_else(|_| text.to_string())
}

fn lines(text: &str, rng: &mut Rng) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    if lines.is_empty() {
        return text.to_string();
    }
    for _ in 0..1 + rng.below(6) {
        let index = rng.below(lines.len());
        match rng.below(4) {
            0 => {
                let n = 1 + rng.below(9);
                lines[index] = (0..n)
                    .map(|_| {
                        let e = rng.pick(&EXTREMES);
                        if e.is_empty() { "0" } else { e }
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            1 => {
                let mut fields: Vec<String> = lines[index].split_whitespace().map(str::to_string).collect();
                if !fields.is_empty() {
                    let at = rng.below(fields.len());
                    fields[at] = rng.pick(&LINE_FIELDS).to_string();
                    lines[index] = fields.join(" ");
                }
            }
            2 => {
                let copy = lines[index].clone();
                lines.insert(index, copy);
            }
            _ => {
                let title = format!("TITLE: {}", "x".repeat(5000));
                lines[index] = [
                    "FCM: DROP FRAME",
                    "FCM: NON-DROP FRAME",
                    title.as_str(),
                    "* FROM CLIP NAME: \u{0}\u{0}\u{0}\u{0}",
                    "M2   AX       999.0    00:00:00:00",
                    "001  AX       V     C        00:00:00:00 00:00:00:00 00:00:00:00 00:00:00:00",
                ][rng.below(6)]
                .to_string();
            }
        }
    }
    lines.join("\n")
}

fn mutate(seed: &str, kind: &str, rng: &mut Rng) -> String {
    let mut text = seed.to_string();
    for _ in 0..[1, 1, 2, 3][rng.below(4)] {
        let mut strategies: Vec<u8> = vec![0, 0, 1, 2, 3, 4];
        if kind == "fcpxml" || kind == "xmeml" {
            strategies.extend([5, 5]);
        }
        if kind == "otio" {
            strategies.extend([6, 6, 6]);
        }
        if kind == "edl" {
            strategies.extend([7, 7, 7]);
        }
        text = match strategies[rng.below(strategies.len())] {
            0 => numbers(&text, rng),
            1 => spans(&text, rng),
            2 => bytes(&text, rng),
            3 => text[..char_boundary(&text, rng.below(text.len() + 1))].to_string(),
            4 => nest(&text, rng, kind),
            5 => encoding(&text, rng),
            6 => json_swap(&text, rng),
            _ => lines(&text, rng),
        };
    }
    text
}

fn finite_numbers(value: &Value, path: &str) -> Result<(), String> {
    match value {
        Value::Number(n) if n.as_f64().is_none_or(|x| !x.is_finite()) => Err(format!("{path}: {n}")),
        Value::Object(m) => m.iter().try_for_each(|(k, v)| finite_numbers(v, &format!("{path}.{k}"))),
        Value::Array(a) => a.iter().enumerate().try_for_each(|(i, v)| finite_numbers(v, &format!("{path}[{i}]"))),
        _ => Ok(()),
    }
}

/// Numeric fields of a project that JSON would hold as null only if a non-finite value slipped
/// through (the reference's fuzz fails on NaN or Infinity in a project).
fn no_lost_numbers(project: &Value) -> Result<(), String> {
    for clip in project["clips"].as_array().into_iter().flatten() {
        for key in ["start", "duration", "in", "track"] {
            if !clip[key].is_number() {
                return Err(format!("clip {} has a {key} that is not a number: {}", clip["id"], clip[key]));
            }
        }
    }
    for item in project["media"].as_array().into_iter().flatten() {
        if !item["duration"].is_number() {
            return Err(format!("media {} has a duration that is not a number", item["id"]));
        }
    }
    if !project["duration"].is_number() || !project["fps"].is_number() {
        return Err("the project's duration or rate is not a number".into());
    }
    Ok(())
}

fn cases() -> u32 {
    std::env::var("SPLICE_FUZZ_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(400)
}

fn seed() -> [u8; 32] {
    let n: u64 = std::env::var("SPLICE_FUZZ_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let mut out = [0u8; 32];
    out[..8].copy_from_slice(&n.to_le_bytes());
    out
}

#[test]
fn damaged_timelines_import_or_refuse_cleanly() {
    let roots = splice_interchange::media::MediaRoots::default();
    let env = common::env(&roots);
    let seeds = common::seed_files(&env);
    let config = Config { cases: cases(), failure_persistence: None, ..Config::default() };
    let mut runner = TestRunner::new_with_rng(config, TestRng::from_seed(RngAlgorithm::ChaCha, &seed()));
    let strategy =
        (0..seeds.len(), any::<u64>(), prop::sample::select(vec!["23.976", "25", "29.97", "1e-300", "nan", "0", "60"]));
    let outcomes = std::cell::RefCell::new(std::collections::BTreeMap::<String, usize>::new());
    runner
        .run(&strategy, |(which, noise, fps)| {
            let (kind, filename, text) = &seeds[which];
            let mut rng = Rng(noise | 1);
            let mutant = mutate(text, kind, &mut rng);
            let options = if kind == "edl" { serde_json::json!({"fps": fps}) } else { serde_json::json!({}) };
            let started = Instant::now();
            let result = api::import_timeline(filename, &mutant, &options, &env);
            let took = started.elapsed();
            prop_assert!(took < Duration::from_secs(10), "{kind} import took {took:?}");
            match result {
                Ok(project) => {
                    finite_numbers(&project, "$").map_err(|e| TestCaseError::fail(format!("{kind}: {e}")))?;
                    no_lost_numbers(&project).map_err(|e| TestCaseError::fail(format!("{kind}: {e}")))?;
                    serde_json::to_string(&project).map_err(|e| TestCaseError::fail(e.to_string()))?;
                    // what was imported exports again or is refused, never a panic
                    let _ = api::export_timeline(
                        &project,
                        &serde_json::json!({"formats": ["fcpxml", "edl", "otio", "xmeml"], "unknownTimecode": "zero"}),
                        &env,
                    );
                    common::bump(&mut outcomes.borrow_mut(), format!("{kind} ok"))
                }
                Err(error) => {
                    prop_assert!(!error.message.is_empty());
                    common::bump(&mut outcomes.borrow_mut(), format!("{kind} refused"))
                }
            };
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{e}"));
    for (outcome, count) in outcomes.borrow().iter() {
        println!("{outcome:20} {count}");
    }
}

#[test]
fn hostile_xml_is_refused_without_expansion() {
    let roots = splice_interchange::media::MediaRoots::default();
    let env = common::env(&roots);
    let bomb = format!(
        "<?xml version=\"1.0\"?><!DOCTYPE fcpxml [<!ENTITY a \"{}\">{}]><fcpxml version=\"1.10\">&j;</fcpxml>",
        "x".repeat(100),
        (b'b'..=b'j')
            .map(|c| format!("<!ENTITY {} \"{}\">", c as char, format!("&{};", (c - 1) as char).repeat(10)))
            .collect::<String>()
    );
    let external = "<?xml version=\"1.0\"?><!DOCTYPE fcpxml SYSTEM \"file:///etc/passwd\"><fcpxml version=\"1.10\"/>";
    let parameter = "<!DOCTYPE x [<!ENTITY % p SYSTEM \"http://example.invalid/x\"> %p;]><xmeml/>";
    for (name, text) in [("bomb.fcpxml", bomb.as_str()), ("external.fcpxml", external), ("param.xml", parameter)] {
        let started = Instant::now();
        let error = api::import_timeline(name, text, &serde_json::json!({}), &env).expect_err(name);
        assert!(error.message.contains("declares entities or an external DTD"), "{name}: {}", error.message);
        assert!(started.elapsed() < Duration::from_secs(1));
    }
    let deep = format!("<fcpxml version=\"1.10\">{}{}</fcpxml>", "<spine>".repeat(100_000), "</spine>".repeat(100_000));
    let error = api::import_timeline("deep.fcpxml", &deep, &serde_json::json!({}), &env).expect_err("deep");
    assert!(error.message.contains("nests elements too deeply"), "{}", error.message);
}
