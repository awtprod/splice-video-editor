//! What a clip's colour, effects and sound effects are made of, as the assistant is told and as
//! what it sends is checked: every field with its range and what it does. Ranges come from the
//! tables the rest of the application goes by, where there are such tables.

use serde_json::{Map, Value, json};
use splice_audio::dsp::fx::{
    COMPRESSOR, DEESS, DENOISE, ECHO, EQ_GAIN, EQ_Q, GATE, HUM, LIMITER, PITCH, REVERB, Stage,
};
use splice_model::edit::titles::{Rule, STYLE};
use splice_model::maps::{DEPTH, SUBJECT};

use super::schema::{choice, flag, list, number, object, or_null, text, whole};
use crate::grade::prop_named;

/// A field with a keyframeable property's range.
fn prop(name: &str, about: &str) -> Value {
    let p = prop_named(name).expect("a property");
    let about = match p.neutral {
        0.0 => about.to_string(),
        n => format!("{about} {n} changes nothing."),
    };
    or_null(number(p.min, p.max, &about))
}

fn wheel(min: f64, max: f64, about: &str) -> Value {
    or_null(list(number(min, max, ""), 4, 4, about))
}

fn curve(max: f64, about: &str) -> Value {
    or_null(list(list(number(0.0, max, ""), 2, 2, ""), 0, 16, about))
}

/// One of the curves that read a colour ([`splice_model::grade::CURVES`]).
fn over(field: &'static str, about: &str) -> (&'static str, Value) {
    let c = splice_model::grade::Curve::of(field).expect("a curve");
    let point = list(number(c.low.min(0.0), c.high.max(1.0), ""), 2, 2, "");
    let about = format!("{about} {} changes nothing. In order of the first number.", c.neutral);
    (field, or_null(list(point, 0, 16, &about)))
}

fn mask() -> Vec<(&'static str, Value)> {
    vec![
        (
            "shape",
            choice(
                &["rectangle", "ellipse", "polygon", DEPTH, SUBJECT],
                "Its shape; depth and subject only for one that depth_mask or magic_mask made.",
            ),
        ),
        ("x", or_null(number(-100.0, 200.0, "Its centre, percent of the frame's width (50 is the middle)."))),
        ("y", or_null(number(-100.0, 200.0, "Its centre, percent of the frame's height."))),
        ("width", or_null(number(0.0, 400.0, "Percent of the frame's width."))),
        ("height", or_null(number(0.0, 400.0, "Percent of the frame's height."))),
        ("rotation", or_null(number(-360.0, 360.0, "Degrees."))),
        ("feather", or_null(number(0.0, 100.0, "How soft its edge is."))),
        ("expansion", or_null(number(-100.0, 100.0, "Larger or smaller."))),
        ("opacity", or_null(number(0.0, 100.0, "Percent."))),
        ("invert", or_null(flag("Everything but the shape."))),
        ("enabled", or_null(flag("On (it is unless this is false)."))),
        (
            "points",
            or_null(list(
                list(number(-200.0, 200.0, ""), 2, 2, ""),
                3,
                16,
                "A polygon's corners, [x, y] in percent of the shape's box.",
            )),
        ),
    ]
}

