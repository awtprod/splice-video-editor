//! Video decoding with frame-exact seeking and optional hardware decode.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ffmpeg_next as ff;
use serde::Serialize;

use crate::color::{ColorInfo, ColorOverride, RawColor};
use crate::ffi::{self, HwApi, HwDevice, RawStreamProps};
use crate::frame::{
    AlphaMode, ContentLight, CpuPicture, DecoderKind, Family, FieldOrder, HwSurface, MasteringDisplay, Orientation,
    PixelLayout, Pixels, ScanType, VideoFrame, layout_of,
};
use crate::index::{FrameIndex, Keyframe, Numbering};
use crate::input::{InputOptions, MediaInput};
use crate::time::{Rational, Timestamp, rescale};
use crate::upright::Turn;
use crate::{Error, Result};

/// Which decoder to use.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum HwPreference {
    /// Software only.
    #[default]
    Software,
    /// The platform's hardware decoder if it supports the stream, else software.
    Auto,
    /// This API (and device string), else software.
    Api(HwApi, Option<String>),
}

impl HwPreference {
    fn candidates(&self) -> Vec<(HwApi, Option<String>)> {
        match self {
            HwPreference::Software => vec![],
            HwPreference::Api(api, dev) => vec![(*api, dev.clone())],
            HwPreference::Auto => {
                let mut v = Vec::new();
                if cfg!(target_os = "linux") {
                    let node = std::env::var("SPLICE_VAAPI_DEVICE").ok();
                    v.push((HwApi::Vaapi, node));
                }
                if cfg!(windows) {
                    v.push((HwApi::D3d11va, None));
                    v.push((HwApi::D3d12va, None));
                }
                v
            }
        }
    }
}

/// Most frame threads one decoder gets by default.
pub const DEFAULT_MAX_THREADS: usize = 8;

/// How a software decoder uses its threads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum ThreadKind {
    /// Slice threads for intra-only codecs that support them up to about 1080p (a seek costs
    /// one picture), frame threads otherwise (more throughput at UHD).
    #[default]
    Auto,
    /// One picture per thread: the most throughput, but a seek refills one picture per thread.
    Frame,
    /// Threads share each picture's slices (intra codecs): a picture comes out as soon as it
    /// is decoded.
    Slice,
}

/// Options for opening a video decoder.
#[derive(Clone, Debug, Default)]
pub struct VideoOptions {
    pub hw: HwPreference,
    /// Software decoder frame threads. `None` uses [`VideoOptions::default_threads`]. Hardware
    /// decoders always run one thread.
    ///
    /// **Budget.** Each frame thread holds its own decode state and reference pictures, so
    /// memory grows with threads × decoders: 24 decoders of 720p H.264 peaked at 1.97 GB with
    /// FFmpeg's automatic count (one thread per core each) and 0.55 GB with 2 threads each. A
    /// timeline that runs several decoders at once should split the machine between them with
    /// [`VideoOptions::threads_for`] (cores ÷ decoders, at least 1, at most
    /// [`DEFAULT_MAX_THREADS`]) until a shared decode pool exists.
    pub threads: Option<usize>,
    /// Frame or slice threads (see [`ThreadKind`]).
    pub thread_kind: ThreadKind,
    /// Per-source colour override (see [`ColorOverride`]).
    pub color: ColorOverride,
    /// How the file is opened (protocols, I/O deadline).
    pub input: InputOptions,
    /// Hand hardware-decoded frames back as surfaces ([`crate::Pixels::Hardware`]) instead of
    /// downloading them. The decoder then keeps [`VideoOptions::surfaces_in_flight`] extra
    /// surfaces so that many frames can be held (in a read-ahead queue) without starving it.
    pub hardware_frames: bool,
    /// Extra hardware surfaces for frames held outside the decoder (default 8 when
    /// `hardware_frames` is set).
    pub surfaces_in_flight: Option<u32>,
    /// Where frame indexes are cached between runs (`None`: always build them). A file seen
    /// before opens without scanning it ([`crate::IndexCache`]).
    pub index_cache: Option<Arc<crate::IndexCache>>,
    /// Halve each picture up to this many times (0: whole pictures, the default; see
    /// [`crate::reduce`]). For a monitor playing at a reduced resolution, never for an export.
    pub reduce: u8,
}

impl VideoOptions {
    /// Threads for one decoder on its own: the core count, at most [`DEFAULT_MAX_THREADS`].
    pub fn default_threads() -> usize {
        Self::threads_for(1)
    }

    /// Threads per decoder when `decoders` decoders share the machine.
    pub fn threads_for(decoders: usize) -> usize {
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        (cores / decoders.max(1)).clamp(1, DEFAULT_MAX_THREADS)
    }

    fn thread_count(&self) -> usize {
        self.threads.unwrap_or_else(Self::default_threads).max(1)
    }
}

/// A start timecode from the stream or container.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Timecode {
    /// As stored, e.g. "01:00:00:00" (";" before the frames for drop-frame).
    pub text: String,
    pub hours: u32,
    pub minutes: u32,
    pub seconds: u32,
    pub frames: u32,
    pub drop_frame: bool,
    /// Where it came from: "stream" (the video stream's metadata, which MOV fills from its
    /// tmcd track), "tmcd" (a separate timecode track), or "container" (MXF and others).
    pub source: &'static str,
}

impl Timecode {
    pub fn parse(text: &str, source: &'static str) -> Option<Timecode> {
        let drop_frame = text.contains(';') || text.matches('.').count() == 1;
        let parts: Vec<u32> = text.split([':', ';', '.']).map(|p| p.trim().parse().ok()).collect::<Option<_>>()?;
        let [hours, minutes, seconds, frames] = parts[..] else { return None };
        (minutes < 60 && seconds < 60).then(|| Timecode {
            text: text.to_string(),
            hours,
            minutes,
            seconds,
            frames,
            drop_frame,
            source,
        })
    }
}

/// Facts about the video stream.
#[derive(Clone, Debug, Serialize)]
pub struct VideoInfo {
    pub stream_index: usize,
    pub codec: String,
    pub profile: String,
    /// Size of the last decoded frame (the stream's declared size until one is decoded). A
    /// stream may change size or format mid-way; [`VideoInfo::format_changes`] counts it.
    pub width: u32,
    pub height: u32,
    /// FFmpeg pixel format of the last decoded frame (the declared one until one is decoded).
    pub pix_fmt: String,
    /// How often a decoded frame's size or pixel format differed from the previous one.
    pub format_changes: u32,
    /// Average frame rate, if the container knows it.
    pub frame_rate: Option<Rational>,
    pub time_base: Rational,
    /// The first shown frame's timestamp: the timeline origin to pass to
    /// [`crate::AudioDecoder::open`].
    pub start: Timestamp,
    /// Seconds from the container's start time to the first shown frame.
    pub start_offset: Rational,
    pub frame_count: usize,
    pub keyframe_count: usize,
    pub intra_only: bool,
    /// Pixel aspect ratio the stream declares (frames carry their own).
    pub sample_aspect_ratio: Option<Rational>,
    /// How its pictures are still to be turned ([`crate::VideoFrame::orientation`]).
    pub orientation: Orientation,
    /// How they lie in the file. The decoder gives them upright, and everything here (size, pixel
    /// aspect ratio, border) is of the upright picture.
    pub stored: Orientation,
    /// Field order the stream declares, `None` if progressive or unknown (frames carry their
    /// own [`ScanType`]).
    pub field_order: Option<FieldOrder>,
    /// The decoder outputs single fields (field-coded HEVC): every "frame" is one field at half
    /// height, and `frame_count`/`frame_rate` count fields.
    pub field_coded: bool,
    pub mastering_display: Option<MasteringDisplay>,
    pub content_light: Option<ContentLight>,
    pub timecode: Option<Timecode>,
    /// The input colour (`splice_model::input_color`) the container's camera tags name, if any.
    pub camera: Option<&'static str>,
    /// Who made the camera that wrote it, where the file says.
    pub maker: Option<String>,
    /// The focal length the file names, as it would be on a camera for 35 mm film, millimetres.
    pub focal_35mm: Option<f64>,
    /// What the file says is not part of its pictures. They have it all the same, and nothing here
    /// takes it off but [`VideoFrame::without`].
    pub border: Option<crate::frame::Border>,
    /// What a camera RAW clip's proxy was developed into ([`crate::proxy::make_of`]).
    pub developed: Option<crate::proxy::Developed>,
    /// Software decoder threads in use (1 for hardware).
    pub threads: usize,
}

