//! What a sequence shows at one frame: the pure half of the engine (no GPU, no decoding).
//!
//! [`plan_frame`] turns a project, a sequence and a timeline frame into a [`FramePlan`]: the
//! layers bottom to top, each with what to draw (a source frame chosen by time, a title, a
//! solid), its transform, opacity, gain, crop and wipe edge, and the dissolves between them.
//! The rules are the reference export's (`render_movie.py`), cited in
//! `docs/native/engine-reference.md`; where the engine deliberately differs, the architecture
//! document's divergence section says so.

use std::collections::BTreeMap;
use std::sync::Arc;

use splice_model::edit::curves::{self, Point};
use splice_model::edit::titles::{LineStyle, StyleOf};
use splice_model::schema::{Clip, ClipKind, Media, Transition};
use splice_model::{ClipId, FrameRate, MediaId, Project, Time};

use crate::nest::Nesting;
use crate::{EngineError, Notice, NoticeKind};

/// The reference samples a source "at the frame start plus one microsecond" (forward) and
/// "one microsecond before" (reverse) so float noise never picks the neighbour.
pub const SAMPLE_TOLERANCE: Time = Time::from_micros_approx(1);
/// A transition's default length when the clip does not say.
pub const DEFAULT_TRANSITION: Time = Time::from_ticks(splice_model::time::TICKS_PER_SECOND / 2);
/// The reference's allowance for reading before a source's first frame (10 ms before the In
/// point; `export::check_footage` has the 50 ms past the end).
const HEAD_ALLOWANCE: f64 = 0.01;

/// Premiere's "black video" generator (ASCII `BLAK`), drawn as opaque black.
pub const GENERATOR_BLACK: i64 = 1_112_293_707;
/// Premiere's adjustment layer (ASCII `TRNV`).
pub const GENERATOR_ADJUSTMENT: i64 = 1_414_680_150;

/// Which sequence of a project: the project's own, or a nested sequence held by a media item.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SequenceId {
    Main,
    Nested(MediaId),
}

impl SequenceId {
    /// `main`, or the media id of a nested sequence.
    pub fn parse(text: &str) -> SequenceId {
        if text.is_empty() || text == "main" { SequenceId::Main } else { SequenceId::Nested(MediaId::from(text)) }
    }
}

/// The project a sequence id names.
pub fn sequence<'a>(project: &'a Project, id: &SequenceId) -> Result<&'a Project, EngineError> {
    match id {
        SequenceId::Main => Ok(project),
        SequenceId::Nested(media) => project
            .media_by_id(media)
            .and_then(|m| m.nested_project.as_deref())
            .ok_or_else(|| EngineError::Plan(format!("no nested sequence with media id {media:?}"))),
    }
}

/// How strictly to plan: the export follows the reference export's refusals (missing handles,
/// offline media); the monitor shows what it can and reports the rest as notices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Strictness {
    #[default]
    Monitor,
    Export,
}

/// How to choose the source frame for a sample time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// The last frame starting at or before `time + SAMPLE_TOLERANCE` (forward play).
    AtOrBefore,
    /// The last frame starting at or before `time - SAMPLE_TOLERANCE` (reverse play: a frame
    /// starting exactly at the sample point is not shown yet).
    Before,
    /// The first frame (stills).
    First,
}

/// A title's look (`titleStyle`, with the reference's defaults).
#[derive(Clone, Debug, PartialEq)]
pub struct TitleStyle {
    pub text: String,
    /// `DM Sans` or `IBM Plex Mono`; anything else falls back to DM Sans with a notice.
    pub font: String,
    /// Percent of the frame height.
    pub size: f64,
    pub color: [u8; 3],
    /// Anchor, percent of the frame (x: per `align`; y: the centre of the block of lines).
    pub x: f64,
    pub y: f64,
    pub align: Align,
    pub stroke_width: f64,
    pub stroke_color: [u8; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// The rest of a title's look, which the reference does not have. Its default is the
/// reference's: the family's regular face, single spacing 1.2, a hard black shadow 3 pixels
/// right and down, no box. Lengths are percent of the frame height unless said otherwise.
#[derive(Clone, Debug, PartialEq)]
pub struct TitleLook {
    /// 1 to 1000.
    pub weight: u16,
    pub italic: bool,
    /// Percent of the type size.
    pub letter_spacing: f64,
    pub line_spacing: f64,
    pub shadow: Option<Shadow>,
    pub boxed: Option<Boxed>,
    /// The lines' own sizes and weights; those after the last are as the last (empty: all are as
    /// the title). They stand on their baselines, one under the other by their sizes.
    pub lines: Vec<LineLook>,
}

/// A line's own size and weight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineLook {
    /// Percent of the title's.
    pub size: f64,
    pub weight: u16,
}

/// Where a caption stands instead of at its style's anchor, and how long its lines are: broken
/// between words ([`crate::captions`]).
#[derive(Clone, Debug, PartialEq)]
pub struct CaptionPlace {
    /// At the frame's top, not its bottom.
    pub top: bool,
    /// From that edge, percent of the frame's height.
    pub margin: f64,
    /// The most characters of a line (`None`: what there is room for).
    pub chars: Option<usize>,
    /// From which byte of the text on it is italic or bold.
    pub marks: Vec<(usize, crate::caption_marks::Marks)>,
}

/// A title's shadow.
#[derive(Clone, Debug, PartialEq)]
pub struct Shadow {
    pub color: [u8; 3],
    /// 0 to 1.
    pub opacity: f64,
    /// Right and down (`None`: 3 pixels, whatever the frame's size).
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub blur: f64,
}

/// The box behind a title.
#[derive(Clone, Debug, PartialEq)]
pub struct Boxed {
    pub color: [u8; 3],
    /// 0 to 1.
    pub opacity: f64,
    pub padding: f64,
    pub radius: f64,
}

impl Default for TitleLook {
    fn default() -> Self {
        let shadow = Shadow { color: [0; 3], opacity: 1.0, x: None, y: None, blur: 0.0 };
        TitleLook {
            weight: 400,
            italic: false,
            letter_spacing: 0.0,
            line_spacing: 120.0,
            shadow: Some(shadow),
            lines: Vec::new(),
            boxed: None,
        }
    }
}

/// A title as it is drawn: everything that shapes its picture. What only moves or fades it (its
/// transform, opacity, grade) is the layer's, so an animated title is drawn once.
#[derive(Clone, Debug, PartialEq)]
pub struct TitlePlan {
    pub style: TitleStyle,
    pub look: TitleLook,
    /// Pixels drawn for each of the sequence's: 2 or 4 for a title that is ever scaled past its
    /// size, so that it is sharp there too.
    pub detail: u8,
    /// The picture is the whole frame, not just the text: a crop and masks are placed on the
    /// frame.
    pub framed: bool,
    /// The text is a caption.
    pub caption: Option<CaptionPlace>,
}

/// Which way a title's text goes past.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toward {
    Up,
    Left,
    Right,
}