/// A clip's colour, as far as the assistant changes it.
pub fn colour() -> Value {
    let range = |about: &str, max: f64| {
        let limits = [
            ("low", number(0.0, max, "")),
            ("high", number(0.0, max, "")),
            ("soft", or_null(number(0.0, max, "How far beyond either end it fades out."))),
        ];
        let mut r = object(&limits, &["low", "high"]);
        r["description"] = about.into();
        or_null(r)
    };
    let correction = object(
        &[
            ("exposure", or_null(number(-4.0, 4.0, "Stops."))),
            ("temperature", or_null(number(-100.0, 100.0, "Cooler below 0, warmer above."))),
            ("tint", or_null(number(-100.0, 100.0, "Greener below 0, more magenta above."))),
            ("contrast", or_null(number(0.0, 200.0, "Percent, 100 changes nothing."))),
            ("pivot", or_null(number(0.05, 0.95, "What contrast turns about."))),
            ("saturation", or_null(number(0.0, 200.0, "Percent, 100 changes nothing."))),
            ("hue", or_null(number(-180.0, 180.0, "Degrees the hue is turned."))),
            ("lift", wheel(-1.0, 1.0, "As the main grade's.")),
            ("gamma", wheel(-1.0, 1.0, "As the main grade's.")),
            ("gain", wheel(0.0, 4.0, "As the main grade's.")),
            ("offset", wheel(-1.0, 1.0, "As the main grade's.")),
            (
                "mosaic",
                or_null(number(0.0, 25.0, "Hides the selection under squares this large, percent of the height.")),
            ),
            ("blur", or_null(number(0.0, 25.0, "Hides the selection under a blur, percent of the height."))),
        ],
        &[],
    );
    let secondary = object(
        &[
            ("id", whole(1, 8, "Its own number on the clip.")),
            ("name", or_null(text("What to call it."))),
            ("enabled", or_null(flag("On (it is unless this is false)."))),
            ("invert", or_null(flag("Corrects everything but the selection."))),
            (
                "qualifier",
                or_null(object(
                    &[
                        (
                            "hue",
                            range(
                                "Degrees: red 0, yellow 60, green 120, cyan 180, blue 240, magenta 300. A low above the high goes round through red. Skin is about 10 to 45.",
                                360.0,
                            ),
                        ),
                        ("saturation", range("Percent.", 100.0)),
                        ("luma", range("Percent.", 100.0)),
                    ],
                    &[],
                )),
            ),
            ("window", or_null(object(&mask(), &["shape"]))),
            ("correction", or_null(correction)),
        ],
        &["id"],
    );
    let grade = object(
        &[
            (
                "lift",
                wheel(
                    -1.0,
                    1.0,
                    "The shadows: [red, green, blue, all three]; 0 changes nothing. Small steps: 0.02 is visible, 0.1 is strong.",
                ),
            ),
            ("gamma", wheel(-1.0, 1.0, "The midtones, as lift.")),
            (
                "gain",
                wheel(0.0, 4.0, "The highlights: [red, green, blue, all three]; 1 changes nothing. 1.05 is visible."),
            ),
            ("offset", wheel(-1.0, 1.0, "The whole picture, as lift.")),
            ("pivot", or_null(number(0.05, 0.95, "What contrast turns about (0.5 unless set)."))),
            ("bypass", or_null(flag("Switches the wheels and curves off, keeping them."))),
            (
                "curves",
                or_null(object(
                    &[
                        (
                            "master",
                            curve(
                                1.0,
                                "Points [in, out] from 0 to 1, in order of in; at least two. [[0,0],[1,1]] changes nothing.",
                            ),
                        ),
                        ("red", curve(1.0, "As master.")),
                        ("green", curve(1.0, "As master.")),
                        ("blue", curve(1.0, "As master.")),
                    ],
                    &[],
                )),
            ),
            (
                "hueSat",
                curve(
                    2.0,
                    "Saturation by hue: points [hue 0 to 1 (red 0, green 0.333, blue 0.667), saturation 0 to 2 (1 changes nothing)].",
                ),
            ),
            over("hueHue", "Turns hues: points [hue 0 to 1, degrees -180 to 180]."),
            over("hueBrightness", "Brightness by hue: points [hue 0 to 1, factor 0 to 2]."),
            over("brightnessSat", "Saturation by brightness: points [brightness 0 to 1, factor 0 to 2]."),
            over("satSat", "Saturation by saturation: points [saturation 0 to 1, factor 0 to 2]."),
        ],
        &[],
    );
    object(
        &[
            ("exposure", prop("exposure", "Stops.")),
            ("temperature", prop("temperature", "White balance: cooler below 0, warmer above.")),
            ("tint", prop("tint", "White balance: greener below 0, more magenta above.")),
            ("contrast", prop("contrast", "Percent.")),
            ("saturation", prop("saturation", "Percent; 0 is black and white.")),
            ("vibrance", prop("vibrance", "Saturation that goes to weak colours first and spares skin.")),
            ("highlights", prop("highlights", "The bright part: below 0 brings a sky back.")),
            ("shadows", prop("shadows", "The dark part: above 0 opens it.")),
            ("whites", prop("whites", "The end next to white.")),
            ("blacks", prop("blacks", "The end next to black.")),
            ("brightness", prop("brightness", "Percent. Prefer exposure.")),
            ("grade", or_null(grade)),
            ("lutIntensity", or_null(number(0.0, 100.0, "How much of the loaded look (LUT) is mixed in, percent."))),
            (
                "secondaries",
                or_null(list(
                    secondary,
                    0,
                    8,
                    "Corrections of a part of the picture, chosen by colour (qualifier), by place (window) or both. The list given replaces the clip's.",
                )),
            ),
        ],
        &[],
    )
}

