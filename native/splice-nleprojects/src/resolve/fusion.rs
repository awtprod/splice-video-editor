//! Fusion compositions (`CompositionBA`): which tools a clip's composition has, and the text of its
//! Text+ tools, which is what Splice can show of a Fusion title.
//!
//! The value is compressed and holds the compositions of the clip, each a header, a zero byte and
//! its tools as text: `{ Name = Kind { Inputs = { Size = Input { Value = 0.08 } } } }`, the way
//! Fusion saves a composition. The Resolve project keeps all of it: a save never writes over one.

use std::collections::HashSet;

use serde_json::{Map, Value as Json, json};
use splice_model::edit::titles::{self, LineStyle};

use super::blobs::{self, BResult, BlobError, Budget, Kd};

/// The longest text of one composition read, in bytes.
const MAX_TEXT: usize = 8 << 20;
/// How deep its tables go, and how many values it has.
const MAX_DEPTH: usize = 60;
const MAX_VALUES: usize = 400_000;
/// The longest name of a typeface a title keeps.
const MAX_FAMILY: usize = 100;
/// Tools that are no picture of their own: the clip coming in and the result going out, notes, and
/// what moves another tool's settings.
const PLUMBING: [&str; 9] =
    ["MediaIn", "MediaOut", "PipeRouter", "Note", "Underlay", "BezierSpline", "PolyPath", "XYPath", "Expression"];
/// How high a line of Text+ is at its line spacing of 1, percent of the type size.
const LINE: f64 = 120.0;

fn bad<T>(m: impl Into<String>) -> BResult<T> {
    Err(BlobError(m.into()))
}

/// A value of a composition's text.
#[derive(Debug, Clone, PartialEq)]
enum Lua {
    Text(String),
    Number(f64),
    Word(String),
    /// `Kind { … }`; what has no name has an empty one.
    Table(String, Vec<(String, Lua)>),
}

struct Reader<'a> {
    text: &'a [u8],
    at: usize,
    values: usize,
}

impl Reader<'_> {
    /// The next byte that is not blank (nor, with `commas`, between two entries).
    fn next(&mut self, commas: bool) -> Option<u8> {
        while let Some(&b) = self.text.get(self.at) {
            if !(b.is_ascii_whitespace() || commas && matches!(b, b',' | b';')) {
                return Some(b);
            }
            self.at += 1;
        }
        None
    }

    fn take(&mut self, wanted: u8) -> BResult<()> {
        if self.next(false) != Some(wanted) {
            return bad(format!("the composition’s text has no “{}” where one belongs", wanted as char));
        }
        self.at += 1;
        Ok(())
    }

    fn string(&mut self) -> BResult<String> {
        self.at += 1;
        let mut out = Vec::new();
        while let Some(&b) = self.text.get(self.at) {
            self.at += 1;
            match b {
                b'"' => return Ok(String::from_utf8_lossy(&out).into_owned()),
                b'\\' => {
                    let Some(&e) = self.text.get(self.at) else { break };
                    self.at += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'0'..=b'9' => {
                            let mut code = u32::from(e - b'0');
                            for _ in 0..2 {
                                let Some(d) = self.text.get(self.at).filter(|d| d.is_ascii_digit()) else { break };
                                code = code * 10 + u32::from(d - b'0');
                                self.at += 1;
                            }
                            out.push(u8::try_from(code).unwrap_or(b'?'));
                        }
                        other => out.push(other),
                    }
                }
                _ => out.push(b),
            }
        }
        bad("the composition’s text ends inside a string")
    }

    fn value(&mut self, depth: usize) -> BResult<Lua> {
        self.values += 1;
        if depth > MAX_DEPTH || self.values > MAX_VALUES {
            return bad("the composition holds more than Splice reads");
        }
        match self.next(false) {
            Some(b'"') => return self.string().map(Lua::Text),
            Some(b'{') => return Ok(Lua::Table(String::new(), self.entries(depth)?)),
            _ => {}
        }
        let from = self.at;
        while self
            .text
            .get(self.at)
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-'))
        {
            self.at += 1;
        }
        let word = String::from_utf8_lossy(&self.text[from..self.at]).into_owned();
        if word.is_empty() {
            return bad("the composition’s text could not be read");
        }
        // `ordered() { … }`
        if self.next(false) == Some(b'(') {
            self.at += 1;
            self.take(b')')?;
        }
        if self.next(false) == Some(b'{') {
            return Ok(Lua::Table(word, self.entries(depth)?));
        }
        Ok(match word.parse::<f64>() {
            Ok(n) if n.is_finite() => Lua::Number(n),
            _ => Lua::Word(word),
        })
    }

    /// The entries of a table, from its `{` to its `}`.
    fn entries(&mut self, depth: usize) -> BResult<Vec<(String, Lua)>> {
        self.at += 1;
        let mut out = Vec::new();
        loop {
            let key = match self.next(true) {
                None => return bad("the composition’s text ends inside a table"),
                Some(b'}') => {
                    self.at += 1;
                    return Ok(out);
                }
                Some(b'[') => {
                    self.at += 1;
                    let key = self.value(depth + 1)?;
                    self.take(b']')?;
                    key
                }
                Some(_) => {
                    let first = self.value(depth + 1)?;
                    if self.next(false) != Some(b'=') {
                        out.push((String::new(), first));
                        continue;
                    }
                    first
                }
            };
            self.take(b'=')?;
            let value = self.value(depth + 1)?;
            let key = match key {
                Lua::Text(t) | Lua::Word(t) => t,
                Lua::Number(n) => n.to_string(),
                Lua::Table(..) => return bad("the composition’s text could not be read"),
            };
            out.push((key, value));
        }
    }
}