/// A title whose text moves over the clip's length ([`crate::roll`]).
#[derive(Clone, Debug, PartialEq)]
pub struct RollPlan {
    pub title: TitlePlan,
    pub toward: Toward,
    /// Its beginning is on the frame at the start, its end is at the end (off it otherwise).
    pub starts_on: bool,
    pub ends_on: bool,
    /// Frames: at rest at the end, and to get up to speed or come to rest on the frame.
    pub hold: i64,
    pub ease: i64,
    /// Between a roll's two columns, percent of the frame's width.
    pub gap: f64,
    /// Its headings' size, percent of the text's, and weight.
    pub head: (f64, u16),
    /// The clip's length.
    pub frames: i64,
}

/// What a layer draws.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    /// The frame of `path`'s video at `time` on the container's clock (seconds from the
    /// container's start time, as the reference's `in` points are).
    Video { media: MediaId, path: Option<String>, time: Time, pick: Pick },
    /// A still image (always its first frame).
    Still { media: MediaId, path: Option<String> },
    /// Text, placed in the frame by its own style and then moved as a picture the size of the
    /// frame would be.
    Title(Arc<TitlePlan>),
    /// Text that goes past, this many frames into its clip. It is a picture the size of the
    /// frame: nothing of it is drawn outside.
    Roll(Arc<RollPlan>, i64),
    /// Opaque black the size of the frame (Premiere's black video generator).
    Black,
    /// An adjustment layer: grades what is below it (its `colour`), mixed in by its opacity.
    Adjustment,
    /// A frame of the nested sequence held by `media` (its own plan, drawn at the nest's size and
    /// placed like a source; see [`crate::nest`]).
    Nested { media: MediaId, plan: Arc<FramePlan> },
}

/// Position, size and rotation of a layer (the reference's `transform`, evaluated).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransformValues {
    /// 1.0 = fitted size.
    pub scale: f64,
    /// Percent of the frame width (+ right) and height (+ down).
    pub x: f64,
    pub y: f64,
    /// Degrees, clockwise.
    pub rotation: f64,
}

impl TransformValues {
    pub const IDENTITY: TransformValues = TransformValues { scale: 1.0, x: 0.0, y: 0.0, rotation: 0.0 };
}

/// A crop: a matte on the fitted picture, fractions of its width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CropValues {
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
    /// Fraction of the picture's height (0: hard).
    pub feather: f64,
}

/// The side of a wipe edge a layer keeps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wipe {
    /// 0–1: the edge's position as a fraction of the frame width, moving left to right.
    pub progress: f64,
    /// Keep the part left of the edge (the incoming clip) or right of it (an outgoing clip
    /// wiped to an empty, disabled clip).
    pub keep_left: bool,
}

/// One layer.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerPlan {
    pub clip: ClipId,
    pub track: u16,
    pub content: Content,
    pub transform: TransformValues,
    /// 0–1, multiplies alpha.
    pub opacity: f64,
    /// Multiplies the picture's R'G'B' (dips to black); 1 leaves it.
    pub gain: f64,
    /// A dip through another colour: its codes (0..1) and how much of it there is.
    pub dip: Option<([f64; 3], f64)>,
    /// How far a push or a slide has moved it, in frames.
    pub shift: [f64; 2],
    pub crop: Option<CropValues>,
    pub wipe: Option<Wipe>,
    /// What the picture is recorded in, when its media item says so instead of the file
    /// (`inputColor`; an input LUT in the same slot is in `colour`).
    pub input: Option<splice_model::input_color::InputColor>,
    /// The grade, LUTs and their keyframes at this frame (`None`: the picture as it is).
    pub colour: Option<Box<crate::colour::ColourPlan>>,
    /// The secondary corrections at this frame, the switched-off and the neutral too, and a bypassed
    /// grade's if they hide something: all the windows of its colour ([`crate::secondary::at`]).
    pub secondaries: Vec<crate::secondary::SecondaryPlan>,
    /// Where its masks and its corrections' windows are taken by what they follow.
    pub tracks: Vec<crate::track::TrackPlan>,
    /// What those of them that are made from the picture take of it.
    pub maps: Vec<crate::maps::MapPlan>,
    /// What of it goes along with another clip's track ([`crate::follow`]).
    pub follows: Vec<crate::follow::FollowPlan>,
    /// Where it stands in the scene of a tracked camera.
    pub scene: Option<Box<crate::scene::ScenePlan>>,
    /// Where its corners are pinned, fractions of its picture.
    pub pin: Option<[[f64; 2]; 4]>,
    /// How the layer combines with what is below.
    pub mode: splice_render::BlendMode,
    /// Masks, the chroma key and stabilisation at this frame (`crate::effects`).
    pub fx: Option<Box<crate::effects::EffectsPlan>>,
    /// Blur, sharpening and grain at this frame.
    pub finish: Option<Box<crate::finish::FinishPlan>>,
    /// Its noise reduction (the same at every frame).
    pub denoise: Option<Box<crate::denoise::DenoisePlan>>,
}

/// One step of a composite, bottom first.
// A dissolve holds two layers; plans are short-lived, so they are not boxed.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// Draw a layer over what is there.
    Layer(LayerPlan),
    /// `A = below + outgoing`, `B = below + incoming`, result `A·(1 − p) + B·p`. Either side
    /// may be empty (a disabled clip): the other then dissolves against what is below.
    /// With a `sweep` it is not mixed: `B` is behind the moving edge, `A` ahead of it. With a
    /// `passage` it does what that says; a frame is `step` of its way.
    Dissolve {
        outgoing: Option<LayerPlan>,
        incoming: Option<LayerPlan>,
        progress: f64,
        sweep: Option<crate::sweep::Sweep>,
        passage: Option<Box<crate::passage::Passage>>,
        step: f64,
    },
}

/// What a sequence shows at one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct FramePlan {
    /// Timeline frame number (frame 0 at time 0).
    pub frame: i64,
    pub time: Time,
    pub width: u32,
    pub height: u32,
    pub rate: FrameRate,
    pub ops: Vec<Op>,
    pub notices: Vec<Notice>,
}

impl FramePlan {
    /// Every layer, in drawing order (both sides of dissolves).
    pub fn layers(&self) -> impl Iterator<Item = &LayerPlan> {
        self.ops.iter().flat_map(|op| match op {
            Op::Layer(l) => vec![l],
            Op::Dissolve { outgoing, incoming, passage, .. } => {
                let map = passage.iter().filter_map(|p| p.map.as_ref());
                outgoing.iter().chain(incoming.iter()).chain(map).collect()
            }
        })
    }

    pub(crate) fn layers_mut(&mut self) -> impl Iterator<Item = &mut LayerPlan> {
        self.ops.iter_mut().flat_map(|op| match op {
            Op::Layer(l) => vec![l],
            Op::Dissolve { outgoing, incoming, passage, .. } => {
                let map = passage.iter_mut().filter_map(|p| p.map.as_mut());
                outgoing.iter_mut().chain(incoming.iter_mut()).chain(map).collect()
            }
        })
    }
}