/// A clip's picture effects.
pub fn effects() -> Value {
    let percent = |about: &str| or_null(number(0.0, 100.0, about));
    let on = || or_null(flag("On (it is unless this is false)."));
    let part = |name: &'static str, fields: &[(&str, Value)], about: &str| {
        let mut o = object(fields, &[]);
        o["description"] = about.into();
        (name, or_null(o))
    };
    let finish = |field: &str, about: &str| prop(&format!("{}{field}", splice_model::finish::PREFIX), about);
    object(
        &[
            (
                "effects",
                or_null(object(
                    &[
                        (
                            "crop",
                            or_null(object(
                                &[
                                    ("left", percent("Percent cut off.")),
                                    ("right", percent("Percent cut off.")),
                                    ("top", percent("Percent cut off.")),
                                    ("bottom", percent("Percent cut off.")),
                                    ("feather", percent("How soft the edges are.")),
                                    ("enabled", on()),
                                ],
                                &[],
                            )),
                        ),
                        (
                            "masks",
                            or_null(list(
                                object(&mask(), &["shape"]),
                                0,
                                8,
                                "The clip shows only inside these shapes. The list given replaces the clip's.",
                            )),
                        ),
                        (
                            "key",
                            or_null(object(
                                &[
                                    ("color", text("The colour made transparent, like #00b140.")),
                                    ("similarity", percent("How near a colour must be to it.")),
                                    ("smoothness", percent("How softly the key ends.")),
                                    ("spill", percent("How much of its light on the subject is taken out.")),
                                    ("choke", percent("Draws the edge in.")),
                                    ("feather", percent("Softens the edge.")),
                                    ("invert", or_null(flag("Keeps the colour and removes the rest."))),
                                    ("enabled", on()),
                                ],
                                &[],
                            )),
                        ),
                        (
                            "blend",
                            or_null(choice(
                                &splice_model::validate::features::BLEND_MODES,
                                "How it mixes with the tracks below.",
                            )),
                        ),
                        ("bypass", or_null(flag("Switches these effects off, keeping them."))),
                    ],
                    &[],
                )),
            ),
            (
                "finish",
                or_null(object(
                    &[
                        (
                            "blur",
                            or_null(object(
                                &[
                                    (
                                        "amount",
                                        finish(
                                            "blur.amount",
                                            "Percent of the picture's height; 1 is soft, 5 is strong.",
                                        ),
                                    ),
                                    ("direction", or_null(choice(&splice_model::finish::DIRECTIONS, "Which way."))),
                                ],
                                &[],
                            )),
                        ),
                        (
                            "sharpen",
                            or_null(object(
                                &[
                                    ("amount", finish("sharpen.amount", "Percent; 50 to 100 is usual.")),
                                    ("radius", finish("sharpen.radius", "Percent of the height.")),
                                    (
                                        "threshold",
                                        finish("sharpen.threshold", "Differences up to this are left alone."),
                                    ),
                                ],
                                &[],
                            )),
                        ),
                        (
                            "grain",
                            or_null(object(
                                &[
                                    ("amount", finish("grain.amount", "Film grain; 10 to 30 is usual.")),
                                    ("size", finish("grain.size", "Percent of the height.")),
                                    ("color", or_null(flag("Grain in every colour by itself."))),
                                ],
                                &[],
                            )),
                        ),
                        part(
                            "flip",
                            &[
                                ("horizontal", or_null(flag("Left and right change places."))),
                                ("vertical", or_null(flag("Top and bottom change places."))),
                            ],
                            "Mirrors the picture.",
                        ),
                        part(
                            "lens",
                            &[(
                                "amount",
                                finish("lens.amount", "Above 0 straightens lines that bulge outwards (a wide lens)."),
                            )],
                            "Lens correction.",
                        ),
                        part(
                            "lumaKey",
                            &[
                                ("low", finish("lumaKey.low", "What is darker becomes transparent, percent.")),
                                ("high", finish("lumaKey.high", "What is brighter becomes transparent, percent.")),
                                ("softness", or_null(number(0.0, 100.0, "How gradually; 10 unless set."))),
                                ("invert", or_null(flag("The range goes and the rest stays."))),
                            ],
                            "Keeps a range of brightness.",
                        ),
                        part(
                            "mosaic",
                            &[("amount", finish("mosaic.amount", "How large the squares are, percent of the height."))],
                            "Hides the whole picture under squares.",
                        ),
                        part(
                            "glow",
                            &[
                                ("amount", finish("glow.amount", "Percent; 30 is gentle.")),
                                (
                                    "size",
                                    or_null(number(
                                        0.1,
                                        25.0,
                                        "How far it reaches, percent of the height; 3 unless set.",
                                    )),
                                ),
                                (
                                    "threshold",
                                    or_null(number(
                                        0.0,
                                        100.0,
                                        "What is darker does not shine, percent; 60 unless set.",
                                    )),
                                ),
                            ],
                            "Bright parts shine over what is round them.",
                        ),
                        part(
                            "vignette",
                            &[
                                (
                                    "amount",
                                    finish(
                                        "vignette.amount",
                                        "-100 (black edges) to 100 (white edges); -30 is gentle.",
                                    ),
                                ),
                                (
                                    "size",
                                    or_null(number(
                                        0.0,
                                        150.0,
                                        "Where it lies, percent of the way to the corners; 75 unless set.",
                                    )),
                                ),
                                ("softness", or_null(number(0.0, 100.0, "How wide the slope is; 50 unless set."))),
                                (
                                    "roundness",
                                    or_null(number(
                                        -100.0,
                                        100.0,
                                        "From nearly a rectangle to a circle; 0 has the picture's shape.",
                                    )),
                                ),
                            ],
                            "Darker or lighter edges.",
                        ),
                        part(
                            "shadow",
                            &[
                                ("opacity", finish("shadow.opacity", "Percent; 50 is usual.")),
                                (
                                    "distance",
                                    or_null(number(0.0, 25.0, "Percent of the frame's height; 1.5 unless set.")),
                                ),
                                (
                                    "angle",
                                    or_null(number(
                                        0.0,
                                        360.0,
                                        "Degrees clockwise from straight up; 135, down to the right, unless set.",
                                    )),
                                ),
                                ("blur", or_null(number(0.0, 10.0, "Percent of the frame's height; 1 unless set."))),
                                ("color", or_null(text("Like #000000."))),
                            ],
                            "A shadow on what is beneath: for a picture in a picture, a cut-out or a title.",
                        ),
                    ],
                    &[],
                )),
            ),
        ],
        &[],
    )
}

