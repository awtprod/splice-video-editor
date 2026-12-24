//! A media item's input colour: what its picture is recorded in when the file cannot say
//! (camera log), or a reading that replaces what the file says. It takes the same slot as the
//! input LUT (`Media::input_lut`): an item uses one or the other, before any grade.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::schema::{Extra, Lut, Media};

/// `inputColor` of a media item. Absent: the picture is read as the file is tagged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputColor {
    /// One of [`SPACES`], by id.
    pub space: String,
    /// The file itself said so when it was read (its camera metadata); otherwise it was chosen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub detected: bool,
    /// The original holds full-range video. A proxy of it may not, and must be read the same.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub full_range: bool,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

impl InputColor {
    /// One a person chose.
    pub fn new(space: &str) -> InputColor {
        InputColor { space: space.into(), detected: false, full_range: false, extra: Extra::new() }
    }
    /// Its name for a person.
    pub fn name(&self) -> &str {
        space_name(&self.space).unwrap_or(&self.space)
    }
}

/// The input colours, (id, name), in the order menus list them. `splice-media` (`camera.rs`)
/// holds what each camera one is, with the maker's document it comes from.
pub const SPACES: [(&str, &str); 20] = [
    ("rec709", "Rec. 709"),
    ("hlg", "HLG (Rec. 2100)"),
    ("pq", "PQ (Rec. 2100)"),
    ("apple-log", "Apple Log"),
    ("apple-log2", "Apple Log 2"),
    ("arri-logc3", "ARRI LogC3 (EI 800)"),
    ("arri-logc4", "ARRI LogC4"),
    ("blackmagic-film5", "Blackmagic Film Gen 5"),
    ("canon-clog2", "Canon C-Log2 / Cinema Gamut"),
    ("canon-clog2-bt2020", "Canon C-Log2 / BT.2020"),
    ("canon-clog3", "Canon C-Log3 / Cinema Gamut"),
    ("canon-clog3-bt2020", "Canon C-Log3 / BT.2020"),
    ("dji-dlog", "DJI D-Log / D-Gamut"),
    ("fujifilm-flog", "Fujifilm F-Log"),
    ("fujifilm-flog2", "Fujifilm F-Log2"),
    ("nikon-nlog", "Nikon N-Log"),
    ("panasonic-vlog", "Panasonic V-Log / V-Gamut"),
    ("sony-slog2", "Sony S-Log2 / S-Gamut"),
    ("sony-slog3", "Sony S-Log3 / S-Gamut3"),
    ("sony-slog3-cine", "Sony S-Log3 / S-Gamut3.Cine"),
];

/// The name of an input colour id (`None`: not one Splice knows).
pub fn space_name(id: &str) -> Option<&'static str> {
    SPACES.iter().find(|s| s.0 == id).map(|s| s.1)
}

/// What sits in a media item's input slot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input<'a> {
    /// A technical LUT.
    Lut(&'a std::sync::Arc<Lut>),
    /// An input colour.
    Color(&'a InputColor),
}

/// The input of a picture read through `chain` (an item, then what it is a subclip of): the
/// first item with one decides. An item that has both (written by another program) uses its LUT.
pub fn input_of<'a>(chain: impl IntoIterator<Item = &'a Media>) -> Option<Input<'a>> {
    chain
        .into_iter()
        .find_map(|m| m.input_lut.as_ref().map(Input::Lut).or_else(|| m.input_color.as_ref().map(Input::Color)))
}

impl Input<'_> {
    /// The name shown for it.
    pub fn name(&self) -> String {
        match self {
            Input::Color(c) => c.name().to_string(),
            Input::Lut(l) => {
                let title = l.extra.get("title").and_then(Value::as_str).filter(|t| !t.is_empty());
                title.map_or("LUT".into(), |t| format!("LUT {t}"))
            }
        }
    }
}

/// What of a project-file media item's input a timeline or project of another application does
/// not get, in words (`None`: nothing): its input colour, or the LUT of a subclip of its own
/// (that of a whole source is reported with the source). `item_of` finds an item by id.
pub fn not_carried<'a>(item: &'a Value, item_of: impl Fn(&str) -> Option<&'a Value>) -> Option<String> {
    let (mut item, mut own) = (item, item.get("parentMediaId").is_some_and(|v| !v.is_null()));
    for _ in 0..64 {
        if let Some(lut) = item.get("inputLut").filter(|v| v.is_object()) {
            let title = lut.get("title").and_then(Value::as_str).filter(|t| !t.is_empty()).unwrap_or("LUT");
            return own.then(|| format!("input LUT ({title})"));
        }
        if let Some(space) = item.get("inputColor").and_then(|c| c.get("space")).and_then(Value::as_str) {
            return Some(format!("input colour ({})", space_name(space).unwrap_or(space)));
        }
        item = item_of(item.get("parentMediaId").and_then(Value::as_str)?)?;
        own = false;
    }
    None
}