/// The timeline's length in frames, as the reference computes it: the latest end of any clip
/// (picture, sound or title), rounded up to a frame.
pub fn timeline_frames(project: &Project) -> i64 {
    let end = project.clips.iter().map(|c| c.end()).max().unwrap_or(Time::ZERO);
    if end <= Time::ZERO { 0 } else { project.frame_rate.frame_ceil(end - SAMPLE_TOLERANCE.min(Time::TICK)) }
}

/// Media root resolution and subclips: the media whose file a clip plays, and the offset of
/// its source times in that file.
pub fn root_media<'a>(project: &'a Project, media: &'a Media) -> Result<(&'a Media, Time), EngineError> {
    let mut m = media;
    let mut offset = Time::ZERO;
    let mut seen = 0;
    while let Some(parent) = m.parent_media_id.as_deref() {
        seen += 1;
        if seen > 64 {
            return Err(EngineError::Plan(format!("Circular subclip reference at {:?}", media.id)));
        }
        offset += m.subclip_in.unwrap_or(Time::ZERO);
        m = project
            .media_by_id(parent)
            .ok_or_else(|| EngineError::Plan(format!("subclip {:?} names a missing parent {parent:?}", m.id)))?;
    }
    Ok((m, offset))
}

/// A media item and its subclip parents, nearest first (stops at a missing parent or a cycle;
/// [`root_media`] reports those).
pub fn media_chain<'a>(project: &'a Project, media: &'a Media) -> Vec<&'a Media> {
    let mut chain = vec![media];
    let mut m = media;
    while let Some(parent) = m.parent_media_id.as_deref().and_then(|id| project.media_by_id(id)) {
        if chain.len() > 64 {
            break;
        }
        m = parent;
        chain.push(m);
    }
    chain
}

/// The input colour a picture is read with (`None`: as its file is tagged, or through a LUT).
pub fn input_color(chain: &[&Media]) -> Option<splice_model::input_color::InputColor> {
    match splice_model::input_color::input_of(chain.iter().copied()) {
        Some(splice_model::input_color::Input::Color(c)) => Some(c.clone()),
        _ => None,
    }
}

/// A still image, by the reference's rule (file extension) or the media's own flag.
pub fn is_still(media: &Media) -> bool {
    if media.still == Some(true) {
        return true;
    }
    let name = media.path.as_deref().filter(|p| !p.is_empty()).unwrap_or(&media.src);
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(ext.as_str(), "png" | "bmp" | "jpg" | "jpeg" | "tif" | "tiff" | "exr" | "dpx")
}

fn points(clip: &Clip, key: &str) -> Option<Vec<Point>> {
    let keys = clip.keyframes.as_ref()?.get(key)?;
    (!keys.is_empty()).then(|| curves::ordered(&keys.iter().map(Point::of).collect::<Vec<_>>()))
}

/// A property's value at clip-local `local` seconds: the keyframe curve if it has keys (held
/// before the first and after the last), else `base`.
fn animated(clip: &Clip, key: &str, local: f64, base: f64) -> f64 {
    match points(clip, key) {
        Some(p) => curves::curve_value(&p, local, base),
        None => base,
    }
}

pub(crate) fn transform_at(clip: &Clip, local: f64) -> TransformValues {
    let t = clip.transform.as_ref();
    let base = |v: Option<f64>, d: f64| v.filter(|v| v.is_finite()).unwrap_or(d);
    TransformValues {
        scale: animated(clip, "scale", local, base(t.and_then(|t| t.scale), 100.0)) / 100.0,
        x: animated(clip, "x", local, base(t.and_then(|t| t.x), 0.0)),
        y: animated(clip, "y", local, base(t.and_then(|t| t.y), 0.0)),
        rotation: animated(clip, "rotation", local, base(t.and_then(|t| t.rotation), 0.0)),
    }
}

fn opacity_at(clip: &Clip, local: f64) -> f64 {
    let base = clip.opacity.filter(|v| v.is_finite()).unwrap_or(100.0);
    (animated(clip, "opacity", local, base) / 100.0).clamp(0.0, 1.0)
}

fn crop_at(clip: &Clip, local: f64) -> Option<CropValues> {
    let effects = clip.effects.as_ref()?;
    if effects.bypass == Some(true) {
        return None;
    }
    let crop = effects.crop.as_ref();
    if crop.is_some_and(|c| c.enabled == Some(false)) {
        return None;
    }
    let keyed = |k: &str| points(clip, &format!("crop.{k}")).is_some();
    let edge = |v: Option<f64>, k: &str| animated(clip, &format!("crop.{k}"), local, v.unwrap_or(0.0)) / 100.0;
    let c = crop.cloned().unwrap_or_default();
    let any = [c.left, c.right, c.top, c.bottom].iter().any(|v| v.is_some_and(|v| v != 0.0))
        || ["left", "right", "top", "bottom"].iter().any(|k| keyed(k));
    if !any {
        return None;
    }
    Some(CropValues {
        left: edge(c.left, "left").clamp(0.0, 1.0),
        right: edge(c.right, "right").clamp(0.0, 1.0),
        top: edge(c.top, "top").clamp(0.0, 1.0),
        bottom: edge(c.bottom, "bottom").clamp(0.0, 1.0),
        feather: edge(c.feather, "feather").clamp(0.0, 1.0),
    })
}

fn hex_color(text: Option<&str>, default: [u8; 3]) -> [u8; 3] {
    let Some(t) = text.and_then(|t| t.strip_prefix('#')).filter(|t| t.len() == 6) else { return default };
    let byte = |i: usize| u8::from_str_radix(t.get(i..i + 2)?, 16).ok();
    match (byte(0), byte(2), byte(4)) {
        (Some(r), Some(g), Some(b)) => [r, g, b],
        _ => default,
    }
}

/// A title clip's style with the reference's defaults.
pub fn title_style(clip: &Clip) -> TitleStyle {
    style_of(StyleOf::clip(clip), clip.title.clone().unwrap_or_default())
}

/// A stored style for `text`.
pub fn style_of(style: StyleOf<'_>, text: String) -> TitleStyle {
    TitleStyle {
        text,
        font: style.family().to_owned(),
        size: style.number("fontSize"),
        color: hex_color(Some(style.colour("color")), [255, 255, 255]),
        x: style.number("x"),
        y: style.number("y"),
        align: match style.choice("align") {
            "left" => Align::Left,
            "right" => Align::Right,
            _ => Align::Center,
        },
        stroke_width: style.number("strokeWidth"),
        stroke_color: hex_color(Some(style.colour("strokeColor")), [0, 0, 0]),
    }
}

/// The rest of a title clip's look.
pub fn title_look(clip: &Clip) -> TitleLook {
    look_of(StyleOf::clip(clip))
}