fn stage(s: &Stage, about: &str) -> Value {
    let mut fields = vec![("enabled", or_null(flag("On (it is unless this is false).")))];
    for p in s.params {
        let about = match p.unit {
            "" => format!("The {}; {} unless given.", p.name, p.default),
            unit => {
                format!("The {}, {}; {} unless given.", p.name, if unit == ":1" { "to 1" } else { unit }, p.default)
            }
        };
        fields.push((p.key, or_null(number(p.min, p.max, &about))));
    }
    let mut o = object(&fields, &[]);
    o["description"] = about.into();
    or_null(o)
}

/// The stages with settings of their own, by their keys.
const STAGES: [(&str, &Stage); 9] = [
    ("hum", &HUM),
    ("denoise", &DENOISE),
    ("gate", &GATE),
    ("pitch", &PITCH),
    ("deess", &DEESS),
    ("comp", &COMPRESSOR),
    ("echo", &ECHO),
    ("reverb", &REVERB),
    ("limiter", &LIMITER),
];

/// Gives the stages in `fx` the settings nobody gave.
pub fn complete_sound(fx: &mut Value) {
    for (key, stage) in STAGES {
        let Some(o) = fx.get_mut(key).and_then(Value::as_object_mut) else { continue };
        for p in stage.params {
            o.entry(p.key).or_insert_with(|| json!(p.default));
        }
    }
}

/// The sound effects of a clip, a track or the master.
pub fn sound() -> Value {
    let band = object(
        &[
            ("type", choice(&["highpass", "lowpass", "lowshelf", "highshelf", "peak"], "What it does.")),
            ("freq", number(20.0, 20_000.0, "Hz.")),
            ("q", or_null(number(EQ_Q.0, EQ_Q.1, "How narrow; 0.7071 unless given."))),
            ("gain", or_null(number(EQ_GAIN.0, EQ_GAIN.1, "dB, for shelves and peaks."))),
            ("enabled", or_null(flag("On (it is unless this is false)."))),
        ],
        &["type", "freq"],
    );
    let eq = object(
        &[
            ("bands", list(band, 0, 8, "The list given replaces the bands there are.")),
            ("enabled", or_null(flag("On (it is unless this is false)."))),
        ],
        &["bands"],
    );
    object(
        &[
            (
                "boost",
                or_null(number(
                    0.0,
                    36.0,
                    "dB added before everything else, for a recording that is too quiet. Not on the master.",
                )),
            ),
            (
                "hum",
                stage(
                    &HUM,
                    "Takes the hum of the mains out: 50 Hz in most of the world, 60 Hz in the Americas. Not on the master.",
                ),
            ),
            ("denoise", stage(&DENOISE, "Takes steady noise (hiss, hum, air conditioning) down. Not on the master.")),
            ("gate", stage(&GATE, "Quietens what is under its threshold. Not on the master.")),
            ("pitch", stage(&PITCH, "Higher or lower at the same length. Not on the master.")),
            ("eq", or_null(eq)),
            ("deess", stage(&DEESS, "Takes harsh esses down. Not on the master.")),
            ("comp", stage(&COMPRESSOR, "Evens out loud and quiet.")),
            ("echo", stage(&ECHO, "Repeats that die away. Not on the master.")),
            ("reverb", stage(&REVERB, "The sound of a room. Not on the master.")),
            ("limiter", stage(&LIMITER, "Keeps peaks under a ceiling.")),
        ],
        &[],
    )
}