fn field<'a>(fields: &'a [(String, Lua)], name: &str) -> Option<&'a Lua> {
    fields.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

fn table<'a>(fields: &'a [(String, Lua)], name: &str) -> &'a [(String, Lua)] {
    match field(fields, name) {
        Some(Lua::Table(_, t)) => t,
        _ => &[],
    }
}

/// A Text+ tool.
#[derive(Debug, Clone, PartialEq)]
struct Text {
    text: String,
    family: Option<String>,
    style: String,
    /// Of the frame's width.
    size: f64,
    /// Of the frame, from the bottom left.
    center: [f64; 2],
    color: [f64; 3],
    align: &'static str,
    line_spacing: f64,
}

impl Text {
    fn read(tool: &[(String, Lua)]) -> Option<Text> {
        let inputs = table(tool, "Inputs");
        // (An input something else drives has no value of its own.)
        let value = |name: &str| field(table(inputs, name), "Value");
        let number = |name: &str, default: f64| match value(name) {
            Some(Lua::Number(n)) => *n,
            _ => default,
        };
        let words = |name: &str| match value(name) {
            Some(Lua::Text(t)) => Some(t.clone()),
            Some(Lua::Table(_, t)) => match field(t, "Value") {
                Some(Lua::Text(t)) => Some(t.clone()),
                _ => None,
            },
            _ => None,
        };
        let text = words("StyledText")?.replace("\r\n", "\n").replace('\r', "\n");
        let text = text.trim_matches('\n').to_string();
        if text.trim().is_empty() {
            return None;
        }
        let center = match value("Center") {
            Some(Lua::Table(_, at)) => match &at[..] {
                [(_, Lua::Number(x)), (_, Lua::Number(y)), ..] => [*x, *y],
                _ => [0.5; 2],
            },
            _ => [0.5; 2],
        };
        // The newer setting counts from 0, and leaves it to the older one where it is 3.
        let align = match number("HorizontalJustificationNew", 3.0) {
            0.0 => "left",
            1.0 => "center",
            2.0 => "right",
            _ => match number("HorizontalLeftCenterRight", 0.0) {
                n if n < 0.0 => "left",
                n if n > 0.0 => "right",
                _ => "center",
            },
        };
        Some(Text {
            text,
            family: words("Font").filter(|f| !f.trim().is_empty()),
            style: words("Style").unwrap_or_default(),
            size: number("Size", 0.08),
            center,
            color: ["Red1", "Green1", "Blue1"].map(|c| number(c, 1.0)),
            align,
            line_spacing: number("LineSpacing", 1.0),
        })
    }

    /// Its style's weight, by the name fonts give it.
    fn weight(&self) -> f64 {
        let name: String = self.style.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect();
        // (A name within another comes after it.)
        const WEIGHTS: [(&str, f64); 13] = [
            ("thin", 100.0),
            ("hairline", 100.0),
            ("extralight", 200.0),
            ("ultralight", 200.0),
            ("light", 300.0),
            ("medium", 500.0),
            ("semibold", 600.0),
            ("demi", 600.0),
            ("extrabold", 800.0),
            ("ultrabold", 800.0),
            ("bold", 700.0),
            ("heavy", 900.0),
            ("black", 900.0),
        ];
        WEIGHTS.iter().find(|(n, _)| name.contains(n)).map_or(400.0, |(_, w)| *w)
    }