/// The rest of a stored style's look.
pub fn look_of(style: StyleOf<'_>) -> TitleLook {
    let weight = style.number("fontWeight");
    let line = |l: LineStyle| LineLook { size: l.size, weight: l.weight.unwrap_or(weight).round() as u16 };
    TitleLook {
        weight: weight.round() as u16,
        italic: style.choice("fontStyle") == "italic",
        letter_spacing: style.number("letterSpacing"),
        line_spacing: style.number("lineSpacing"),
        shadow: style.flag("shadow").then(|| Shadow {
            color: hex_color(Some(style.colour("shadowColor")), [0; 3]),
            opacity: style.number("shadowOpacity") / 100.0,
            x: style.number_or_none("shadowX"),
            y: style.number_or_none("shadowY"),
            blur: style.number("shadowBlur"),
        }),
        boxed: style.flag("box").then(|| Boxed {
            color: hex_color(Some(style.colour("boxColor")), [0; 3]),
            opacity: style.number("boxOpacity") / 100.0,
            padding: style.number("boxPadding"),
            radius: style.number("boxRadius"),
        }),
        lines: style.lines().into_iter().map(line).collect(),
    }
}

/// How a title clip's text moves (`None`: it stands still), for the clip's length at the
/// sequence's rate.
pub fn title_roll(project: &Project, clip: &Clip) -> Option<RollPlan> {
    use splice_model::edit::titles::{ROLL_LINES, ROLL_TEXT_LIMIT};
    let of = StyleOf::clip(clip);
    let toward = match of.choice("motion") {
        "roll" => Toward::Up,
        "crawlLeft" => Toward::Left,
        "crawlRight" => Toward::Right,
        _ => return None,
    };
    let mut style = title_style(clip);
    let mut most = style.text.len().min(ROLL_TEXT_LIMIT);
    while !style.text.is_char_boundary(most) {
        most -= 1;
    }
    if let Some((end, _)) = style.text[..most].match_indices('\n').nth(ROLL_LINES - 1) {
        most = end;
    }
    style.text.truncate(most);
    let rate = project.frame_rate;
    let frames = |seconds: f64| (seconds * rate.as_f64()).round() as i64;
    Some(RollPlan {
        title: TitlePlan {
            style,
            // (A roll's lines are its headings and the others.)
            look: TitleLook { lines: Vec::new(), ..title_look(clip) },
            detail: title_detail(clip),
            framed: false,
            caption: None,
        },
        toward,
        starts_on: of.flag("motionStart"),
        ends_on: of.flag("motionEnd"),
        hold: frames(of.number("motionHold")),
        ease: frames(of.number("motionEase")),
        gap: of.number("motionGap"),
        head: (of.number("motionHeadSize"), of.number("motionHeadWeight").round() as u16),
        frames: (rate.frame_ceil(clip.end()) - rate.frame_ceil(clip.start)).max(1),
    })
}

/// How finely to draw a title: for the largest it is ever scaled to, so its picture is the same
/// one through an animation.
fn title_detail(clip: &Clip) -> u8 {
    let still = clip.transform.as_ref().and_then(|t| t.scale).filter(|v| v.is_finite()).unwrap_or(100.0);
    let largest = match points(clip, "scale") {
        Some(p) => p.iter().map(|p| p.value).fold(0.0, f64::max),
        None => still,
    };
    match largest {
        s if s > 200.0 => 4,
        s if s > 100.0 => 2,
        _ => 1,
    }
}

/// A title's transform. A title that does not move stands on whole pixels, as its text was
/// drawn; one that moves is placed between them (a picture clip steps from pixel to pixel, as
/// the reference's does; slow type would be seen to jump).
pub(crate) fn title_transform(project: &Project, clip: &Clip, local: f64) -> TransformValues {
    let mut t = transform_at(clip, local);
    let whole = |percent: f64, size: u32| {
        let size = f64::from(size.max(1));
        (percent * size / 100.0).round() * 100.0 / size
    };
    if points(clip, "x").is_none() && points(clip, "y").is_none() && t.scale == 1.0 && t.rotation == 0.0 {
        t.x = whole(t.x, project.width);
        t.y = whole(t.y, project.height);
    }
    t
}

/// The features a clip carries that this phase does not draw: each is reported once per frame
/// plan as [`NoticeKind::NotRenderedYet`], and the clip is drawn without it.
/// `media` is every media item the clip reads through: the item it names and, for a subclip,
/// each parent up to the file's root (a RAW or input-LUT root is reported through its subclips).
fn unrendered(project: &Project, clip: &Clip, media: &[&Media], out: &mut Vec<Notice>) {
    let mut note = |feature: &str| {
        out.push(Notice { clip: Some(clip.id.clone()), kind: NoticeKind::NotRenderedYet(feature.to_owned()) })
    };
    // Colour controls, the grade, LUTs (look and input), grade keyframes and blend modes are
    // drawn (`crate::colour`); crops, masks (and their keyframes), the chroma key and
    // stabilisation too (`crate::effects`).
    if let Some(k) = &clip.keyframes {
        const PICTURE: [&str; 5] = ["opacity", "x", "y", "scale", "rotation"];
        for key in k.keys() {
            let handled = PICTURE.contains(&key.as_str())
                || key == "speed"
                || key == "volume"
                || key == "pan"
                || key.starts_with("crop.")
                || key.starts_with("mask.")
                || splice_model::pin::parse_key(key).is_some()
                || key == splice_model::pin::FOUND
                || crate::colour::ANIMATED.iter().any(|a| a.0 == key)
                || crate::secondary::is_key(key)
                || crate::finish::is_key(key);
            if !handled {
                note(&format!("keyframes on {key}"));
            }
        }
    }
    if let Some(e) = &clip.effects
        && e.bypass != Some(true)
    {
        if e.blend.as_deref().is_some_and(|b| splice_render::BlendMode::parse(b).is_none()) {
            note("blend mode");
        }
        if !e.extra.is_empty() {
            note("effects");
        }
    }
    if clip.native_time_remap.is_some() {
        note("Premiere time remapping");
    }
    let _ = (project, media);
}

/// A clip's transition from the clip before it, evaluated.
#[derive(Clone, Copy, Debug)]
struct TransitionPlan {
    kind: Kind,
    /// Effect length (capped to the clip's rendered length).
    duration: Time,
    /// The part before the cut (0 for dips).
    before: Time,
    /// The dip's head (dips): `duration − transitionBefore`.
    dip_head: Time,
    /// The stored `transitionBefore` (dips: how long the clip before fades out).
    stored_before: Time,
    /// Retiming clock origin, seconds into the effect at the incoming clip's first frame.
    origin: f64,
    clock_duration: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    None,
    Dissolve,
    Wipe,
    Dip,
}