/// How the pictures of the file at `path` lie in it, by what the file says of them all: none of them is read.
/// `None`: it cannot be opened, or has no pictures.
pub fn stored(path: &Path) -> Option<Orientation> {
    crate::init();
    let input = crate::input::open(path, &InputOptions::default()).ok()?;
    let stream = input.streams().best(ff::media::Type::Video)?.index();
    Some(ffi::stream_props(&input, stream).display_matrix.as_ref().map(ffi::orientation).unwrap_or_default())
}

/// Whether they lie otherwise than the decoder gives them ([`stored`]). `false` too if it cannot be opened.
pub fn is_turned(path: &Path) -> bool {
    stored(path).is_some_and(Orientation::is_turned)
}

impl VideoInfo {
    /// Whether its pictures lie otherwise in the file.
    pub fn is_turned(&self) -> bool {
        self.stored.is_turned()
    }

    /// The container's average rate as a project [`crate::FrameRate`], exactly (`None` when the
    /// container does not say, or the rate does not fit 32-bit terms).
    pub fn model_frame_rate(&self) -> Option<crate::FrameRate> {
        self.frame_rate.and_then(Rational::to_frame_rate)
    }

    /// [`VideoInfo::start_offset`] as a project [`crate::Time`], losslessly.
    pub fn model_start_offset(&self) -> std::result::Result<crate::Time, crate::InexactTime> {
        self.start_offset.to_time()
    }

    /// [`VideoInfo::start`] (the first shown frame's timestamp) as a project [`crate::Time`] on
    /// the stream's clock, losslessly.
    pub fn model_start(&self) -> std::result::Result<crate::Time, crate::InexactTime> {
        self.start.to_time()
    }
}

/// Why a decoder fell back to software.
#[derive(Clone, Debug, Serialize)]
pub struct HwStatus {
    pub active: Option<HwApi>,
    pub attempts: Vec<String>,
    /// Seeks the hardware decoder failed and software completed.
    pub software_seeks: u32,
}

/// Consecutive per-frame errors after which decoding gives up.
const MAX_CONSECUTIVE_ERRORS: u32 = 64;