    fn slanted(&self) -> bool {
        let name = self.style.to_lowercase();
        name.contains("italic") || name.contains("oblique")
    }
}

/// What a clip's active composition has in it.
#[derive(Debug, Default, PartialEq)]
pub struct Composition {
    texts: Vec<Text>,
    /// The kinds of its tools, once each, in order.
    pub tools: Vec<String>,
    named: HashSet<String>,
}

/// The composition of a clip's `CompositionBA` that is on, `active` counted from 0.
pub fn read(data: &[u8], active: usize, budget: &mut Budget) -> BResult<Composition> {
    let held = blobs::keyed_dict(&blobs::qcompressed(data, budget, MAX_TEXT)?)?;
    let entry = |i: usize| held.get(&format!("{i}_data")).and_then(Kd::as_bytes).filter(|b| !b.is_empty());
    // (One of several that is not there is not another of them.)
    let only = || entry(0).filter(|_| entry(1).is_none());
    let Some(entry) = entry(active).or_else(only) else {
        return bad("the clip has no composition where one is named");
    };
    let Some(end) = entry.iter().position(|b| *b == 0) else {
        return bad("the composition is not laid out as Resolve’s are");
    };
    let text = blobs::qcompressed(&entry[end + 1..], budget, MAX_TEXT)?;
    let mut reader = Reader { text: &text, at: 0, values: 0 };
    if reader.next(false) != Some(b'{') {
        return bad("the composition is not laid out as Resolve’s are");
    }
    let mut out = Composition::default();
    out.collect(&reader.entries(0)?);
    Ok(out)
}

impl Composition {
    fn collect(&mut self, tools: &[(String, Lua)]) {
        for (_, tool) in tools {
            let Lua::Table(kind, fields) = tool else { continue };
            if matches!(field(fields, "PassThrough"), Some(Lua::Word(w)) if w == "true") {
                continue;
            }
            if matches!(kind.as_str(), "GroupOperator" | "MacroOperator") {
                self.collect(table(fields, "Tools"));
                continue;
            }
            if kind == "TextPlus" {
                self.texts.extend(Text::read(fields));
            }
            if kind.is_empty() || PLUMBING.contains(&kind.as_str()) {
                continue;
            }
            let name = match kind.as_str() {
                "TextPlus" => "Text+",
                k => k.rsplit('.').next().unwrap_or(k),
            };
            if self.named.insert(name.to_string()) {
                self.tools.push(name.to_string());
            }
        }
    }

    /// Whether the picture comes out as it went in.
    pub fn nothing(&self) -> bool {
        self.tools.is_empty()
    }

    /// Its text, the top line first, and the look as a title's `titleStyle` in a frame of `size`
    /// (`None`: it has no text). Several Text+ tools are the lines of one title.
    pub fn title(&self, size: (u32, u32)) -> Option<(String, Map<String, Json>)> {
        let mut texts: Vec<&Text> = self.texts.iter().collect();
        texts.sort_by(|a, b| b.center[1].total_cmp(&a.center[1]));
        let main = *texts.iter().max_by(|a, b| a.size.total_cmp(&b.size))?;
        let limit = |v: f64, (low, high): (f64, f64)| if v.is_finite() { v.clamp(low, high) } else { low };
        let round = |v: f64| (v * 1000.0).round() / 1000.0;
        let mut lines = Vec::new();
        let mut text = String::new();
        for t in &texts {
            for line in t.text.split('\n') {
                let units = text.encode_utf16().count();
                if lines.len() == titles::TITLE_LINES || units + 1 >= titles::TITLE_TEXT_LIMIT {
                    break;
                }
                if !lines.is_empty() {
                    text.push('\n');
                }
                text.push_str(&super::start_of(line, titles::TITLE_TEXT_LIMIT - units - 1));
                lines.push(LineStyle {
                    size: limit(round(100.0 * t.size / main.size), titles::LINE_SIZE),
                    weight: Some(t.weight()),
                    ..LineStyle::default()
                });
            }
        }
        let y = texts.iter().map(|t| t.center[1]).sum::<f64>() / texts.len() as f64;
        let height = main.size * f64::from(size.0) / f64::from(size.1.max(1)) * 100.0;
        let color = main.color.map(|c| (limit(c, (0.0, 1.0)) * 255.0).round() as u8);
        let mut style = Map::new();
        if let Some(family) = &main.family {
            style.insert("fontFamily".into(), Json::from(super::start_of(family, MAX_FAMILY)));
        }
        style.insert("fontWeight".into(), json!(main.weight()));
        style.insert("fontStyle".into(), Json::from(if main.slanted() { "italic" } else { "normal" }));
        style.insert("fontSize".into(), json!(limit(round(height), titles::TITLE_SIZE)));
        style.insert("color".into(), Json::from(format!("#{:02x}{:02x}{:02x}", color[0], color[1], color[2])));
        style.insert("x".into(), json!(limit(round(main.center[0] * 100.0), titles::TITLE_ANCHOR)));
        style.insert("y".into(), json!(limit(round((1.0 - y) * 100.0), titles::TITLE_ANCHOR)));
        style.insert("align".into(), Json::from(main.align));
        style.insert("lineSpacing".into(), json!(limit(round(main.line_spacing * LINE), (50.0, 400.0))));
        style.insert("shadow".into(), Json::Bool(false));
        if lines.windows(2).any(|l| l[0] != l[1]) {
            style.insert("lines".into(), titles::lines_value(&lines));
        }
        Some((text, style))
    }

