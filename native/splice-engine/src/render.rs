//! The engine: frame plans drawn on the GPU.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use splice_media::{
    ColorInfo, ColorOverride, Decoded, DecoderPool, FrameCache, FrameIndex, Pixel, PooledDecoder, SourceId, Time,
    VideoFrame,
    frame::{Plane, layout_of},
};
use splice_model::Project;
use splice_render::{
    BlendSpace, Canvas, Compositor, EdgeMask, Encoding, Gpu, GpuFrame, Layer, Uploader, composite::TARGET_FORMAT,
};

use crate::geometry::{crop_rect, layer_affine, output_map, title_affine};
use crate::plan::{self, Content, FramePlan, LayerPlan, Op, Pick, SequenceId, Strictness};
use crate::{EngineError, EngineOptions, Notice, NoticeKind, Result, resolve_media};

mod ahead;
mod maps;

pub use ahead::{Shape, Walk};

/// Frames decoded forward from the last one rather than seeking, when the wanted frame is at
/// most this far ahead.
const DECODE_AHEAD: u64 = 48;
/// But not when seeking to it decodes this many frames fewer (every frame of the file may be a key
/// frame). A seek throws away what the decoder's threads have begun, so for less it does not pay.
const SEEK_SAVES: u64 = 8;

/// Where the time of one frame went.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct FrameTimings {
    pub plan_ms: f64,
    /// Fetching source frames (cache, decode, seek).
    pub decode_ms: f64,
    /// Copying planes to the GPU.
    pub upload_ms: f64,
    /// Recording and submitting the composite (not waiting for it).
    pub composite_ms: f64,
}

/// What one rendered frame showed.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct FrameReport {
    pub frame: i64,
    pub layers: usize,
    /// Where each layer's picture was placed: what an interface drawing over the frame (mask
    /// handles, an eyedropper) maps through, so it matches the composite exactly.
    #[serde(skip)]
    pub placed: Vec<Placement>,
    pub dissolves: usize,
    /// Source frames by clip: (clip id, file, frame number).
    pub sources: Vec<(String, String, u64)>,
    /// A playing source had a new picture due and did not have one yet: the frame shows the one
    /// before again ([`crate::PlaybackSession::hold_late`]).
    pub repeated: bool,
    pub notices: Vec<Notice>,
    /// The RAW settings a clip's decoder did not take, by the project's names of them.
    #[serde(skip)]
    pub raw_refused: Vec<(splice_model::ClipId, Vec<&'static str>)>,
    pub timings: FrameTimings,
}

/// Where a layer's picture landed in a frame the engine drew.
#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    pub clip: splice_model::ClipId,
    /// The picture's size in pixels (an adjustment layer's is the frame's: its masks and crop
    /// are in frame coordinates).
    pub picture: (u32, u32),
    /// Picture pixels to the output's pixels (fit, pixel aspect ratio and transform).
    pub to_output: splice_render::Affine,
    /// The output's size the map is to.
    pub output: (u32, u32),
    /// The picture's display aspect (width × pixel aspect ÷ height): what its masks and crop
    /// feather are drawn with.
    pub aspect: f64,
    /// The part of the picture that shows something, in its pixels (left, top, right, bottom):
    /// a title's letters and their box; the whole picture otherwise.
    pub ink: [f64; 4],
    /// Its lens correction, done before `to_output`: what is said in fractions of the picture (a
    /// mask, a window, `tracks`) is on the picture as it was taken.
    pub lens: Option<splice_render::looks::Lens>,
    /// Its stabilisation, done before that: where a place of the steadied picture is in the file's,
    /// fractions of both. The maps lie on the file's picture ([`crate::maps`]).
    pub steadied: Option<splice_render::Affine>,
    /// Where the masks and windows that follow something are drawn: a place of each as the user
    /// set it to its place now, fractions of the picture.
    pub tracks: Vec<(splice_model::track::Target, splice_render::Affine)>,
    /// How it was moved by what it follows ([`crate::follow`]).
    pub went: Option<splice_model::follow::Moved>,
    /// It is seen in perspective: where the output's pixels, as `to_output` gives them, are seen.
    pub through: Option<splice_render::Through>,
    /// Fractions of its picture as it is seen (a title's is the frame) to the output's pixels, before
    /// its corners are pinned; and the scene it is seen in then.
    pub lies: splice_render::Affine,
    pub scene: Option<splice_render::Through>,
}

/// An open source: its index, its decoder (from the pool; none while a playback session's
/// worker decodes the file) and the last frame that gave.
struct Source {
    decoder: Option<PooledDecoder>,
    index: Arc<FrameIndex>,
    rate: Option<splice_model::FrameRate>,
    /// The cache key of its whole pictures ([`SourceId::reduced`] of it: smaller ones).
    id: SourceId,
    start_offset: Time,
    frames: u64,
    /// Its pictures' size as it says, and how wide their samples are.
    size: (u32, u32),
    par: f64,
    /// A camera RAW clip's proxy: what it was developed into. Of other files the input colour their
    /// camera names.
    developed: Option<splice_media::proxy::Developed>,
    camera: Option<&'static str>,
    /// What the file says is not part of its pictures.
    border: Option<splice_media::Border>,
    last: Option<u64>,
    /// When it was last used (the engine's use counter), for evicting the oldest.
    used: u64,
    /// The file's stamp when it was opened (`splice_raw::sequence::stamp`: size, modification
    /// time and the file system's identity with its change time). Checked on every use: a file
    /// overwritten in place, even with its size and time put back, is opened again and its
    /// cached frames dropped.
    stamp: Option<splice_raw::sequence::Stamp>,
    /// The engine frame its stamp was last checked in (once per frame, however often it is used).
    checked: u64,
}

/// Sources kept open at once; the least recently used goes back to the decoder pool (whose own
/// budget closes idle decoders).
pub const MAX_OPEN_SOURCES: usize = 16;
/// While playing, a file that did not open is tried again after this long.
pub(crate) const REOPEN: std::time::Duration = std::time::Duration::from_secs(5);
/// Output sizes whose working textures are kept (a monitor and an export, say).
pub const MAX_TARGET_SIZES: usize = 2;
/// Nested-sequence sizes whose working textures are kept (separate from the output's, so a
/// nest of another size does not push the monitor's or the export's out).
pub const MAX_NEST_SIZES: usize = 4;

/// A stabilisation ready to draw: the first analysed frame, one transform per analysed frame, and
/// the source range analysed.
type StabEntry = (u64, Vec<splice_render::Affine>, [f64; 2]);
/// What a stabilisation is drawn from: the analysis, the settings, the picture size and the file
/// the clip resolves to (a relinked or replaced file never reuses another file's transforms).
type StabKey = (String, String, u32, u32, crate::stabilize::FileIdentity);

/// Source frames a frame showed: (clip id, file, frame number).
type Sources = Vec<(String, String, u64)>;

/// A drawn nest frame, the source frames it showed and what its drawing could not do (an
/// offline file, a font), replayed on every frame that reuses it.
#[derive(Clone)]
struct NestEntry {
    frame: Arc<GpuFrame>,
    sources: Sources,
    notices: Vec<Notice>,
}

/// Rendered nest frames by fingerprint (see [`nest_key`]), most recently used last, with the
/// source frames they showed.
struct NestCache {
    capacity: usize,
    entries: VecDeque<(u64, NestEntry)>,
    hits: u64,
    misses: u64,
}

impl NestCache {
    fn get(&mut self, key: u64) -> Option<NestEntry> {
        let Some(i) = self.entries.iter().position(|e| e.0 == key) else {
            self.misses += 1;
            return None;
        };
        self.hits += 1;
        let e = self.entries.remove(i)?;
        let out = e.1.clone();
        self.entries.push_back(e);
        Some(out)
    }
    fn put(&mut self, key: u64, entry: NestEntry) {
        if self.capacity == 0 {
            return;
        }
        self.entries.retain(|e| e.0 != key);
        self.entries.push_back((key, entry));
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
        }
    }
}

/// What makes a nest frame look as it does: its plan (every layer, source time, transform,
/// transition, and the plans of nests inside it, recursively), its size and rate, how the
/// engine blends and its background, and for every source it reads, the file it resolves to
/// (through the engine's resolver: `path`, `originalSrc`, `src`, the media root) with the whole
/// media item (its colour reading, overrides and every other field). Ids alone are not enough:
/// two nests may hold the same ids for different files, and a relink may keep the ids. Two
/// frames with the same key draw the same picture while the files on disk are unchanged
/// (`Engine::release` forgets them). Camera RAW sources add `raw`: what their developed frame
/// depends on beyond the media item (the clip's RAW settings, the DNG sequence's fingerprint
/// of every member, the debayer scale of the monitor or export; see
/// [`Engine::raw_identities`]).
#[allow(clippy::too_many_arguments)]
fn nest_key(
    child: &Project,
    plan: &FramePlan,
    blend: BlendSpace,
    transparent: bool,
    program: Option<crate::colour::Program>,
    resolve: &dyn Fn(&splice_model::schema::Media) -> Option<PathBuf>,
    raw: &[u64],
    stamp: &dyn Fn(&Path) -> Option<splice_raw::sequence::Stamp>,
    unstamped: &std::cell::Cell<bool>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    type H = std::collections::hash_map::DefaultHasher;
    let mut h = H::new();
    format!("{plan:?}").hash(&mut h);
    raw.hash(&mut h);
    (plan.width, plan.height, plan.rate.num(), plan.rate.den(), format!("{blend:?}"), transparent).hash(&mut h);
    // The programme the nest is drawn in (an HDR master draws it in PQ or HLG). Each layer's
    // colour (grade values and keyframe mix at this frame, LUT content digests, blend mode,
    // adjustment layers) is in the plan's `Debug` form above.
    format!("{program:?}").hash(&mut h);
    type Stamper<'a> = &'a dyn Fn(&Path) -> Option<splice_raw::sequence::Stamp>;
    fn sources(
        seq: &Project,
        plan: &FramePlan,
        h: &mut H,
        resolve: &dyn Fn(&splice_model::schema::Media) -> Option<PathBuf>,
        stamp: Stamper<'_>,
        unstamped: &std::cell::Cell<bool>,
    ) {
        let file = |media: &splice_model::MediaId, h: &mut H| match seq.media_by_id(media) {
            Some(m) => {
                // The media item as it is, its input LUT as a digest of its content (not
                // its samples, which would be formatted on every frame).
                let mut item: splice_model::schema::Media = (**m).clone();
                let lut = item.input_lut.take().map(|l| crate::colour::lut_digest(&l));
                // The file's stamp: a file overwritten in place (its path, name and item
                // unchanged) draws its new pictures, not a cached nest frame of the old.
                let path = resolve(m);
                let stamp = path.as_deref().map(|p| {
                    let s = stamp(p);
                    // A file that cannot be stamped is never served from the cache.
                    if s.is_none() {
                        unstamped.set(true);
                    }
                    s
                });
                format!(
                    "{path:?}|{stamp:?}|{:?}|{:?}|{item:?}|{lut:?}",
                    color_interpretation(m),
                    forced_interpretation(m)
                )
                .hash(h);
            }
            None => format!("missing {media:?}").hash(h),
        };
        for l in plan.layers() {
            // (What a layer goes along with says where it is, and need not be drawn itself.)
            l.goes_by().iter().for_each(|t| file(t.media, h));
            match &l.content {
                Content::Video { media, .. } | Content::Still { media, .. } => file(media, h),
                Content::Nested { media, plan } => {
                    if let Some(c) = seq.media_by_id(media).and_then(|m| m.nested_project.as_deref()) {
                        "nest".hash(h);
                        sources(c, plan, h, resolve, stamp, unstamped);
                    }
                }
                _ => {}
            }
        }
    }
    sources(child, plan, &mut h, resolve, stamp, unstamped);
    h.finish()
}

/// An uploaded picture and where its top-left goes in sequence pixels (titles; 0 for sources,
/// which are placed by their transform).
#[derive(Clone)]
pub(crate) struct Picture {
    pub(crate) frame: Arc<GpuFrame>,
    origin: (f64, f64),
    /// A title: its pixels to the sequence's one, and where its ink is.
    title: Option<(f64, [f64; 4])>,
    /// It goes past the frame, and is cut off at its edges.
    rolls: bool,
    /// The file and source frame number it shows (files only; stabilisation looks its
    /// transform up, for that file).
    pub(crate) number: Option<u64>,
    pub(crate) path: Option<PathBuf>,
    /// A camera RAW frame (developed): stabilisation is refused for it, as in the reference.
    pub(crate) raw: bool,
    /// What the picture is, by its content (the uploaded frame's key; `None`: not known).
    pub(crate) key: Option<(SourceId, u64)>,
    /// The colour the file says it has, before the media item's own reading.
    pub(crate) tags: Option<ColorInfo>,
}

impl Picture {
    fn at(frame: Arc<GpuFrame>) -> Picture {
        Picture {
            frame,
            origin: (0.0, 0.0),
            title: None,
            rolls: false,
            number: None,
            path: None,
            raw: false,
            key: None,
            tags: None,
        }
    }

    fn source(frame: Arc<GpuFrame>, key: (SourceId, u64), path: &Path, tags: ColorInfo) -> Picture {
        let path = Some(path.to_path_buf());
        Picture { number: Some(key.1), path, key: Some(key), tags: Some(tags), ..Picture::at(frame) }
    }

    fn developed(frame: Arc<GpuFrame>, key: (SourceId, u64)) -> Picture {
        Picture { raw: true, key: Some(key), ..Picture::at(frame) }
    }
}

/// Titles kept for reuse, and their pixels' bytes together: past either the ones shown longest ago
/// go, but never one the frame being drawn has used (three animated titles at 4K are drawn once
/// however large they are).
const TITLES: usize = 128;
const TITLE_BYTES: usize = 384 << 20;

/// Why an export stops when its titles' fonts are not there.
const FONTS_LATE: &str = "This computer's fonts could not be read in time to draw the titles.";

/// A rasterised title (`None`: it draws nothing) and what to say about it.
struct KeptTitle {
    picture: Option<Picture>,
    notes: Vec<String>,
    bytes: usize,
    /// The engine frame that last showed it.
    used: u64,
}

/// A credit roll or crawl kept for reuse, with the windows of it that are on the GPU.
struct KeptRoll {
    roll: Option<crate::roll::Roll>,
    notes: Vec<String>,
    windows: Vec<(i64, Option<Picture>)>,
    used: u64,
}

/// Rolls laid out at once: past it the one shown longest ago goes.
const ROLLS: usize = 8;

/// Rasterised titles by everything their pictures depend on.
#[derive(Default)]
struct TitleCache {
    kept: HashMap<String, KeptTitle>,
    rolls: HashMap<String, KeptRoll>,
    /// Titles rasterised (diagnostics and tests).
    drawn: u64,
}

impl TitleCache {
    /// Room for one more roll, and no painted text of those `frame` does not show.
    fn trim_rolls(&mut self, frame: u64) {
        while self.rolls.len() >= ROLLS {
            let old = self.rolls.iter().filter(|(_, r)| r.used < frame).min_by_key(|(_, r)| r.used);
            let Some(key) = old.map(|(k, _)| k.clone()) else { break };
            self.rolls.remove(&key);
        }
        for r in self.rolls.values_mut().filter(|r| r.used < frame) {
            r.windows.clear();
            if let Some(r) = &mut r.roll {
                r.rest();
            }
        }
    }

    fn trim(&mut self, frame: u64) {
        while self.kept.len() > TITLES || self.kept.values().map(|t| t.bytes).sum::<usize>() > TITLE_BYTES {
            let old = self.kept.iter().filter(|(_, t)| t.used < frame).min_by_key(|(_, t)| t.used);
            let Some(key) = old.map(|(k, _)| k.clone()) else { return };
            self.kept.remove(&key);
        }
    }
}

/// Uploaded frames kept whatever their size: one cleaned of noise, and those beside it.
const GPU_KEPT: usize = splice_render::denoise::MAX_NEAR + 1;

/// Small LRU of uploaded frames.
pub(crate) struct GpuCache {
    capacity: usize,
    /// The memory its frames may take, once there are more than [`GPU_KEPT`].
    budget: u64,
    entries: VecDeque<((SourceId, u64), Arc<GpuFrame>)>,
}

impl GpuCache {
    pub(crate) fn new(capacity: usize, budget: u64) -> GpuCache {
        GpuCache { capacity, budget, entries: VecDeque::new() }
    }
    pub(crate) fn bytes(&self) -> u64 {
        self.entries.iter().map(|(_, f)| f.texture_bytes()).sum()
    }
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
    pub(crate) fn get(&mut self, key: (SourceId, u64)) -> Option<Arc<GpuFrame>> {
        let i = self.entries.iter().position(|(k, _)| *k == key)?;
        let e = self.entries.remove(i)?;
        let f = e.1.clone();
        self.entries.push_back(e);
        Some(f)
    }
    fn has(&self, key: (SourceId, u64)) -> bool {
        self.entries.iter().any(|(k, _)| *k == key)
    }
    pub(crate) fn put(&mut self, key: (SourceId, u64), frame: Arc<GpuFrame>) {
        self.entries.retain(|(k, _)| *k != key);
        self.entries.push_back((key, frame));
        let mut bytes = self.bytes();
        while self.entries.len() > self.capacity.max(1) || (self.entries.len() > GPU_KEPT && bytes > self.budget) {
            let Some((_, f)) = self.entries.pop_front() else { break };
            bytes -= f.texture_bytes();
        }
    }
}