pub struct VideoDecoder {
    path: PathBuf,
    input: MediaInput,
    input_options: InputOptions,
    stream: usize,
    decoder: ff::decoder::Video,
    /// The hardware decoder, parked while a software decoder completes a seek it failed.
    parked_hw: Option<ff::decoder::Video>,
    index: Arc<FrameIndex>,
    info: VideoInfo,
    stream_props: RawStreamProps,
    color_override: ColorOverride,
    /// The original this file is a proxy of ([`crate::proxy`]), and its own size.
    stands_for: Option<crate::proxy::Original>,
    own_size: (u32, u32),
    /// [`VideoOptions::reduce`].
    reduce: u8,
    threads: usize,
    hw: Option<HwDevice>,
    hw_status: HwStatus,
    keep_hw_frames: bool,
    thread_kind: ThreadKind,
    interrupt: crate::input::Interrupter,
    identity: Option<crate::index_cache::FileIdentity>,
    stream_format: bool,
    mxf: bool,
    /// What the times of an MXF file's packets are off by since it was last sought in by place.
    off: i64,
    eof_sent: bool,
    /// A picture decoded to see whether it covers the one before it (`next_raw`).
    ahead: Option<ff::frame::Video>,
    finished: bool,
    consecutive_errors: u32,
    scaler: Option<(ff::format::Pixel, u32, u32, ffi::Scaler)>,
    /// Output-order numbering: the number of the next frame the decoder outputs, and the keyframes
    /// (of the index) whose groups the last packet read and the last picture out are of.
    next_output: u64,
    group_read: Option<usize>,
    group_out: Option<usize>,
    /// The stream has pictures that come before ones they are predicted from.
    reorders: bool,
    /// Packet numbering: which packet of the stream the next one read is, if that is known.
    next_packet: Option<u64>,
    /// The first packet sent to the decoder since it was last positioned: its time, or with packet
    /// numbering which one it is (of those that are known).
    began: Option<i64>,
    /// The picture a seek came to instead of the one it was for: the next one given.
    passed: Option<ff::frame::Video>,
    last_format: Option<(u32, u32, String)>,
    /// Test hook: fail this many upcoming hardware decodes as the driver would.
    inject_hw_errors: u32,
    /// Statistics of the last seek.
    pub last_seek: SeekStats,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct SeekStats {
    pub attempts: u32,
    pub frames_decoded: u32,
    /// Per-frame decode errors met (and decoded past) during the seek.
    pub errors: u32,
    pub elapsed: Duration,
    /// The hardware decoder failed and software completed this seek.
    pub software_fallback: bool,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn open_decoder(
    input: &ff::format::context::Input,
    stream: usize,
    hw: Option<&HwDevice>,
    threads: usize,
    kind: ThreadKind,
    extra_surfaces: u32,
    tag_packets: bool,
    reduced: bool,
) -> Result<ff::decoder::Video> {
    let st = input.stream(stream).ok_or(Error::NoVideo)?;
    let mut ctx = ff::codec::Context::from_parameters(st.parameters())?;
    if tag_packets {
        // Numbering by packet: pictures carry the tag of the packet they come from.
        ffi::set_copy_opaque(&mut ctx);
    }
    if reduced {
        ffi::skip_loop_filter(&mut ctx);
    }
    if let Some(device) = hw {
        let codec = ff::decoder::find(ctx.id()).ok_or(Error::Unsupported("no decoder".into()))?;
        let fmt = ffi::hw_pix_fmt(&codec, device.api)
            .ok_or_else(|| Error::Unsupported(format!("{:?} cannot decode {:?}", device.api, ctx.id())))?;
        ffi::attach_hw_device(&mut ctx, device, fmt, extra_surfaces)?;
    }
    // Hardware decoders run single-threaded: with frame threads, a flush after a seek can hand
    // back surfaces whose decode was abandoned ("Failed to sync surface" on Intel VAAPI).
    //
    // Intra-only codecs that can split a picture into slices (ProRes, DNxHR, ...) can use slice
    // threads: every picture comes out as soon as it is decoded, so a seek or a step costs one
    // picture. With frame threads a seek first refills one picture per thread.
    let can_slice = ff::decoder::find(ctx.id())
        .is_some_and(|c| c.capabilities().contains(ff::codec::capabilities::Capabilities::SLICE_THREADS));
    let (w, h) = ffi::context_size(&ctx);
    let slices = can_slice
        && match kind {
            // Up to about 1080p: there slice threads decode fast enough for 60 fps and a seek
            // costs a quarter of what it does with frame threads (ProRes 422 HQ 1080p on 20
            // threads: 6.8 vs 21 ms). Above it frame threads keep up where slices do not (UHD
            // ProRes 422 HQ: 13 ms per picture with 8 frame threads, 23 with 8 slice threads),
            // and reverse play decodes chunks so it does not seek per frame.
            ThreadKind::Auto => ffi::codec_intra_only(ctx.id()) && (w as u64 * h as u64) <= 2048 * 1152,
            ThreadKind::Slice => true,
            ThreadKind::Frame => false,
        };
    ctx.set_threading(ff::codec::threading::Config {
        kind: if slices { ff::codec::threading::Type::Slice } else { ff::codec::threading::Type::Frame },
        count: if hw.is_some() { 1 } else { threads.max(1) },
    });
    // Packet timestamps are in the stream time base. FFmpeg 8.1 decoders drop frame timestamps
    // unless pkt_timebase says what they are in.
    ctx.set_time_base(st.time_base());
    let mut decoder = ctx.decoder();
    decoder.set_packet_time_base(st.time_base());
    Ok(decoder.video()?)
}

/// What the first picture the decoder outputs looks like.
struct Probe {
    pts: Option<i64>,
    interlaced: bool,
}

/// Decodes from the start until the first picture comes out (software, one thread), to find
/// which leading packets the decoder drops. Gives up after `MAX_PACKETS`.
fn probe_first_picture(
    path: &Path,
    stream: usize,
    index: &FrameIndex,
    options: &InputOptions,
) -> Result<Option<Probe>> {
    const MAX_PACKETS: usize = 2048;
    let mut input = crate::input::open(path, options)?;
    let mut decoder = open_decoder(&input, stream, None, 1, ThreadKind::Frame, 0, false, false)?;
    let mut sent = 0;
    let mut eof = false;
    loop {
        let mut frame = ff::frame::Video::empty();
        match decoder.receive_frame(&mut frame) {
            Ok(()) => {
                let props = ffi::frame_props(&frame);
                return Ok(Some(Probe { pts: VideoDecoder::frame_pts(&frame), interlaced: props.interlaced }));
            }
            Err(ff::Error::Eof) => return Ok(None),
            Err(ff::Error::Other { errno }) if errno == ff::ffi::EAGAIN => {}
            Err(_) => {}
        }
        if eof || sent >= MAX_PACKETS {
            return Ok(None);
        }
        input.arm();
        let mut packet = ff::Packet::empty();
        match packet.read(&mut input) {
            Ok(()) if packet.stream() == stream => {
                sent += 1;
                index.time_packet(&mut packet);
                let _ = decoder.send_packet(&packet);
            }
            Ok(()) | Err(ff::Error::InvalidData) => {}
            Err(ff::Error::Eof) => {
                let _ = decoder.send_eof();
                eof = true;
            }
            Err(e) => return Err(crate::input::map_err(e)),
        }
    }
}

/// When a packet's picture is shown (before anything else, if the file does not say).
fn packet_time(packet: &ff::Packet) -> i64 {
    packet.pts().or(packet.dts()).unwrap_or(i64::MIN)
}

fn timecode_of(input: &ff::format::context::Input, stream: usize) -> Option<Timecode> {
    let tag = |m: ff::DictionaryRef<'_>| m.get("timecode").map(str::to_string);
    if let Some(t) = input.stream(stream).and_then(|s| tag(s.metadata())) {
        return Timecode::parse(&t, "stream");
    }
    for s in input.streams() {
        if s.parameters().medium() == ff::media::Type::Data
            && let Some(t) = tag(s.metadata())
        {
            return Timecode::parse(&t, "tmcd");
        }
    }
    tag(input.metadata()).and_then(|t| Timecode::parse(&t, "container"))
}

/// The identity of a regular file (`None` for anything else: opening a FIFO to hash it would
/// block, and the input layer refuses non-files anyway).
pub(crate) fn identity_of(path: &Path) -> Option<crate::index_cache::FileIdentity> {
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    crate::index_cache::FileIdentity::of(path).ok()
}

/// Where the pictures of the files opened so far begin.
static STARTS: Mutex<Option<HashMap<crate::index_cache::FileIdentity, Timestamp>>> = Mutex::new(None);

fn remember_start(identity: Option<&crate::index_cache::FileIdentity>, info: &VideoInfo) {
    if let (Some(id), Ok(mut starts)) = (identity, STARTS.lock()) {
        starts.get_or_insert_default().insert(*id, info.start);
    }
}

/// [`VideoInfo::start`] of a file whose pictures this process has opened before (this version of
/// it): what its sound is placed by, without opening them again.
pub fn known_start(path: &Path) -> Option<Timestamp> {
    let id = identity_of(path)?;
    STARTS.lock().ok()?.as_ref()?.get(&id).copied()
}

fn is_field_codec(id: ff::codec::Id) -> bool {
    // FFmpeg's HEVC and VVC decoders output one picture per field for field-coded streams.
    matches!(id, ff::codec::Id::HEVC | ff::codec::Id::VVC)
}

impl VideoDecoder {
    /// Opens the best video stream of `path`.
    ///
    /// The file's identity ([`crate::FileIdentity`]) is read before and after opening; if it
    /// changed in between (the file was replaced while it was being opened or indexed), the
    /// open is retried, so a decoder and its index always describe one version of the file.
    /// [`VideoDecoder::identity`] is that version.
    pub fn open(path: impl AsRef<Path>, options: &VideoOptions) -> Result<VideoDecoder> {
        crate::init();
        let path = path.as_ref().to_path_buf();
        // Its name, never its folders, in what is logged from now on (FFmpeg's errors included).
        crate::redact::remember(&path);
        for _ in 0..3 {
            let before = identity_of(&path);
            let mut dec = Self::open_once(path.clone(), options, before.as_ref())?;
            if before.is_none() || identity_of(&path) == before {
                remember_start(before.as_ref(), &dec.info);
                dec.identity = before;
                return Ok(dec);
            }
            log::warn!("{} changed while it was being opened; opening it again", crate::redact::Redacted(&path));
        }
        Err(Error::Unsupported(format!("{} kept changing while it was being opened", path.display())))
    }

    /// The version of the file this decoder decodes (`None` if it could not be read: not a
    /// regular file).
    pub fn identity(&self) -> Option<&crate::index_cache::FileIdentity> {
        self.identity.as_ref()
    }

    /// The frame-cache key of the file version this decoder decodes.
    pub fn source_id(&self) -> Option<crate::cache::SourceId> {
        self.whole_source_id().map(|id| crate::cache::SourceId::reduced(id, self.reduce))
    }

    /// [`VideoDecoder::source_id`] of the same file version's whole pictures.
    pub fn whole_source_id(&self) -> Option<crate::cache::SourceId> {
        use crate::cache::SourceId;
        self.identity.as_ref().map(|identity| SourceId::with_color(SourceId::of(identity), &self.color_override))
    }

    /// Qualifies an explicit cache key with the decoder's colour interpretation and reduction.
    pub(crate) fn cache_source_id(&self, base: crate::cache::SourceId) -> crate::cache::SourceId {
        use crate::cache::SourceId;
        SourceId::reduced(SourceId::with_color(base, &self.color_override), self.reduce)
    }

    /// How many times this decoder was asked to halve its pictures ([`VideoOptions::reduce`]).
    pub fn reduce(&self) -> u8 {
        self.reduce
    }

    fn open_once(
        path: PathBuf,
        options: &VideoOptions,
        identity: Option<&crate::index_cache::FileIdentity>,
    ) -> Result<VideoDecoder> {
        // A cached index for exactly this version of the file skips the scan and the probe.
        let identity = options.index_cache.as_ref().and(identity);
        if let (Some(cache), Some(id)) = (&options.index_cache, identity)
            && let Some(cached) = cache.load(id)
        {
            let input = crate::input::open(&path, &options.input)?;
            if input.stream(cached.stream).is_some_and(|s| s.parameters().medium() == ff::media::Type::Video) {
                let mut dec = Self::open_with_index(path, input, cached.stream, Arc::new(cached.index), options)?;
                dec.info.field_coded = cached.field_coded;
                return Ok(dec);
            }
        }
        let input = crate::input::open(&path, &options.input)?;
        let st = input.streams().best(ff::media::Type::Video).ok_or(Error::NoVideo)?;
        let stream = st.index();
        let codec_id = st.parameters().id();
        // Before the file is gone through: a camera's own format can be a hundred gigabytes of it.
        if ff::codec::decoder::find(codec_id).is_none() {
            return Err(ff::Error::DecoderNotFound.into());
        }
        let intra_only = ffi::codec_intra_only(codec_id);
        let mut index = FrameIndex::build(&path, stream, intra_only, &options.input)?;
        let mut field_coded = false;
        if !intra_only && index.numbering == Numbering::Timestamps {
            // Frame 0 is the first picture the decoder outputs: drop leading pictures it skips
            // (a stream cut mid-GOP, open-GOP pictures referencing a GOP that is not there).
            if let Some(probe) = probe_first_picture(&path, stream, &index, &options.input)? {
                if let Some(pts) = probe.pts {
                    index.drop_before(pts);
                }
                field_coded = probe.interlaced && is_field_codec(codec_id);
            }
        }
        if index.is_empty() {
            return Err(Error::NoVideo);
        }
        if let (Some(cache), Some(id)) = (&options.index_cache, identity) {
            cache.store(id, stream, field_coded, &index);
        }
        let mut dec = Self::open_with_index(path, input, stream, Arc::new(index), options)?;
        dec.info.field_coded = field_coded;
        Ok(dec)
    }

    /// Opens a decoder on `path` with an index already built for it (by an earlier decoder of
    /// the same file): no demux pass, no probe.
    ///
    /// `identity` is the file version the index was built for: the file must still be that
    /// version after it is opened, or this fails with [`Error::Changed`] (open it afresh).
    pub fn open_indexed(
        path: impl AsRef<Path>,
        index: Arc<FrameIndex>,
        field_coded: bool,
        identity: &crate::index_cache::FileIdentity,
        options: &VideoOptions,
    ) -> Result<VideoDecoder> {
        crate::init();
        let path = path.as_ref().to_path_buf();
        let input = crate::input::open(&path, &options.input)?;
        let st = input.streams().best(ff::media::Type::Video).ok_or(Error::NoVideo)?;
        let stream = st.index();
        let mut dec = Self::open_with_index(path.clone(), input, stream, index, options)?;
        dec.info.field_coded = field_coded;
        if identity_of(&path).as_ref() != Some(identity) {
            return Err(Error::Changed(path));
        }
        remember_start(Some(identity), &dec.info);
        dec.identity = Some(*identity);
        Ok(dec)
    }

    /// Opens another decoder on the same file reusing an index (no demux pass).
    /// Fails with [`Error::Changed`] if the file is no longer the version this decoder has.
    pub fn reopen(&self, options: &VideoOptions) -> Result<VideoDecoder> {
        let input = crate::input::open(&self.path, &options.input)?;
        let mut dec = Self::open_with_index(self.path.clone(), input, self.stream, self.index.clone(), options)?;
        dec.info.field_coded = self.info.field_coded;
        if self.identity.is_some() && identity_of(&self.path) != self.identity {
            return Err(Error::Changed(self.path.clone()));
        }
        dec.identity = self.identity;
        Ok(dec)
    }

    fn open_with_index(
        path: PathBuf,
        input: MediaInput,
        stream: usize,
        index: Arc<FrameIndex>,
        options: &VideoOptions,
    ) -> Result<VideoDecoder> {
        let threads = options.thread_count();
        let reduce = options.reduce.min(crate::reduce::MAX_HALVINGS);
        let (tags, kind) = (index.numbering != Numbering::Timestamps, options.thread_kind);
        let extra_surfaces = if options.hardware_frames { options.surfaces_in_flight.unwrap_or(8) } else { 0 };
        let mut attempts = Vec::new();
        let mut chosen = None;
        for (api, device) in options.hw.candidates() {
            match HwDevice::open(api, device.as_deref()) {
                Ok(dev) => {
                    match open_decoder(&input, stream, Some(&dev), threads, kind, extra_surfaces, tags, reduce > 0) {
                        Ok(d) => {
                            attempts.push(format!("{api:?}: opened"));
                            chosen = Some((d, dev));
                            break;
                        }
                        Err(e) => attempts.push(format!("{api:?}: {e}")),
                    }
                }
                Err(e) => attempts.push(format!("{api:?}: device: {e}")),
            }
        }
        let (decoder, hw) = match chosen {
            Some((d, dev)) => (d, Some(dev)),
            None => (open_decoder(&input, stream, None, threads, kind, 0, tags, reduce > 0)?, None),
        };
        let st = input.stream(stream).ok_or(Error::NoVideo)?;
        let tb = index.time_base;
        let codec_name = decoder.codec().map(|c| c.name().to_string()).unwrap_or_default();
        let intra_only = ffi::codec_intra_only(decoder.id());
        let frame_rate = Rational::from_ff(st.avg_frame_rate()).filter(|r| r.num > 0);
        let start = Timestamp::new(index.pts[0], tb);
        let container_start = ffi::input_start_time(&input)
            .map(|t| Timestamp::new(t, Rational { num: 1, den: ff::ffi::AV_TIME_BASE as i64 }));
        // (FFmpeg does not count pictures without a time: the file can start with ours.)
        let start_offset = container_start.map_or(start.time(), |c| start.since(c));
        let start_offset = if index.early.is_empty() { start_offset } else { start_offset.max(Rational::ZERO) };
        let props = ffi::stream_props(&input, stream);
        let field_order = match props.field_order {
            2 | 4 => Some(FieldOrder::TopFirst),
            3 | 5 => Some(FieldOrder::BottomFirst),
            _ => None,
        };
        let sar =
            Rational::new(props.sample_aspect_ratio.0 as i64, props.sample_aspect_ratio.1 as i64).filter(|r| r.num > 0);
        let own_size = (decoder.width(), decoder.height());
        let stands_for = input.metadata().get("comment").and_then(|c| crate::proxy::Original::of(c, own_size));
        let developed = stands_for.and(input.metadata().get("comment")).and_then(crate::proxy::Developed::of);
        let (width, height) = stands_for.map_or(own_size, |o| o.size);
        let stored = props.display_matrix.as_ref().map(ffi::orientation).unwrap_or_default();
        let turn = Turn::of(stored);
        let (width, height) = turn.map_or((width, height), |t| t.size((width, height)));
        let info = VideoInfo {
            stream_index: stream,
            codec: codec_name,
            profile: format!("{:?}", decoder.profile()),
            width,
            height,
            pix_fmt: format!("{:?}", decoder.format()),
            format_changes: 0,
            frame_rate,
            time_base: tb,
            start,
            start_offset: stands_for.map_or(start_offset, |o| o.start_offset),
            frame_count: index.len(),
            keyframe_count: index.keyframes.len(),
            intra_only,
            sample_aspect_ratio: sar.map(|a| turn.map_or(a, |t| t.aspect(a))),
            orientation: if turn.is_some() { Orientation::default() } else { stored },
            stored,
            field_order,
            field_coded: false,
            mastering_display: props.mastering,
            content_light: props.content_light,
            timecode: timecode_of(&input, stream),
            camera: crate::camera::from_tags(
                &|k| input.metadata().get(k).map(str::to_owned),
                (props.color_primaries, props.color_trc),
            ),
            border: props
                .border
                .filter(|b| stands_for.is_none() && b.inside(own_size).is_some())
                .map(|b| turn.map_or(b, |t| t.border(b))),
            maker: input.metadata().get("com.apple.proapps.manufacturer").map(str::to_owned),
            // (Phones write it, one for the whole film.)
            focal_35mm: input
                .metadata()
                .get("com.apple.quicktime.camera.focal_length.35mm_equivalent")
                .and_then(|v| v.trim().parse::<f64>().ok())
                .filter(|v| (4.0..=2000.0).contains(v)),
            developed,
            threads: if hw.is_some() { 1 } else { threads },
        };
        let hw_status = HwStatus { active: hw.as_ref().map(|h| h.api), attempts, software_seeks: 0 };
        let stream_format = ffi::input_is_stream_format(&input);
        let mxf = ffi::input_is(&input, "mxf");
        let reorders = props.video_delay > 0;
        let interrupt = input.interrupter();
        Ok(VideoDecoder {
            path,
            input,
            input_options: options.input.clone(),
            stream,
            decoder,
            parked_hw: None,
            index,
            info,
            stream_props: props,
            color_override: options.color,
            stands_for,
            own_size,
            reduce,
            threads,
            hw,
            hw_status,
            keep_hw_frames: options.hardware_frames,
            thread_kind: options.thread_kind,
            interrupt,
            identity: None,
            stream_format,
            mxf,
            off: 0,
            eof_sent: false,
            ahead: None,
            finished: false,
            consecutive_errors: 0,
            scaler: None,
            next_output: 0,
            group_read: None,
            group_out: None,
            reorders,
            next_packet: Some(0),
            began: None,
            passed: None,
            last_format: None,
            inject_hw_errors: 0,
            last_seek: SeekStats::default(),
        })
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    pub fn index(&self) -> &Arc<FrameIndex> {
        &self.index
    }

    /// Aborts this decoder's blocking I/O from another thread (see [`crate::Interrupter`]).
    pub fn interrupter(&self) -> crate::input::Interrupter {
        self.interrupt.clone()
    }

    pub fn hw_status(&self) -> &HwStatus {
        &self.hw_status
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Test hook: make the next `n` hardware decode results fail with `EIO`, as Intel's VAAPI
    /// driver does after "Failed to sync surface". No effect on a software decoder.
    #[doc(hidden)]
    pub fn inject_hardware_errors(&mut self, n: u32) {
        self.inject_hw_errors = n;
    }

    fn hardware_active(&self) -> bool {
        self.hw.is_some() && self.parked_hw.is_none()
    }

    /// The next FFmpeg frame in presentation order, or `None` at the end. Per-frame failures
    /// come back as [`Error::Decode`]; the next call continues after them.
    ///
    /// Of several pictures at one time the last is the frame: a picture is on the screen until the
    /// next one's time, so the others never are. (FFmpeg's `fps` filter and players that show
    /// what is due keep that one too.) Not every packet makes a picture, so what follows is
    /// decoded to see, at such a time only.
    fn next_raw(&mut self) -> Result<Option<ff::frame::Video>> {
        if let Some(frame) = self.passed.take() {
            return Ok(Some(frame));
        }
        let mut frame = match self.ahead.take() {
            Some(f) => f,
            None => match self.next_decoded()? {
                Some(f) => f,
                None => return Ok(None),
            },
        };
        while self.index.numbering == Numbering::Timestamps
            && let Some(at) = Self::frame_pts(&frame).filter(|&t| self.index.may_be_covered(t))
            && let Ok(Some(next)) = self.next_decoded()
        {
            if Self::frame_pts(&next) != Some(at) {
                self.ahead = Some(next);
                break;
            }
            frame = next;
        }
        Ok(Some(frame))
    }

    /// The next picture out of the decoder.
    fn next_decoded(&mut self) -> Result<Option<ff::frame::Video>> {
        loop {
            let mut frame = ff::frame::Video::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    if self.inject_hw_errors > 0 && self.hardware_active() {
                        self.inject_hw_errors -= 1;
                        return Err(Error::Decode(ff::Error::from(ff::ffi::AVERROR(ff::ffi::EIO))));
                    }
                    return Ok(Some(frame));
                }
                Err(ff::Error::Eof) => {
                    self.finished = true;
                    return Ok(None);
                }
                Err(ff::Error::Other { errno }) if errno == ff::ffi::EAGAIN => {}
                Err(e) => return Err(Error::Decode(e)),
            }
            if self.eof_sent {
                self.finished = true;
                return Ok(None);
            }
            // Feed one packet of our stream. A fresh packet per read: av_read_frame does not
            // unref the packet it fills, so reusing one would leak every skipped packet.
            loop {
                // Aborted from another thread: FFmpeg only consults the interrupt callback when
                // it goes to the file, so check between packets too.
                if self.interrupt.is_aborted() {
                    return Err(Error::TimedOut);
                }
                self.input.arm();
                let mut packet = ff::Packet::empty();
                match packet.read(&mut self.input) {
                    Ok(()) => {
                        if packet.stream() == self.stream {
                            self.time_packet(&mut packet, None);
                            self.tag_group(&mut packet);
                            if self.index.numbering == Numbering::Packets {
                                // (The picture of one that is not known gets no number.)
                                let known = self.index.packet_marks.ordinal(&packet, self.next_packet);
                                ffi::set_packet_tag(&mut packet, known.unwrap_or(u64::MAX));
                                self.next_packet = known.map(|k| k + 1);
                                self.began = self.began.or(known.map(|k| k as i64));
                            } else {
                                self.began.get_or_insert_with(|| packet_time(&packet));
                            }
                            match self.decoder.send_packet(&packet) {
                                Ok(()) => break,
                                Err(ff::Error::Eof) => break,
                                Err(e) => return Err(Error::Decode(e)),
                            }
                        }
                    }
                    Err(ff::Error::Eof) => {
                        self.decoder.send_eof()?;
                        self.eof_sent = true;
                        break;
                    }
                    // A damaged chunk of the container; the demuxer resyncs on the next read.
                    Err(ff::Error::InvalidData) => return Err(Error::Decode(ff::Error::InvalidData)),
                    Err(e) => return Err(crate::input::map_err(e)),
                }
            }
        }
    }

    /// Gives a packet the time the index has for it. `is`: the keyframe it is, if it is known to be one.
    fn time_packet(&mut self, packet: &mut ff::Packet, is: Option<&Keyframe>) {
        self.index.time_packet(packet);
        if self.mxf {
            // The demuxer counts on from where it was: those after this one are as far off as it is.
            if let (Some(kf), Some(t)) = (is, packet.pts()) {
                self.off = kf.pts - t;
            }
            packet.set_pts(packet.pts().map(|t| t + self.off));
        }
    }

    /// With output-order numbering: tells the packet's picture which group it is of.
    fn tag_group(&mut self, packet: &mut ff::Packet) {
        if self.index.numbering != Numbering::OutputOrder {
            return;
        }
        if packet.is_key() {
            let next = self.group_read.map_or(0, |k| k + 1);
            // (One without a place is the next. One the index does not have is only decoded.)
            let pos = packet.position() as i64;
            let found = if pos < 0 { Some(next) } else { self.index.keyframe_at(pos, next) };
            self.group_read = found.or(self.group_read);
        }
        ffi::set_packet_tag(packet, self.group_read.map_or(0, |k| k as u64 + 1));
    }

    /// The time of a picture: its packet's, as the index has it. (FFmpeg's best effort goes over to
    /// the DTS once two pictures had one time.)
    fn frame_pts(frame: &ff::frame::Video) -> Option<i64> {
        frame.pts().or(frame.timestamp())
    }

    /// The number and pts of a frame just output by the decoder.
    fn number_frame(&mut self, frame: &ff::frame::Video) -> Option<(u64, i64)> {
        match self.index.numbering {
            Numbering::Timestamps => {
                let pts = Self::frame_pts(frame)?;
                if pts < self.index.pts[0] {
                    // A leading picture before frame 0 (not numbered).
                    return None;
                }
                Some((self.index.shown_at(pts) as u64, pts))
            }
            Numbering::OutputOrder => {
                let group = (ffi::frame_tag(frame) as usize).checked_sub(1);
                if group > self.group_out {
                    self.group_out = group;
                    let first = group.and_then(|k| self.index.keyframes.get(k));
                    self.next_output = first.map_or(self.next_output, |k| k.decode_index as u64);
                }
                let (n, shown) = self.index.frame_of_output(self.next_output as usize);
                self.next_output += 1;
                // (Else the next picture has the same time and is the frame.)
                let pts = *self.index.pts.get(n).filter(|_| shown)?;
                Some((n as u64, pts))
            }
            Numbering::Packets => {
                // The picture the tagged packet produces, whatever the decoder's output order.
                let n = *self.index.packet_pictures.get(ffi::frame_tag(frame) as usize)?;
                let n = u64::try_from(n).ok()?;
                Some((n, *self.index.pts.get(n as usize)?))
            }
        }
    }

    fn count_error(&mut self, e: Error) -> Error {
        if e.is_fatal() {
            return e;
        }
        self.consecutive_errors += 1;
        if self.consecutive_errors > MAX_CONSECUTIVE_ERRORS {
            return Error::TooManyErrors(self.consecutive_errors);
        }
        e
    }

    /// The next frame in presentation order, `None` at the end. A per-frame error
    /// (`!e.is_fatal()`) loses only that frame: call again to continue.
    pub fn next_frame(&mut self) -> Result<Option<VideoFrame>> {
        loop {
            let f = match self.next_raw() {
                Ok(Some(f)) => f,
                Ok(None) => return Ok(None),
                Err(e) => return Err(self.count_error(e)),
            };
            if let Some((n, pts)) = self.number_frame(&f) {
                return match self.convert(f, n, pts) {
                    Ok(frame) => {
                        self.consecutive_errors = 0;
                        Ok(Some(frame))
                    }
                    Err(e) => Err(self.count_error(e)),
                };
            }
        }
    }

    /// The next frame without converting it (a hardware frame stays on the GPU). Used for
    /// DMA-BUF export.
    #[cfg(target_os = "linux")]
    pub fn next_dmabuf(&mut self) -> Result<Option<(ffi::DmabufFrame, u64, ColorInfo)>> {
        match self.next_raw()? {
            Some(f) => {
                let props = ffi::frame_props(&f);
                if !props.has_hw_frames {
                    return Err(Error::Unsupported("not a hardware frame".into()));
                }
                let n = self.number_frame(&f).map(|(n, _)| n).unwrap_or(0);
                let color = ColorInfo::from_raw(
                    self.raw_color(
                        props.color_space,
                        props.color_range,
                        props.color_primaries,
                        props.color_trc,
                        props.chroma_location,
                    ),
                    false,
                    false,
                    f.height(),
                )
                .with_override(&self.color_override);
                Ok(Some((ffi::map_dmabuf(&f)?, n, color)))
            }
            None => Ok(None),
        }
    }

    fn reset_decoder(&mut self) {
        self.decoder.flush();
        self.ahead = None;
        self.eof_sent = false;
        self.finished = false;
        self.consecutive_errors = 0;
        (self.began, self.passed, self.off) = (None, None, 0);
    }

    fn seek_to_keyframe(&mut self, k: usize) -> Result<()> {
        let kf = self.index.keyframes[k];
        self.next_output = kf.decode_index as u64;
        self.group_read = k.checked_sub(1);
        self.group_out = None;
        self.input.arm();
        if self.stream_format && kf.pos >= 0 {
            // MPEG-TS/PS seek by timestamp lands on the keyframe after the byte position the
            // timestamp maps to (up to a whole GOP late), so seek by byte position instead.
            ffi::seek_stream(&mut self.input, self.stream, kf.pos, ffi::SEEK_BYTE)?;
            if self.index.numbering == Numbering::OutputOrder {
                // Output-order numbering counts pictures from this keyframe, so decoding must
                // start exactly at its packet: a byte seek into a program stream can resume at
                // a packet of a neighbouring GOP. Read up to the keyframe's own packet (by
                // position) and hand that to the decoder; if the seek went past it, start over
                // from the beginning of the file.
                self.reset_decoder();
                if !self.read_to_packet(Some(&kf))? {
                    self.back_to_start()?;
                    if !self.read_to_packet(Some(&kf))? {
                        return Err(Error::SeekFailed(kf.decode_index as u64));
                    }
                }
                return Ok(());
            }
            self.next_packet = None;
        } else if self.mxf && kf.pos >= 0 {
            let found = ffi::seek_stream(&mut self.input, self.stream, kf.pts, ffi::SEEK_BACKWARD).is_ok();
            self.reset_decoder();
            if found && self.read_to_packet(None)? {
                return Ok(());
            }
            // A recording that was cut short has no index: FFmpeg guesses the place, and says it is
            // the time asked for. By the packet's own place, then.
            ffi::seek_stream(&mut self.input, self.stream, kf.pos, ffi::SEEK_BYTE)?;
            self.reset_decoder();
            if !self.read_to_packet(Some(&kf))? {
                return self.rewind();
            }
            return Ok(());
        } else if self.untimed() && self.index.early_time(kf.pos).is_none() && kf.pos >= 0 {
            // Pictures without a timestamp (those before zero in a Matroska file) are numbered on
            // a grid of their own, so `kf.pts` is no place in the file. By the packet's own
            // timestamp then (it is at or before the keyframe), and on to its very packet;
            // where that has none either, from the beginning.
            let found = ffi::seek_stream(&mut self.input, self.stream, kf.dts, ffi::SEEK_BACKWARD).is_ok();
            self.reset_decoder();
            if found && self.read_to_packet(Some(&kf))? {
                return Ok(());
            }
            self.rewind()?;
            if self.read_to_packet(Some(&kf))? {
                self.next_output = kf.decode_index as u64;
                return Ok(());
            }
            // (No packet is there now: decoded from the beginning, and counted.)
            return self.rewind();
        } else {
            // By the keyframe's presentation timestamp: demuxers index samples by a timestamp
            // at or below it (MOV/MP4 by decode time, which an edit list shifts relative to
            // packet DTS), so seeking backward from the PTS lands on this keyframe. Seeking
            // from the packet DTS landed one keyframe early on B-frame MP4s and decoded a whole
            // extra GOP per seek. Landing late is caught by `seek_exact`, which backs off.
            let early = self.index.early_time(kf.pos).is_some();
            let found = !early
                && ffi::seek_stream(&mut self.input, self.stream, kf.pts, ffi::SEEK_BACKWARD)
                    .map_or_else(|e| if self.index.early.is_empty() { Err(e) } else { Ok(false) }, |()| Ok(true))?;
            if !found {
                // It has no time in the file, or none that the file is sought by (one that begins
                // before zero): from the beginning to it.
                self.rewind()?;
                if !self.read_to_packet(Some(&kf))? {
                    return self.rewind();
                }
                return Ok(());
            }
        }
        self.reset_decoder();
        Ok(())
    }

    /// Reads packets until this stream's packet at the keyframe's place, and sends it to the decoder.
    /// `false` if a later packet of the stream came first (the read went past it). Without a keyframe
    /// the first packet has to be one, with the time the index has for it.
    fn read_to_packet(&mut self, kf: Option<&Keyframe>) -> Result<bool> {
        loop {
            self.input.arm();
            let mut packet = ff::Packet::empty();
            match packet.read(&mut self.input) {
                Ok(()) if packet.stream() == self.stream => {
                    let at = packet.position() as i64;
                    let is = match kf {
                        Some(kf) => at == kf.pos,
                        None => {
                            let key = self.index.keyframe_at(at, 0).map(|k| self.index.keyframes[k].pts);
                            key.is_some() && key == packet.pts().or(packet.dts())
                        }
                    };
                    if is {
                        self.time_packet(&mut packet, kf);
                        self.tag_group(&mut packet);
                        self.began = Some(packet_time(&packet));
                        match self.decoder.send_packet(&packet) {
                            Ok(()) | Err(ff::Error::Eof) => return Ok(true),
                            Err(e) => return Err(Error::Decode(e)),
                        }
                    }
                    if kf.is_none_or(|kf| at > kf.pos) {
                        return Ok(false);
                    }
                }
                Ok(()) | Err(ff::Error::InvalidData) => {}
                Err(ff::Error::Eof) => return Ok(false),
                Err(e) => return Err(crate::input::map_err(e)),
            }
        }
    }

    /// Pictures without a timestamp in a file that is sought by time.
    fn untimed(&self) -> bool {
        !self.stream_format && self.index.numbering == Numbering::OutputOrder && self.index.missing_timestamps > 0
    }

    /// Reads on from the beginning of the file.
    fn back_to_start(&mut self) -> Result<()> {
        self.input.arm();
        // (No seek by time reaches a picture that has none: the file is opened again, or a stream read
        // from its first byte.)
        let (target, flags) = if self.stream_format { (0, ffi::SEEK_BYTE) } else { (i64::MIN / 2, ffi::SEEK_BACKWARD) };
        if self.untimed()
            || !self.index.early.is_empty()
            || ffi::seek_stream(&mut self.input, self.stream, target, flags).is_err()
        {
            self.input = crate::input::open_with(&self.path, &self.input_options, &self.interrupt)?;
        }
        self.reset_decoder();
        Ok(())
    }

    fn rewind(&mut self) -> Result<()> {
        self.back_to_start()?;
        self.next_output = 0;
        (self.group_read, self.group_out) = (None, None);
        self.next_packet = Some(0);
        Ok(())
    }

    /// Puts the hardware decoder back after a software-completed seek.
    fn restore_hardware(&mut self) {
        if let Some(hw) = self.parked_hw.take() {
            self.decoder = hw;
        }
    }

    /// Swaps in a software decoder until the next seek.
    fn use_software(&mut self) -> Result<()> {
        if self.parked_hw.is_some() {
            return Ok(());
        }
        let tags = self.index.numbering != Numbering::Timestamps;
        let sw =
            open_decoder(&self.input, self.stream, None, self.threads, self.thread_kind, 0, tags, self.reduce > 0)?;
        self.parked_hw = Some(std::mem::replace(&mut self.decoder, sw));
        Ok(())
    }

    /// Positions the decoder so that the next frame returned is exactly frame `n`, and
    /// returns it.
    ///
    /// With a hardware decoder, a decode error during the seek (Intel VAAPI's "Failed to sync
    /// surface" on long-GOP HEVC, say) is retried from an earlier keyframe, and if that fails
    /// too the seek is completed by a software decoder, which then serves the frames after it
    /// until the next seek. A seek never fails because of the hardware path.
    ///
    /// After [`Error::SeekFailed`] (the frame is damaged) decoding goes on: the next frame given is
    /// the first there is after it.
    pub fn seek_frame(&mut self, n: u64) -> Result<VideoFrame> {
        if self.interrupt.is_aborted() {
            return Err(Error::TimedOut);
        }
        let started = Instant::now();
        self.restore_hardware();
        let mut stats = SeekStats::default();
        let result = match self.seek_exact(n, 0, &mut stats) {
            Err(e) if self.hw.is_some() && !matches!(e, Error::OutOfRange(_) | Error::TimedOut) => {
                log::warn!("hardware decode failed seeking to frame {n} ({e}); retrying from an earlier keyframe");
                match self.seek_exact(n, 2, &mut stats) {
                    Err(e) => {
                        log::warn!("hardware decode failed again ({e}); completing the seek in software");
                        self.use_software()?;
                        stats.software_fallback = true;
                        self.hw_status.software_seeks += 1;
                        self.seek_exact(n, 0, &mut stats)
                    }
                    ok => ok,
                }
            }
            other => other,
        };
        stats.elapsed = started.elapsed();
        self.last_seek = stats;
        result
    }

    /// One seek strategy: from the keyframe before `n` (stepped back `extra` keyframes more),
    /// backing off further while the decoder lands after the target. With an active hardware
    /// decoder any decode error fails the attempt; in software, frames that fail to decode
    /// before the target are decoded past.
    ///
    /// Decoding that began at the target's own keyframe, met an error or gave a picture before it, and
    /// came past it, is not tried from further back: the picture is damaged, and it would be from
    /// anywhere. Without an error that only holds where pictures carry their own times: those that are
    /// counted from the keyframe can come up short in an intact file, and are right from further back.
    fn seek_exact(&mut self, n: u64, extra: usize, stats: &mut SeekStats) -> Result<VideoFrame> {
        let target = *self.index.pts.get(n as usize).ok_or(Error::OutOfRange(n))?;
        let mut k = match self.index.numbering {
            Numbering::Timestamps => self.index.keyframe_before(target),
            // Packet numbering starts one keyframe earlier than the target's: right after a
            // seek, a decoder that drops the GOP's open leading pictures (MPEG-2) hands the
            // next pictures back with a neighbouring packet's tag, so the target's GOP must be
            // decoded in the same steady state as the index pass was.
            Numbering::Packets => self.index.keyframe_before(target).and_then(|k| k.checked_sub(1)),
            // As for packets where pictures are reordered: a group can be open.
            Numbering::OutputOrder => {
                self.index.keyframe_before_number(n as usize).and_then(|k| k.checked_sub(self.reorders.into()))
            }
        }
        .map(|k| k.saturating_sub(extra));
        let own = match self.index.numbering {
            Numbering::Packets => {
                self.index.keyframe_before(target).map(|k| self.index.keyframes[k].decode_index as i64)
            }
            _ => k.map(|k| self.index.keyframes[k].pts),
        };
        // A program or transport stream seeks by byte position, and output-order numbering
        // needs to start exactly at a keyframe's packet: a keyframe whose packet has no known
        // position (packets sharing a pack) cannot be sought to, so start from the nearest
        // earlier one that can, or from the beginning.
        if self.stream_format && matches!(self.index.numbering, Numbering::OutputOrder | Numbering::Packets) {
            while let Some(i) = k {
                if self.index.keyframes[i].pos >= 0 {
                    break;
                }
                k = i.checked_sub(1);
            }
        }
        let mut attempts = 0u32;
        loop {
            attempts += 1;
            stats.attempts += 1;
            match k {
                Some(i) => self.seek_to_keyframe(i)?,
                None => self.rewind()?,
            }
            let (mut errors, mut before) = (0, false);
            loop {
                let frame = match self.next_raw() {
                    Ok(Some(f)) => f,
                    Ok(None) => break,
                    Err(e) if !e.is_fatal() && !self.hardware_active() && errors < MAX_CONSECUTIVE_ERRORS => {
                        errors += 1;
                        stats.errors += 1;
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                stats.frames_decoded += 1;
                let Some((number, pts)) = self.number_frame(&frame) else { continue };
                if number == n && pts == target {
                    return self.convert(frame, number, pts);
                }
                if pts > target {
                    // Landed after the target (a late keyframe, or leading pictures the decoder
                    // dropped), or passed it without seeing it.
                    if self.index.numbering == Numbering::OutputOrder {
                        self.next_output -= 1;
                    }
                    self.passed = Some(frame);
                    break;
                }
                before = true;
            }
            let began = self.began.is_some_and(|at| own.is_none_or(|own| at <= own));
            if began && (errors > 0 || before && self.index.numbering == Numbering::Timestamps) {
                return Err(Error::SeekFailed(n));
            }
            k = match k {
                // Step back twice as far each time (by keyframes).
                Some(i) if i > 0 && attempts < 12 => Some(i.saturating_sub(1usize << (attempts - 1).min(10))),
                Some(_) => None,
                None => return Err(Error::SeekFailed(n)),
            };
        }
    }

    /// Seeks to the frame shown at project time `time` from the first frame (rounded down to the
    /// stream's time base: the frame on screen at that instant).
    pub fn seek_model_time(&mut self, time: crate::Time) -> Result<VideoFrame> {
        let n = self.index.frame_at_time(time);
        self.seek_frame(n as u64)
    }

    /// Seeks to the frame shown at `time` seconds from the first frame.
    pub fn seek_time(&mut self, time: Rational) -> Result<VideoFrame> {
        let n = self.index.frame_at(time);
        self.seek_frame(n as u64)
    }

    /// Display duration of frame `n` with pts `pts`, in time-base units.
    fn duration_of(&self, n: u64, pts: i64, decoder_duration: i64) -> i64 {
        if let Some(next) = self.index.pts.get(n as usize + 1) {
            return next - pts;
        }
        if decoder_duration > 0 {
            return decoder_duration;
        }
        match self.info.frame_rate.and_then(|r| r.recip()) {
            Some(period) => rescale(1, period, self.index.time_base).max(1),
            None => 1,
        }
    }

    /// How large a picture of `size` is shown: a proxy's are as large as what they stand for.
    fn shown_as(&self, size: (u32, u32)) -> (u32, u32) {
        self.stands_for.filter(|_| size == self.own_size).map_or(size, |o| o.size)
    }

    fn convert(&mut self, frame: ff::frame::Video, frame_number: u64, pts: i64) -> Result<VideoFrame> {
        let props = ffi::frame_props(&frame);
        // A film has one for all its pictures, the file's: one that a stream sends along says it with some of
        // them only. A photo says it itself (Exif).
        let own = props.display_matrix.as_ref().filter(|_| self.index.len() <= 1);
        let stored = own.or(self.stream_props.display_matrix.as_ref());
        let stored = stored.map(ffi::orientation).unwrap_or_default();
        let turn = Turn::of(stored);
        let api = self.hw.as_ref().map(|h| h.api).unwrap_or(HwApi::Vaapi);
        // A hardware surface stays on the GPU when asked and when its software format is one
        // the renderer reads directly (NV12, P010); otherwise it is downloaded into a pooled
        // buffer. So is one that has to be turned.
        if props.has_hw_frames
            && self.keep_hw_frames
            && turn.is_none()
            && let Some(sw) = ffi::hw_sw_format(&frame)
            && let Some(layout) = layout_of(sw)
        {
            let decoded_format = ffi::pix_fmt_desc(sw).map(|d| d.name).unwrap_or_default();
            let (width, height) = (frame.width(), frame.height());
            let surface = HwSurface::wrap(frame, api)?;
            return Ok(self.finish(
                Pixels::Hardware(surface),
                layout,
                decoded_format,
                (width, height),
                (0, self.shown_as((width, height))),
                stored,
                &props,
                frame_number,
                pts,
                DecoderKind::Hardware(api),
            ));
        }
        let (frame, decoder) = if props.has_hw_frames {
            (ffi::download_hw_frame(&frame).map_err(Error::Decode)?, DecoderKind::Hardware(api))
        } else {
            (frame, DecoderKind::Software)
        };
        let raw_format = ffi::frame_format_raw(&frame);
        let format = ffi::pixel_from_raw(raw_format).ok_or(Error::UnsupportedPixelFormat(raw_format))?;
        let decoded_format = ffi::pix_fmt_desc(format).map(|d| d.name).unwrap_or_default();
        let (frame, layout) = match layout_of(format) {
            Some(l) => (frame, l),
            None => self.make_supported(frame, format)?,
        };
        let size = (frame.width(), frame.height());
        let format = ffi::pixel_from_raw(ffi::frame_format_raw(&frame)).unwrap_or(format);
        let picture = CpuPicture::wrap(frame, &layout)?;
        // A picture with alpha stays whole: averaging straight colour would bleed what is
        // transparent into what is not.
        let halvings = if layout.has_alpha { 0 } else { crate::reduce::halvings(size.0, size.1, self.reduce) };
        let (picture, small) = if halvings > 0 {
            let f = crate::reduce::reduce(&picture, &layout, format, size, halvings)?;
            let small = (f.width(), f.height());
            (CpuPicture::wrap(f, &layout)?, small)
        } else {
            (picture, size)
        };
        let whole = (halvings, self.shown_as(size));
        let (picture, layout) = match turn {
            Some(t) => self.turned(t, picture, layout, format, small)?,
            None => (picture, layout),
        };
        let pixels = Pixels::Cpu(picture);
        let f = self.finish(pixels, layout, decoded_format, small, whole, stored, &props, frame_number, pts, decoder);
        Ok(match turn {
            Some(t) => self.upright(t, f),
            None => f,
        })
    }

    /// A picture (of `size`, in `format`) as it is to be shown.
    fn turned(
        &mut self,
        turn: Turn,
        picture: CpuPicture,
        layout: PixelLayout,
        format: ff::format::Pixel,
        size: (u32, u32),
    ) -> Result<(CpuPicture, PixelLayout)> {
        let to = |f| layout_of(f).ok_or_else(|| Error::Unsupported(format!("{f:?}")));
        if let Some(turned) = turn.format(format, &layout) {
            let f = turn.turned(&picture, &layout, turned, size)?;
            let layout = to(turned)?;
            return Ok((CpuPicture::wrap(f, &layout)?, layout));
        }
        // No format has such chroma the other way round: whole, it has none of its own shape.
        let frame = picture.frame().ok_or(Error::Unsupported("no pixels".into()))?.clone();
        let (frame, layout) = self.make_supported(frame, format)?;
        let format = ffi::pixel_from_raw(ffi::frame_format_raw(&frame)).unwrap_or(format);
        let f = turn.turned(&CpuPicture::wrap(frame, &layout)?, &layout, format, size)?;
        Ok((CpuPicture::wrap(f, &layout)?, layout))
    }

    /// What is said of a picture that was turned, and of the file by it.
    fn upright(&mut self, turn: Turn, f: VideoFrame) -> VideoFrame {
        let ((width, height), full) = (turn.size((f.width, f.height)), turn.size(f.full));
        let sample_aspect_ratio = f.sample_aspect_ratio.map(|a| turn.aspect(a));
        (self.info.width, self.info.height) = full;
        let color = ColorInfo { chroma_location: turn.chroma(f.color.chroma_location), ..f.color };
        let (scan, orientation) = (turn.scan(f.scan), Orientation::default());
        self.info.orientation = orientation;
        VideoFrame { width, height, full, sample_aspect_ratio, color, scan, orientation, ..f }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish(
        &mut self,
        pixels: Pixels,
        layout: PixelLayout,
        decoded_format: String,
        size: (u32, u32),
        (halvings, full): (u8, (u32, u32)),
        stored: Orientation,
        props: &ffi::RawFrameProps,
        frame_number: u64,
        pts: i64,
        decoder: DecoderKind,
    ) -> VideoFrame {
        let (width, height) = full;
        let jpeg = decoded_format.starts_with("yuvj");
        let read = ColorInfo::from_raw(
            self.raw_color(
                props.color_space,
                props.color_range,
                props.color_primaries,
                props.color_trc,
                props.chroma_location,
            ),
            layout.family == Family::Rgb,
            jpeg,
            height,
        );
        // (A proxy's is what its original's was read as.)
        let color = self.stands_for.map_or(read, |o| ColorInfo { chroma_location: read.chroma_location, ..o.color });
        let color = color.with_override(&self.color_override);
        // Track the stream's current format: a mid-stream change shows in `info()`.
        let same = |(w, h, f): &(u32, u32, String)| *w == width && *h == height && *f == decoded_format;
        match &self.last_format {
            Some(last) if same(last) => {}
            last => {
                if last.is_some() {
                    self.info.format_changes += 1;
                }
                self.info.pix_fmt = decoded_format.clone();
                self.last_format = Some((width, height, decoded_format.clone()));
            }
        }
        self.info.width = width;
        self.info.height = height;
        (self.info.orientation, self.info.stored) = (stored, stored);
        let aspect = |(num, den): (i32, i32)| Rational::new(num.into(), den.into()).filter(|r| r.num > 0);
        let sample_aspect_ratio =
            aspect(props.sample_aspect_ratio).or_else(|| aspect(self.stream_props.sample_aspect_ratio));
        let scan = if !props.interlaced {
            ScanType::Progressive
        } else if is_field_codec(self.decoder.id()) {
            ScanType::Field { top: props.top_field_first }
        } else if props.top_field_first {
            ScanType::Interlaced(FieldOrder::TopFirst)
        } else {
            ScanType::Interlaced(FieldOrder::BottomFirst)
        };
        let alpha = match (layout.has_alpha, props.alpha_mode) {
            (false, _) => AlphaMode::None,
            (true, 1) => AlphaMode::Premultiplied,
            (true, _) => AlphaMode::Straight,
        };
        VideoFrame {
            width: size.0,
            height: size.1,
            halvings,
            full,
            layout,
            pixels,
            color,
            pts,
            time_base: self.index.time_base,
            time: self.index.time_of(pts),
            duration: self.duration_of(frame_number, pts, props.duration),
            frame_number,
            decoder,
            decoded_format,
            sample_aspect_ratio,
            orientation: stored,
            scan,
            alpha,
            mastering_display: props.mastering.or(self.stream_props.mastering),
            content_light: props.content_light.or(self.stream_props.content_light),
        }
    }

    /// A frame's colour tags, with the stream's (a MOV `colr` atom, the codec parameters) for
    /// each one the frame leaves unspecified: FFmpeg 8.1's ProRes decoder tags frames from the
    /// frame header only, so a file retagged in its container (`-c copy` with `-color_trc`)
    /// lost its tags where 8.0 kept them.
    fn raw_color(&self, space: i32, range: i32, primaries: i32, trc: i32, chroma_location: i32) -> RawColor {
        let s = &self.stream_props;
        // AVCOL_SPC_UNSPECIFIED, AVCOL_PRI_UNSPECIFIED and AVCOL_TRC_UNSPECIFIED are 2; ranges
        // and the reserved values 0 for primaries and transfer mean unknown too.
        let pick = |frame: i32, stream: i32, unknown: &[i32]| if unknown.contains(&frame) { stream } else { frame };
        RawColor {
            space: pick(space, s.color_space, &[2]),
            range: pick(range, s.color_range, &[0]),
            primaries: pick(primaries, s.color_primaries, &[0, 2]),
            trc: pick(trc, s.color_trc, &[0, 2]),
            chroma_location,
        }
    }

    /// Converts a frame whose layout the GPU path cannot read into the nearest one it can,
    /// without losing precision (planar, 8 or 16 bits).
    fn make_supported(
        &mut self,
        frame: ff::frame::Video,
        format: ff::format::Pixel,
    ) -> Result<(ff::frame::Video, PixelLayout)> {
        use ff::format::Pixel as P;
        let desc = ffi::pix_fmt_desc(format).ok_or(Error::Unsupported(format!("{format:?}")))?;
        let rgb = desc.flags & ffi::pixflag::RGB != 0;
        let alpha = desc.flags & ffi::pixflag::ALPHA != 0;
        // 8-bit sources stay 8-bit (planar): swscale widens 8 bits to 16 by a shift, not by
        // ×257, so 8-bit white would read as 65280 / 65535 (a PNG's 255 became 254).
        let deep = desc.comp.iter().take(desc.nb_components as usize).any(|c| c.depth > 8);
        let target = match (rgb, alpha, deep) {
            (true, true, true) => P::RGBA64LE,
            (true, false, true) => P::GBRP16LE,
            (false, true, true) => P::YUVA444P16LE,
            (false, false, true) => P::YUV444P16LE,
            (true, true, false) => P::GBRAP,
            (true, false, false) => P::GBRP,
            (false, true, false) => P::YUVA444P,
            // (A photo's "yuvj" is full range by its format's name, and stays so.)
            (false, false, false) if desc.name.starts_with("yuvj") => P::YUVJ444P,
            (false, false, false) => P::YUV444P,
        };
        let (w, h) = (frame.width(), frame.height());
        let rebuild = !matches!(&self.scaler, Some((f, sw, sh, _)) if *f == format && *sw == w && *sh == h);
        if rebuild {
            let ctx = ff::software::scaling::Context::get(
                format,
                w,
                h,
                target,
                w,
                h,
                ff::software::scaling::Flags::POINT
                    | ff::software::scaling::Flags::ACCURATE_RND
                    | ff::software::scaling::Flags::FULL_CHR_H_INT
                    | ff::software::scaling::Flags::BITEXACT,
            )?;
            self.scaler = Some((format, w, h, ffi::Scaler(ctx)));
        }
        // The converted picture goes into a pooled buffer: no allocation per frame.
        let mut out = ffi::frame_pool(target, w, h).map_err(Error::Decode)?.get().map_err(Error::Decode)?;
        if let Some((_, _, _, ctx)) = self.scaler.as_mut() {
            ctx.0.run(&frame, &mut out).map_err(Error::Decode)?;
        }
        out.set_color_space(frame.color_space());
        out.set_color_range(frame.color_range());
        out.set_color_primaries(frame.color_primaries());
        out.set_color_transfer_characteristic(frame.color_transfer_characteristic());
        let layout = layout_of(target).ok_or(Error::Unsupported(format!("{target:?}")))?;
        Ok((out, layout))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timecodes_parse() {
        let t = Timecode::parse("01:02:03:04", "stream").unwrap();
        assert_eq!((t.hours, t.minutes, t.seconds, t.frames, t.drop_frame), (1, 2, 3, 4, false));
        assert!(Timecode::parse("00:59:59;29", "container").unwrap().drop_frame);
        assert!(Timecode::parse("garbage", "stream").is_none());
        assert!(Timecode::parse("00:61:00:00", "stream").is_none());
    }

    /// A picture of full range that no layout here has (a photo in 4:1:1) keeps its black and white on the way
    /// to one that is read.
    #[test]
    fn full_range_stays_full() {
        use ff::format::Pixel as P;
        let dir = splice_testmedia::scratch("video-full-range");
        let film = dir.join("a.mov");
        let of = ["-f", "lavfi", "-i", "color=s=64x32:d=0.1", "-pix_fmt", "yuv420p", film.to_str().unwrap()];
        splice_testmedia::ffmpeg(&of);
        let mut d = VideoDecoder::open(&film, &VideoOptions::default()).unwrap();
        for (from, to) in [(P::YUVJ411P, P::YUVJ444P), (P::YUV411P, P::YUV444P)] {
            let mut frame = ff::frame::Video::new(from, 64, 32);
            for (plane, value) in [(0, 240), (1, 90), (2, 200)] {
                frame.data_mut(plane).fill(value);
            }
            let (made, _) = d.make_supported(frame, from).unwrap();
            assert_eq!((made.format(), [0, 1, 2].map(|i| made.data(i)[0])), (to, [240, 90, 200]));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thread_budget() {
        assert!(VideoOptions::default_threads() >= 1 && VideoOptions::default_threads() <= DEFAULT_MAX_THREADS);
        assert_eq!(VideoOptions::threads_for(10_000), 1);
        assert_eq!(VideoOptions { threads: Some(0), ..Default::default() }.thread_count(), 1);
    }
}