    /// Its tools and its text, for a warning.
    pub fn describe(&self) -> String {
        const MOST: usize = 6;
        let mut out = self.tools.iter().take(MOST).cloned().collect::<Vec<_>>().join(", ");
        if self.tools.len() > MOST {
            out.push_str(&format!(" and {} more", self.tools.len() - MOST));
        }
        let mut texts: Vec<String> = Vec::new();
        for t in self.texts.iter().take(MOST) {
            let line: String = t.text.lines().next().unwrap_or("").trim().chars().take(40).collect();
            texts.push(format!("“{line}”"));
        }
        if !texts.is_empty() {
            out.push_str(&format!("; its text: {}", texts.join(", ")));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::codec;
    use super::*;
    use std::io::Write;

    fn packed(data: &[u8], big: bool) -> Vec<u8> {
        let n = data.len() as u32;
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        let mut out = if big { n.to_be_bytes() } else { n.to_le_bytes() }.to_vec();
        out.extend(e.finish().unwrap());
        out
    }

    fn parsed(text: &str) -> BResult<Composition> {
        let mut entry = b"Composition { CurrentTime = 0 }\0".to_vec();
        entry.extend(packed(text.as_bytes(), false));
        let dict = codec::kd_encode(&[codec::kd_entry("0_data", codec::KD_BYTES, Kd::Bytes(Some(entry)))]).unwrap();
        read(&packed(&dict, true), 0, &mut Budget::default())
    }

    const LOWER_THIRD: &str = r#"{
        MediaIn1 = MediaIn { Inputs = { Layer = Input { Value = "0", }, } },
        Bar = Background { Inputs = { TopLeftRed = Input { Value = -1.5e-05, }, ["Gamut.SLogVersion"] = Input { Value = FuID { "SLog2" }, }, } },
        Lower = GroupOperator {
            CustomData = { Settings = { [2] = { Tools = ordered() { Old = TextPlus { Inputs = { StyledText = Input { Value = "not this" } } } } } } },
            Inputs = ordered() { Input1 = InstanceInput { SourceOp = "Role", Source = "StyledText", } },
            Tools = ordered() {
                Role = TextPlus { Inputs = { StyledText = Input { Value = "Host \"and\"\nguest", }, Size = Input { Value = 0.025, }, Center = Input { Value = { 0.2, 0.1 }, }, HorizontalLeftCenterRight = Input { Value = -1, }, HorizontalJustificationNew = Input { Value = 3 }, Style = Input { Value = "Light", } } },
                Name = TextPlus { Inputs = { StyledText = Input { Value = StyledText { Value = "Ann Example", Array = { } } }, Font = Input { Value = "Open Sans", }, Style = Input { Value = "SemiBold Italic", }, Size = Input { Value = 0.05, }, Center = Input { Value = { 0.2, 0.2 }, }, Blue1 = Input { Value = 0, }, HorizontalLeftCenterRight = Input { Value = -1, }, Opacity = Input { SourceOp = "Fade", Source = "Value", } } },
                Clone = TextPlus { SourceOp = "Name", Inputs = { EffectMask = Input { } } },
            },
        },
        Fade = BezierSpline { KeyFrames = { [3] = { 0, RH = { 4, 1 } }, [9] = { 1 } } },
        Off = Blur { PassThrough = true, },
    }"#;

    #[test]
    fn a_lower_third_is_a_title() {
        let c = parsed(LOWER_THIRD).unwrap();
        assert_eq!(c.tools, ["Background", "Text+"]);
        assert_eq!(c.describe(), "Background, Text+; its text: “Host \"and\"”, “Ann Example”");
        let (text, style) = c.title((1920, 1080)).unwrap();
        assert_eq!(text, "Ann Example\nHost \"and\"\nguest");
        assert_eq!(
            Json::Object(style),
            json!({"fontFamily": "Open Sans", "fontWeight": 600.0, "fontStyle": "italic", "fontSize": 8.889,
                "color": "#ffff00", "x": 20.0, "y": 85.0, "align": "left", "lineSpacing": 120.0, "shadow": false,
                "lines": [{"weight": 600.0}, {"size": 50.0, "weight": 300.0}, {"size": 50.0, "weight": 300.0}]})
        );
    }

    /// The number in use may not be there: the only composition is the one, one of several is not.
    #[test]
    fn a_composition_that_is_not_there_is_not_another() {
        let held = |count: usize| {
            let entries: Vec<_> = (0..count)
                .map(|i| {
                    let mut entry = b"Composition { }\0".to_vec();
                    entry.extend(packed(format!("{{ A = Tool{i} {{ }} }}").as_bytes(), false));
                    codec::kd_entry(&format!("{i}_data"), codec::KD_BYTES, Kd::Bytes(Some(entry)))
                })
                .collect();
            packed(&codec::kd_encode(&entries).unwrap(), true)
        };
        let tools = |count, active| read(&held(count), active, &mut Budget::default()).map(|c| c.tools);
        assert_eq!(tools(2, 1).unwrap(), ["Tool1"]);
        assert_eq!(tools(1, 1).unwrap(), ["Tool0"]);
        assert!(tools(2, 2).is_err());
    }

    #[test]
    fn a_composition_of_very_many_kinds_is_read_quickly() {
        let many: String = (0..MAX_VALUES / 4).map(|i| format!("A=T{i}{{}},")).collect();
        let began = std::time::Instant::now();
        let c = parsed(&format!("{{{many}}}")).unwrap();
        assert_eq!(c.tools.len(), MAX_VALUES / 4);
        assert!(began.elapsed().as_secs() < 20);
    }

    #[test]
    fn a_composition_that_does_nothing() {
        let c = parsed("{ MediaIn1 = MediaIn { }, MediaOut1 = MediaOut { Inputs = { Input = Input { SourceOp = \"MediaIn1\" } } } }").unwrap();
        assert!(c.nothing());
        assert_eq!(c.title((1920, 1080)), None);
    }

    #[test]
    fn long_text_is_cut_to_a_title() {
        let c = parsed(&format!("{{ T = TextPlus {{ Inputs = {{ StyledText = Input {{ Value = \"{}\" }}, Size = Input {{ Value = 90 }} }} }} }}", "😀\\n".repeat(400))).unwrap();
        let (text, style) = c.title((1920, 1080)).unwrap();
        assert_eq!(text.split('\n').count(), titles::TITLE_LINES);
        assert_eq!(style["fontSize"], 100.0);
        let c = parsed(&format!(
            "{{ T = TextPlus {{ Inputs = {{ StyledText = Input {{ Value = \"{}\" }} }} }} }}",
            "😀".repeat(400)
        ))
        .unwrap();
        assert!(c.title((1920, 1080)).unwrap().0.encode_utf16().count() <= titles::TITLE_TEXT_LIMIT);
        let c = parsed(&format!("{{ T = TextPlus {{ Inputs = {{ StyledText = Input {{ Value = \"a\" }}, Font = Input {{ Value = \"{}\" }} }} }} }}", "x".repeat(400))).unwrap();
        let (_, style) = c.title((1920, 1080)).unwrap();
        assert_eq!(style["fontFamily"].as_str().unwrap().len(), MAX_FAMILY);
    }

    #[test]
    fn damaged_text_is_refused_in_bounds() {
        for text in ["", "nothing", "{", "{ A = ", "{ A = B { \"", "{ [ }", "{ ) }", "{ A = \"\\", "{ {} = 1 }"] {
            assert!(parsed(text).is_err(), "{text}");
        }
        assert!(parsed(&"{".repeat(100_000)).is_err());
        assert!(parsed(&format!("{{{}}}", "1,".repeat(MAX_VALUES + 1))).is_err());
        assert!(read(b"", 0, &mut Budget::default()).is_err());
        assert!(read(&[0; 64], 0, &mut Budget::default()).is_err());
    }
}