/// The render engine. One per device; not shared between threads (decoding runs on the pool's
/// threads and the read-ahead workers of a [`crate::PlaybackSession`]).
pub struct Engine {
    pub(crate) options: EngineOptions,
    pub(crate) pool: Arc<DecoderPool>,
    pub(crate) cache: Arc<FrameCache>,
    pub(crate) uploader: Uploader,
    compositor: Compositor,
    canvas: Canvas,
    sources: HashMap<PathBuf, Source>,
    pub(crate) gpu_frames: GpuCache,
    titles: TitleCache,
    black: Option<Arc<GpuFrame>>,
    /// Solid colours (the multicam viewer's tiles and borders).
    solids: HashMap<[u8; 4], Arc<GpuFrame>>,
    /// Scratch composites by size: [working, dissolve side].
    /// Working textures by size, most recently used last (at most [`MAX_TARGET_SIZES`]).
    scratch: Vec<((u32, u32), [wgpu::Texture; 2])>,
    /// Working textures for drawing nested sequences, by size.
    nest_scratch: Vec<((u32, u32), [wgpu::Texture; 2])>,
    /// Two more, for the transitions of [`crate::passage`].
    passage_scratch: Vec<((u32, u32), [wgpu::Texture; 2])>,
    nests: NestCache,
    uses: u64,
    warned: HashSet<Notice>,
    /// Frames supplied by a playback session's read-ahead (source path, frame number).
    /// Each frame carries the stamp of the file version it was decoded from; it is used only
    /// while the file still has that stamp.
    /// (With how many times the picture is halved: one that stands in may be larger than what is
    /// drawn now.)
    pub(crate) prefetched: HashMap<(PathBuf, u64), (Decoded, Option<splice_raw::sequence::Stamp>, u8)>,
    /// Files that did not open: when, which version, and why.
    pub(crate) unopened: HashMap<PathBuf, (Instant, Option<splice_raw::sequence::Stamp>, splice_media::Error)>,
    /// Files' stamps, taken once per engine frame (`frame`) and shared by everything that
    /// draws or decodes ahead in it.
    stamps: std::cell::RefCell<HashMap<PathBuf, (u64, Option<splice_raw::sequence::Stamp>)>>,
    frame: std::cell::Cell<u64>,
    /// A playback session has begun this frame (its look-ahead and render share one frame).
    pub(crate) in_session: bool,
    /// Camera RAW sources (decoded and developed outside the FFmpeg decoder pool).
    pub(crate) raw: crate::raw::RawState,
    /// Source frames a RAW source's decode-ahead reads after the one drawn (negative: reverse).
    pub(crate) raw_step: i64,
    /// Colour chains (grade tables, converted LUTs) by what shapes them.
    chains: crate::colour::ChainCache,
    /// For pipelines made before they are needed.
    ahead: ahead::Known,
    scopes: Option<splice_render::Scopes>,
    /// An HDR program being exported (`None`: SDR BT.709, HDR sources tone mapped).
    program: Option<crate::colour::Program>,
    /// Stabilisation analyses (`None` without a store or media root).
    stabilizer: Option<Arc<crate::stabilize::Stabilizer>>,
    /// Per-frame stabilising transforms by (analysis, settings, picture size): the first analysed
    /// frame, one transform per analysed frame, and the source range analysed.
    stab: HashMap<StabKey, Arc<StabEntry>>,
    /// Analyses loaded (for the nest cache key: a nest drawn before its analysis was ready is
    /// drawn again once it is).
    stab_ready: HashSet<String>,
    /// Files' names for tracks, by the stamp they had ([`Engine::print_of`]).
    prints: HashMap<PathBuf, (splice_raw::sequence::Stamp, String)>,
    /// What was worked out of files' pictures, and what is kept of it.
    pub(crate) maps: Option<Arc<crate::maps::Maps>>,
    mapped: maps::Kept,
    /// The clip whose alpha matte the monitor shows (`effects-ui.js`'s "View alpha matte").
    matte_view: Option<splice_model::ClipId>,
    /// The secondary correction (its clip and id) whose selection the monitor shows.
    selection_view: Option<(splice_model::ClipId, u8)>,
    captions: bool,
    /// How strictly the frame being drawn is planned (the export waits for analyses).
    pub(crate) drawing: Strictness,
    /// Noise reduction (`crate::denoise`).
    pub(crate) denoise: crate::denoise::State,
    /// How many times the monitor's pictures are halved ([`Engine::set_reduce`]).
    pub(crate) reduce: u8,
    /// Frames only decoded on the way to another are kept too. Not while a few frames are measured
    /// over and over: those would push the few out, and all would be decoded again each time.
    pub(crate) keep_passed: bool,
    /// Some of `prefetched` stand in for frames that are late: what is drawn from them must not
    /// be kept as the frame that was asked for.
    pub(crate) standing_in: bool,
}

/// What a RAW source gives a layer.
enum RawPicture {
    Drawn(Option<Picture>),
    /// No decoder: the media item's attached proxy plays instead.
    Proxy(PathBuf),
}

/// Frames of a DNG source read ahead of the one drawn.
const RAW_AHEAD: i64 = 6;

/// Dropped frames passed over, for one picture, in looking for one the camera has not dropped. Each is
/// asked for once, takes the library no time, and can be cancelled in between; this many is a file
/// that lies about its length.
const MOST_DROPPED: u32 = 1 << 20;

/// At what fraction of its size (1 / this) a monitor has a Blackmagic RAW clip developed.
fn bridge_scale(settings: &splice_raw::RawSettings, reduce: u8) -> u32 {
    settings.debayer.scale().max(1 << reduce).min(8)
}

/// The size of the pictures it then gets.
fn bridge_size((w, h): (u32, u32), scale: u32) -> (u32, u32) {
    use splice_raw::bridge::wire::scaled;
    (scaled(w, scale), scaled(h, scale))
}

/// How a layer's picture from the installed library is read: as the input colour chosen for it, or
/// as what its settings (but for those the library `refused`) make of it.
fn bridge_reading(
    settings: &splice_raw::RawSettings,
    turned: bool,
    refused: &[&str],
    layer: &LayerPlan,
    hdr: bool,
) -> ColorInfo {
    match &layer.input {
        Some(i) => {
            let plain = splice_render::debayer::developed_color();
            plain.with_override(&input_reading(i, &plain, &plain))
        }
        None => {
            let lut = has_input_lut(layer);
            crate::camera_raw::read_as(splice_raw::RawFormat::Braw, settings, turned, refused, lut, hdr)
        }
    }
}

fn has_input_lut(layer: &LayerPlan) -> bool {
    layer.colour.as_ref().is_some_and(|c| c.input.is_some())
}

/// A developed picture on the graphics processor, read as `read` says (as Rec. 709 otherwise).
fn read_frame(mut g: GpuFrame, read: Option<&ColorOverride>) -> Arc<GpuFrame> {
    if let Some(r) = read {
        g.color = g.color.with_override(r);
    }
    Arc::new(g)
}

impl Engine {
    pub fn new(gpu: &Gpu, options: EngineOptions) -> Engine {
        let cache_bytes = options.cache_bytes;
        splice_media::init();
        let pool = DecoderPool::new(options.pool.clone());
        let cache = FrameCache::new(options.cache_bytes);
        let mut compositor = Compositor::new(gpu);
        compositor.settings.blend_space = options.blend;
        // Sequences are SDR BT.709: PQ and HLG sources are tone mapped as the reference does.
        compositor.settings.tone_map = Some(splice_render::ToneMap::default());
        let nest_frames = options.nest_frames;
        Engine {
            gpu_frames: GpuCache::new(options.gpu_frames, options.gpu_bytes),
            options,
            pool,
            cache,
            uploader: Uploader::new(),
            compositor,
            canvas: Canvas::new(gpu),
            sources: HashMap::new(),
            titles: TitleCache::default(),
            black: None,
            solids: HashMap::new(),
            scratch: Vec::new(),
            nest_scratch: Vec::new(),
            passage_scratch: Vec::new(),
            nests: NestCache { capacity: nest_frames, entries: VecDeque::new(), hits: 0, misses: 0 },
            uses: 0,
            warned: HashSet::new(),
            prefetched: HashMap::new(),
            unopened: HashMap::new(),
            stamps: Default::default(),
            frame: std::cell::Cell::new(1),
            in_session: false,
            raw: crate::raw::RawState::new(cache_bytes),
            raw_step: 1,
            chains: Default::default(),
            ahead: Default::default(),
            scopes: None,
            program: None,
            stabilizer: None,
            stab: HashMap::new(),
            stab_ready: HashSet::new(),
            prints: HashMap::new(),
            maps: None,
            mapped: Default::default(),
            matte_view: None,
            selection_view: None,
            captions: false,
            drawing: Strictness::Monitor,
            denoise: crate::denoise::State::new(gpu.summary.software),
            reduce: 0,
            keep_passed: true,
            standing_in: false,
        }
        .with_stabilizer()
    }

    fn with_stabilizer(mut self) -> Engine {
        let own = || Some(crate::maps::Maps::new(self.options.media_root.as_ref()?.join(crate::maps::STORE_DIR)));
        self.maps = self.options.maps.clone().or_else(own);
        if let Some(s) = &self.options.stabilizer {
            self.stabilizer = Some(s.clone());
            return self;
        }
        let store = match (&self.options.stabilize_store, &self.options.media_root) {
            (Some(dir), _) => Some(crate::stabilize::Store::new(dir.clone())),
            (None, Some(root)) => Some(crate::stabilize::Store::under_media_root(root)),
            _ => None,
        };
        self.stabilizer = store.map(crate::stabilize::Stabilizer::new);
        self
    }

    /// Background stabilisation analyses (start, progress, cancel) on the engine's store.
    pub fn stabilizer(&self) -> Option<Arc<crate::stabilize::Stabilizer>> {
        self.stabilizer.clone()
    }

    /// Draws the captions on screen over the picture, as the monitor shows them and an export with
    /// them burned in writes them (off until set).
    pub fn set_captions(&mut self, on: bool) {
        self.captions = on;
    }

    pub fn captions(&self) -> bool {
        self.captions
    }

    /// Shows one clip's alpha matte (opaque grey: its crop, masks, key and opacity) instead of
    /// its picture, on the monitor (`None`: off). Exports never draw it.
    pub fn set_matte_view(&mut self, clip: Option<splice_model::ClipId>) {
        self.matte_view = clip;
    }

    /// Draws the monitor ([`Engine::render`]) from pictures halved `times` times (1: half the
    /// width and height, 2: a quarter), decoded so where that saves work, with nested sequences
    /// drawn at the same fraction. Everything stays where it is; only the sharpness changes.
    /// [`Strictness::Export`] frames (exports, stills) are always drawn from whole pictures.
    pub fn set_reduce(&mut self, times: u8) {
        self.reduce = times.min(splice_media::reduce::MAX_HALVINGS);
    }

    /// Camera RAW clips are read no further once `cancel` is set (the project was closed): the frame
    /// ends with [`EngineError::Cancelled`].
    pub fn stop_raw_on(&mut self, cancel: Arc<std::sync::atomic::AtomicBool>) {
        self.raw.cancel = Some(cancel);
    }

    /// The halvings in force for a frame drawn as `strict`.
    pub(crate) fn reduce_for(&self, strict: Strictness) -> u8 {
        if strict == Strictness::Export { 0 } else { self.reduce }
    }

    /// Shows what one secondary correction of a clip selects (the rest of its picture grey), on
    /// the monitor (`None`: off). Exports never draw it.
    pub fn set_selection_view(&mut self, of: Option<(splice_model::ClipId, u8)>) {
        self.selection_view = of;
    }

    /// The secondary of a clip whose selection is drawn now.
    fn selection_shown(&self, clip: &splice_model::ClipId) -> Option<u8> {
        let shown = self.selection_view.as_ref().filter(|_| self.drawing == Strictness::Monitor);
        shown.filter(|(c, _)| c == clip).map(|(_, id)| *id)
    }

    pub fn options(&self) -> &EngineOptions {
        &self.options
    }

    /// Draws gaps (and everything under the lowest layer) transparent instead of opaque black:
    /// exports with alpha (ProRes 4444, FFV1 with alpha) store the straight colour and the alpha.
    pub fn transparent_background(&self) -> bool {
        self.compositor.settings.background[3] == 0.0
    }

    pub fn set_transparent_background(&mut self, transparent: bool) {
        self.compositor.settings.background = if transparent { [0.0; 4] } else { [0.0, 0.0, 0.0, 1.0] };
    }

    /// Renders an HDR program (PQ or HLG in BT.2020, every layer brought into it with
    /// 203 cd/m² as reference white, as the reference's HDR masters are made), or with `None`
    /// SDR BT.709 again (HDR sources tone mapped). The export sets this for the frames it
    /// writes; HDR programs blend on the signal.
    pub fn set_program(&mut self, program: Option<crate::colour::Program>) -> Result<()> {
        if program.is_some() && self.options.blend != BlendSpace::Signal {
            return Err(EngineError::Plan("HDR exports blend on the signal (use --blend signal)".into()));
        }
        let s = &mut self.compositor.settings;
        match program {
            Some(p) => {
                s.target_primaries = splice_media::Primaries::Bt2020;
                s.signal = p.signal;
            }
            None => {
                s.target_primaries = splice_media::Primaries::Bt709;
                s.signal = splice_render::SignalCurve::Sdr;
            }
        }
        if self.program != program {
            self.chains.clear();
        }
        self.program = program;
        Ok(())
    }

    pub fn program(&self) -> Option<crate::colour::Program> {
        self.program
    }

    /// The colour a source's first picture carries (tags, and what was guessed), as decoded.
    pub fn source_colour(&mut self, path: &Path) -> Result<ColorInfo> {
        let (frame, _, _) = self.source_frame(path, Time::ZERO, Pick::First, 0)?;
        Ok(frame.color)
    }

    /// The file a media item plays.
    pub fn resolve(&self, media: &splice_model::schema::Media) -> Option<PathBuf> {
        match &self.options.resolver {
            Some(r) => r(media),
            None => resolve_media(media, self.options.media_root.as_deref()),
        }
    }

    /// Starts an engine frame: files are stamped again (once each) in it.
    pub(crate) fn begin_frame(&mut self) {
        self.compositor.begin_frame();
        self.frame.set(self.frame.get() + 1);
        self.denoise.tick(self.frame.get());
        if self.stamps.borrow().len() > 4096 {
            self.stamps.borrow_mut().clear();
        }
    }

    /// A file's stamp (`splice_raw::sequence::stamp`), taken at most once per engine frame;
    /// `None` when it cannot be read (counted as changed).
    pub(crate) fn stamp_of(&self, path: &Path) -> Option<splice_raw::sequence::Stamp> {
        let frame = self.frame.get();
        if let Some(&(f, s)) = self.stamps.borrow().get(path)
            && f == frame
        {
            return s;
        }
        let s = splice_raw::sequence::stamp(path);
        self.stamps.borrow_mut().insert(path.to_path_buf(), (frame, s));
        s
    }

    /// Closes decoders and drops cached frames (after media changed on disk, or to free memory).
    pub fn release(&mut self) {
        self.sources.clear();
        self.scratch.clear();
        self.nest_scratch.clear();
        self.passage_scratch.clear();
        self.nests.entries.clear();
        self.black = None;
        self.solids.clear();
        self.gpu_frames.clear();
        self.denoise.clear();
        self.titles.kept.clear();
        self.titles.rolls.clear();
        self.prefetched.clear();
        self.unopened.clear();
        self.chains.clear();
        self.ahead.clear();
        self.compositor.release_colour();
        self.stab.clear();
        self.stab_ready.clear();
        self.prints.clear();
        self.mapped = Default::default();
        self.cache.clear();
        self.pool.clear_idle();
        self.raw.release();
    }

    fn scratch(&mut self, gpu: &Gpu, w: u32, h: u32) -> Result<[wgpu::Texture; 2]> {
        scratch_in(&mut self.scratch, MAX_TARGET_SIZES, gpu, w, h)
    }

    /// A layer's uploaded picture for the multicam viewer (monitor rules).
    pub(crate) fn picture_for(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        plan: &FramePlan,
        layer: &LayerPlan,
        report: &mut FrameReport,
    ) -> Result<Option<Arc<GpuFrame>>> {
        Ok(self.picture(gpu, seq, plan, layer, Strictness::Monitor, report)?.map(|p| p.frame))
    }

    /// An opaque frame of one colour (R'G'B'A, kept for reuse).
    pub(crate) fn solid_frame(&mut self, gpu: &Gpu, rgba: [u8; 4]) -> Result<Arc<GpuFrame>> {
        if let Some(f) = self.solids.get(&rgba) {
            return Ok(f.clone());
        }
        let f = Arc::new(self.uploader.upload(gpu, &solid(2, 2, rgba))?);
        self.solids.insert(rgba, f.clone());
        Ok(f)
    }

    pub(crate) fn compositor_mut(&mut self) -> &mut Compositor {
        &mut self.compositor
    }

    /// The engine's working texture of a size.
    pub(crate) fn working_texture(&mut self, gpu: &Gpu, w: u32, h: u32) -> Result<wgpu::Texture> {
        Ok(self.scratch(gpu, w, h)?[0].clone())
    }

    /// Whether a frame waits for the graphics processor's programs that are not made yet (the
    /// default: an export, a tool). If not (a monitor), drawing it gives [`EngineError::Preparing`]
    /// at once while they are made elsewhere, and [`Engine::can_go_on`] says when to draw it again.
    pub fn set_waits(&mut self, waits: bool) {
        self.compositor.set_waits(waits);
        self.denoise.set_waits(waits);
    }

    /// For a monitor: a flag that says, while a maker's RAW program is at work on a frame, that its
    /// settings are not those wanted any more. The program is ended and the frame is
    /// [`EngineError::Cancelled`].
    pub fn set_outdated(&mut self, flag: Arc<std::sync::atomic::AtomicBool>) {
        self.raw.outdated = Some(flag);
    }

    /// How many uploaded frames are kept for reuse, and the graphics memory they take.
    pub fn gpu_frames_kept(&self) -> (usize, u64) {
        (self.gpu_frames.len(), self.gpu_frames.bytes())
    }

    /// Whether what the last frame lacked ([`EngineError::Preparing`]) is made.
    pub fn can_go_on(&self, gpu: &Gpu) -> bool {
        self.compositor.can_go_on(gpu) && self.denoise.can_go_on(gpu)
    }

    /// A picture begins: nothing is missing in it.
    pub(crate) fn start_over(&mut self) {
        self.compositor.start_over();
        self.denoise.start_over();
    }

    /// Whether anything was missing for what was drawn since then.
    fn unfinished(&self) -> bool {
        self.compositor.unfinished() || self.denoise.unfinished()
    }

    /// Whether one of the graphics processor's programs could not be made since this was asked last:
    /// a frame drawn again after [`splice_render::PAUSE`] has them tried again.
    pub fn take_refused(&mut self) -> bool {
        // (Both are asked.)
        self.compositor.take_refused() | self.denoise.take_refused()
    }

    /// The decoded pictures held (cached, and queued by playback) and the decoders open.
    pub fn decoding_stats(&self) -> (splice_media::CacheStats, splice_media::PoolStats) {
        (self.cache.stats(), self.pool.stats())
    }

    /// Nested-sequence frames found in the cache and drawn (diagnostics and tests).
    pub fn nest_cache_stats(&self) -> (u64, u64) {
        (self.nests.hits, self.nests.misses)
    }

    /// Titles rasterised so far (diagnostics and tests): moving or fading one draws it no more.
    pub fn titles_drawn(&self) -> u64 {
        self.titles.drawn
    }

    /// Renders `time` of a sequence into `target`, an `Rgba16Float` texture made by the caller
    /// on the engine's device (render attachment and texture binding usage; any size: the
    /// sequence is fitted into it). `target` receives premultiplied **linear light**, as
    /// `splice-render`'s presenter expects. Returns without waiting for the GPU.
    pub fn render(
        &mut self,
        gpu: &Gpu,
        project: &Project,
        sequence: &SequenceId,
        time: Time,
        target: &wgpu::Texture,
    ) -> Result<FrameReport> {
        if target.format() != TARGET_FORMAT {
            return Err(EngineError::Plan(format!("the target must be {TARGET_FORMAT:?}")));
        }
        let seq = plan::sequence(project, sequence)?;
        let frame = seq.frame_rate.frame_floor(time);
        let (w, h) = (target.width(), target.height());
        match self.options.blend {
            BlendSpace::Linear => {
                // Blend modes copy the target under a layer: a caller's texture without copy
                // usage is drawn into a working texture first.
                let direct = target.usage().contains(wgpu::TextureUsages::COPY_SRC);
                let into = if direct { target.clone() } else { self.scratch(gpu, w, h)?[0].clone() };
                let (report, result) = self.render_frame_into(gpu, seq, frame, Strictness::Monitor, &into)?;
                if result != *target {
                    self.canvas.copy(gpu, target, &result)?;
                }
                Ok(report)
            }
            BlendSpace::Signal => {
                let [work, _] = self.scratch(gpu, w, h)?;
                let (report, result) = self.render_frame_into(gpu, seq, frame, Strictness::Monitor, &work)?;
                self.canvas.to_linear(gpu, &result, target, self.monitor_encoding())?;
                Ok(report)
            }
        }
    }