fn transition_of(clip: &Clip, notices: &mut Vec<Notice>) -> TransitionPlan {
    let kind = match clip.transition_kind() {
        Transition::None => Kind::None,
        Transition::Dissolve => Kind::Dissolve,
        Transition::Wipe => Kind::Wipe,
        Transition::Fade => Kind::Dip,
        Transition::Native => {
            notices.push(Notice {
                clip: Some(clip.id.clone()),
                kind: NoticeKind::Warning(
                    "a Premiere transition this editor cannot reproduce is played as a cross dissolve".into(),
                ),
            });
            Kind::Dissolve
        }
        Transition::Other(name) => {
            notices.push(Notice {
                clip: Some(clip.id.clone()),
                kind: NoticeKind::NotRenderedYet(format!("transition {name:?} (played as a cut)")),
            });
            Kind::None
        }
    };
    let stored_before = clip.transition_before.unwrap_or(Time::ZERO).max(Time::ZERO);
    let before = if matches!(kind, Kind::Dissolve | Kind::Wipe) {
        stored_before.min(clip.start.max(Time::ZERO))
    } else {
        Time::ZERO
    };
    let duration = clip
        .transition_duration
        .unwrap_or(DEFAULT_TRANSITION)
        .max(Time::TICK)
        .min(clip.duration + before)
        .max(Time::TICK);
    let (origin, clock_duration) = match &clip.transition_clock {
        Some(c) if c.rate == 1.0 && c.duration > Time::ZERO => (c.origin.as_secs_f64(), Some(c.duration.as_secs_f64())),
        _ => (0.0, None),
    };
    TransitionPlan {
        kind,
        duration,
        before,
        dip_head: (duration - stored_before).max(Time::ZERO),
        stored_before,
        origin,
        clock_duration,
    }
}

/// One clip of a track, as planned.
struct Item<'a> {
    clip: &'a Arc<Clip>,
    transition: TransitionPlan,
    /// When the clip starts drawing (its start minus its transition's lead).
    render_start: Time,
    /// How long the clip keeps drawing past its end (the next clip's dissolve or wipe tail).
    tail: Time,
    enabled: bool,
    /// The clip before it on the track, ending at its start.
    prior: Option<usize>,
    /// The clip after it, starting at its end.
    next: Option<usize>,
    /// The lead of a dip to black on the next clip: this clip fades to black over it.
    dip_out: Time,
    /// The clip that dip belongs to.
    dip_of: Option<&'a Clip>,
    /// Notices about this clip's transition, reported when the clip is drawn.
    notes: Vec<Notice>,
}

/// Plans timeline frame `frame` of `project` (one sequence: see [`sequence`]).
pub fn plan_frame(project: &Project, frame: i64, strict: Strictness) -> Result<FramePlan, EngineError> {
    plan_frame_in(project, frame, strict, &Nesting::ROOT)
}

/// [`plan_frame`] for a sequence at `nesting` inside nested sequences.
pub fn plan_frame_in(
    project: &Project,
    frame: i64,
    strict: Strictness,
    nesting: &Nesting,
) -> Result<FramePlan, EngineError> {
    let rate = project.frame_rate;
    let time = rate.frames(frame);
    let mut notices = Vec::new();
    let long = |clip: &Clip, why: &str| {
        let why = format!("{why}; the end of its text is left out");
        Notice { clip: Some(clip.id.clone()), kind: NoticeKind::Warning(why) }
    };

    // Picture tracks with their clips (video and titles), hidden tracks removed.
    let mut tracks: BTreeMap<u16, Vec<&Arc<Clip>>> = BTreeMap::new();
    // Multicam clips are planned as the clips of their angles (crate::nest).
    let expanded = splice_model::editorial::expand_multicam(project).map_err(EngineError::Plan)?;
    let clips: Box<dyn Iterator<Item = &Arc<Clip>>> = match &expanded {
        Some(e) => Box::new(e.clips.iter()),
        None => Box::new(project.clips.iter()),
    };
    for clip in clips {
        if clip.kind == ClipKind::Audio {
            continue;
        }
        if clip.kind == ClipKind::Title && clip.title.as_deref().is_none_or(|t| t.trim().is_empty()) {
            continue;
        }
        if project.track_hidden(&clip.kind, clip.track) {
            continue;
        }
        tracks.entry(clip.track.index()).or_default().push(clip);
    }

    let mut ops = Vec::new();
    for (track, mut clips) in tracks {
        // The reference's order: video before titles on a track, then by start.
        clips.sort_by_key(|c| (c.kind == ClipKind::Title, c.start));
        let (videos, titles): (Vec<_>, Vec<_>) = clips.into_iter().partition(|c| c.kind != ClipKind::Title);
        plan_track(project, track, &videos, frame, time, strict, nesting, &mut ops, &mut notices)?;
        for clip in titles {
            let first = rate.frame_ceil(clip.start);
            let stop = rate.frame_ceil(clip.end());
            if frame < first || frame >= stop || !clip.is_enabled() {
                continue;
            }
            let local = (time - clip.start).as_secs_f64();
            unrendered(project, clip, &[], &mut notices);
            let crop = crop_at(clip, local);
            // (A title has no footage to stabilise, and no backdrop to key out.)
            let fx = crate::effects::effects_at(clip, local, rate.frame().as_secs_f64())
                .map(|fx| crate::effects::EffectsPlan { stabilize: None, key: None, ..fx })
                .filter(|fx| !fx.is_empty());
            let secondaries = crate::secondary::at(clip, local);
            let framed = crop.is_some()
                || fx.as_ref().is_some_and(|f| !f.masks.is_empty())
                || secondaries.iter().any(|s| s.drawn.window.is_some());
            let content = match title_roll(project, clip) {
                Some(mut roll) => {
                    if roll.title.style.text.len() < clip.title.as_ref().map_or(0, String::len) {
                        notices
                            .push(long(clip, "this title has more than the 2000 lines or 64 KB a roll or crawl shows"));
                    }
                    // (A soft crop fades from the frame's edges, not from the text's.)
                    roll.title.framed = crop.as_ref().is_some_and(|c| c.feather > 0.0);
                    Content::Roll(Arc::new(roll), frame - first)
                }
                None => {
                    let mut style = title_style(clip);
                    if let Some((end, _)) = style.text.char_indices().nth(crate::title::MAX_CHARS) {
                        style.text.truncate(end);
                        notices.push(long(
                            clip,
                            "this title has more than the 500 characters one that stands still shows",
                        ));
                    }
                    let (look, detail) = (title_look(clip), title_detail(clip));
                    Content::Title(Arc::new(TitlePlan { style, look, detail, framed, caption: None }))
                }
            };
            ops.push(Op::Layer(LayerPlan {
                clip: clip.id.clone(),
                track,
                content,
                transform: title_transform(project, clip, local),
                opacity: opacity_at(clip, local),
                gain: 1.0,
                dip: None,
                shift: [0.0; 2],
                crop,
                wipe: None,
                input: None,
                colour: crate::colour::plan(clip, &[], local).map(Box::new),
                secondaries,
                tracks: Vec::new(),
                maps: crate::maps::plans(clip, local, rate.frame().as_secs_f64()),
                follows: follows(project, clip, time, &mut notices),
                scene: scene(project, clip, time, &mut notices),
                pin: pin(clip, local, rate, &mut notices),
                mode: crate::colour::blend_mode(clip),
                fx: fx.map(Box::new),
                finish: crate::finish::at(clip, &[], local, rate.frame_round(time - clip.start))
                    .and_then(crate::finish::of_text),
                denoise: None,
            }));
        }
    }
    notices.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    notices.dedup();
    let mut plan = FramePlan { frame, time, width: project.width, height: project.height, rate, ops, notices };
    // What stands in the scene of a picture that a push or a slide takes away goes with it.
    let gone: Vec<_> = plan.layers().filter(|l| l.shift != [0.0; 2]).map(|l| (l.clip.clone(), l.shift)).collect();
    for s in plan.layers_mut().filter(|_| !gone.is_empty()).filter_map(|l| l.scene.as_mut()) {
        s.shift = gone.iter().find(|g| g.0 == s.under.clip).map_or([0.0; 2], |g| g.1);
    }
    Ok(plan)
}