/// How a title looks: [`STYLE`]. A roll's and the lines' own are left to the user.
pub fn title_style() -> Value {
    style(STYLE.iter())
}

/// How the captions look: a title's keys but for its place and movement, and their own.
pub fn caption_style() -> Value {
    style(splice_model::edit::caption_style::keys())
}

fn style(keys: impl Iterator<Item = &'static (&'static str, Rule, &'static str)>) -> Value {
    let mut fields: Vec<(&str, Value)> = Vec::new();
    for (key, rule, what) in keys {
        let about = match *key {
            "fontFamily" => "A typeface installed on this computer.".into(),
            "fontSize" => "Percent of the frame's height; 8 is large, 5 is usual.".into(),
            "x" => "Where the lines are anchored, percent of the frame's width; 50 is the middle.".into(),
            "y" => "The middle of the lines, percent of the frame's height; 78 is a lower third, 50 the middle.".into(),
            "captionMargin" => "How far from that edge, percent of the frame's height.".into(),
            "captionChars" => "Characters to a line before it wraps.".into(),
            "motion" => "\"roll\" for credits, or a crawl; null for none.".into(),
            "color" => "Like #ffcc00.".into(),
            _ if matches!(rule, Rule::Colour(_)) => String::new(),
            // (The name says it.)
            _ if !key.starts_with("motion") => String::new(),
            _ => format!("Sets {what}."),
        };
        let v = match rule {
            Rule::Family => text(&about),
            Rule::Number(min, max, _) => number(*min, *max, &about),
            Rule::Colour(_) => text(&about),
            Rule::Choice(of) => choice(of, &about),
            Rule::Flag(_) => flag(&about),
            Rule::Lines => continue,
        };
        fields.push((key, v));
    }
    object(&fields, &[])
}

/// A title style's fields as a change takes them.
pub fn style_values(v: &Value) -> Vec<(&'static str, Value)> {
    given(STYLE.iter(), v)
}

/// The captions' as a change takes them.
pub fn caption_values(v: &Value) -> Vec<(&'static str, Value)> {
    given(splice_model::edit::caption_style::keys(), v)
}

fn given(
    keys: impl Iterator<Item = &'static (&'static str, Rule, &'static str)>,
    v: &Value,
) -> Vec<(&'static str, Value)> {
    keys.filter_map(|(k, ..)| Some((*k, v.get(*k)?.clone()))).collect()
}

/// `v` without what is only for the program, or too much to read: a look's samples, and what a
/// track or a noise measurement keeps.
pub fn readable(v: &mut Value) {
    match v {
        Value::Object(o) => {
            for (k, v) in o.iter_mut() {
                match k.as_str() {
                    "lut" | "inputLut" => {
                        let name = v.get("title").and_then(Value::as_str).unwrap_or("LUT").to_string();
                        *v = json!({ "name": name });
                    }
                    "track" if v.is_object() => *v = json!("follows a tracked thing"),
                    _ => readable(v),
                }
            }
        }
        Value::Array(list) => {
            let n = list.len();
            list.truncate(200);
            list.iter_mut().for_each(readable);
            if n > 200 {
                list.push(json!(format!("… and {} more", n - 200)));
            }
        }
        _ => {}
    }
}

/// The part of `v` that `schema` describes (what a change may send back).
pub fn described(schema: &Value, v: &Value) -> Value {
    match (schema["properties"].as_object(), v.as_object()) {
        (Some(fields), Some(o)) => {
            let kept = o.iter().filter_map(|(k, v)| Some((k.clone(), described(fields.get(k)?, v))));
            Value::Object(kept.collect::<Map<_, _>>())
        }
        _ => v.clone(),
    }
}
