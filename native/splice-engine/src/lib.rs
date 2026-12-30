//! Splice's render engine: one render graph for the monitor and the export.
//!
//! [`Engine`] evaluates a `splice-model` sequence at a time ([`plan::plan_frame`]: which
//! layers, which source frames, transforms, opacity, crops, transitions, titles, speed) and
//! draws it through `splice-render`'s compositor on the caller's `wgpu` device, decoding through
//! `splice-media`'s [`splice_media::DecoderPool`]. The monitor calls [`Engine::render`] (or a
//! [`PlaybackSession`], which decodes ahead of the playhead); the export ([`export`]) renders the
//! same frames at sequence size and hands them to `splice-media`'s encoder. See the crate README
//! for the API and for what is not rendered yet.

pub mod balance;
pub mod camera;
mod camera_math;
mod camera_plane;
mod camera_points;
pub mod camera_raw;
mod camera_solve;
pub mod caption_marks;
pub mod captions;
pub mod colour;
pub mod denoise;
pub mod effects;
pub mod export;
pub mod finish;
pub mod follow;
pub mod fonts;
pub mod geometry;
mod glyph_cost;
mod glyphs;
pub mod guard;
pub mod maps;
pub mod multicam;
pub mod nest;
pub mod passage;
pub mod pin;
pub mod plan;
mod playback;
pub mod raw_proxy;
pub mod reference;
mod render;
pub mod roll;
pub mod scene;
pub mod secondary;
pub mod stabilize;
pub mod subject;
pub mod sweep;
mod text;
pub mod title;
pub mod track;
mod tracker;
pub mod upright;

use std::path::PathBuf;
use std::sync::Arc;

pub use export::{ColorSpace, ExportControl, ExportOptions, ExportReport, export};
pub use multicam::{GridReport, GridTile, grid_layout};
pub use nest::{MulticamPosition, multicam_at};
pub use plan::{FramePlan, SequenceId, Strictness, plan_frame};
pub use playback::{PlaybackSession, PlaybackStats};
pub(crate) mod raw;
pub use render::{
    Engine, FrameReport, FrameTimings, MAX_OPEN_SOURCES, MAX_TARGET_SIZES, Placement, Shape, Walk,
    apply_interpretation, color_interpretation, forced_interpretation, input_reading, read_as,
};
pub use splice_media::{Time, encode};
pub use splice_model::ClipId;
pub use splice_render::BlendSpace;

/// Something the engine could not draw as the project asks, reported with each frame (and
/// logged once per clip and feature).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub enum NoticeKind {
    /// A feature not drawn yet (camera RAW, Premiere time remapping, other Premiere generators,
    /// effects a newer build wrote): the clip is drawn without it, and its settings are kept
    /// untouched in the project.
    NotRenderedYet(String),
    /// Drawn differently from what was asked (a font fallback, an offline file on the monitor).
    Warning(String),
    /// Drawn, but not where it was put: what it follows or stands in is not there or not known then, or its
    /// corners give no picture. (The words are those of [`follow`] and [`scene`]; a nested sequence's have
    /// more behind them, so ask for this and not for them.)
    Adrift(String),
    /// A clip whose picture cannot be read: why. The monitor shows a dark slate for it (an export
    /// stops with the same words).
    NoPicture(String),
    /// Source frames the camera dropped while it recorded, by the library's own word: `shown`, the
    /// nearest frame before them (or after, where there is none), is in their place.
    Dropped { file: String, first: u64, last: u64, shown: u64 },
}

impl NoticeKind {
    /// What it says, without the clip it is about.
    pub fn text(&self) -> String {
        match self {
            NoticeKind::NotRenderedYet(what) => format!("{what} is not rendered yet"),
            NoticeKind::Warning(what) | NoticeKind::Adrift(what) | NoticeKind::NoPicture(what) => what.clone(),
            NoticeKind::Dropped { file, first, last, shown } if first == last => {
                format!("{file}: the camera dropped frame {first}; frame {shown} is shown in its place")
            }
            NoticeKind::Dropped { file, first, last, shown } => {
                format!("{file}: the camera dropped frames {first} to {last}; frame {shown} is shown in their place")
            }
        }
    }
}