#[allow(clippy::too_many_arguments)]
fn plan_track(
    project: &Project,
    track: u16,
    clips: &[&Arc<Clip>],
    frame: i64,
    time: Time,
    strict: Strictness,
    nesting: &Nesting,
    ops: &mut Vec<Op>,
    notices: &mut Vec<Notice>,
) -> Result<(), EngineError> {
    let rate = project.frame_rate;
    let mut items: Vec<Item<'_>> = clips
        .iter()
        .map(|&clip| {
            let mut notes = Vec::new();
            let transition = transition_of(clip, &mut notes);
            Item {
                clip,
                render_start: clip.start - transition.before,
                transition,
                tail: Time::ZERO,
                enabled: clip.is_enabled(),
                prior: None,
                next: None,
                dip_out: Time::ZERO,
                dip_of: None,
                notes,
            }
        })
        .collect();
    // Partners: the clip ending exactly where another starts (same frame); adjustment layers
    // are never partners.
    let mut ending: std::collections::HashMap<i64, Vec<usize>> = std::collections::HashMap::new();
    for (j, it) in items.iter().enumerate() {
        let generator =
            it.clip.media_id.as_deref().and_then(|m| project.media_by_id(m)).and_then(|m| m.native_generator);
        if generator != Some(GENERATOR_ADJUSTMENT) {
            ending.entry(rate.frame_round(it.clip.end())).or_default().push(j);
        }
    }
    for i in 0..items.len() {
        let start_frame = rate.frame_round(items[i].clip.start);
        if let Some(&j) = ending.get(&start_frame).and_then(|v| v.iter().find(|&&j| j != i)) {
            items[i].prior = Some(j);
            items[j].next = Some(i);
        }
    }
    for i in 0..items.len() {
        if let Some(n) = items[i].next {
            let t = items[n].transition;
            if matches!(t.kind, Kind::Dissolve | Kind::Wipe) {
                items[i].tail = (t.duration - t.before).max(Time::ZERO);
            }
            if t.kind == Kind::Dip {
                items[i].dip_out = t.stored_before;
                items[i].dip_of = Some(items[n].clip);
            }
        }
    }
    // Which clips draw at this frame: the incoming one from its render start, an outgoing one
    // through its tail.
    let shows = |it: &Item<'_>| {
        let first = rate.frame_ceil(it.render_start);
        let stop = rate.frame_ceil(it.clip.end() + it.tail);
        frame >= first && frame < stop
    };
    let showing: Vec<usize> = (0..items.len()).filter(|&i| shows(&items[i])).collect();
    // A clip in its transition with the clip before it: the transition's two sides. The
    // outgoing clip is drawn by its incoming clip's transition only, never on its own as well.
    let in_transition = |it: &Item<'_>| {
        let t = it.transition;
        matches!(t.kind, Kind::Dissolve | Kind::Wipe) && time < it.render_start + t.duration
    };
    let mut done = vec![false; items.len()];
    for &i in &showing {
        if in_transition(&items[i])
            && let Some(p) = items[i].prior
        {
            done[p] = true;
        }
    }
    for &i in &showing {
        if done[i] {
            continue;
        }
        let it = &items[i];
        let t = it.transition;
        if in_transition(it) {
            let prior = it.prior.filter(|&p| showing.contains(&p));
            let clock = (time - it.render_start).as_secs_f64() + t.origin;
            let duration = t.clock_duration.unwrap_or(t.duration.as_secs_f64());
            let p = if duration > 0.0 { clock / duration } else { 1.0 };
            let incoming = if it.enabled { layer(project, it, track, time, strict, nesting, notices)? } else { None };
            let outgoing = match prior {
                Some(pi) => {
                    let pit = &items[pi];
                    if pit.enabled { layer(project, pit, track, time, strict, nesting, notices)? } else { None }
                }
                None => None,
            };
            done[i] = true;
            let has_prior = it.prior.is_some();
            let style = it.clip.transition_style.as_ref();
            let step = rate.frame().as_secs_f64() / duration.max(1e-6);
            // (What is drawn by itself first cannot be mixed with what is below as its mode says, and
            // an adjustment has no picture of its own.)
            let plain = |l: &LayerPlan| l.mode == splice_render::BlendMode::Normal && l.content != Content::Adjustment;
            let passage = |w: f64, sides: [&Option<LayerPlan>; 2], notices: &mut Vec<Notice>| {
                let found = crate::passage::Passage::of(project, it.clip, w)?;
                let by_map = |k: &crate::passage::Kind| matches!(k, crate::passage::Kind::Edge(e) if e.field == splice_render::passage::Field::Map);
                if by_map(&found.kind) && found.map.is_none() {
                    let what = "the picture this wipe goes by is not there: it is played as a cross dissolve";
                    let kind = NoticeKind::Warning(what.into());
                    notices.push(Notice { clip: Some(it.clip.id.clone()), kind });
                    return None;
                }
                (!found.alone() || sides.into_iter().flatten().all(plain)).then(|| Box::new(found))
            };
            let by_picture = |style: &splice_model::transition::TransitionStyle| style.motion() == "luma";
            match t.kind {
                Kind::Dissolve if has_prior => {
                    if p <= 0.0 {
                        ops.extend(outgoing.map(Op::Layer));
                    } else if p >= 1.0 {
                        ops.extend(incoming.map(Op::Layer));
                    } else {
                        let progress = crate::passage::eased(style, p);
                        let passage = passage(progress, [&outgoing, &incoming], notices);
                        ops.push(Op::Dissolve { outgoing, incoming, progress, sweep: None, passage, step });
                    }
                }
                Kind::Dissolve => {
                    // Nothing before it: the clip fades in over what is below.
                    let progress = crate::passage::eased(style, p);
                    let passage =
                        if p > 0.0 && p < 1.0 { passage(progress, [&None, &incoming], notices) } else { None };
                    if passage.is_some() {
                        ops.push(Op::Dissolve { outgoing: None, incoming, progress, sweep: None, passage, step });
                    } else if let Some(mut l) = incoming {
                        l.opacity *= progress;
                        ops.push(Op::Layer(l));
                    }
                }
                _ => {
                    // Wipe: a hard edge moving left to right.
                    let w = if clock >= duration - 1e-6 { 1.0 } else { (clock / duration).clamp(0.0, 1.0) };
                    let sweep = crate::sweep::Sweep::of(style);
                    let running = w > 0.0 && w < 1.0;
                    let w = if running { crate::passage::eased(style, w) } else { w };
                    let passage = if running { passage(w, [&outgoing, &incoming], notices) } else { None };
                    match (outgoing, incoming) {
                        (outgoing, incoming) if passage.is_some() || (running && style.is_some_and(by_picture)) => {
                            ops.push(Op::Dissolve { outgoing, incoming, progress: w, sweep: None, passage, step });
                        }
                        (mut outgoing, mut incoming) if sweep.is_some() && w > 0.0 && w < 1.0 => {
                            let shifts = sweep.expect("checked").shifts(w);
                            for (l, shift) in [&mut outgoing, &mut incoming].into_iter().zip(shifts) {
                                l.iter_mut().for_each(|l| l.shift = shift);
                            }
                            ops.push(Op::Dissolve { outgoing, incoming, progress: w, sweep, passage: None, step });
                        }
                        (o, i) if sweep.is_some() => ops.extend(if w > 0.0 { i } else { o }.map(Op::Layer)),
                        (o, Some(mut l)) => {
                            ops.extend(o.map(Op::Layer));
                            if w < 1.0 {
                                l.wipe = Some(Wipe { progress: w, keep_left: true });
                            }
                            ops.push(Op::Layer(l));
                        }
                        (Some(mut o), None) => {
                            o.wipe = Some(Wipe { progress: w, keep_left: false });
                            ops.push(Op::Layer(o));
                        }
                        (None, None) => {}
                    }
                }
            }
            continue;
        }
        done[i] = true;
        if it.enabled
            && let Some(l) = layer(project, it, track, time, strict, nesting, notices)?
        {
            ops.push(Op::Layer(l));
        }
    }
    Ok(())
}