    /// How signal is turned into the linear light a monitor is given ([`EngineOptions::monitor`]).
    pub(crate) fn monitor_encoding(&self) -> Encoding {
        match self.options.monitor {
            crate::MonitorLight::Scene => Encoding::Signal,
            crate::MonitorLight::Display => Encoding::SignalDisplay,
        }
    }

    /// Renders timeline frame `frame` of `seq` (the sequence's project) at `w`×`h` into the
    /// engine's working texture and returns it with what it holds (premultiplied signal or
    /// linear light, per [`EngineOptions::blend`]). The export and still output use this.
    pub fn render_frame(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        frame: i64,
        w: u32,
        h: u32,
        strict: Strictness,
    ) -> Result<(wgpu::Texture, Encoding, FrameReport)> {
        let [work, _] = self.scratch(gpu, w, h)?;
        let (report, work) = self.render_frame_into(gpu, seq, frame, strict, &work)?;
        let encoding = match self.options.blend {
            BlendSpace::Linear => Encoding::Linear,
            BlendSpace::Signal => Encoding::Signal,
        };
        Ok((work, encoding, report))
    }

    /// Converts a composite into integer planes (exports).
    pub fn planes(
        &mut self,
        gpu: &Gpu,
        texture: &wgpu::Texture,
        encoding: Encoding,
        color: splice_media::encode::OutputColor,
        format: splice_render::PlaneFormat,
    ) -> Result<splice_render::Planes> {
        Ok(self.canvas.to_planes(gpu, texture, encoding, color.matrix, color.range, format)?)
    }

    /// As [`Engine::planes`], without waiting (see `splice_render::Canvas::to_planes_submit`).
    pub fn planes_submit(
        &mut self,
        gpu: &Gpu,
        texture: &wgpu::Texture,
        encoding: Encoding,
        color: splice_media::encode::OutputColor,
        format: splice_render::PlaneFormat,
    ) -> Result<splice_render::PendingPlanes> {
        Ok(self.canvas.to_planes_submit(gpu, texture, encoding, color.matrix, color.range, format)?)
    }

    /// Waveform, parade, vectorscope and histograms of a composite, computed on the GPU from
    /// its signal (what the export writes), for the app's scopes. `texture` is a monitor target
    /// ([`Engine::render`]: `Encoding::Linear`) or [`Engine::render_frame`]'s result with its
    /// encoding. Waits for the GPU.
    pub fn scopes(
        &mut self,
        gpu: &Gpu,
        texture: &wgpu::Texture,
        encoding: Encoding,
        settings: splice_render::ScopeSettings,
    ) -> Result<splice_render::ScopeData> {
        let scopes = self.scopes.get_or_insert_with(|| splice_render::Scopes::new(gpu));
        Ok(scopes.measure(gpu, texture, encoding, settings)?)
    }

    /// Converts a composite into premultiplied linear light in `dst`.
    pub fn to_linear(&self, gpu: &Gpu, src: &wgpu::Texture, dst: &wgpu::Texture, encoding: Encoding) -> Result<()> {
        self.canvas.to_linear(gpu, src, dst, encoding)?;
        Ok(())
    }

    pub(crate) fn note(&mut self, notices: &[Notice]) {
        for n in notices {
            if self.warned.insert(n.clone()) {
                log::warn!("{n}");
            }
        }
    }

    /// Renders into `target` or the engine's other working texture; returns the one holding
    /// the frame.
    pub(crate) fn render_frame_into(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        frame: i64,
        strict: Strictness,
        target: &wgpu::Texture,
    ) -> Result<(FrameReport, wgpu::Texture)> {
        let t0 = Instant::now();
        if !self.in_session {
            self.begin_frame();
        }
        self.start_over();
        self.drawing = strict;
        let mut plan = plan::plan_frame(seq, frame, strict)?;
        // (A clip's matte or selection is looked at without them; an export never has one.)
        let looked_at =
            self.matte_view.is_some() || self.selection_view.is_some() || self.denoise.look_at(&mut plan, strict);
        if self.captions && (!looked_at || strict == Strictness::Export) {
            plan.ops.extend(crate::captions::layers(seq, plan.time).map(Op::Layer));
        }
        let mut report = FrameReport { frame, ..Default::default() };
        self.go_along(seq, &mut plan, &mut report)?;
        report.timings.plan_ms = t0.elapsed().as_secs_f64() * 1e3;
        self.note(&plan.notices);
        report.notices.splice(0..0, plan.notices.iter().cloned());
        // Fetch and upload every layer's picture first (nested sequences are drawn here, into
        // their own textures, before this frame's composite starts).
        let mut pictures: Vec<Option<Picture>> = Vec::new();
        for layer in plan.layers() {
            let p = self.picture(gpu, seq, &plan, layer, strict, &mut report)?;
            let p = self.cleaned(gpu, layer, p, &mut report)?;
            pictures.push(p);
        }
        report.layers = pictures.iter().filter(|p| p.is_some()).count();
        let t2 = Instant::now();
        let [_, spare] = self.scratch(gpu, target.width(), target.height())?;
        let result = self.draw(gpu, seq, &plan, &pictures, target, spare, &mut report)?;
        report.timings.composite_ms = t2.elapsed().as_secs_f64() * 1e3;
        self.finished()?;
        Ok((report, result))
    }

    /// An error if anything is missing in what was drawn.
    pub(crate) fn finished(&self) -> Result<()> {
        if self.unfinished() { Err(EngineError::Preparing) } else { Ok(()) }
    }

    /// A nested sequence's frame (`plan`, of the nest held by `media` in `seq`) drawn at the
    /// nest's size and turned into a frame the parent composites like a source; from the nest
    /// cache when the same plan was drawn before.
    #[allow(clippy::too_many_arguments)]
    fn nested_picture(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        layer: &LayerPlan,
        media: &splice_model::MediaId,
        plan: &FramePlan,
        strict: Strictness,
        report: &mut FrameReport,
    ) -> Result<Option<Picture>> {
        let m = seq.media_by_id(media).ok_or_else(|| EngineError::Plan(format!("missing media {media:?}")))?;
        let child = m
            .nested_project
            .as_deref()
            .ok_or_else(|| EngineError::Plan(format!("media {media:?} holds no nested sequence")))?;
        let prefix = |sources: &[(String, String, u64)]| {
            sources.iter().map(|(c, f, n)| (format!("{}/{c}", layer.clip), f.clone(), *n)).collect::<Vec<_>>()
        };
        let resolver = self.options.resolver.clone();
        let root = self.options.media_root.clone();
        let resolve = move |m: &splice_model::schema::Media| match &resolver {
            Some(r) => r(m),
            None => resolve_media(m, root.as_deref()),
        };
        let mut raw = Vec::new();
        self.raw_identities(child, plan, strict, &mut raw)?;
        let stabilizer = self.stabilizer.clone();
        let loaded = &self.stab_ready;
        let ready = |id: &str| loaded.contains(id) || stabilizer.as_ref().is_some_and(|s| s.finished(id));
        let unstamped = std::cell::Cell::new(false);
        let mut key = nest_key(
            child,
            plan,
            self.options.blend,
            self.transparent_background(),
            self.program,
            &resolve,
            &raw,
            &|p: &Path| self.stamp_of(p),
            &unstamped,
        );
        {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            key.hash(&mut h);
            stabilised_layers(plan, &mut |id| ready(id).hash(&mut h));
            crate::maps::inside_of(plan, &mut |id| self.maps.as_ref().and_then(|m| m.state(id)).hash(&mut h));
            // What the monitor draws and the export does not: smaller pictures, the matte and
            // selection views, and a stabilised clip drawn as shot (with a notice) where the
            // export refuses.
            let monitor = self.drawing == Strictness::Monitor;
            let views = monitor.then_some((&self.matte_view, &self.selection_view));
            format!("{:?}|{:?}|{views:?}", self.drawing, self.reduce_for(strict)).hash(&mut h);
            // (While it plays, noise is reduced otherwise: `crate::denoise`.)
            (self.quick_denoise() && crate::denoise::inside(plan)).then_some(self.denoise.live).hash(&mut h);
            key = h.finish();
        }
        // The export checks every stabilisation it draws (the analysis may have gone or its file
        // changed since the nest frame was drawn): a stabilised nest is drawn again, not reused.
        let mut stabilised = false;
        stabilised_layers(plan, &mut |_| stabilised = true);
        crate::maps::inside_of(plan, &mut |_| stabilised = true);
        let cacheable = !(stabilised && self.drawing == Strictness::Export) && !unstamped.get() && !self.standing_in;
        if let Some(hit) = if cacheable { self.nests.get(key) } else { None } {
            report.sources.extend(prefix(&hit.sources));
            // The draw's notices again, on the clip showing it now.
            for n in &hit.notices {
                report.notices.push(crate::nest::from_nest(n, m, &layer.clip));
            }
            return Ok(Some(Picture { key: Some((SourceId(key), 0)), ..Picture::at(hit.frame) }));
        }
        let mut sub = FrameReport { frame: plan.frame, ..Default::default() };
        let failures = self.raw.failures;
        let mut plan = plan.clone();
        self.go_along(child, &mut plan, &mut sub)?;
        let plan = &plan;
        let mut pictures: Vec<Option<Picture>> = Vec::new();
        for l in plan.layers() {
            let p = self.picture(gpu, child, plan, l, strict, &mut sub)?;
            let p = self.cleaned(gpu, l, p, &mut sub)?;
            pictures.push(p);
        }
        let t = Instant::now();
        let by = 1 << self.reduce_for(strict);
        let (nw, nh) = (plan.width.div_ceil(by), plan.height.div_ceil(by));
        let [work, spare] = scratch_in(&mut self.nest_scratch, MAX_NEST_SIZES, gpu, nw, nh)?;
        // The child's layers are drawn with the child's own clips (grades, LUTs, blend modes,
        // adjustment layers), exactly as at the top level.
        let result = self.draw(gpu, child, plan, &pictures, &work, spare, &mut sub)?;
        let encoding = match self.options.blend {
            BlendSpace::Linear => Encoding::Linear,
            BlendSpace::Signal => Encoding::Signal,
        };
        // In an HDR master the nest holds the programme's PQ or HLG signal in BT.2020.
        let mut frame = match self.program {
            Some(p) => {
                let transfer = match p.signal {
                    splice_render::SignalCurve::Hlg => splice_media::Transfer::Hlg,
                    _ => splice_media::Transfer::Pq,
                };
                self.canvas.to_frame_in(gpu, &result, encoding, splice_media::Primaries::Bt2020, transfer)?
            }
            None => self.canvas.to_frame(gpu, &result, encoding)?,
        };
        frame.full = (plan.width, plan.height);
        let frame = Arc::new(frame);
        sub.timings.composite_ms += t.elapsed().as_secs_f64() * 1e3;
        // What the nest's own drawing could not do (an offline file, a font) is reported on the
        // parent clip; what its plan could not draw is already in the parent plan's notices.
        for n in &sub.notices {
            let n = crate::nest::from_nest(n, m, &layer.clip);
            self.note(std::slice::from_ref(&n));
            report.notices.push(n);
        }
        report.timings.decode_ms += sub.timings.decode_ms;
        report.timings.upload_ms += sub.timings.upload_ms;
        report.timings.composite_ms += sub.timings.composite_ms;
        report.dissolves += sub.dissolves;
        report.sources.extend(prefix(&sub.sources));
        // (A title drawn before the fonts were read is drawn again, and so are a RAW clip that could not
        // be read and one whose noise could not be reduced: it may be the next time.)
        let failed = self.raw.failures != failures || self.denoise.failed;
        let whole = cacheable && !crate::title::waiting(&sub.notices) && !self.unfinished() && !failed;
        if whole {
            self.nests.put(key, NestEntry { frame: frame.clone(), sources: sub.sources, notices: sub.notices });
        }
        Ok(Some(Picture { key: whole.then_some((SourceId(key), 0)), ..Picture::at(frame) }))
    }