/// A notice about one clip (or the sequence).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub struct Notice {
    pub clip: Option<ClipId>,
    pub kind: NoticeKind,
}

impl std::fmt::Display for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let clip = self.clip.as_deref().map(|c| format!("clip {c}: ")).unwrap_or_default();
        write!(f, "{clip}{}", self.kind.text())
    }
}

/// Adds a notice of one more frame to those of the frames before it: each once, and dropped frames
/// with the same one in their place as one ("frames 10 to 12").
pub(crate) fn add_notice(all: &mut Vec<Notice>, n: Notice) {
    if let NoticeKind::Dropped { file, first, last, shown } = &n.kind {
        for old in all.iter_mut().filter(|o| o.clip == n.clip) {
            if let NoticeKind::Dropped { file: f, first: a, last: b, shown: s } = &mut old.kind
                && (&*f, &*s) == (file, shown)
                // (Every frame between one and the one in its place was dropped, too.)
                && (*a > *s) == (first > shown)
            {
                (*a, *b) = ((*a).min(*first), (*b).max(*last));
                return;
            }
        }
    }
    if !all.contains(&n) {
        all.push(n);
    }
}

/// Engine errors.
#[derive(Debug)]
pub enum EngineError {
    /// The project cannot be drawn as asked (the reference export's refusals, a missing media
    /// item, an unknown sequence).
    Plan(String),
    /// A media file could not be found, opened or decoded.
    Media(String, splice_media::Error),
    /// A file's path could not be resolved from its media item.
    Unresolved(String),
    Render(splice_render::Error),
    Encode(splice_media::Error),
    Io(std::io::Error),
    /// The graphics processor's programs for this frame are still being made
    /// ([`Engine::set_waits`]): what was drawn is not the frame and must not be shown.
    Preparing,
    /// The export was cancelled (a progress callback returned `Stop`, or the cancel flag was
    /// set); nothing was written at the destination.
    Cancelled,
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::Plan(s) => f.write_str(s),
            EngineError::Media(path, e) => write!(f, "{path}: {e}"),
            EngineError::Unresolved(s) => write!(f, "cannot find the file for media {s}"),
            EngineError::Render(e) => write!(f, "render: {e}"),
            EngineError::Encode(e) => write!(f, "encode: {e}"),
            EngineError::Io(e) => write!(f, "{e}"),
            EngineError::Preparing => f.write_str("The picture is being prepared."),
            EngineError::Cancelled => f.write_str("The export was cancelled."),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<splice_render::Error> for EngineError {
    fn from(e: splice_render::Error) -> Self {
        EngineError::Render(e)
    }
}

impl From<std::io::Error> for EngineError {
    fn from(e: std::io::Error) -> Self {
        EngineError::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, EngineError>;

/// Maps a media item to the file it plays.
pub type MediaResolver = Arc<dyn Fn(&splice_model::schema::Media) -> Option<PathBuf> + Send + Sync>;

/// How the engine finds media, blends and caches.
#[derive(Clone)]
pub struct EngineOptions {
    /// Where the reference application's `/media/...` URLs point (its `SPLICE_DATA_DIR/media`).
    pub media_root: Option<PathBuf>,
    /// Replaces the default lookup (`path`, then `src` as a file path or `file://` URL, then
    /// `/media/...` under `media_root`).
    pub resolver: Option<MediaResolver>,
    /// Finds originals, when `resolver` gives stand-ins for some (proxies on a monitor): what is
    /// known of the original file itself (a stabilisation's analysis) is looked up by it.
    pub originals: Option<MediaResolver>,
    /// For a monitor: finds what stands for a camera RAW clip, by the clip's own settings, which
    /// `resolver` does not know. (That one answers with a RAW item's original.)
    pub raw_stand_ins: Option<raw_proxy::StandIns>,
    /// Where layers blend. `Signal` (the default) mixes the gamma-encoded picture as the
    /// reference and most editors' Rec.709 timelines do; `Linear` mixes light.
    pub blend: BlendSpace,
    /// Decoder pool settings (threads, open decoders).
    pub pool: splice_media::PoolConfig,
    /// RAM for decoded frames.
    pub cache_bytes: usize,
    /// Uploaded frames kept on the GPU for reuse (held frames, slow motion, scrubbing).
    pub gpu_frames: usize,
    /// The graphics memory they may take: of large pictures fewer are kept (five at least).
    pub gpu_bytes: u64,
    /// Rendered nested-sequence frames kept on the GPU, so a nest frame shown again (a held
    /// frame, slow motion, a redraw, the same nest twice) is not drawn again while its plan is
    /// unchanged.
    pub nest_frames: usize,
    /// Where stabilisation analyses are kept (`None`: `<media_root>/.effects/stabilize`, the
    /// reference's store; without a media root either, stabilisation is not drawn).
    pub stabilize_store: Option<PathBuf>,
    /// The analyses to use, shared with whoever starts them (an application's panel, another
    /// engine); `None`: the engine makes its own on `stabilize_store`. One shared stabiliser
    /// means a finished analysis is seen at once by every engine drawing it.
    pub stabilizer: Option<std::sync::Arc<crate::stabilize::Stabilizer>>,
    /// What was worked out of the files' pictures (depth, subjects), shared with whoever does that;
    /// `None`: the engine reads `<media_root>/.effects/maps`. (Without either, a mask that needs it
    /// selects nothing, and an export refuses.)
    pub maps: Option<std::sync::Arc<crate::maps::Maps>>,
    /// An export is made though a magic mask lost its thing and something hidden may be seen. Without it it
    /// asks, and is refused, unless the user agreed to that ([`crate::subject::uncovered`]).
    pub lost_too: bool,
    /// How [`Engine::render`] turns the composite into light for a monitor (blending on the
    /// signal): the camera curve undone (scene light, the default), or a BT.1886 display's
    /// light (gamma 2.4), the SDR viewing rule an editor's monitor and a display conversion of
    /// the export follow. Exports are not affected.
    pub monitor: MonitorLight,
}

/// See [`EngineOptions::monitor`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MonitorLight {
    /// Scene light: the BT.709 camera curve undone.
    #[default]
    Scene,
    /// Display light: what a BT.1886 reference display emits for the signal.
    Display,
}

impl Default for EngineOptions {
    fn default() -> Self {
        EngineOptions {
            media_root: None,
            resolver: None,
            originals: None,
            raw_stand_ins: None,
            blend: BlendSpace::Signal,
            pool: splice_media::PoolConfig { streams: 4, ..Default::default() },
            cache_bytes: 512 << 20,
            gpu_frames: 24,
            gpu_bytes: 768 << 20,
            nest_frames: 8,
            stabilize_store: None,
            stabilizer: None,
            maps: None,
            lost_too: false,
            monitor: MonitorLight::Scene,
        }
    }
}

impl std::fmt::Debug for EngineOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineOptions")
            .field("media_root", &self.media_root)
            .field("resolver", &self.resolver.is_some())
            .field("originals", &self.originals.is_some())
            .field("raw_stand_ins", &self.raw_stand_ins.is_some())
            .field("blend", &self.blend)
            .field("cache_bytes", &self.cache_bytes)
            .field("gpu_frames", &self.gpu_frames)
            .field("gpu_bytes", &self.gpu_bytes)
            .field("nest_frames", &self.nest_frames)
            .field("stabilize_store", &self.stabilize_store)
            .field("stabilizer", &self.stabilizer.is_some())
            .field("maps", &self.maps.is_some())
            .field("lost_too", &self.lost_too)
            .field("monitor", &self.monitor)
            .finish()
    }
}