/// One clip's layer at `time`, with its dip gain and source frame.
fn layer(
    project: &Project,
    it: &Item<'_>,
    track: u16,
    time: Time,
    strict: Strictness,
    nesting: &Nesting,
    notices: &mut Vec<Notice>,
) -> Result<Option<LayerPlan>, EngineError> {
    let clip = it.clip;
    let rate = project.frame_rate;
    let local = (time - clip.start).as_secs_f64();
    notices.extend(it.notes.iter().cloned());
    let media = match clip.media_id.as_deref() {
        Some(id) => Some(
            project
                .media_by_id(id)
                .ok_or_else(|| EngineError::Plan(format!("clip {:?} names missing media {id:?}", clip.id)))?,
        ),
        None => None,
    };
    // The whole subclip chain, so a parent's RAW or input LUT is reported through its subclips.
    let chain = media.map(|m| media_chain(project, m)).unwrap_or_default();
    unrendered(project, clip, &chain, notices);
    let Some(media) = media else {
        notices.push(Notice {
            clip: Some(clip.id.clone()),
            kind: NoticeKind::Warning("a picture clip without media".into()),
        });
        return Ok(None);
    };
    let (root, sub_in) = root_media(project, media)?;
    let content = if let Some(generator) = root.native_generator {
        match generator {
            GENERATOR_BLACK => Content::Black,
            GENERATOR_ADJUSTMENT => Content::Adjustment,
            other => {
                notices.push(Notice {
                    clip: Some(clip.id.clone()),
                    kind: NoticeKind::NotRenderedYet(format!("Premiere generator {other}")),
                });
                return Ok(None);
            }
        }
    } else if let Some(child) = root.nested_project.as_deref() {
        let (t, pick) = source_time(clip, it, time, rate, strict)?;
        crate::nest::nested_content(root, child, t + sub_in, pick, strict, nesting, &clip.id, notices)?
    } else if root.multicam.is_some() {
        // A multicam clip reached through a subclip (the editor never makes one).
        notices.push(Notice {
            clip: Some(clip.id.clone()),
            kind: NoticeKind::NotRenderedYet("a subclip of a multicam clip".into()),
        });
        return Ok(None);
    } else if root.adjustment == Some(true) {
        Content::Adjustment
    } else if root.offline == Some(true) {
        if strict == Strictness::Export {
            return Err(EngineError::Plan(format!("Relink {} before exporting.", root.name)));
        }
        notices.push(Notice {
            clip: Some(clip.id.clone()),
            kind: NoticeKind::Warning(format!("{} is offline", root.name)),
        });
        return Ok(None);
    } else if is_still(root) {
        Content::Still { media: root.id.clone(), path: root.path.clone() }
    } else {
        let source = source_time(clip, it, time, rate, strict)?;
        let (t, pick) = source;
        Content::Video { media: root.id.clone(), path: root.path.clone(), time: t + sub_in, pick }
    };

    // Dips to black: a gain on this clip's own picture.
    // A retimed dip (`pictureDip`, kept by cuts, trims and multicam angle windows) applies with
    // or without a dip transition, as in the reference; otherwise a dip transition's head.
    // (Through another colour, not a gain: `crate::sweep::dip`.)
    let (mut gain, mut going) = (1.0, 1.0);
    let t = it.transition;
    let clock = (time - clip.start).as_secs_f64();
    match &clip.picture_dip {
        Some(d) if d.rate != 0.0 && d.duration > Time::ZERO => {
            let origin = d.origin.as_secs_f64() - if d.rate < 0.0 { rate.frame().as_secs_f64() } else { 0.0 };
            gain = ((origin + d.rate * clock) / d.duration.as_secs_f64()).clamp(0.0, 1.0);
        }
        _ if t.kind == Kind::Dip && t.dip_head > Time::ZERO => {
            gain = (clock / t.dip_head.as_secs_f64()).clamp(0.0, 1.0);
        }
        _ => {}
    }
    // The clip before a dip fades out over the dip's lead.
    if it.dip_out > Time::ZERO {
        going = ((clip.end() - time).as_secs_f64() / it.dip_out.as_secs_f64()).clamp(0.0, 1.0);
    }
    let (gain, dip) = crate::sweep::dip(clip, gain, it.dip_of, going);
    let opacity = opacity_at(clip, local);
    let adjusts = content == Content::Adjustment;
    let tracks = match &content {
        Content::Video { time, pick, .. } => crate::track::plans(clip, *time, *pick),
        _ => Vec::new(),
    };
    let finish = crate::finish::at(clip, &chain, local, rate.frame_round(time - clip.start));
    let finish = match content {
        Content::Adjustment => finish.and_then(crate::finish::of_adjustment),
        _ => finish,
    };
    Ok(Some(LayerPlan {
        clip: clip.id.clone(),
        track,
        content,
        transform: transform_at(clip, local),
        opacity,
        gain,
        dip,
        shift: [0.0; 2],
        crop: crop_at(clip, local),
        wipe: None,
        input: input_color(&chain),
        colour: crate::colour::plan(clip, &chain, local).map(Box::new),
        secondaries: crate::secondary::at(clip, local),
        tracks,
        maps: crate::maps::plans(clip, local, rate.frame().as_secs_f64()),
        follows: follows(project, clip, time, notices),
        scene: scene(project, clip, time, notices),
        // (An adjustment has no corners.)
        pin: if adjusts { None } else { pin(clip, local, rate, notices) },
        mode: crate::colour::blend_mode(clip),
        fx: crate::effects::effects_at(clip, local, rate.frame().as_secs_f64()).map(Box::new),
        finish,
        denoise: crate::denoise::at(clip),
    }))
}