    /// Draws a plan into `target` (or, after a dissolve, into the engine's other working
    /// texture: no copy back) and returns the texture that holds the frame.
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        plan: &FramePlan,
        pictures: &[Option<Picture>],
        target: &wgpu::Texture,
        spare: wgpu::Texture,
        report: &mut FrameReport,
    ) -> Result<wgpu::Texture> {
        let (ow, oh) = (target.width(), target.height());
        let mut next = 0usize;
        let mut take = || {
            let p = pictures.get(next).cloned().flatten();
            next += 1;
            p
        };
        let (mut cur, mut other) = (target.clone(), spare);
        let mut cleared = false;
        let mut pending: Vec<(LayerPlan, Picture)> = Vec::new();
        for op in &plan.ops {
            match op {
                Op::Layer(l) => {
                    if let Some(p) = take() {
                        pending.push((l.clone(), p));
                    }
                }
                Op::Dissolve { outgoing, incoming, progress, sweep, passage, step } => {
                    let o = outgoing.as_ref().and_then(|l| take().map(|p| (l.clone(), p)));
                    let i = incoming.as_ref().and_then(|l| take().map(|p| (l.clone(), p)));
                    let map = passage.as_ref().and_then(|p| p.map.as_ref());
                    let map = map.and_then(|l| take().map(|p| (l.clone(), p)));
                    if let Some(passage) = passage.as_ref().filter(|p| p.alone()) {
                        self.flush(gpu, seq, plan, &cur, &mut pending, &mut cleared, ow, oh, report)?;
                        if !cleared {
                            self.compositor.compose(gpu, &cur, &[])?;
                            cleared = true;
                        }
                        self.pass_alone(gpu, seq, plan, passage, [o, i], (*progress, *step), [&cur, &other], report)?;
                        report.dissolves += 1;
                        continue;
                    }
                    // B = below + incoming (in `other`), A = below + outgoing (in `cur`). With
                    // nothing below, both start from the background and nothing is copied.
                    let below = cleared || !pending.is_empty();
                    if below {
                        self.flush(gpu, seq, plan, &cur, &mut pending, &mut cleared, ow, oh, report)?;
                        self.canvas.copy(gpu, &other, &cur)?;
                    }
                    let (mut a, mut b): (Vec<_>, Vec<_>) = (o.into_iter().collect(), i.into_iter().collect());
                    let (mut ca, mut cb) = (below, below);
                    self.flush(gpu, seq, plan, &cur, &mut a, &mut ca, ow, oh, report)?;
                    self.flush(gpu, seq, plan, &other, &mut b, &mut cb, ow, oh, report)?;
                    if let Some(passage) = passage {
                        self.pass(gpu, seq, plan, passage, map, *progress, [&cur, &other], report)?;
                    } else if let Some(sweep) = sweep {
                        let frame = (plan.width, plan.height);
                        let edge = sweep.edge(*progress, frame, &output_map(frame.0, frame.1, ow, oh));
                        self.canvas.sweep(gpu, &cur, &other, &edge)?;
                    } else {
                        self.canvas.mix(gpu, &other, &cur, 1.0 - progress)?;
                        std::mem::swap(&mut cur, &mut other);
                    }
                    cleared = true;
                    report.dissolves += 1;
                }
            }
        }
        self.flush(gpu, seq, plan, &cur, &mut pending, &mut cleared, ow, oh, report)?;
        if !cleared {
            self.compositor.compose(gpu, &cur, &[])?;
        }
        Ok(cur)
    }

    /// Where the frame lies on an output, and what the composites hold.
    fn lies(&self, plan: &FramePlan, ow: u32, oh: u32) -> splice_render::passage::Lies {
        let (w, h) = (plan.width, plan.height);
        let out = output_map(w, h, ow, oh);
        let ((x0, y0), (x1, y1)) = (out.apply(0.0, 0.0), out.apply(f64::from(w), f64::from(h)));
        splice_render::passage::Lies::new([x0, y0, x1 - x0, y1 - y0], &self.compositor.settings)
    }

    /// Turns `cur` (what is below and the outgoing side) into `other` (that and the incoming one) as
    /// a transition says, in `cur`.
    #[allow(clippy::too_many_arguments)]
    fn pass(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        plan: &FramePlan,
        passage: &crate::passage::Passage,
        map: Option<(LayerPlan, Picture)>,
        progress: f64,
        [cur, other]: [&wgpu::Texture; 2],
        report: &mut FrameReport,
    ) -> Result<()> {
        use crate::passage::Kind;
        let (ow, oh) = (cur.width(), cur.height());
        let [out, drawn] = scratch_in(&mut self.passage_scratch, MAX_NEST_SIZES, gpu, ow, oh)?;
        let lies = self.lies(plan, ow, oh);
        match &passage.kind {
            Kind::Edge(e) => {
                let by_map = passage.map.is_some();
                if let Some((mut l, p)) = map {
                    // Over the whole frame, cut off where its shape is another.
                    let par = crate::follow::par(p.frame.sample_aspect_ratio.map(|r| r.to_f64()));
                    let own = f64::from(p.frame.full.0) * par / f64::from(p.frame.full.1.max(1));
                    let of = f64::from(plan.width) / f64::from(plan.height.max(1));
                    // (And a little over: a scaled picture's size is rounded down.)
                    l.transform.scale = (own / of).max(of / own) * 1.01;
                    let mut one = vec![(l, p)];
                    // (Its codes are what is meant, also where the sides are mixed as light.)
                    let was = std::mem::replace(&mut self.compositor.settings.blend_space, BlendSpace::Signal);
                    let made = self.flush(gpu, seq, plan, &drawn, &mut one, &mut false, ow, oh, report);
                    self.compositor.settings.blend_space = was;
                    made?;
                } else if by_map {
                    // (Its picture could not be read: the notice says so.)
                    self.canvas.mix(gpu, cur, other, progress)?;
                    return Ok(());
                }
                self.canvas.field(gpu, &out, [cur, other], by_map.then_some(&drawn), e, &lies)?;
            }
            Kind::Light(m) => self.canvas.light_mix(gpu, &out, [cur, other], m, &lies)?,
            _ => return Ok(()),
        }
        self.canvas.copy(gpu, cur, &out)?;
        Ok(())
    }

    /// Draws a transition that moves or smears its two sides over what is in `cur`.
    #[allow(clippy::too_many_arguments)]
    fn pass_alone(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        plan: &FramePlan,
        passage: &crate::passage::Passage,
        sides: [Option<(LayerPlan, Picture)>; 2],
        (progress, step): (f64, f64),
        [cur, other]: [&wgpu::Texture; 2],
        report: &mut FrameReport,
    ) -> Result<()> {
        let (ow, oh) = (cur.width(), cur.height());
        let aspect = f64::from(plan.width) / f64::from(plan.height.max(1));
        let Some(how) = crate::passage::smears(&passage.kind, progress, step, aspect) else { return Ok(()) };
        let [sum, alone] = scratch_in(&mut self.passage_scratch, MAX_NEST_SIZES, gpu, ow, oh)?;
        let lies = self.lies(plan, ow, oh);
        let mut begun = false;
        for (side, steps) in sides.into_iter().zip(how) {
            let Some(side) = side else { continue };
            // By itself, on nothing.
            let was = std::mem::replace(&mut self.compositor.settings.background, [0.0; 4]);
            let drawn = self.flush(gpu, seq, plan, &alone, &mut vec![side], &mut false, ow, oh, report);
            self.compositor.settings.background = was;
            drawn?;
            let mut src = &alone;
            if let [first, _] = steps[..] {
                self.canvas.smear(gpu, other, src, &first, false, &lies)?;
                src = other;
            }
            if let Some(last) = steps.last() {
                self.canvas.smear(gpu, &sum, src, last, begun, &lies)?;
                begun = true;
            }
        }
        if begun {
            self.canvas.over(gpu, cur, &sum, &lies)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn flush(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        plan: &FramePlan,
        target: &wgpu::Texture,
        pending: &mut Vec<(LayerPlan, Picture)>,
        cleared: &mut bool,
        ow: u32,
        oh: u32,
        report: &mut FrameReport,
    ) -> Result<()> {
        if pending.is_empty() && *cleared {
            return Ok(());
        }
        // An adjustment layer grades what is drawn below it: the layers before it are drawn
        // first, then the target is graded in place.
        if let Some(i) = pending.iter().position(|(l, _)| l.content == Content::Adjustment) {
            let mut rest = pending.split_off(i + 1);
            let (mut adj, frame) = pending.pop().expect("found");
            self.flush(gpu, seq, plan, target, pending, cleared, ow, oh, report)?;
            if !*cleared {
                self.compositor.compose(gpu, target, &[])?;
                *cleared = true;
            }
            let mut masks: Vec<_> =
                adj.fx.iter().flat_map(|f| f.masks.iter().map(crate::effects::render_mask)).collect();
            let tracks = follow_on_frame(plan, &mut adj, &mut masks);
            // Its window is in frame coordinates, whatever its transform.
            report.placed.push(Placement {
                clip: adj.clip.clone(),
                picture: (plan.width, plan.height),
                to_output: output_map(plan.width, plan.height, ow, oh),
                output: (ow, oh),
                aspect: f64::from(plan.width) / f64::from(plan.height.max(1)),
                ink: [0.0, 0.0, f64::from(plan.width), f64::from(plan.height)],
                lens: None,
                steadied: None,
                tracks,
                went: None,
                through: None,
                lies: splice_render::Affine::scale(f64::from(ow), f64::from(oh)),
                scene: None,
            });
            // Its crop and masks are a window in frame coordinates (a power window).
            let mut fx = splice_render::LayerFx { masks, ..Default::default() };
            // (It has no picture of its own: one made from the picture selects nothing.)
            self.mapped(seq, &mut adj, &frame, Some(&mut fx), report)?;
            let colour = self.colour(seq, &adj, &frame.frame)?;
            if adj.opacity > 0.0 && (colour.is_some() || adj.is_finished()) {
                let windowed = adj.adjusts_in_a_window(colour.as_ref());
                let window = windowed.then(|| splice_render::AdjustWindow {
                    crop: adj.crop.map(|c| [c.left, c.right, c.top, c.bottom, c.feather]),
                    masks: fx.masks,
                    to_frame: output_map(plan.width, plan.height, ow, oh)
                        .inverse()
                        .unwrap_or(splice_render::Affine::IDENTITY),
                    frame: (plan.width, plan.height),
                });
                let opacity = adj.opacity as f32;
                if let (Some(w), true) = (&window, adj.is_finished()) {
                    let finish = self.finish(seq, &adj, &frame, plan.height)?.unwrap_or_default();
                    self.compositor.adjust_finished(gpu, target, colour.as_ref(), opacity, w, &finish)?;
                } else if let Some(colour) = &colour {
                    self.compositor.adjust_in(gpu, target, colour, opacity, window.as_ref())?;
                }
            }
            self.flush(gpu, seq, plan, target, &mut rest, cleared, ow, oh, report)?;
            pending.clear();
            return Ok(());
        }
        let mut colours = Vec::with_capacity(pending.len());
        let mut finishes = Vec::with_capacity(pending.len());
        let mut fxs = Vec::with_capacity(pending.len());
        let mut tracks = Vec::with_capacity(pending.len());
        for (l, p) in pending.iter_mut() {
            let mut fx = self.layer_fx(seq, l, p, report)?;
            let mut moved = self.follow(seq, l, p, fx.as_mut(), report)?;
            moved.extend(self.follow_masks(plan, l, p, fx.as_mut()));
            tracks.push(moved);
            self.mapped(seq, l, p, fx.as_mut(), report)?;
            let (l, p) = (&*l, &*p);
            let mut colour = self.colour(seq, l, &p.frame)?;
            let mut finish = self.finish(seq, l, p, plan.height)?;
            let selections = finish.as_mut().and_then(|f| f.selections.as_mut());
            for c in colour.iter_mut().chain(selections).filter(|_| p.rolls) {
                // Its windows are placed on the frame, as its masks are.
                let list = c.secondaries.as_mut().map(|s| &mut Arc::make_mut(s).list);
                let windows = list.into_iter().flatten().filter_map(|s| s.window.as_mut());
                windows.for_each(|m| mask_on(m, p, plan.width, plan.height));
            }
            colours.push(colour);
            finishes.push(finish);
            if let (Some(fx), true) = (&mut fx, p.rolls) {
                // Its masks are placed on the frame, not on the part of the text that is drawn.
                fx.masks.iter_mut().for_each(|m| mask_on(m, p, plan.width, plan.height));
            }
            fxs.push(fx);
        }
        let layers: Vec<Layer<'_>> = pending
            .iter()
            .zip(colours)
            .zip(fxs)
            .zip(finishes)
            .map(|((((l, p), colour), fx), finish)| Layer { colour, fx, finish, ..self.layer(plan, l, p, ow, oh) })
            .collect();
        for (((l, p), layer), tracks) in pending.iter().zip(&layers).zip(tracks) {
            let (fw, fh) = (f64::from(plan.width), f64::from(plan.height));
            // (The picture as it is in the file, whatever size it was decoded at.)
            let picture = layer.frame.full;
            let (w, h) = (f64::from(picture.0), f64::from(picture.1));
            let par = layer.frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
            let place = match p.title {
                // A title's picture is the frame its text is laid out in, whatever was rasterised.
                Some((_, ink)) => Placement {
                    clip: l.clip.clone(),
                    picture: (plan.width, plan.height),
                    to_output: title_affine(plan.width, plan.height, &l.transform).then(output_map(
                        plan.width,
                        plan.height,
                        ow,
                        oh,
                    )),
                    output: (ow, oh),
                    aspect: fw / fh.max(1.0),
                    ink,
                    lens: None,
                    steadied: None,
                    tracks,
                    went: l.went(),
                    through: layer.through,
                    lies: self.picture_lies(plan, l, p, ow, oh),
                    scene: self.scene_of(plan, l, ow, oh),
                },
                None => Placement {
                    clip: l.clip.clone(),
                    picture,
                    to_output: from_full(layer.frame).then(layer.transform),
                    output: (ow, oh),
                    aspect: w * par / h.max(1.0),
                    ink: [0.0, 0.0, w, h],
                    lens: l.finish.as_ref().and_then(|f| f.lens),
                    steadied: layer.fx.as_ref().and_then(|f| f.stabilised).map(|s| {
                        let whole = from_full(layer.frame).then(s.inner).then(to_full(layer.frame));
                        let scale = splice_render::Affine::scale;
                        scale(w, h).then(whole).then(scale(1.0 / w, 1.0 / h))
                    }),
                    tracks,
                    went: l.went(),
                    through: layer.through,
                    lies: self.picture_lies(plan, l, p, ow, oh),
                    scene: self.scene_of(plan, l, ow, oh),
                },
            };
            report.placed.push(place);
        }
        if *cleared {
            self.compositor.compose_over(gpu, target, &layers)?;
        } else {
            self.compositor.compose(gpu, target, &layers)?;
            *cleared = true;
        }
        drop(layers);
        pending.clear();
        Ok(())
    }

    /// The scene a layer stands in, as its flat frame is seen on the output.
    fn scene_of(&self, plan: &FramePlan, l: &LayerPlan, ow: u32, oh: u32) -> Option<splice_render::Through> {
        let (w, h) = (plan.width, plan.height);
        let (s, out) = (l.scene.as_ref()?, output_map(w, h, ow, oh));
        let through = s.now.through((w, h), &out)?;
        Some(if s.shift == [0.0; 2] {
            through
        } else {
            crate::scene::then(&through, &crate::sweep::moved(s.shift, (w, h), &out))
        })
    }

    /// How finely the text of a title is to be drawn: finer than its own size asks for where it is seen
    /// larger, in a scene or by its corners. (In the same steps, and no finer than those go.)
    fn detail(&self, plan: &FramePlan, l: &LayerPlan, own: u8) -> u8 {
        let (w, h) = (plan.width, plan.height);
        let placed = title_affine(w, h, &l.transform);
        let mut through = self.scene_of(plan, l, w, h);
        if let Some(pin) = &l.pin {
            let lies = splice_render::Affine::scale(f64::from(w), f64::from(h)).then(placed);
            through = Some(crate::scene::pinned(through, pin, &lies, 0.0));
        }
        let Some(through) = through else { return own };
        let large = through.grows((w, h)) * (placed.a * placed.e - placed.b * placed.d).abs().sqrt();
        own.max(match large {
            s if s > 2.02 => 4,
            s if s > 1.02 => 2,
            _ => 1,
        })
    }

    /// Where a layer lies flat on the output, from the fractions of its picture as it is seen (a
    /// title's is the frame), before its corners are pinned and the scene it stands in.
    fn picture_lies(
        &self,
        plan: &FramePlan,
        l: &LayerPlan,
        picture: &Picture,
        ow: u32,
        oh: u32,
    ) -> splice_render::Affine {
        let (w, h) = (plan.width, plan.height);
        let out = output_map(w, h, ow, oh);
        let (iw, ih, par) = match &l.content {
            Content::Title(_) | Content::Roll(..) | Content::Black => (w, h, 1.0),
            _ => {
                let par = picture.frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
                (picture.frame.full.0, picture.frame.full.1, par)
            }
        };
        let to = match &l.content {
            Content::Title(_) | Content::Roll(..) => title_affine(w, h, &l.transform).then(out),
            _ if l.went().is_some() => crate::geometry::moved_affine(iw, ih, par, w, h, &l.transform).then(out),
            _ => layer_affine(iw, ih, par, w, h, &l.transform, ow, oh),
        };
        splice_render::Affine::scale(f64::from(iw), f64::from(ih)).then(to)
    }

    fn layer<'a>(&self, plan: &FramePlan, l: &LayerPlan, picture: &'a Picture, ow: u32, oh: u32) -> Layer<'a> {
        let frame: &'a GpuFrame = &picture.frame;
        let (w, h) = (plan.width, plan.height);
        let out = output_map(w, h, ow, oh);
        let transform = match &l.content {
            Content::Title(_) | Content::Roll(..) => {
                // Placed in the frame by their own layout; the frame is what moves.
                let scale = picture.title.map_or(1.0, |t| t.0);
                splice_render::Affine::translate(picture.origin.0, picture.origin.1)
                    .then(splice_render::Affine::scale(1.0 / scale, 1.0 / scale))
                    .then(title_affine(w, h, &l.transform))
                    .then(out)
            }
            Content::Black => {
                // A frame-sized picture, as Premiere's generator is.
                let fit = match l.went() {
                    Some(_) => crate::geometry::moved_affine(w, h, 1.0, w, h, &l.transform).then(out),
                    None => layer_affine(w, h, 1.0, w, h, &l.transform, ow, oh),
                };
                splice_render::Affine::scale(w as f64 / frame.width as f64, h as f64 / frame.height as f64).then(fit)
            }
            _ => {
                let par = frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
                let (iw, ih) = frame.full;
                let flip = l.finish.as_ref().map_or([false; 2], |f| f.flip);
                let placed = match l.went() {
                    Some(_) => crate::geometry::moved_affine(iw, ih, par, w, h, &l.transform).then(out),
                    None => layer_affine(iw, ih, par, w, h, &l.transform, ow, oh),
                };
                to_full(frame).then(mirror(flip, iw, ih)).then(placed)
            }
        };
        let through = self.scene_of(plan, l, ow, oh);
        let shift = (l.shift != [0.0; 2]).then(|| crate::sweep::moved(l.shift, (w, h), &out));
        let transform = match (shift, &through) {
            (Some(by), None) => transform.then(by),
            _ => transform,
        };
        let shadow = l.finish.as_ref().and_then(|f| f.shadow).map(|s| {
            // (Pixels of the output, wherever the clip is and however large.)
            let high = f64::from(h) * out.e.abs();
            let (offset, blur) = (s.offset.map(|v| v * high), s.blur * high);
            splice_render::looks::Shadow { offset, blur, opacity: s.opacity, colour: s.colour }
        });
        let through = match &l.pin {
            Some(pin) => {
                let round = shadow.map_or(0.0, |s| 3.0 * s.blur + s.offset[0].abs().max(s.offset[1].abs()));
                Some(crate::scene::pinned(through, pin, &self.picture_lies(plan, l, picture, ow, oh), round))
            }
            None => through,
        };
        let mut layer = Layer::new(frame, transform);
        // (A push moves the picture it is in, not the thing on its plane.)
        layer.through = through.map(|t| shift.map_or(t, |by| crate::scene::then(&t, &by)));
        layer.mode = l.mode;
        // A picture file with no transfer tag is read as the reference reads pictures.
        layer.graphic = matches!(l.content, Content::Still { .. }) && frame.color.guessed.transfer;
        layer.opacity = l.opacity as f32;
        layer.gain = l.gain as f32;
        layer.shadow = shadow;
        layer.dip = l.dip.map(|(c, much)| (c.map(|c| c as f32), much as f32));
        if picture.rolls {
            // It is cut where the frame is, wherever its own picture ends.
            let all = crate::plan::CropValues { left: 0.0, right: 0.0, top: 0.0, bottom: 0.0, feather: 0.0 };
            let c = l.crop.as_ref().unwrap_or(&all);
            let scale = picture.title.map_or(1.0, |t| t.0);
            let r = crop_rect(w, h, c);
            layer.crop = Some(splice_render::Rect {
                x0: r.x0 * scale - picture.origin.0,
                y0: r.y0 * scale - picture.origin.1,
                x1: r.x1 * scale - picture.origin.0,
                y1: r.y1 * scale - picture.origin.1,
            });
            layer.crop_feather = (c.feather * f64::from(h) * scale / f64::from(frame.height)) as f32;
        } else if let Some(c) = &l.crop {
            layer.crop = Some(crop_rect(frame.width, frame.height, c));
            layer.crop_feather = c.feather as f32;
        }
        if let Some(wipe) = &l.wipe {
            // The edge in output pixels: column X of the frame is kept when X < W·p.
            let left = out.apply(0.0, 0.0).0;
            let edge = left + out.a * w as f64 * wipe.progress;
            layer.edge = Some(if wipe.keep_left {
                EdgeMask { normal: [1.0, 0.0], offset: edge + 0.5, softness: 0.0 }
            } else {
                EdgeMask { normal: [-1.0, 0.0], offset: -(edge + 0.5) + 1e-3, softness: 0.0 }
            });
        }
        layer
    }

    /// A layer's masks, key and stabilisation at this frame, in `splice-render`'s terms.
    fn layer_fx(
        &mut self,
        seq: &Project,
        l: &LayerPlan,
        p: &Picture,
        report: &mut FrameReport,
    ) -> Result<Option<splice_render::LayerFx>> {
        let matte = self.drawing == Strictness::Monitor && self.matte_view.as_ref() == Some(&l.clip);
        let Some(mut fx) = self.layer_masks(seq, l, p, matte) else { return Ok(None) };
        let Some(plan) = l.fx.as_deref() else { return Ok(Some(fx)) };
        if plan.stabilize.is_some() && p.raw {
            // The model refuses this when a project opens; a project made in code is refused
            // here, never drawn unstabilised without a word.
            if self.drawing == Strictness::Export {
                return Err(EngineError::Plan(splice_model::validate::features::STABILIZE_RAW.into()));
            }
            let notice = Notice {
                clip: Some(l.clip.clone()),
                kind: NoticeKind::Warning(splice_model::validate::features::STABILIZE_RAW.into()),
            };
            self.note(std::slice::from_ref(&notice));
            report.notices.push(notice);
        }
        if let Some(s) = &plan.stabilize
            && let (Some(n), Some(path)) = (p.number, p.path.as_deref())
        {
            // Worked out on the whole picture, then moved to the samples there are.
            let (w, h) = p.frame.full;
            // A proxy has its original's pictures, and its original's analysis.
            let original = match (&self.options.originals, &l.content) {
                (Some(find), Content::Video { media, .. }) => seq.media_by_id(media).and_then(|m| find(m)),
                _ => None,
            };
            let path = original.as_deref().unwrap_or(path);
            fx.stabilised = self.stabilised(seq, &l.clip, s, (path, n), w, h, report)?.map(|inner| {
                splice_render::Stabilised { inner: to_full(&p.frame).then(inner).then(from_full(&p.frame)) }
            });
        }
        Ok((!fx.is_empty()).then_some(fx))
    }

    /// A layer's masks and key at this frame, and whether its matte is looked at.
    fn layer_masks(&self, seq: &Project, l: &LayerPlan, p: &Picture, matte: bool) -> Option<splice_render::LayerFx> {
        let (lens, luma) = l.finish.as_deref().map(|f| (f.lens, f.luma)).unwrap_or_default();
        let none = crate::effects::EffectsPlan::default();
        let plan = match l.fx.as_deref() {
            Some(plan) => plan,
            None if matte || lens.is_some() || luma.is_some() => &none,
            None => return None,
        };
        let mut fx = splice_render::LayerFx {
            lens,
            luma,
            masks: plan.masks.iter().map(crate::effects::render_mask).collect(),
            matte_view: matte,
            ..Default::default()
        };
        if let Some(k) = &plan.key {
            let media = match &l.content {
                Content::Video { media, .. } | Content::Still { media, .. } => seq.media_by_id(media),
                _ => None,
            };
            // A nest is keyed as the reference keys its intermediate (BT.709 Y'CbCr).
            let matrix = match &l.content {
                Content::Nested { .. } => "bt709",
                _ => crate::effects::key_matrix(p.frame.color.matrix, media.and_then(|m| m.color_matrix.as_deref())),
            };
            fx.key = Some(crate::effects::render_key(k, matrix));
        }
        Some(fx)
    }

    /// Moves a layer's masks (`fx`'s) and its corrections' windows to where what they follow is in
    /// this picture: how each is moved. Not when they were tracked in another file: they stay where
    /// the user put them, with a notice (the export refuses).
    fn follow(
        &mut self,
        seq: &Project,
        l: &mut LayerPlan,
        p: &Picture,
        mut fx: Option<&mut splice_render::LayerFx>,
        report: &mut FrameReport,
    ) -> Result<Vec<(splice_model::track::Target, splice_render::Affine)>> {
        use splice_model::track::Target;
        let mut out = Vec::new();
        let Content::Video { media, .. } = &l.content else { return Ok(out) };
        if l.tracks.is_empty() {
            return Ok(out);
        }
        let file = seq.media_by_id(media).and_then(|m| self.original_of(m)).and_then(|path| self.print_of(&path));
        // (On the whole picture, whatever size it was decoded at.)
        let (w, h) = p.frame.full;
        let par = p.frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
        let aspect = f64::from(w) * par / f64::from(h.max(1));
        let held = fx.as_ref().and_then(|f| f.stabilised.as_ref());
        let held = held.map(|s| {
            let inner = from_full(&p.frame).then(s.inner).then(to_full(&p.frame));
            crate::track::pose_of(&inner, w, h)
        });
        let selected = self.selection_shown(&l.clip);
        let mut told = false;
        for t in std::mem::take(&mut l.tracks) {
            let (mask, drawn) = match t.target {
                Target::Mask(_) => (t.nth.and_then(|n| fx.as_mut()?.masks.get_mut(n)), true),
                Target::Window(id) => {
                    let of = l.secondaries.iter_mut().find(|s| s.id == id);
                    let drawn = of.as_ref().is_some_and(|s| {
                        // (What hides a part of the picture is drawn though the grade is bypassed.)
                        crate::secondary::is_drawn(s, selected) || s.on && s.drawn.hides()
                    });
                    (of.and_then(|s| s.drawn.window.as_mut()), drawn)
                }
            };
            if file.as_ref().is_some_and(|f| *f != t.file) {
                // A mask or window that is not drawn (it or its correction switched off, a correction
                // that changes nothing, its clip's effects or a grade's look bypassed) follows nothing, so
                // another file's track is no matter.
                if mask.is_none() || !drawn || told {
                    continue;
                }
                if self.drawing == Strictness::Export {
                    return Err(EngineError::Plan(crate::track::OTHER_FILE.into()));
                }
                let notice =
                    Notice { clip: Some(l.clip.clone()), kind: NoticeKind::Warning(crate::track::OTHER_FILE.into()) };
                self.note(std::slice::from_ref(&notice));
                report.notices.push(notice);
                // (Said once of a clip; its other masks may follow this file.)
                told = true;
                continue;
            }
            let pose = t.drawn(held.as_ref(), aspect);
            if let Some(mask) = mask {
                crate::track::move_mask(mask, &pose, aspect);
            }
            out.push((t.target, crate::track::affine(&pose, aspect)));
        }
        Ok(out)
    }

    /// Puts what goes along with another clip's track where that is ([`crate::follow`]), before any
    /// of it is drawn; its masks are moved when its own picture is known. (Every plan that is drawn comes
    /// through here, a nested sequence's too, and what there is to do is asked nowhere else: to draw such
    /// a layer without it is to draw it flat, or standing still, and to say nothing.)
    fn go_along(&mut self, seq: &Project, plan: &mut FramePlan, report: &mut FrameReport) -> Result<()> {
        let frame = (plan.width, plan.height);
        for l in plan.layers_mut() {
            for i in 0..l.follows.len() {
                let f = &l.follows[i];
                match self.thing(seq, &f.thing, frame, report)? {
                    Ok(now) => l.follows[i].now = Some(f.follow.moved(&now)),
                    Err(why) if self.drawing == Strictness::Export => return Err(EngineError::Plan(why)),
                    Err(why) => {
                        let notice = Notice { clip: Some(l.clip.clone()), kind: NoticeKind::Warning(why) };
                        self.note(std::slice::from_ref(&notice));
                        report.notices.push(notice);
                    }
                }
            }
            if let Some(by) = l.went() {
                l.transform = crate::follow::placed(&l.transform, &by, frame);
            }
            if let Some(s) = l.scene.as_mut() {
                match self.stand(seq, s, frame, report)? {
                    Ok(seen) => s.now = seen,
                    Err(why) if self.drawing == Strictness::Export => return Err(EngineError::Plan(why)),
                    Err(why) => {
                        let notice = Notice { clip: Some(l.clip.clone()), kind: NoticeKind::Warning(why) };
                        self.note(std::slice::from_ref(&notice));
                        report.notices.push(notice);
                    }
                }
            }
        }
        Ok(())
    }

    /// Where a tracked thing is on a frame, or why that cannot be said.
    fn thing(
        &mut self,
        seq: &Project,
        t: &crate::follow::ThingPlan,
        frame: (u32, u32),
        report: &mut FrameReport,
    ) -> Result<std::result::Result<splice_model::follow::Thing, String>> {
        let transform = match &t.follow {
            Some(f) => match self.thing(seq, &f.thing, frame, report)? {
                Ok(now) => crate::follow::placed(&t.transform, &f.follow.moved(&now), frame),
                Err(why) => return Ok(Err(why)),
            },
            None => t.transform,
        };
        let seen = self.footage_seen(seq, &t.footage(), report)?;
        let seen = seen.map_err(|e| if e.is_empty() { crate::track::OTHER_FILE.into() } else { e });
        Ok(seen.map(|seen| crate::follow::thing(t, &seen, &transform, frame)))
    }

    /// The picture a clip's track or camera was made in, at a frame, or why it cannot be said (nothing:
    /// it was made in another file).
    fn footage_seen(
        &mut self,
        seq: &Project,
        t: &crate::follow::Footage<'_>,
        report: &mut FrameReport,
    ) -> Result<std::result::Result<crate::follow::Seen, String>> {
        let Some(m) = seq.media_by_id(t.media) else { return Ok(Err(crate::follow::GONE.into())) };
        let Some(path) = self.resolve(m) else {
            return Ok(Err(format!("what this follows is in {}, which is offline", m.name)));
        };
        let original = self.original_of(m);
        if original.as_deref().and_then(|p| self.print_of(p)).is_some_and(|p| p != t.file) {
            return Ok(Err(String::new()));
        }
        let (size, par) = match self.open(&path) {
            Ok(s) => (s.size, s.par),
            Err(e) => return Ok(Err(e.to_string())),
        };
        let held = match t.stabilize {
            Some(s) => {
                let (_, n) = self.locate(&path, t.time, t.pick)?;
                let of = original.as_deref().unwrap_or(&path);
                self.stabilised(seq, t.clip, s, (of, n), size.0, size.1, report)?
            }
            None => None,
        };
        Ok(Ok(crate::follow::Seen { size, par, held }))
    }

    /// Where a sheet that stands in a tracked scene is seen, or why that cannot be said.
    fn stand(
        &mut self,
        seq: &Project,
        s: &crate::scene::ScenePlan,
        frame: (u32, u32),
        report: &mut FrameReport,
    ) -> Result<std::result::Result<crate::scene::Seen, String>> {
        let transform = match &s.under.follow {
            Some(f) => match self.thing(seq, &f.thing, frame, report)? {
                Ok(now) => crate::follow::placed(&s.under.transform, &f.follow.moved(&now), frame),
                Err(why) => return Ok(Err(why)),
            },
            None => s.under.transform,
        };
        let seen = self.footage_seen(seq, &s.under.footage(&s.file), report)?;
        let seen = seen.map_err(|e| if e.is_empty() { crate::camera::OTHER_FILE.into() } else { e });
        Ok(seen.and_then(|seen| s.is_of(seen)).map(|seen| s.seen(&seen, &transform, frame)))
    }

    /// Moves a layer's masks (`fx`'s) and its corrections' windows that go along with another
    /// clip's track: how each is moved in the layer's picture.
    fn follow_masks(
        &self,
        plan: &FramePlan,
        l: &mut LayerPlan,
        p: &Picture,
        fx: Option<&mut splice_render::LayerFx>,
    ) -> Vec<(splice_model::track::Target, splice_render::Affine)> {
        if l.follows.iter().all(|f| f.what.is_none()) {
            return Vec::new();
        }
        let frame = (plan.width, plan.height);
        let (map, size, par) = if p.title.is_some() {
            (title_affine(frame.0, frame.1, &l.transform), frame, 1.0)
        } else {
            let par = crate::follow::par(p.frame.sample_aspect_ratio.map(|r| r.to_f64()));
            let map = from_full(&p.frame).then(self.layer(plan, l, p, frame.0, frame.1).transform);
            (map, p.frame.full, par)
        };
        let mut none = Vec::new();
        moved_masks(l, fx.map_or(&mut none, |f| &mut f.masks), &map, (size, par), frame)
    }

    /// The file an item's pictures were recorded in (`None`: not there, only a stand-in for it).
    fn original_of(&self, m: &splice_model::schema::Media) -> Option<PathBuf> {
        let path = match &self.options.originals {
            Some(find) => find(m),
            None => self.resolve(m),
        }?;
        // (A `src` that was refused, for climbing out of the media root, is no proxy of anything.)
        let src = crate::src_path(&m.src, self.options.media_root.as_deref());
        let proxy = m.original_src.as_deref().is_some_and(|o| !o.is_empty() && o != m.src) && src == Some(path.clone());
        (!proxy).then_some(path)
    }

    /// What a track names a file by ([`crate::track::print`]), read again when the file changes.
    fn print_of(&mut self, path: &Path) -> Option<String> {
        let stamp = self.stamp_of(path)?;
        if let Some((_, print)) = self.prints.get(path).filter(|p| p.0 == stamp) {
            return Some(print.clone());
        }
        let print = crate::track::print(path).ok()?;
        self.prints.insert(path.to_path_buf(), (stamp, print.clone()));
        Some(print)
    }

    /// The stabilising transform of frame `n` of `path` (`None`: drawn as it is, with a notice on
    /// the monitor when the analysis is missing, still running or made from another file; the
    /// export refuses those).
    #[allow(clippy::too_many_arguments)]
    fn stabilised(
        &mut self,
        seq: &Project,
        clip: &splice_model::ClipId,
        s: &crate::effects::StabilizePlan,
        (path, n): (&Path, u64),
        w: u32,
        h: u32,
        report: &mut FrameReport,
    ) -> Result<Option<splice_render::Affine>> {
        use crate::stabilize as st;
        let export = self.drawing == Strictness::Export;
        let warn = |engine: &mut Engine, report: &mut FrameReport, what: &str| {
            let notice = Notice { clip: Some(clip.clone()), kind: NoticeKind::Warning(what.to_owned()) };
            engine.note(std::slice::from_ref(&notice));
            report.notices.push(notice);
        };
        // Refused on export; on the monitor, drawn as shot with the reason.
        let refuse = |engine: &mut Engine, report: &mut FrameReport, what: &str| {
            if export {
                return Err(EngineError::Plan(what.to_owned()));
            }
            warn(engine, report, what);
            Ok(None)
        };
        let Some(stabilizer) = self.stabilizer.clone() else {
            return refuse(
                self,
                report,
                if export { st::MISSING } else { "stabilization needs the project's media folder" },
            );
        };
        // A file whose identity cannot be read counts as changed.
        let Ok(identity) = st::FileIdentity::of(path) else { return refuse(self, report, st::UNREADABLE) };
        let key = (s.analysis.clone(), s.settings.key(), w, h, identity.clone());
        let entry = match self.stab.get(&key) {
            Some(e) => e.clone(),
            None => {
                let store = stabilizer.store();
                // The reference's record of the analysis applies only to the file it names.
                let reference = store.reference(&s.analysis).map_err(EngineError::Plan)?;
                let reference_state = reference.as_ref().map(|r| {
                    if r.version.as_deref() != Some(st::REFERENCE_VERSION) {
                        Err(st::OUTDATED)
                    } else if st::FileIdentity::of(Path::new(&r.path)).ok().as_ref() != Some(&identity) {
                        Err(st::OTHER_FILE)
                    } else {
                        Ok(())
                    }
                });
                let mut motion = store.load(&s.analysis).map_err(EngineError::Plan)?;
                if motion.as_ref().is_some_and(|m| m.file != identity) {
                    // An analysis of another file (a relink): analysed again only when the
                    // reference's record names this clip's file.
                    if reference_state != Some(Ok(())) {
                        return refuse(self, report, st::OTHER_FILE);
                    }
                    store.forget(&s.analysis).map_err(EngineError::Plan)?;
                    motion = None;
                }
                if motion.is_none() {
                    match reference_state {
                        Some(Err(why)) => return refuse(self, report, why),
                        Some(Ok(())) => stabilizer.start_reference(&s.analysis).map_err(EngineError::Plan)?,
                        None if matches!(stabilizer.status(&s.analysis), st::Status::Running { .. }) => {}
                        None => return refuse(self, report, st::MISSING),
                    }
                    if !export {
                        warn(
                            self,
                            report,
                            "stabilization is being analyzed; the clip is shown as shot until it is ready",
                        );
                        return Ok(None);
                    }
                    log::info!("analysing stabilization {} for the export", s.analysis);
                    match stabilizer.wait(&s.analysis) {
                        st::Status::Done { .. } => {}
                        st::Status::Failed(e) => return Err(EngineError::Plan(e)),
                        _ => return Err(EngineError::Plan(st::MISSING.into())),
                    }
                    motion = store.load(&s.analysis).map_err(EngineError::Plan)?;
                }
                let Some(m) = motion else { return refuse(self, report, st::MISSING) };
                if m.file != identity {
                    return refuse(self, report, st::OTHER_FILE);
                }
                log::info!(
                    "stabilization {}: {} frames from frame {} ({})",
                    s.analysis,
                    m.frames(),
                    m.first,
                    s.settings.key()
                );
                let e = Arc::new((m.first, st::transforms(&m, &s.settings, w, h), m.source));
                self.stab_ready.insert(s.analysis.clone());
                self.stab.insert(key, e.clone());
                e
            }
        };
        let (first, transforms, range) = (&entry.0, &entry.1, entry.2);
        if export && let Some(c) = seq.clip(clip) {
            // The reference's check: the clip reads only what was analysed.
            let span = match splice_model::edit::curves::ramp_points(c) {
                Some(p) => splice_model::edit::curves::ramp_source(&p, c.duration.as_secs_f64()),
                None => c.duration.as_secs_f64() * c.speed(),
            };
            let source_in = c.source_in.as_secs_f64();
            if source_in < range[0] - 0.02 || source_in + span > range[1] + 0.05 {
                return Err(EngineError::Plan(st::TRIMMED.into()));
            }
        }
        let inner = n.checked_sub(*first).and_then(|i| transforms.get(i as usize)).copied();
        if let Some(t) = inner
            && st::shown(&t, w, h) < 0.5
        {
            // Never silently: a frame moved mostly out of the picture (a wrong analysis, or
            // settings that ask for it) is reported on the monitor and in the export.
            warn(self, report, st::MOSTLY_OUT);
        }
        Ok(inner)
    }

    /// A layer's colour chain at this frame (built on first use).
    pub(crate) fn colour(
        &mut self,
        seq: &Project,
        l: &LayerPlan,
        frame: &GpuFrame,
    ) -> Result<Option<splice_render::LayerColour>> {
        use crate::colour::SourceLight;
        let source = SourceLight::of(frame.color.transfer);
        if self.program.is_some() {
            crate::colour::hdr_master_check(seq, l, source, !frame.color.guessed.matrix).map_err(EngineError::Plan)?;
        }
        let hdr = self.program.is_some();
        let secondaries = crate::secondary::drawn(&l.secondaries, self.selection_shown(&l.clip), hdr);
        let alone = |secondaries: Option<_>| {
            let chain = crate::secondary::no_chain();
            secondaries.map(|s| splice_render::LayerColour { chain, mix: 0.0, secondaries: Some(s) })
        };
        let Some(p) = &l.colour else { return Ok(alone(secondaries)) };
        let clip: &splice_model::schema::Clip = &p.clip;
        let chain = if self.program.is_some() {
            if source == SourceLight::Sdr {
                return Ok(None);
            }
            match self.chains.hdr_master_chain(clip, p).map_err(EngineError::Plan)? {
                Some(c) => c,
                None => return Ok(alone(secondaries)),
            }
        } else {
            let mapped = source != SourceLight::Hdr || self.compositor.settings.tone_map.is_some();
            self.chains.chain(clip, p, if mapped { source } else { SourceLight::Sdr }).map_err(EngineError::Plan)?
        };
        Ok(Some(splice_render::LayerColour { chain, mix: p.b.as_ref().map_or(0.0, |b| b.1 as f32), secondaries }))
    }

    /// A layer's blur, sharpening, grain and hidden parts at this frame ([`crate::finish`]).
    fn finish(
        &mut self,
        seq: &Project,
        l: &LayerPlan,
        p: &Picture,
        height: u32,
    ) -> Result<Option<splice_render::Finish>> {
        let selections = match l.selecting() {
            Some(mut l) => {
                // (An SDR clip has no grade in an HDR master, with a bypass or without one.)
                let light = crate::colour::SourceLight::of(p.frame.color.transfer);
                if self.program.is_some() && light == crate::colour::SourceLight::Sdr {
                    l.colour = None;
                }
                self.colour(seq, &l, &p.frame)?
            }
            None => None,
        };
        let text = p.title.filter(|_| l.is_finished()).map(|t| (t.0, height));
        Ok(l.finishing(selections, text))
    }

    /// A title's picture, rasterised when it or the frame's size changed.
    fn title_picture(
        &mut self,
        gpu: &Gpu,
        plan: &FramePlan,
        layer: &LayerPlan,
        title: &Arc<crate::plan::TitlePlan>,
        strict: Strictness,
        report: &mut FrameReport,
    ) -> Result<Option<Picture>> {
        use crate::title;
        let mut title = title.clone();
        // (Only the monitor looks at a matte; an export draws the text as it is.)
        if self.drawing == Strictness::Monitor && self.matte_view.as_ref() == Some(&layer.clip) && !title.framed {
            // The matte is of the frame, black where there is no text.
            Arc::make_mut(&mut title).framed = true;
        }
        let detail = self.detail(plan, layer, title.detail);
        if detail != title.detail {
            Arc::make_mut(&mut title).detail = detail;
        }
        let key = format!("{title:?}|{}x{}", plan.width, plan.height);
        let frame = self.frame.get();
        if !self.titles.kept.contains_key(&key) {
            let export = strict == Strictness::Export;
            let wait = if export { title::EXPORT_WAIT } else { title::MONITOR_WAIT };
            let t = Instant::now();
            let made = title::render_plan(&title, plan.width, plan.height, wait);
            self.titles.drawn += 1;
            report.timings.decode_ms += t.elapsed().as_secs_f64() * 1e3;
            let mut kept = KeptTitle { picture: None, notes: Vec::new(), bytes: 0, used: frame };
            if let Some(img) = made {
                if img.faults.waiting && export {
                    return Err(EngineError::Plan(FONTS_LATE.into()));
                }
                let want = crate::fonts::FaceStyle { weight: title.look.weight, italic: title.look.italic };
                kept.notes = img.faults.notes(&title.style.font, want);
                kept.bytes = img.rgba.len();
                let f = rgba_frame(img.width, img.height, img.rgba);
                let t = Instant::now();
                let uploaded = Arc::new(self.uploader.upload(gpu, &f)?);
                report.timings.upload_ms += t.elapsed().as_secs_f64() * 1e3;
                kept.picture = Some(Picture {
                    origin: (f64::from(img.x), f64::from(img.y)),
                    title: Some((img.scale, img.ink)),
                    ..Picture::at(uploaded)
                });
                if img.faults.waiting {
                    // Drawn again, in its own font, once the fonts have been read.
                    let picture = kept.picture.clone();
                    self.say(layer, &kept.notes, report);
                    return Ok(picture);
                }
            }
            self.titles.kept.insert(key.clone(), kept);
            self.titles.trim(frame);
        }
        let Some(kept) = self.titles.kept.get_mut(&key) else { return Ok(None) };
        kept.used = frame;
        let (picture, notes) = (kept.picture.clone(), kept.notes.clone());
        self.say(layer, &notes, report);
        Ok(picture)
    }

    /// The part of a credit roll or crawl that is on the frame `step` frames into it (and a
    /// little more, for the frames that follow).
    #[allow(clippy::too_many_arguments)]
    fn roll_picture(
        &mut self,
        gpu: &Gpu,
        plan: &FramePlan,
        layer: &LayerPlan,
        roll: &Arc<crate::plan::RollPlan>,
        step: i64,
        strict: Strictness,
        report: &mut FrameReport,
    ) -> Result<Option<Picture>> {
        use crate::roll::Roll;
        let mut roll = roll.clone();
        if self.drawing == Strictness::Monitor && self.matte_view.as_ref() == Some(&layer.clip) {
            Arc::make_mut(&mut roll).title.framed = true;
        }
        let detail = self.detail(plan, layer, roll.title.detail);
        if detail != roll.title.detail {
            Arc::make_mut(&mut roll).title.detail = detail;
        }
        let (w, h) = (plan.width, plan.height);
        let key = format!("{:?}|{:?}|{}|{:?}|{w}x{h}", roll.title, roll.toward, roll.gap, roll.head);
        let frame = self.frame.get();
        let mut kept = match self.titles.rolls.remove(&key) {
            Some(k) => k,
            None => {
                self.titles.trim_rolls(frame);
                let export = strict == Strictness::Export;
                let wait = if export { crate::title::EXPORT_WAIT } else { crate::title::MONITOR_WAIT };
                let t = Instant::now();
                let laid = Roll::new(&roll, w, h, wait);
                report.timings.decode_ms += t.elapsed().as_secs_f64() * 1e3;
                let faults = laid.as_ref().map(|r| r.faults.clone()).unwrap_or_default();
                if faults.waiting && export {
                    return Err(EngineError::Plan(FONTS_LATE.into()));
                }
                let look = &roll.title.look;
                let want = crate::fonts::FaceStyle { weight: look.weight, italic: look.italic };
                let notes = faults.notes(&roll.title.style.font, want);
                KeptRoll { roll: laid, notes, windows: Vec::new(), used: frame }
            }
        };
        kept.used = frame;
        self.say(layer, &kept.notes, report);
        let mut picture = None;
        let mut waiting = false;
        if let Some(laid) = &mut kept.roll {
            waiting = laid.faults.waiting;
            let up = roll.toward == crate::plan::Toward::Up;
            let at = roll.travel(laid.extent, w, h).at(step);
            let window = laid.window_at(at);
            match kept.windows.iter().find(|k| k.0 == window) {
                Some(k) => {
                    picture = k.1.clone();
                    let t = Instant::now();
                    laid.ahead(laid.after(window));
                    report.timings.decode_ms += t.elapsed().as_secs_f64() * 1e3;
                }
                None => {
                    let t = Instant::now();
                    let made = laid.picture(window);
                    self.titles.drawn += 1;
                    report.timings.decode_ms += t.elapsed().as_secs_f64() * 1e3;
                    if let Some(made) = made {
                        let f = rgba_frame(made.width, made.height, made.rgba);
                        let t = Instant::now();
                        let uploaded = Arc::new(self.uploader.upload(gpu, &f)?);
                        report.timings.upload_ms += t.elapsed().as_secs_f64() * 1e3;
                        let (a, b) = laid.seen_across();
                        let (fw, fh) = (f64::from(w), f64::from(h));
                        let ink = if up { [a, 0.0, b.min(fw), fh] } else { [0.0, a, fw, b.min(fh)] };
                        picture = Some(Picture {
                            origin: (made.x as f64, made.y as f64),
                            title: Some((laid.scale, ink)),
                            rolls: true,
                            ..Picture::at(uploaded)
                        });
                    }
                    kept.windows.retain(|k| (k.0 - window).abs() == 1);
                    kept.windows.push((window, picture.clone()));
                }
            }
            if let Some(p) = &mut picture {
                let along = if up { &mut p.origin.1 } else { &mut p.origin.0 };
                *along += at * laid.scale;
            }
        }
        // (Laid out again, in its own font, once the fonts have been read.)
        if !waiting {
            self.titles.rolls.insert(key, kept);
        }
        Ok(picture)
    }

    /// Reports warnings about a layer.
    fn say(&mut self, layer: &LayerPlan, notes: &[String], report: &mut FrameReport) {
        let captions = layer.clip.as_str().starts_with(crate::captions::LAYER);
        for n in notes {
            let n = match captions {
                true => format!("{}{}", crate::captions::SAID, n.replace("this title's", "the captions'")),
                false => n.clone(),
            };
            let n = Notice { clip: (!captions).then(|| layer.clip.clone()), kind: NoticeKind::Warning(n) };
            self.note(std::slice::from_ref(&n));
            report.notices.push(n);
        }
    }

    fn black(&mut self, gpu: &Gpu) -> Result<Arc<GpuFrame>> {
        if let Some(f) = &self.black {
            return Ok(f.clone());
        }
        let f = Arc::new(self.uploader.upload(gpu, &solid(2, 2, [0, 0, 0, 255]))?);
        self.black = Some(f.clone());
        Ok(f)
    }

    /// The uploaded picture for a layer.
    fn picture(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        plan: &FramePlan,
        layer: &LayerPlan,
        strict: Strictness,
        report: &mut FrameReport,
    ) -> Result<Option<Picture>> {
        let (media, time, pick) = match &layer.content {
            Content::Black | Content::Adjustment => {
                return Ok(Some(Picture::at(self.black(gpu)?)));
            }
            Content::Title(title) => return self.title_picture(gpu, plan, layer, title, strict, report),
            Content::Roll(roll, step) => return self.roll_picture(gpu, plan, layer, roll, *step, strict, report),
            Content::Video { media, time, pick, .. } => (media, *time, *pick),
            Content::Still { media, .. } => (media, Time::ZERO, Pick::First),
            Content::Nested { media, plan } => {
                let plan = plan.clone();
                return self.nested_picture(gpu, seq, layer, media, &plan, strict, report);
            }
        };
        {
            let m = seq.media_by_id(media).ok_or_else(|| EngineError::Plan(format!("missing media {media:?}")))?;
            let clip = seq.clip(&layer.clip).map(|c| c.as_ref());
            if strict != Strictness::Export
                && let Some(p) = self.stand_in_picture(gpu, clip, m, layer, true, time, pick, strict, report)?
            {
                return Ok(Some(p));
            }
            let Some(path) = self.resolve(m) else {
                if strict == Strictness::Export {
                    return Err(crate::export::unavailable(m));
                }
                if let Some(p) = self.stand_in_picture(gpu, clip, m, layer, false, time, pick, strict, report)? {
                    return Ok(Some(p));
                }
                let n = Notice {
                    clip: Some(layer.clip.clone()),
                    kind: NoticeKind::Warning(format!("{} is offline", m.name)),
                };
                self.note(std::slice::from_ref(&n));
                report.notices.push(n);
                return Ok(None);
            };
            let mut path = path;
            if let Some(format) = self.raw.format(m, &path) {
                let failures = self.raw.failures;
                match self.raw_picture(gpu, seq, m, layer, &path, format, time, pick, strict, report)? {
                    RawPicture::Drawn(p) => {
                        if let Some(p) = &p {
                            match self.raw.bridge_size(&path).filter(|_| self.raw.failures == failures) {
                                Some(size) => self.ahead.braw(&path, size),
                                None => self.ahead.developed(&path, &p.frame),
                            }
                        }
                        return Ok(p);
                    }
                    RawPicture::Proxy(proxy) => path = proxy,
                }
            }
            let t1 = Instant::now();
            self.run_up(layer, &path, time, pick);
            let (frame, id, n) = self.source_frame(&path, time, pick, self.reduce_for(strict))?;
            report.timings.decode_ms += t1.elapsed().as_secs_f64() * 1e3;
            report.sources.push((layer.clip.to_string(), path.display().to_string(), n));
            self.ahead.read(&path, &frame);
            let (color, known) = self.reading(m, layer, frame.color);
            let id = SourceId::with_color(id, &known);
            if let Some(g) = self.gpu_frames.get((id, n)) {
                return Ok(Some(Picture::source(g, (id, n), &path, frame.color)));
            }
            let mut frame = frame;
            let tags = frame.color;
            frame.color = color;
            let t2 = Instant::now();
            let g = Arc::new(self.uploader.upload(gpu, &frame)?);
            report.timings.upload_ms += t2.elapsed().as_secs_f64() * 1e3;
            self.gpu_frames.put((id, n), g.clone());
            Ok(Some(Picture::source(g, (id, n), &path, tags)))
        }
    }

    /// The colour of a frame (`tagged`: as its stream has it) of media item `m` as a layer reads
    /// it, and what of it is known, not guessed (that is the same for all of a file's frames).
    fn reading(
        &self,
        m: &splice_model::schema::Media,
        layer: &LayerPlan,
        tagged: ColorInfo,
    ) -> (ColorInfo, ColorOverride) {
        // The media item's reading of what the stream leaves untagged. Decoding does not
        // depend on it, so decoders and decoded frames are shared per file; uploaded frames
        // carry the colour they are converted with and are kept for each, so two
        // media items reading one file differently never share one.
        let interpretation = color_interpretation(m);
        // The reference reads 240M and FCC as BT.601 only on its grade path (any colour
        // work, or a matrix chosen for the item); ungraded, FFmpeg reads the tag. In an HDR
        // master a bypassed grade with no input LUT is not that path: `_picture_grade`
        // returns before it, and the clip is read as an ungraded one.
        let hdr_bypass = |c: &crate::colour::ColourPlan| self.program.is_some() && c.bypassed() && c.input.is_none();
        let graded = layer.colour.as_ref().is_some_and(|c| !hdr_bypass(c)) || m.color_matrix.is_some();
        let forced = if graded { forced_interpretation(m) } else { ColorOverride::default() };
        let color = read_as(tagged, &interpretation, &forced);
        // The item's input colour, over everything the file says.
        let input = layer.input.as_ref().map(|i| input_reading(i, &tagged, &color)).unwrap_or_default();
        let color = color.with_override(&input);
        let g = color.guessed;
        let known = ColorOverride {
            matrix: (!g.matrix).then_some(color.matrix),
            range: (!g.range).then_some(color.range),
            primaries: (!g.primaries).then_some(color.primaries),
            transfer: (!g.transfer).then_some(color.transfer),
        };
        (color, known)
    }

    /// A RAW layer's picture: developed on the GPU (CinemaDNG), decoded by its vendor program,
    /// or the slate (monitor) / refusal (export) when no decoder is installed.
    #[allow(clippy::too_many_arguments)]
    fn raw_picture(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        m: &splice_model::schema::Media,
        layer: &LayerPlan,
        path: &Path,
        format: splice_raw::RawFormat,
        time: Time,
        pick: Pick,
        strict: Strictness,
        report: &mut FrameReport,
    ) -> Result<RawPicture> {
        use crate::raw::{self, Kind};
        let export = strict == Strictness::Export;
        let clip = seq.clip(&layer.clip).map(|c| c.as_ref());
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let t0 = Instant::now();
        // A frame whose file changed on disk (a repaired frame, a replaced clip, in place)
        // reopens the source first: its identity, and every cache key, changes with it.
        let shown = raw::frame_at(self.raw.open(m, path, format)?, time, pick);
        self.raw.refresh_if_changed(m, path, shown, export)?;
        if !export && self.raw.still_changing(path) {
            let words = format!("{name} is still being written: the picture is of what it was a moment ago.");
            self.say(layer, &[words], report);
        }
        let (missing, gaps, tool, identity, still, mut n) = {
            let src = self.raw.open(m, path, format)?;
            let missing = match &src.kind {
                Kind::Missing(message) => Some(message.clone()),
                _ => None,
            };
            let gaps = match &src.kind {
                Kind::Dng { seq: s, .. } if s.missing_frames > 0 => Some(s.missing_frame_ranges.clone()),
                _ => None,
            };
            let tool = match &src.kind {
                Kind::Vendor { exe, .. } => Some(splice_raw::vendor::Tool::of(exe)),
                _ => None,
            };
            (missing, gaps, tool, src.identity, src.still, raw::frame_at(src, time, pick))
        };
        let unreadable = match self.raw.source(path).map(|s| &s.kind) {
            Some(Kind::Unreadable(why)) => Some(why.clone()),
            _ => None,
        };
        if !export
            && (missing.is_some() || unreadable.is_some())
            && let Some(p) = self.stand_in_picture(gpu, clip, m, layer, false, time, pick, strict, report)?
        {
            return Ok(RawPicture::Drawn(Some(p)));
        }
        if let Some(why) = unreadable {
            return if export { Err(EngineError::Plan(why)) } else { self.raw_slate(gpu, m, layer, why, report) };
        }
        if let Some(message) = missing {
            if let Some(proxy) =
                m.extra.get("rawAttachedProxy").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).and_then(|s| {
                    let mut stand_in = m.clone();
                    stand_in.path = None;
                    stand_in.original_src = None;
                    stand_in.src = s.to_owned();
                    self.resolve(&stand_in)
                })
            {
                return Ok(RawPicture::Proxy(proxy));
            }
            if export {
                return Err(EngineError::Plan(message));
            }
            return self.raw_slate(gpu, m, layer, message, report);
        }
        let settings = match raw::settings_for(clip, m, format) {
            Ok(s) => s,
            Err(e) if export => return Err(EngineError::Plan(format!("{}: {e}", m.name))),
            Err(e) => {
                let n =
                    Notice { clip: Some(layer.clip.clone()), kind: NoticeKind::Warning(format!("{}: {e}", m.name)) };
                self.note(std::slice::from_ref(&n));
                report.notices.push(n);
                splice_raw::RawSettings::normalize(None, format, None).map_err(|e| EngineError::Plan(e.to_string()))?
            }
        };
        if let Some(ranges) = gaps {
            let w = Notice {
                clip: Some(layer.clip.clone()),
                kind: NoticeKind::Warning(format!("{}: missing frames {ranges} (previous picture held)", m.name)),
            };
            self.note(std::slice::from_ref(&w));
            report.notices.push(w);
        }
        if matches!(self.raw.source(path).map(|s| &s.kind), Some(Kind::Bridge(_))) {
            return self.bridge_picture(gpu, m, layer, clip, path, &settings, n, strict, report);
        }
        // What the picture is, by what it is developed into.
        let turned = crate::camera_raw::turned(clip, m, false, &settings);
        let pair = tool.map(|t| splice_raw::vendor::unapplied(t, &settings, &["colorSpace", "gamma"]));
        let (pair, lut) = (pair.unwrap_or_default(), has_input_lut(layer));
        let read = crate::camera_raw::reading(format, &settings, turned, &pair, lut, self.program.is_some());
        let known = |id| read.map_or(id, |r| SourceId::with_color(id, &r));
        if let Some(tool) = tool {
            let ignored = splice_raw::vendor::unapplied(tool, &settings, &raw::present_keys(clip));
            report.raw_refused.push((layer.clip.clone(), ignored.clone()));
            if settings.decode_using_clip && !ignored.is_empty() {
                self.raw_unapplied(m, layer, clip, tool.name(), &ignored, report);
            }
            let quality = if export { splice_raw::settings::Debayer::Full } else { settings.debayer };
            let id = known(raw::source_id(identity ^ 0x7e4d, &settings, quality.scale()));
            if still {
                n = 0;
            }
            report.sources.push((layer.clip.to_string(), path.display().to_string(), n));
            if let Some(g) = self.gpu_frames.get((id, n)) {
                return Ok(RawPicture::Drawn(Some(Picture::developed(g, (id, n)))));
            }
            let frame = self.raw.vendor_frame(path, &settings, quality, n, if export { 24 } else { 12 })?;
            report.timings.decode_ms += t0.elapsed().as_secs_f64() * 1e3;
            let t2 = Instant::now();
            let g = read_frame(self.uploader.upload(gpu, &frame)?, read.as_ref());
            report.timings.upload_ms += t2.elapsed().as_secs_f64() * 1e3;
            self.gpu_frames.put((id, n), g.clone());
            return Ok(RawPicture::Drawn(Some(Picture::developed(g, (id, n)))));
        }
        let step = if export { 1 } else { settings.debayer.scale().max(1 << self.reduce) };
        if format == splice_raw::RawFormat::ProresRaw {
            let id = known(raw::source_id(identity ^ 0x9e0, &settings, step));
            report.sources.push((layer.clip.to_string(), path.display().to_string(), n));
            if let Some(g) = self.gpu_frames.get((id, n)) {
                return Ok(RawPicture::Drawn(Some(Picture::developed(g, (id, n)))));
            }
            let f = self.raw.bayer_frame(path, n, if export { 24 } else { 12 })?;
            report.timings.decode_ms += t0.elapsed().as_secs_f64() * 1e3;
            let develop = splice_raw::Develop::prores_raw(f.width, f.height, f.cfa, &settings, step)
                .map_err(|e| EngineError::Plan(e.to_string()))?;
            let plane = splice_raw::Plane { width: f.width, height: f.height, data: f.data.clone() };
            let t2 = Instant::now();
            if self.raw.debayer.is_none() {
                self.raw.debayer = Some(splice_render::Debayer::new(gpu)?);
            }
            let debayer = self.raw.debayer.as_mut().expect("made");
            let g = read_frame(debayer.develop(gpu, &plane, &develop, n)?, read.as_ref());
            report.timings.upload_ms += t2.elapsed().as_secs_f64() * 1e3;
            self.gpu_frames.put((id, n), g.clone());
            return Ok(RawPicture::Drawn(Some(Picture::developed(g, (id, n)))));
        }
        // CinemaDNG, decoded and developed here.
        if self.raw.refresh_if_changed(m, path, n, export)? {
            n = n.min(self.raw.source(path).map_or(0, |s| s.frames.saturating_sub(1)));
        }
        let src = self.raw.source(path).ok_or_else(|| EngineError::Plan("RAW source closed".into()))?;
        let (identity, frames) = (src.identity, src.frames);
        let id = known(raw::source_id(identity, &settings, step));
        report.sources.push((layer.clip.to_string(), path.display().to_string(), n));
        let ahead: Vec<u64> = (1..=RAW_AHEAD)
            .map(|k| n as i64 + k * self.raw_step)
            .filter(|&k| k >= 0 && (k as u64) < frames)
            .map(|k| k as u64)
            .collect();
        if let Some(g) = self.gpu_frames.get((id, n)) {
            self.raw.prefetch(path, &ahead);
            return Ok(RawPicture::Drawn(Some(Picture::developed(g, (id, n)))));
        }
        let decoded = self.raw.plane(path, n, &ahead)?;
        let d = decoded.as_ref().as_ref().map_err(|e| EngineError::Plan(e.clone()))?;
        report.timings.decode_ms += t0.elapsed().as_secs_f64() * 1e3;
        if let Some(first) = self.raw.source(path).and_then(|s| s.size)
            && (d.meta.width, d.meta.height) != first
        {
            return Err(EngineError::Plan(format!(
                "CinemaDNG frame {name} is {}x{}, not {}x{}",
                d.meta.width, d.meta.height, first.0, first.1
            )));
        }
        let develop = raw::develop(d, &settings, step, &name)?;
        let t2 = Instant::now();
        if self.raw.debayer.is_none() {
            self.raw.debayer = Some(splice_render::Debayer::new(gpu)?);
        }
        let debayer = self.raw.debayer.as_mut().expect("made");
        let g = read_frame(debayer.develop(gpu, &d.plane, &develop, n)?, read.as_ref());
        report.timings.upload_ms += t2.elapsed().as_secs_f64() * 1e3;
        self.gpu_frames.put((id, n), g.clone());
        Ok(RawPicture::Drawn(Some(Picture::developed(g, (id, n)))))
    }

    /// What stands for a camera RAW clip of `m` on this monitor.
    fn raw_stand_in(
        &self,
        clip: Option<&splice_model::schema::Clip>,
        m: &splice_model::schema::Media,
        readable: bool,
    ) -> Option<crate::raw_proxy::StandIn> {
        let find = self.options.raw_stand_ins.as_ref()?;
        if m.raw != Some(true) || m.still == Some(true) {
            return None;
        }
        let (look, own) = crate::raw_proxy::look_of(clip, m);
        find(m, crate::raw_proxy::StandInFor { look, own, readable })
    }

    /// A RAW layer's picture from what stands for it, if something does (`readable`: its original
    /// could be shown too). A stand-in that cannot be read is none.
    #[allow(clippy::too_many_arguments)]
    fn stand_in_picture(
        &mut self,
        gpu: &Gpu,
        clip: Option<&splice_model::schema::Clip>,
        m: &splice_model::schema::Media,
        layer: &LayerPlan,
        readable: bool,
        time: Time,
        pick: Pick,
        strict: Strictness,
        report: &mut FrameReport,
    ) -> Result<Option<Picture>> {
        use crate::raw_proxy::StandInOf;
        let Some(proxy) = self.raw_stand_in(clip, m, readable) else { return Ok(None) };
        let path = proxy.path.as_path();
        let t0 = Instant::now();
        let (mut frame, mut id, n) = match self.source_frame(path, time, pick, self.reduce_for(strict)) {
            Ok(got) => got,
            Err(e @ (EngineError::Cancelled | EngineError::Preparing)) => return Err(e),
            Err(e) => {
                log::warn!("a proxy cannot be read: {e}");
                return Ok(None);
            }
        };
        report.timings.decode_ms += t0.elapsed().as_secs_f64() * 1e3;
        report.sources.push((layer.clip.to_string(), path.display().to_string(), n));
        self.ahead.read(path, &frame);
        let look = match proxy.of {
            StandInOf::Same => None,
            StandInOf::Another => Some("this is a proxy made with other RAW settings"),
            StandInOf::Attached if crate::raw_proxy::look_of(clip, m).1 => None,
            StandInOf::Attached => Some("this is the attached proxy, without the clip's RAW settings"),
        };
        if let Some(look) = look {
            self.say(layer, &[format!("{}: its original cannot be shown: {look}", m.name)], report);
        }
        let own = self.sources.get(path).map(|s| (s.developed.clone(), s.camera, s.border));
        let (mut developed, camera, border) = own.unwrap_or_default();
        if proxy.of == StandInOf::Attached
            && camera == Some("blackmagic-film5")
            && crate::camera_raw::format_of(m) == splice_raw::RawFormat::Braw
        {
            // The camera's own, in the log the library develops the clip into: read as that is.
            developed = Some(splice_media::proxy::Developed {
                space: "bmd_wide_gamut_gen5".into(),
                gamma: "bmd_film_gen5".into(),
                library: true,
            });
        }
        let read = match &developed {
            Some(d) => self.developed_reading(d, clip, m, layer),
            None => {
                camera.and_then(|c| splice_media::camera::input_override(c, false, &frame.color)).unwrap_or_default()
            }
        };
        // An attached one is placed as the original is, without the black that a camera puts around a
        // picture of another shape than its proxies have. (The film itself shows it, elsewhere.)
        let size = crate::raw::media_size(m).filter(|_| proxy.of == StandInOf::Attached);
        let border = border.filter(|_| size.is_some());
        if let Some(size) = size {
            // (One file can be attached to clips of different sizes.)
            id = SourceId::shown_as(id, size, border.is_none());
        }
        let id = SourceId::with_color(id, &read);
        if let Some(g) = self.gpu_frames.get((id, n)) {
            return Ok(Some(Picture::developed(g, (id, n))));
        }
        if let Some(b) = border {
            // (Only now: it is a copy of the picture.)
            frame = match frame.without(&b) {
                Ok(f) => f,
                Err(e) => {
                    log::warn!("a proxy cannot be read: {e}");
                    return Ok(None);
                }
            };
        }
        frame.full = size.unwrap_or(frame.full);
        frame.color = frame.color.with_override(&read);
        let t1 = Instant::now();
        let g = Arc::new(self.uploader.upload(gpu, &frame)?);
        report.timings.upload_ms += t1.elapsed().as_secs_f64() * 1e3;
        self.gpu_frames.put((id, n), g.clone());
        Ok(Some(Picture::developed(g, (id, n))))
    }

    /// How a proxy's picture, developed into `d`, is read for a layer: as the original's would be.
    fn developed_reading(
        &self,
        d: &splice_media::proxy::Developed,
        clip: Option<&splice_model::schema::Clip>,
        m: &splice_model::schema::Media,
        layer: &LayerPlan,
    ) -> ColorOverride {
        let s = crate::camera_raw::effective(clip, m, crate::camera_raw::format_of(m));
        let hdr = self.program.is_some();
        let color = match &layer.input {
            // (An input colour is read into the library's pictures only, proxy or not.)
            Some(_) if d.library => bridge_reading(&s, false, &[], layer, hdr),
            _ => crate::raw_proxy::color_of(d, clip, m, &s, has_input_lut(layer), hdr),
        };
        ColorOverride { primaries: Some(color.primaries), transfer: Some(color.transfer), ..Default::default() }
    }

    /// The file a clip of `m` is shown from, and whether it is camera RAW to develop.
    pub(crate) fn shown_file(
        &mut self,
        clip: Option<&splice_model::schema::Clip>,
        m: &splice_model::schema::Media,
    ) -> Option<(PathBuf, bool)> {
        if let Some(s) = self.raw_stand_in(clip, m, true) {
            return Some((s.path, false));
        }
        let Some(path) = self.resolve(m) else { return self.raw_stand_in(clip, m, false).map(|s| (s.path, false)) };
        let raw = self.is_raw(m, &path);
        if raw
            && self.raw.unreadable(&path)
            && let Some(s) = self.raw_stand_in(clip, m, false)
        {
            return Some((s.path, false));
        }
        Some((path, raw))
    }

    /// The monitor's picture for a RAW clip it cannot show, and why.
    fn raw_slate(
        &mut self,
        gpu: &Gpu,
        m: &splice_model::schema::Media,
        layer: &LayerPlan,
        why: String,
        report: &mut FrameReport,
    ) -> Result<RawPicture> {
        let n = Notice { clip: Some(layer.clip.clone()), kind: NoticeKind::NoPicture(why) };
        self.note(std::slice::from_ref(&n));
        report.notices.push(n);
        self.raw.failures += 1;
        let slate = crate::raw::slate(m);
        let key = (SourceId(0x51a7e ^ u64::from(slate.width) << 32 ^ u64::from(slate.height) << 48), 0);
        if let Some(g) = self.gpu_frames.get(key) {
            return Ok(RawPicture::Drawn(Some(Picture::developed(g, key))));
        }
        let g = Arc::new(self.uploader.upload(gpu, &slate)?);
        self.gpu_frames.put(key, g.clone());
        Ok(RawPicture::Drawn(Some(Picture::developed(g, key))))
    }

    /// Names the clip's settings its decoder cannot apply.
    fn raw_unapplied(
        &mut self,
        m: &splice_model::schema::Media,
        layer: &LayerPlan,
        clip: Option<&splice_model::schema::Clip>,
        tool: &str,
        ignored: &[&str],
        report: &mut FrameReport,
    ) {
        let who = clip
            .and_then(|c| c.extra.get("name").and_then(|v| v.as_str()).map(str::to_owned))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                Path::new(&m.name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
            });
        // What Splice switches off for every clip, so that the picture is what the settings say.
        for (key, what) in [("clipLut", "the clip's own LUT"), ("gamutCompression", "the gamut compression")] {
            if ignored.contains(&key) {
                self.say(layer, &[format!("{who}: {tool} does not switch off {what}")], report);
            }
        }
        let ignored: Vec<&str> =
            ignored.iter().copied().filter(|k| !matches!(*k, "clipLut" | "gamutCompression")).collect();
        if ignored.is_empty() {
            return;
        }
        let names: Vec<&str> = ignored
            .iter()
            .map(|k| match *k {
                "iso" => "ISO",
                "kelvin" => "color temperature",
                "colorSpace" => "color space",
                "highlightRecovery" => "highlight recovery",
                "debayer" => "debayer quality",
                other => other,
            })
            .collect();
        let words = format!("{who}: {tool} can't apply {} — exported with camera values", names.join(", "));
        self.say(layer, &[words], report);
    }

    /// A Blackmagic RAW picture, developed by the installed library in the bridge's process.
    #[allow(clippy::too_many_arguments)]
    fn bridge_picture(
        &mut self,
        gpu: &Gpu,
        m: &splice_model::schema::Media,
        layer: &LayerPlan,
        clip: Option<&splice_model::schema::Clip>,
        path: &Path,
        settings: &splice_raw::RawSettings,
        n: u64,
        strict: Strictness,
        report: &mut FrameReport,
    ) -> Result<RawPicture> {
        use crate::raw;
        let export = strict == Strictness::Export;
        let t0 = Instant::now();
        let identity = self.raw.source(path).map_or(0, |s| s.identity);
        let scale = if export { 1 } else { bridge_scale(settings, self.reduce) };
        let source = raw::source_id(identity ^ 0xb4a3, settings, scale);
        // The picture's colour is known with the library's answer to the settings, which is the same
        // for all of a clip's frames.
        let turned = crate::camera_raw::turned(clip, m, true, settings);
        let hdr = self.program.is_some();
        let color_of = |refused: &[&str]| bridge_reading(settings, turned, refused, layer, hdr);
        let key = |c: &ColorInfo| {
            let known = ColorOverride {
                matrix: Some(c.matrix),
                range: Some(c.range),
                primaries: Some(c.primaries),
                transfer: Some(c.transfer),
            };
            SourceId::with_color(source, &known)
        };
        let tell = |e: &mut Engine, refused: &[&'static str], report: &mut FrameReport| {
            report.raw_refused.push((layer.clip.clone(), refused.to_vec()));
            // (The camera's values are not the user's to miss; the rest is asked for in every clip.)
            let camera = |k: &str| matches!(k, "iso" | "exposure" | "kelvin" | "tint" | "highlightRecovery");
            let ignored: Vec<&str> =
                refused.iter().copied().filter(|k| settings.decode_using_clip || !camera(k)).collect();
            if !ignored.is_empty() {
                e.raw_unapplied(m, layer, clip, "Blackmagic's library", &ignored, report);
            }
        };
        let known = self.raw.refused.get(&source).cloned();
        let id = key(&color_of(known.as_deref().unwrap_or_default()));
        // The frame itself, or the one that stands for it if the camera dropped it.
        let (wanted, mut asked) = (n, 0);
        let (n, picture) = loop {
            let shown = self.raw.stand_in(path, wanted).filter(|_| asked <= MOST_DROPPED);
            let Some(shown) = shown else {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let why = match asked > MOST_DROPPED {
                    true => {
                        format!("{name}: the camera dropped frame {wanted} and more than {MOST_DROPPED} beside it.")
                    }
                    false => format!("{name}: the camera dropped every frame of this clip."),
                };
                return if export { Err(EngineError::Plan(why)) } else { self.raw_slate(gpu, m, layer, why, report) };
            };
            if known.is_some()
                && let Some(g) = self.gpu_frames.get((id, shown))
            {
                let have = &self.gpu_frames;
                self.raw.bridge_ahead(path, settings, scale, wanted, |k| have.has((id, k)));
                break (shown, Err(g));
            }
            let have = &self.gpu_frames;
            match self.raw.bridge_frame(path, settings, scale, shown, wanted, export, |k| have.has((id, k))) {
                Ok(Some(p)) => break (shown, Ok(p)),
                Ok(None) => asked += 1,
                Err(EngineError::Plan(why)) if !export => return self.raw_slate(gpu, m, layer, why, report),
                Err(e) => return Err(e),
            }
        };
        report.sources.push((layer.clip.to_string(), path.display().to_string(), n));
        if n != wanted {
            let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let kind = NoticeKind::Dropped { file, first: wanted, last: wanted, shown: n };
            let notice = Notice { clip: Some(layer.clip.clone()), kind };
            self.note(std::slice::from_ref(&notice));
            report.notices.push(notice);
        }
        let picture = match picture {
            Ok(p) => p,
            Err(there) => {
                tell(self, known.as_deref().unwrap_or_default(), report);
                return Ok(RawPicture::Drawn(Some(Picture::developed(there, (id, n)))));
            }
        };
        report.timings.decode_ms += t0.elapsed().as_secs_f64() * 1e3;
        let refused = picture.unapplied.clone();
        tell(self, &refused, report);
        let color = color_of(&refused);
        if self.raw.refused.len() > 256 {
            self.raw.refused.clear();
        }
        self.raw.refused.insert(source, refused);
        let t1 = Instant::now();
        let video = raw::bridge_video(picture, color);
        let g = Arc::new(self.uploader.upload(gpu, &video)?);
        raw::bridge_done(video);
        report.timings.upload_ms += t1.elapsed().as_secs_f64() * 1e3;
        let key = (key(&color), n);
        self.gpu_frames.put(key, g.clone());
        Ok(RawPicture::Drawn(Some(Picture::developed(g, key))))
    }

    /// What every camera RAW layer of `plan` (nests inside included) develops from: its
    /// clip's settings, its source's fingerprint (refreshed first if the frame it shows changed
    /// on disk) and the debayer scale `strict` uses. Part of the nest cache key.
    pub(crate) fn raw_identities(
        &mut self,
        seq: &Project,
        plan: &FramePlan,
        strict: Strictness,
        out: &mut Vec<u64>,
    ) -> Result<()> {
        for l in plan.layers() {
            match &l.content {
                Content::Video { .. } | Content::Still { .. } => {
                    let (media, time, pick) = match &l.content {
                        Content::Video { media, time, pick, .. } => (media, *time, *pick),
                        Content::Still { media, .. } => (media, Time::ZERO, Pick::First),
                        _ => continue,
                    };
                    let Some(m) = seq.media_by_id(media) else { continue };
                    let clip = seq.clip(&l.clip).map(|c| c.as_ref());
                    if strict != Strictness::Export
                        && let Some((path, false)) = self.shown_file(clip, m)
                        && self.options.raw_stand_ins.is_some()
                        && m.raw == Some(true)
                    {
                        // A proxy: which, and how it is read.
                        use std::hash::{Hash, Hasher};
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        let s = crate::camera_raw::effective(clip, m, crate::camera_raw::format_of(m));
                        let turned = [true, false].map(|l| crate::camera_raw::turned(clip, m, l, &s));
                        (&path, self.stamp_of(&path), s.key(), turned).hash(&mut h);
                        out.push(h.finish());
                        continue;
                    }
                    let Some(path) = self.resolve(m) else { continue };
                    let Some(format) = self.raw.format(m, &path) else { continue };
                    let n = crate::raw::frame_at(self.raw.open(m, &path, format)?, time, pick);
                    self.raw.refresh_if_changed(m, &path, n, strict == Strictness::Export)?;
                    let identity = self.raw.source(&path).map_or(0, |s| s.identity);
                    let settings = crate::raw::settings_for(clip, m, format).ok();
                    let step = match (&settings, strict) {
                        (_, Strictness::Export) | (None, _) => 1,
                        (Some(s), _) => s.debayer.scale().max(1 << self.reduce),
                    };
                    let key =
                        settings.map_or(0, |s| s.key() ^ crate::camera_raw::turned_key(clip, m, &s).rotate_left(23));
                    out.push(identity ^ key.rotate_left(17) ^ (step as u64).rotate_left(41));
                }
                Content::Nested { media, plan } => {
                    if let Some(child) = seq.media_by_id(media).and_then(|m| m.nested_project.clone()) {
                        self.raw_identities(&child, plan, strict, out)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// For the export's programme decision: `None` for ordinary media; `Some(None)` for a RAW
    /// source developed here or by its decoder (BT.709); `Some(Some(proxy))` for one with no
    /// decoder that plays its attached proxy instead.
    pub(crate) fn raw_source_for_programme(
        &mut self,
        m: &splice_model::schema::Media,
        path: &Path,
    ) -> Result<Option<Option<PathBuf>>> {
        let Some(format) = self.raw.format(m, path) else { return Ok(None) };
        let missing = matches!(self.raw.open(m, path, format)?.kind, crate::raw::Kind::Missing(_));
        if missing
            && let Some(proxy) =
                m.extra.get("rawAttachedProxy").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).and_then(|s| {
                    let mut stand_in = m.clone();
                    stand_in.path = None;
                    stand_in.original_src = None;
                    stand_in.src = s.to_owned();
                    self.resolve(&stand_in)
                })
        {
            return Ok(Some(Some(proxy)));
        }
        Ok(Some(None))
    }

    /// Whether a media item is read as camera RAW.
    pub(crate) fn is_raw(&mut self, m: &splice_model::schema::Media, path: &Path) -> bool {
        self.raw.format(m, path).is_some()
    }

    /// Starts reading a RAW layer's frames ahead (playback); `None` for ordinary media.
    pub(crate) fn raw_ahead(
        &mut self,
        m: &splice_model::schema::Media,
        path: &Path,
        time: Time,
        pick: Pick,
        step: i64,
    ) -> Option<()> {
        let format = self.raw.format(m, path)?;
        self.raw_step = if step == 0 { 1 } else { step };
        if self.raw.warm(path, format) {
            return Some(());
        }
        let Ok(src) = self.raw.open(m, path, format) else { return Some(()) };
        let n = crate::raw::frame_at(src, time, pick) as i64;
        let frames = src.frames as i64;
        let ahead: Vec<u64> = (0..=RAW_AHEAD)
            .map(|k| n + k * self.raw_step)
            .filter(|&k| k >= 0 && k < frames)
            .map(|k| k as u64)
            .collect();
        self.raw.prefetch(path, &ahead);
        Some(())
    }

    /// A source's frame count and length, RAW or not (the export's footage checks).
    pub fn media_length(&mut self, m: &splice_model::schema::Media, path: &Path) -> Result<(u64, Time)> {
        if let Some(format) = self.raw.format(m, path) {
            let src = self.raw.open(m, path, format)?;
            return Ok((src.frames, src.rate.frames(src.frames as i64)));
        }
        self.source_length(path)
    }

    /// The frame number a source time picks, and the source's identity.
    pub(crate) fn locate(&mut self, path: &Path, time: Time, pick: Pick) -> Result<(SourceId, u64)> {
        let src = self.open(path)?;
        let n = plan::frame_shown(&src.index, src.start_offset, time, pick) as u64;
        Ok((src.id, n.min(src.frames.saturating_sub(1))))
    }

    /// Open sources and target sizes held (tests and diagnostics).
    pub fn held(&self) -> (usize, usize) {
        (self.sources.len(), self.scratch.len())
    }

    /// The key of a file's frames as they are decoded now (halved, for a monitor that asks for it),
    /// and how many it has.
    pub(crate) fn frames_of(&mut self, path: &Path) -> Result<(SourceId, u64)> {
        let reduce = self.reduce_for(self.drawing);
        self.open(path).map(|s| (SourceId::reduced(s.id, reduce), s.frames))
    }

    /// Engine frames begun (what is kept for a frame or two goes by it).
    pub(crate) fn frame_count(&self) -> u64 {
        self.frame.get()
    }

    /// Whether `path` is open (its index read): [`Engine::locate`] answers without a demux pass.
    pub(crate) fn is_open(&self, path: &Path) -> bool {
        self.sources.contains_key(path)
    }

    /// The index of an open source, and its frames per second.
    pub(crate) fn index_of(&self, path: &Path) -> Option<(Arc<FrameIndex>, Option<f64>)> {
        self.sources.get(path).map(|s| (s.index.clone(), s.rate.map(|r| r.as_f64())))
    }

    /// Gives an open source's decoder back to the pool: a playback worker decodes the file now.
    pub(crate) fn hand_over(&mut self, path: &Path) {
        if let Some(s) = self.sources.get_mut(path) {
            s.decoder = None;
            s.last = None;
        }
    }

    /// Drops every decoded frame of a source, whole and reduced.
    fn forget_frames(&self, id: SourceId) {
        for halvings in 0..=splice_media::reduce::MAX_HALVINGS {
            self.cache.forget(SourceId::reduced(id, halvings));
        }
    }

    /// Opens a decoder of `path` with `open`. While playing, a file that did not open is not tried
    /// again for each picture (it may take a disk seconds to say so).
    pub(crate) fn try_open(
        &mut self,
        path: &Path,
        open: impl FnOnce(&mut Engine) -> splice_media::Result<PooledDecoder>,
    ) -> Result<PooledDecoder> {
        let stamp = self.stamp_of(path);
        let failed = |e| EngineError::Media(path.display().to_string(), e);
        if let Some((at, of, e)) = self.unopened.get(path)
            && self.in_session
            && *of == stamp
            && at.elapsed() < REOPEN
        {
            return Err(failed(e.clone()));
        }
        match open(self) {
            Ok(d) => {
                self.unopened.remove(path);
                Ok(d)
            }
            Err(e) => {
                self.unopened.insert(path.to_path_buf(), (Instant::now(), stamp, e.clone()));
                Err(failed(e))
            }
        }
    }

    fn open(&mut self, path: &Path) -> Result<&mut Source> {
        self.uses += 1;
        let uses = self.uses;
        let frame = self.frame.get();
        let stamp = self.stamp_of(path);
        // A file changed since it was opened (or whose stamp cannot be read, which counts as
        // changed), checked once per engine frame: its decoder (closed, not pooled), its index,
        // its decoded and prefetched frames go; it is opened again.
        if let Some(src) = self.sources.get_mut(path)
            && src.checked != frame
        {
            src.checked = frame;
            if stamp.is_none() || src.stamp != stamp {
                let id = src.id;
                drop(self.sources.remove(path));
                self.pool.forget(path);
                self.forget_frames(id);
                self.prefetched.retain(|(p, _), _| p != path);
                // Uploaded frames are keyed with each media item's colour reading: all go (a
                // rare event; they are uploaded again as they are shown).
                self.gpu_frames.clear();
                self.denoise.clear();
            }
        }
        if !self.sources.contains_key(path) {
            while self.sources.len() >= MAX_OPEN_SOURCES {
                let oldest = self.sources.iter().min_by_key(|(_, s)| s.used).map(|(p, _)| p.clone());
                match oldest {
                    Some(p) => {
                        self.sources.remove(&p);
                    }
                    None => break,
                }
            }
            let reduce = self.reduce_for(self.drawing);
            let decoder = self.try_open(path, |e| e.pool.checkout_at(path, reduce))?;
            let info = decoder.info();
            let start_offset = info.start_offset.to_time_nearest().unwrap_or(Time::ZERO);
            let frames = info.frame_count as u64;
            let id = decoder.whole_source_id().unwrap_or_else(|| SourceId::for_path(path).unwrap_or(SourceId(0)));
            let (size, par) = ((info.width, info.height), info.sample_aspect_ratio.map(|r| r.to_f64()));
            let (rate, index) = (info.model_frame_rate(), decoder.index().clone());
            let (developed, camera, border) = (info.developed.clone(), info.camera, info.border);
            self.sources.insert(
                path.to_path_buf(),
                Source {
                    decoder: Some(decoder),
                    index,
                    rate,
                    id,
                    start_offset,
                    frames,
                    size,
                    par: crate::follow::par(par),
                    developed,
                    camera,
                    border,
                    last: None,
                    used: uses,
                    stamp,
                    checked: frame,
                },
            );
        }
        let src = self.sources.get_mut(path).expect("inserted");
        src.used = uses;
        Ok(src)
    }

    /// Decodes (or finds) the frame of `path` shown at source `time`, halved up to `reduce`
    /// times: the frame, its cache key and its number (a playback session may have put another
    /// frame in the place of one that is late).
    fn source_frame(&mut self, path: &Path, time: Time, pick: Pick, reduce: u8) -> Result<(VideoFrame, SourceId, u64)> {
        let (whole, n) = self.locate(path, time, pick)?;
        let id = SourceId::reduced(whole, reduce);
        if let Some((f, decoded, halved)) = self.prefetched.get(&(path.to_path_buf(), n)).cloned()
            && decoded.is_some()
            && decoded == self.stamp_of(path)
        {
            let f = match f {
                Decoded::Picture(f) => f,
                Decoded::Lost(_, e) => return Err(EngineError::Media(path.display().to_string(), e)),
            };
            // Kept as what it is, not as what was asked for.
            let id = SourceId::reduced(whole, halved);
            self.cache.insert(id, &f);
            let n = f.frame_number;
            return Ok((f, id, n));
        }
        Ok((self.frame_numbered(path, id, n, reduce)?, id, n))
    }

    /// Decodes (or finds) frame `n` of `path`, halved up to `reduce` times, whose key is `id`.
    pub(crate) fn frame_numbered(&mut self, path: &Path, id: SourceId, n: u64, reduce: u8) -> Result<VideoFrame> {
        if let Some(f) = self.cache.get(id, n) {
            return Ok(f);
        }
        let (cache, pool, keep_passed) = (self.cache.clone(), self.pool.clone(), self.keep_passed);
        let src = self.open(path)?;
        let err = |e| EngineError::Media(path.display().to_string(), e);
        if src.decoder.as_ref().is_none_or(|d| d.reduce() != reduce) {
            // The old one back to the pool first: its threads make room.
            (src.decoder, src.last) = (None, None);
            src.decoder = Some(pool.checkout_at(path, reduce).map_err(err)?);
        }
        let decoder = src.decoder.as_mut().expect("checked out above");
        let frame = match src.last {
            Some(last)
                if n > last
                    && n - last <= DECODE_AHEAD
                    && src.index.seek_start(n) <= last.saturating_add(SEEK_SAVES) =>
            {
                let mut got = None;
                while let Some(f) = decoder.next_frame().map_err(err)? {
                    src.last = Some(f.frame_number);
                    if keep_passed {
                        cache.insert(id, &f);
                    }
                    if f.frame_number >= n {
                        got = Some(f);
                        break;
                    }
                }
                match got {
                    Some(f) if f.frame_number == n => f,
                    _ => {
                        let f = decoder.seek_frame(n).map_err(err)?;
                        src.last = Some(n);
                        f
                    }
                }
            }
            _ => {
                let f = decoder.seek_frame(n).map_err(err)?;
                src.last = Some(n);
                f
            }
        };
        self.cache.insert(id, &frame);
        Ok(frame)
    }

    /// The decoded frame count and length of a source (for the export's handle checks).
    pub fn source_length(&mut self, path: &Path) -> Result<(u64, Time)> {
        let src = self.open(path)?;
        let index = src.index.clone();
        let last = index.pts.last().copied().unwrap_or(0);
        let end = index.time_of_model(last).unwrap_or_else(|e| e.nearest.unwrap_or(Time::ZERO));
        let one = src.rate.map(|r| r.frame()).unwrap_or(Time::ZERO);
        Ok((src.frames, src.start_offset + end + one))
    }
}

/// A picture of `w`×`h` turned over: left and right, top and bottom.
pub(crate) fn mirror([across, up]: [bool; 2], w: u32, h: u32) -> splice_render::Affine {
    let of = |on: bool, n: u32| if on { (-1.0, f64::from(n)) } else { (1.0, 0.0) };
    let ((a, c), (e, f)) = (of(across, w), of(up, h));
    splice_render::Affine { a, c, e, f, ..splice_render::Affine::IDENTITY }
}

/// Moves the masks and windows of `l` that go along with something; `map`: the pixels of its
/// picture (of that size) to the frame's.
fn moved_masks(
    l: &mut LayerPlan,
    masks: &mut [splice_render::Mask],
    map: &splice_render::Affine,
    size: ((u32, u32), f64),
    frame: (u32, u32),
) -> Vec<(splice_model::track::Target, splice_render::Affine)> {
    use splice_model::track::Target;
    let aspect = f64::from(size.0.0) * size.1 / f64::from(size.0.1.max(1));
    let mut out = Vec::new();
    for f in std::mem::take(&mut l.follows) {
        if let (Some((target, nth)), Some(by)) = (f.what, &f.now) {
            let mask = match target {
                Target::Mask(_) => nth.and_then(|n| masks.get_mut(n)),
                Target::Window(id) => {
                    l.secondaries.iter_mut().find(|s| s.id == id).and_then(|s| s.drawn.window.as_mut())
                }
            };
            if let Some(m) = mask
                && let Some(pose) = crate::follow::in_picture(by, [m.x, m.y], map, size, frame)
            {
                out.push((target, crate::follow::move_mask(m, &pose, aspect)));
            }
        }
        l.follows.push(f);
    }
    out
}

/// The same for an adjustment, whose masks are on the frame.
fn follow_on_frame(
    plan: &FramePlan,
    l: &mut LayerPlan,
    masks: &mut [splice_render::Mask],
) -> Vec<(splice_model::track::Target, splice_render::Affine)> {
    let frame = (plan.width, plan.height);
    moved_masks(l, masks, &splice_render::Affine::IDENTITY, (frame, 1.0), frame)
}

/// From the samples of a frame to the pixels of the picture it shows, and back.
fn to_full(frame: &GpuFrame) -> splice_render::Affine {
    let (w, h) = frame.full;
    if (w, h) == (frame.width, frame.height) {
        return splice_render::Affine::IDENTITY;
    }
    splice_render::Affine::scale(f64::from(w) / f64::from(frame.width), f64::from(h) / f64::from(frame.height))
}

fn from_full(frame: &GpuFrame) -> splice_render::Affine {
    to_full(frame).inverse().unwrap_or(splice_render::Affine::IDENTITY)
}

/// Every stabilised layer's analysis in a plan, nests inside included.
fn stabilised_layers(plan: &FramePlan, f: &mut dyn FnMut(&str)) {
    for l in plan.layers() {
        if let Some(s) = l.fx.as_ref().and_then(|x| x.stabilize.as_ref()) {
            f(&s.analysis);
        }
        for s in l.goes_by().iter().filter_map(|t| t.stabilize) {
            f(&s.analysis);
        }
        if let Content::Nested { plan, .. } = &l.content {
            stabilised_layers(plan, f);
        }
    }
}

/// Working textures of size `w`×`h` from `list` (most recently used last, at most `limit`
/// sizes).
fn scratch_in(
    list: &mut Vec<((u32, u32), [wgpu::Texture; 2])>,
    limit: usize,
    gpu: &Gpu,
    w: u32,
    h: u32,
) -> Result<[wgpu::Texture; 2]> {
    if let Some(i) = list.iter().position(|(size, _)| *size == (w, h)) {
        let entry = list.remove(i);
        let pair = entry.1.clone();
        list.push(entry);
        return Ok(pair);
    }
    let pair = [splice_render::Compositor::target(gpu, w, h)?, splice_render::Compositor::target(gpu, w, h)?];
    list.push(((w, h), pair.clone()));
    while list.len() > limit {
        list.remove(0);
    }
    Ok(pair)
}

/// How a media item asks for its source's untagged colour to be read: `colorMatrix`
/// (`bt709` or `bt601`, the reference's field), and `colorRange` (`tv`/`limited`, `pc`/`full`),
/// `colorPrimaries` and `colorTransfer` (FFmpeg's names) when a project carries them.
pub fn color_interpretation(media: &splice_model::schema::Media) -> ColorOverride {
    use splice_media::{Matrix, Primaries, Range, Transfer};
    let text = |k: &str| media.extra.get(k).and_then(|v| v.as_str()).map(str::to_ascii_lowercase);
    ColorOverride {
        matrix: match media.color_matrix.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("bt709") => Some(Matrix::Bt709),
            Some("bt601" | "smpte170m" | "bt470bg") => Some(Matrix::Bt601),
            Some("bt2020" | "bt2020nc") => Some(Matrix::Bt2020Ncl),
            _ => None,
        },
        range: match text("colorRange").as_deref() {
            Some("tv" | "limited" | "mpeg") => Some(Range::Limited),
            Some("pc" | "full" | "jpeg") => Some(Range::Full),
            _ => None,
        },
        primaries: match text("colorPrimaries").as_deref() {
            Some("bt709") => Some(Primaries::Bt709),
            Some("smpte170m") => Some(Primaries::Smpte170m),
            Some("bt470bg") => Some(Primaries::Bt470bg),
            Some("bt2020") => Some(Primaries::Bt2020),
            Some("smpte432" | "p3") => Some(Primaries::DisplayP3),
            _ => None,
        },
        transfer: match text("colorTransfer").as_deref() {
            Some("bt709" | "smpte170m" | "bt2020-10" | "bt2020-12") => Some(Transfer::Bt709),
            Some("iec61966-2-1" | "srgb") => Some(Transfer::Srgb),
            Some("smpte2084" | "pq") => Some(Transfer::Pq),
            Some("arib-std-b67" | "hlg") => Some(Transfer::Hlg),
            Some("linear") => Some(Transfer::Linear),
            _ => None,
        },
    }
}

/// A matrix that replaces the stream's own tag on the grade path (`colorMatrixOverride`, written
/// by [`crate::reference::apply_reference_colour_rule`] for 240M- and FCC-tagged sources of
/// reference projects, which the reference's grade reads as BT.601; an ungraded clip keeps the
/// tag, as FFmpeg reads it there).
pub fn forced_interpretation(media: &splice_model::schema::Media) -> ColorOverride {
    let matrix = match media
        .extra
        .get(crate::reference::MATRIX_OVERRIDE_FIELD)
        .and_then(|v| v.as_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("bt601") => Some(splice_media::Matrix::Bt601),
        Some("bt709") => Some(splice_media::Matrix::Bt709),
        _ => None,
    };
    ColorOverride { matrix, ..Default::default() }
}

/// A frame's colour (`tagged`: as its stream has it) as its media item reads it, before an input
/// colour: the monitors, thumbnails and exports all go by this.
pub fn read_as(tagged: ColorInfo, interpretation: &ColorOverride, forced: &ColorOverride) -> ColorInfo {
    apply_interpretation(if forced.is_empty() { tagged } else { tagged.with_override(forced) }, interpretation)
}

/// Applies an interpretation to the values the stream did not tag (a tag wins, as in the
/// reference's `source_matrix`).
pub fn apply_interpretation(color: ColorInfo, o: &ColorOverride) -> ColorInfo {
    let g = color.guessed;
    let only_guessed = ColorOverride {
        matrix: o.matrix.filter(|_| g.matrix),
        range: o.range.filter(|_| g.range),
        primaries: o.primaries.filter(|_| g.primaries),
        transfer: o.transfer.filter(|_| g.transfer),
    };
    if only_guessed.is_empty() { color } else { color.with_override(&only_guessed) }
}

/// What a media item's input colour replaces of a frame's `color` (`splice_media::camera`), which
/// the stream gave as `tagged`: a matrix only the project supplies (`colorMatrix`, which the
/// reference's rule writes on every untagged source) is still a guess, and gives way. A valid
/// project names only input colours this version knows.
pub fn input_reading(
    input: &splice_model::input_color::InputColor,
    tagged: &ColorInfo,
    color: &ColorInfo,
) -> ColorOverride {
    let mut color = *color;
    color.guessed.matrix = tagged.guessed.matrix;
    splice_media::camera::input_override(&input.space, input.full_range, &color).unwrap_or_default()
}

/// A picture of one colour.
fn solid(w: u32, h: u32, rgba: [u8; 4]) -> VideoFrame {
    let data: Vec<u8> = (0..w * h).flat_map(|_| rgba).collect();
    rgba_frame(w, h, data)
}

/// Straight-alpha RGBA8 R'G'B' (BT.709 signal) as a frame.
/// A mask of a `w`×`h` frame as one of `picture`, which is another part of the frame's plane.
fn mask_on(m: &mut splice_render::Mask, picture: &Picture, w: u32, h: u32) {
    let scale = picture.title.map_or(1.0, |t| t.0);
    let (pw, ph) = (f64::from(picture.frame.width), f64::from(picture.frame.height));
    let (kx, ky) = (f64::from(w) * scale / pw, f64::from(h) * scale / ph);
    m.x = m.x * kx - picture.origin.0 / pw;
    m.y = m.y * ky - picture.origin.1 / ph;
    m.w *= kx;
    m.h *= ky;
    m.feather *= ky;
    m.expansion *= ky;
}

fn rgba_frame(w: u32, h: u32, data: Vec<u8>) -> VideoFrame {
    let layout = layout_of(Pixel::RGBA).expect("RGBA layout");
    let color = ColorInfo {
        matrix: splice_media::Matrix::Rgb,
        range: splice_media::Range::Full,
        primaries: splice_media::Primaries::Bt709,
        transfer: splice_media::Transfer::Bt709,
        chroma_location: splice_media::ChromaLocation::Left,
        guessed: Default::default(),
        overridden: Default::default(),
    };
    VideoFrame::from_planes(w, h, layout, vec![Plane { data, width: w, height: h, row_bytes: w as usize * 4 }], color)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_kept_are_bounded_but_never_dropped_while_they_show() {
        let title = |used, bytes| KeptTitle { picture: None, notes: Vec::new(), bytes, used };
        let mut c = TitleCache::default();
        for i in 0..TITLES as u64 + 10 {
            c.kept.insert(format!("{i}"), title(i, 1));
            c.trim(i);
        }
        assert_eq!(c.kept.len(), TITLES);
        assert!(!c.kept.contains_key("9") && c.kept.contains_key("10"), "the ones shown longest ago go");
        // Three huge ones in one frame all stay, and everything older goes.
        for k in ["a", "b", "c"] {
            c.kept.insert(k.into(), title(1000, TITLE_BYTES / 2));
        }
        c.trim(1000);
        assert_eq!(c.kept.len(), 3);
        c.trim(1001);
        assert!(c.kept.values().map(|t| t.bytes).sum::<usize>() <= TITLE_BYTES);
    }
}