/// The default media lookup: `path`, `src` as a path or `file://` URL, `/media/...` under
/// `media_root`. Of an item that names its original (`originalSrc`), `src` is a proxy, which never
/// stands for a missing original here (exports read what this finds).
pub fn resolve_media(media: &splice_model::schema::Media, media_root: Option<&std::path::Path>) -> Option<PathBuf> {
    let mut paths = media_paths(media, media_root);
    if media.original_src.as_deref().is_some_and(|o| !o.is_empty() && o != media.src) && !media.src.is_empty() {
        // Drop the proxy's path, if it gave one: a proxy that was refused (it climbs out of the
        // media root) left nothing to drop, and the original before it must stay.
        if src_path(&media.src, media_root).is_some() {
            paths.pop();
        }
    }
    paths.into_iter().find(|p| p.is_file())
}

/// Every file a media item names, in the order [`resolve_media`] looks for them.
pub fn media_paths(media: &splice_model::schema::Media, media_root: Option<&std::path::Path>) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = media.path.iter().filter(|p| !p.is_empty()).map(PathBuf::from).collect();
    for src in [media.original_src.as_deref(), Some(media.src.as_str())].into_iter().flatten() {
        paths.extend(src_path(src, media_root));
    }
    paths
}

/// The file one `src` names (a path, a `file://` URL or `/media/...` under the root), or `None`
/// when it is empty or climbs out of the media root.
pub(crate) fn src_path(src: &str, media_root: Option<&std::path::Path>) -> Option<PathBuf> {
    if src.is_empty() {
        return None;
    }
    let decoded = percent_decode(src.split('?').next().unwrap_or(src));
    if let Some(rest) = decoded.strip_prefix("file://") {
        Some(rest.into())
    } else if let (Some(rest), Some(root)) = (decoded.strip_prefix("/media/"), media_root) {
        // Stay inside the media root: names under it, no way up, no root or drive of its own (which
        // `join` would go to instead).
        use std::path::Component;
        let inside = |c: Component| matches!(c, Component::Normal(_) | Component::CurDir);
        std::path::Path::new(rest).components().all(inside).then(|| root.join(rest))
    } else {
        Some(decoded.into())
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            // The two bytes after the `%` may be part of a letter, so look at bytes, not text.
            && let Some(v) =
                bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(extra: serde_json::Value) -> splice_model::schema::Media {
        let mut item = serde_json::json!({"id": "m1", "name": "clip", "type": "video", "duration": 1});
        item.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let p = serde_json::json!({"name": "t", "width": 64, "height": 36, "fps": 24, "media": [item], "clips": []});
        splice_model::migrate::open_any(&p.to_string()).expect("opens").project.media[0].as_ref().clone()
    }

    #[test]
    fn a_percent_sign_before_a_wide_letter_is_kept_as_it_is() {
        for src in ["/tmp/100%€uro.mov", "/tmp/50%é.mov", "/tmp/%€", "/tmp/a%"] {
            let found = media_paths(&media(serde_json::json!({"src": src})), None);
            assert_eq!(found, vec![PathBuf::from(src)], "{src}");
        }
        let found = media_paths(&media(serde_json::json!({"src": "/tmp/a%20b%C3%A9.mov"})), None);
        assert_eq!(found, vec![PathBuf::from("/tmp/a bé.mov")]);
    }

    #[test]
    fn a_media_url_names_nothing_outside_the_media_root() {
        let root = std::path::Path::new("/srv/media");
        for src in ["/media/a.mov", "/media/day%201/a..b.mov", "/media/./a.mov"] {
            assert!(src_path(src, Some(root)).is_some_and(|p| p.starts_with(root)), "{src}");
        }
        for src in ["/media/../x", "/media/a/../../x", "/media//etc/passwd", "/media/%2fetc/passwd", "/media/%2e%2e/x"]
        {
            assert_eq!(src_path(src, Some(root)), None, "{src}");
        }
        #[cfg(windows)]
        for src in ["/media/..\\..\\x.mov", "/media/C:\\x.mov", "/media/C:x.mov", "/media/\\\\server\\share\\x.mov"] {
            assert_eq!(src_path(src, Some(root)), None, "{src}");
        }
    }

    #[test]
    fn a_proxy_refused_for_leaving_the_media_root_does_not_take_the_original_with_it() {
        let dir = std::env::temp_dir().join(format!("splice-resolve-{}", std::process::id()));
        let root = dir.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let original = dir.join("original.mov");
        std::fs::write(&original, b"x").unwrap();
        let item = media(serde_json::json!({
            "originalSrc": original.to_string_lossy(), "src": "/media/../escaped_proxy.mov"
        }));
        let found = resolve_media(&item, Some(&root));
        // The proxy, when it is allowed, still never stands for a missing original.
        let proxied = media(serde_json::json!({
            "originalSrc": dir.join("gone.mov").to_string_lossy(), "src": original.to_string_lossy()
        }));
        let stood_in = resolve_media(&proxied, Some(&root));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(found, Some(original));
        assert_eq!(stood_in, None);
    }
}