/// Where a clip's corners are pinned (`None`: nowhere else than they are).
pub fn pin_at(clip: &Clip, local: f64) -> Option<[[f64; 2]; 4]> {
    use splice_model::pin::{self, FIELDS};
    let own = clip.corner_pin.as_ref();
    let keyed = |f: &str| points(clip, &pin::key(f)).is_some();
    if own.is_some_and(|p| p.enabled == Some(false)) || own.is_none() && !FIELDS.iter().any(|f| keyed(f)) {
        return None;
    }
    let values = own.map(|p| p.values()).unwrap_or_default();
    let values = std::array::from_fn(|i| animated(clip, &pin::key(FIELDS[i]), local, values[i]));
    (values != [0.0; 8]).then(|| pin::corners(&values))
}

/// What of a clip follows another's track, with a notice when that is gone or not there now.
fn follows(project: &Project, clip: &Clip, time: Time, notices: &mut Vec<Notice>) -> Vec<crate::follow::FollowPlan> {
    crate::follow::plans(project, clip, time, &mut |why| {
        notices.push(Notice { clip: Some(clip.id.clone()), kind: NoticeKind::Warning(why.into()) });
    })
}

/// Where a clip stands in a tracked scene, with a notice when that is gone or not known now.
fn scene(
    project: &Project,
    clip: &Clip,
    time: Time,
    notices: &mut Vec<Notice>,
) -> Option<Box<crate::scene::ScenePlan>> {
    let (plan, says) = crate::scene::plan(project, clip, time);
    let tell = |why: &str| Notice { clip: Some(clip.id.clone()), kind: NoticeKind::Warning(why.into()) };
    notices.extend(says.map(tell));
    plan.map(Box::new)
}

/// [`pin_at`], with a notice when the corners give no picture, or stand still where they were to go along.
fn pin(clip: &Clip, local: f64, rate: FrameRate, notices: &mut Vec<Notice>) -> Option<[[f64; 2]; 4]> {
    let at = pin_at(clip, local)?;
    let mut tell = |why: &str| {
        notices.push(Notice { clip: Some(clip.id.clone()), kind: NoticeKind::Warning(why.into()) });
    };
    if splice_model::pin::onto(&at).is_none() {
        tell(crate::scene::FOLDED);
    }
    let now = |s: &(Time, Time)| s.0.as_secs_f64() <= local && local < s.1.as_secs_f64();
    if splice_model::pin::stills(clip, rate.frame()).iter().any(now) {
        tell(crate::scene::STILL);
    }
    Some(at)
}

/// The source time (on the container's clock) a clip shows at timeline `time`, and how to pick
/// the frame for it.
fn source_time(
    clip: &Clip,
    it: &Item<'_>,
    time: Time,
    rate: FrameRate,
    strict: Strictness,
) -> Result<(Time, Pick), EngineError> {
    let shown = source_at(clip, it.transition.before, time);
    if clip.is_reverse() || curves::ramp_points(clip).is_some() {
        return Ok(shown);
    }
    if strict == Strictness::Export {
        // The reference export refuses a dissolve whose incoming clip has no footage before its
        // In point (10 ms of slack); the monitor holds the first frame.
        let lead = clip.source_in - it.transition.before.mul_f64(clip.speed()).unwrap_or(Time::ZERO);
        if it.transition.before >= rate.frame() && lead.as_secs_f64() < -HEAD_ALLOWANCE {
            return Err(EngineError::Plan("Incoming clip lacks pre-cut footage for its transition".into()));
        }
    }
    Ok(shown)
}

/// [`source_time`] without the export's refusals; `before` is the lead of the clip's transition.
pub(crate) fn source_at(clip: &Clip, before: Time, time: Time) -> (Time, Pick) {
    let speed = clip.speed();
    if let Some(points) = curves::ramp_points(clip) {
        let local = (time - clip.start).as_secs_f64();
        let offset = curves::ramp_source(&points, local);
        (clip.source_in + Time::from_secs_f64(offset).unwrap_or(Time::ZERO), Pick::AtOrBefore)
    } else if clip.is_reverse() {
        // Played backwards from the end of the source span.
        let u = time - (clip.start - before);
        (clip.source_in + (clip.duration + before - u).mul_f64(speed).unwrap_or(Time::ZERO), Pick::Before)
    } else {
        (clip.source_in + (time - clip.start).mul_f64(speed).unwrap_or(Time::ZERO), Pick::AtOrBefore)
    }
}

/// How much earlier than its start a clip draws (its transition's lead), and how much longer than
/// its end (the next clip's dissolve or wipe).
pub(crate) fn lead_and_tail(project: &Project, clip: &Clip) -> (Time, Time) {
    let of = |c: &Clip| transition_of(c, &mut Vec::new());
    let end = project.frame_rate.frame_round(clip.end());
    let next = project
        .clips
        .iter()
        .find(|c| c.kind == ClipKind::Video && c.track == clip.track && project.frame_rate.frame_round(c.start) == end);
    let next = next.map(|c| of(c)).filter(|t| matches!(t.kind, Kind::Dissolve | Kind::Wipe));
    (of(clip).before, next.map_or(Time::ZERO, |t| (t.duration - t.before).max(Time::ZERO)))
}

/// How much earlier than its start a clip draws.
pub(crate) fn lead(clip: &Clip) -> Time {
    transition_of(clip, &mut Vec::new()).before
}

/// The number of the frame shown at `time` (on the container's clock) of a file whose pictures
/// start at `start`.
pub(crate) fn frame_shown(index: &splice_media::FrameIndex, start: Time, time: Time, pick: Pick) -> usize {
    let Some(t) = sampled(time, pick).map(|t| t - start) else { return 0 };
    if t < Time::ZERO { 0 } else { index.frame_at_time(t) }
}

/// The time at or before which the frame begins that is shown at `time` (`None`: the first one is).
pub(crate) fn sampled(time: Time, pick: Pick) -> Option<Time> {
    match pick {
        Pick::First => None,
        Pick::Before => Some(time - SAMPLE_TOLERANCE),
        Pick::AtOrBefore => Some(time + SAMPLE_TOLERANCE),
    }
}

#[cfg(test)]
mod colour_tests {
    use super::hex_color;

    #[test]
    fn a_title_colour_with_wide_letters_falls_back_instead_of_panicking() {
        assert_eq!(hex_color(Some("#€abc"), [1, 2, 3]), [1, 2, 3]);
        assert_eq!(hex_color(Some("#12é456"), [1, 2, 3]), [1, 2, 3]);
        assert_eq!(hex_color(Some("#ff8000"), [1, 2, 3]), [255, 128, 0]);
    }
}
