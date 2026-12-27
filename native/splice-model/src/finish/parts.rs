//! The parts of a clip's finish that change the picture's shape, its light and what is round it:
//! flip, lens correction, the key on brightness, the mosaic of the whole clip, glow, vignette and
//! drop shadow. They are fields of [`super::Finish`], kept, keyframed, copied and checked like its
//! blur.

use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

use super::Finish;
use crate::schema::Extra;

/// Mirrors the picture, with its crop, masks and corrections' windows. No keyframes.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Flip {
    /// Left and right change places (absent: no).
    pub horizontal: Option<bool>,
    /// Top and bottom change places (absent: no).
    pub vertical: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Straightens what a lens bent.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Lens {
    /// -100 to 100: over 0 straightens lines that bulge outwards (a wide lens), under 0 lines that
    /// bend inwards.
    pub amount: Option<f64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Keeps what is as bright as a range says and makes the rest transparent.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LumaKey {
    /// What is darker goes, percent of the signal, 0-100 (absent: 0, nothing).
    pub low: Option<f64>,
    /// What is brighter goes, percent of the signal, 0-100 (absent: 100, nothing).
    pub high: Option<f64>,
    /// How gradually it goes, percent of the signal, 0-100.
    pub softness: Option<f64>,
    /// The range goes and the rest stays (absent: no).
    pub invert: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Squares over the whole picture.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Mosaic {
    /// How high a square is, percent of the picture's height, 0-25 (0: none).
    pub amount: Option<f64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// What is bright shines over what is round it.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Glow {
    /// How much of the light is added, percent, 0-200.
    pub amount: Option<f64>,
    /// How far it reaches, percent of the picture's height, 0.1-25 (its standard deviation).
    pub size: Option<f64>,
    /// What is darker does not shine, percent of the signal, 0-100.
    pub threshold: Option<f64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Darker or lighter towards the edges.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Vignette {
    /// -100 (black at the edges) to 100 (white at the edges).
    pub amount: Option<f64>,
    /// Where the middle of the slope is, percent of the way to the corners, 0-150.
    pub size: Option<f64>,
    /// How wide the slope is, percent of the way to the corners, 0-100.
    pub softness: Option<f64>,
    /// -100 (nearly a rectangle) to 100 (a circle); 0 has the picture's own proportions.
    pub roundness: Option<f64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A shadow of what the clip covers, on what is under it.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Shadow {
    /// 0-100, percent (0: none).
    pub opacity: Option<f64>,
    /// How far off it is, percent of the frame's height, 0-25.
    pub distance: Option<f64>,
    /// Which way, degrees clockwise from straight up, 0-360 (135: down and to the right).
    pub angle: Option<f64>,
    /// How soft it is, percent of the frame's height, 0-10 (its standard deviation).
    pub blur: Option<f64>,
    /// `#rrggbb` (absent: black).
    pub color: Option<String>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

impl Finish {
    /// The number `name` of `part`, made if it is not there.
    pub(super) fn part_slot(&mut self, part: &str, name: &str) -> Option<&mut Option<f64>> {
        Some(match (part, name) {
            ("lens", "amount") => &mut self.lens.get_or_insert_with(Default::default).amount,
            ("lumaKey", "low") => &mut self.luma_key.get_or_insert_with(Default::default).low,
            ("lumaKey", "high") => &mut self.luma_key.get_or_insert_with(Default::default).high,
            ("lumaKey", "softness") => &mut self.luma_key.get_or_insert_with(Default::default).softness,
            ("mosaic", "amount") => &mut self.mosaic.get_or_insert_with(Default::default).amount,
            ("glow", "amount") => &mut self.glow.get_or_insert_with(Default::default).amount,
            ("glow", "size") => &mut self.glow.get_or_insert_with(Default::default).size,
            ("glow", "threshold") => &mut self.glow.get_or_insert_with(Default::default).threshold,
            ("vignette", "amount") => &mut self.vignette.get_or_insert_with(Default::default).amount,
            ("vignette", "size") => &mut self.vignette.get_or_insert_with(Default::default).size,
            ("vignette", "softness") => &mut self.vignette.get_or_insert_with(Default::default).softness,
            ("vignette", "roundness") => &mut self.vignette.get_or_insert_with(Default::default).roundness,
            ("shadow", "opacity") => &mut self.shadow.get_or_insert_with(Default::default).opacity,
            ("shadow", "distance") => &mut self.shadow.get_or_insert_with(Default::default).distance,
            ("shadow", "angle") => &mut self.shadow.get_or_insert_with(Default::default).angle,
            ("shadow", "blur") => &mut self.shadow.get_or_insert_with(Default::default).blur,
            _ => return None,
        })
    }

    /// Whether the picture is mirrored: left and right, top and bottom.
    pub fn flips(&self) -> [bool; 2] {
        self.flip.as_ref().map_or([false; 2], |f| [f.horizontal == Some(true), f.vertical == Some(true)])
    }

    /// Mirrors the picture, or no longer.
    pub fn set_flip(&mut self, [horizontal, vertical]: [bool; 2]) {
        let f = self.flip.get_or_insert_with(Default::default);
        (f.horizontal, f.vertical) = (horizontal.then_some(true), vertical.then_some(true));
        self.tidy();
    }
}
