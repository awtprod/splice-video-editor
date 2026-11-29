//! The FFmpeg boundary. Every `unsafe` block in this crate is in this module, and each one
//! states the invariant it relies on. The rest of the crate uses the safe `ffmpeg-next` types
//! and the plain-data values returned from here.

use std::ffi::{CStr, CString};
use std::os::raw::c_int;
use std::ptr;

use ff::ffi as sys;
use ff::packet::Ref as _;
use ffmpeg_next as ff;

/// `AVPixFmtDescriptor.flags` bits (libavutil/pixdesc.h). These are ABI and do not change.
pub(crate) mod pixflag {
    pub const BE: u64 = 1 << 0;
    pub const PAL: u64 = 1 << 1;
    pub const BITSTREAM: u64 = 1 << 2;
    pub const HWACCEL: u64 = 1 << 3;
    pub const RGB: u64 = 1 << 5;
    pub const ALPHA: u64 = 1 << 7;
    pub const BAYER: u64 = 1 << 8;
    pub const FLOAT: u64 = 1 << 9;
    pub const XYZ: u64 = 1 << 10;
}

/// One component of a pixel format, as `AVComponentDescriptor` describes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RawComponent {
    pub plane: u8,
    pub step: u8,
    pub offset: u8,
    pub shift: u8,
    pub depth: u8,
}

/// A copy of the fields of `AVPixFmtDescriptor` that the frame layout needs.
#[derive(Clone, Debug)]
pub(crate) struct RawPixDesc {
    pub name: String,
    pub nb_components: u8,
    pub log2_chroma_w: u8,
    pub log2_chroma_h: u8,
    pub flags: u64,
    pub comp: [RawComponent; 4],
}

/// The pixel-format descriptor FFmpeg keeps for `format`.
pub(crate) fn pix_fmt_desc(format: ff::format::Pixel) -> Option<RawPixDesc> {
    let raw: sys::AVPixelFormat = format.into();
    // SAFETY: av_pix_fmt_desc_get accepts any AVPixelFormat value and returns either null or a
    // pointer to a static, immutable descriptor table entry that lives for the whole program.
    let desc = unsafe { sys::av_pix_fmt_desc_get(raw).as_ref() }?;
    let name = if desc.name.is_null() {
        String::new()
    } else {
        // SAFETY: a non-null descriptor name is a static NUL-terminated C string.
        unsafe { CStr::from_ptr(desc.name) }.to_string_lossy().into_owned()
    };
    let mut comp = [RawComponent::default(); 4];
    for (out, c) in comp.iter_mut().zip(desc.comp.iter()) {
        *out = RawComponent {
            plane: c.plane as u8,
            step: c.step as u8,
            offset: c.offset as u8,
            shift: c.shift as u8,
            depth: c.depth as u8,
        };
    }
    Some(RawPixDesc {
        name,
        nb_components: desc.nb_components,
        log2_chroma_w: desc.log2_chroma_w,
        log2_chroma_h: desc.log2_chroma_h,
        flags: desc.flags,
        comp,
    })
}

/// The plain-data properties of a decoded frame that the safe wrapper does not expose.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RawFrameProps {
    pub color_space: i32,
    pub color_range: i32,
    pub color_primaries: i32,
    pub color_trc: i32,
    pub chroma_location: i32,
    pub has_hw_frames: bool,
}

pub(crate) fn frame_props(frame: &ff::frame::Video) -> RawFrameProps {
    // SAFETY: `frame` owns a valid, initialised AVFrame for as long as the borrow lasts; these
    // are plain integer fields and a pointer that is only compared with null.
    let f = unsafe { &*frame.as_ptr() };
    RawFrameProps {
        color_space: f.colorspace as i32,
        color_range: f.color_range as i32,
        color_primaries: f.color_primaries as i32,
        color_trc: f.color_trc as i32,
        chroma_location: f.chroma_location as i32,
        has_hw_frames: !f.hw_frames_ctx.is_null(),
    }
}

/// `AV_PKT_FLAG_DISCARD`: the demuxer marks packets that exist only to prime the decoder (an
/// edit list starting after a keyframe). Their frames are never shown.
pub(crate) fn packet_is_discard(packet: &ff::Packet) -> bool {
    // SAFETY: `packet` owns a valid AVPacket; `flags` is a plain integer field.
    let flags = unsafe { (*packet.as_ptr()).flags };
    flags & sys::AV_PKT_FLAG_DISCARD as c_int != 0
}

pub(crate) const SEEK_BACKWARD: c_int = 1;
pub(crate) const SEEK_BYTE: c_int = 2;

/// `av_seek_frame` on one stream (timestamps in that stream's time base, or a byte position).
pub(crate) fn seek_stream(
    input: &mut ff::format::context::Input,
    stream: usize,
    target: i64,
    flags: c_int,
) -> Result<(), ff::Error> {
    // SAFETY: `input` owns an open AVFormatContext and `stream` is an index the caller took from
    // that context's stream list. av_seek_frame only reads and updates the context.
    let ret = unsafe { sys::av_seek_frame(input.as_mut_ptr(), stream as c_int, target, flags) };
    if ret < 0 { Err(ff::Error::from(ret)) } else { Ok(()) }
}

/// Whether the container format has no usable index and seeks by scanning timestamps
/// (MPEG transport and program streams).
pub(crate) fn input_is_stream_format(input: &ff::format::context::Input) -> bool {
    let name = input.format().name().to_string();
    name.split(',').any(|n| matches!(n, "mpegts" | "mpeg" | "mpegvideo" | "h264" | "hevc"))
}

// ---------------------------------------------------------------- hardware decode

/// The hardware decode APIs this crate can drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum HwApi {
    Vaapi,
    D3d11va,
    D3d12va,
}

impl HwApi {
    fn device_type(self) -> sys::AVHWDeviceType {
        match self {
            HwApi::Vaapi => sys::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
            HwApi::D3d11va => sys::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
            HwApi::D3d12va => sys::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D12VA,
        }
    }
}

/// An FFmpeg hardware device context (`AVBufferRef` holding an `AVHWDeviceContext`).
pub(crate) struct HwDevice {
    buf: *mut sys::AVBufferRef,
    pub api: HwApi,
}

// SAFETY: an AVHWDeviceContext is reference counted with atomic counters and FFmpeg documents
// device contexts as usable from any thread; this wrapper only refs and unrefs it.
unsafe impl Send for HwDevice {}

impl HwDevice {
    /// Opens a device of `api`. `device` is the API's device string (a DRM render node for VAAPI,
    /// an adapter index for D3D11VA), or `None` for the default.
    pub fn open(api: HwApi, device: Option<&str>) -> Result<HwDevice, String> {
        #[cfg(target_os = "linux")]
        if api == HwApi::Vaapi && !vaapi_libraries_present() {
            return Err("libva is not installed".into());
        }
        let mut buf: *mut sys::AVBufferRef = ptr::null_mut();
        let device = device.map(|d| CString::new(d).unwrap_or_default());
        let device_ptr = device.as_ref().map_or(ptr::null(), |d| d.as_ptr());
        // SAFETY: `buf` is a valid out-pointer; `device_ptr` is null or a NUL-terminated string
        // that outlives the call; no options dictionary is passed.
        let ret = unsafe { sys::av_hwdevice_ctx_create(&mut buf, api.device_type(), device_ptr, ptr::null_mut(), 0) };
        if ret < 0 || buf.is_null() {
            return Err(ff::Error::from(ret.min(-1)).to_string());
        }
        Ok(HwDevice { buf, api })
    }
}

/// Whether libva can be loaded. Some FFmpeg builds (FFmpeg-Builds' LGPL shared libraries among
/// them) load libva lazily through generated stubs that abort the whole process when it is
/// missing, so this must be checked before asking FFmpeg for a VAAPI device.
#[cfg(target_os = "linux")]
fn vaapi_libraries_present() -> bool {
    [c"libva.so.2", c"libva-drm.so.2"].iter().all(|name| {
        // SAFETY: `name` is a NUL-terminated static string. dlopen with RTLD_LAZY | RTLD_LOCAL
        // only maps the library (running its initialisers, as FFmpeg itself would); the handle
        // is closed again at once and no symbol from it is used.
        unsafe {
            let handle = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if handle.is_null() {
                return false;
            }
            libc::dlclose(handle);
            true
        }
    })
}

impl Drop for HwDevice {
    fn drop(&mut self) {
        // SAFETY: `buf` came from av_hwdevice_ctx_create and this wrapper holds one reference.
        unsafe { sys::av_buffer_unref(&mut self.buf) };
    }
}

/// The hardware pixel format a decoder for `codec` produces with `api`, if it supports it
/// through a device context.
pub(crate) fn hw_pix_fmt(codec: &ff::Codec, api: HwApi) -> Option<sys::AVPixelFormat> {
    const METHOD_HW_DEVICE_CTX: c_int = 0x01; // AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX
    for i in 0.. {
        // SAFETY: `codec` wraps a registered, static AVCodec; avcodec_get_hw_config returns null
        // past the last entry and otherwise a pointer to static configuration data.
        let config = unsafe { sys::avcodec_get_hw_config(codec.as_ptr(), i).as_ref() }?;
        if config.methods & METHOD_HW_DEVICE_CTX != 0 && config.device_type == api.device_type() {
            return Some(config.pix_fmt);
        }
    }
    None
}

/// `AVCodecContext.get_format`: pick the hardware format stored in `opaque` if the decoder
/// offers it, otherwise the first software format (FFmpeg then decodes on the CPU).
unsafe extern "C" fn get_hw_format(
    ctx: *mut sys::AVCodecContext,
    formats: *const sys::AVPixelFormat,
) -> sys::AVPixelFormat {
    // SAFETY: FFmpeg calls this with the context `attach_hw_device` configured, whose `opaque` is
    // the hardware AVPixelFormat stored as an integer, and a list terminated by AV_PIX_FMT_NONE.
    unsafe {
        let wanted = (*ctx).opaque as isize as c_int;
        let mut first_software = sys::AVPixelFormat::AV_PIX_FMT_NONE;
        let mut p = formats;
        while *p != sys::AVPixelFormat::AV_PIX_FMT_NONE {
            if *p as c_int == wanted {
                return *p;
            }
            if first_software == sys::AVPixelFormat::AV_PIX_FMT_NONE {
                let desc = sys::av_pix_fmt_desc_get(*p);
                if !desc.is_null() && (*desc).flags & pixflag::HWACCEL == 0 {
                    first_software = *p;
                }
            }
            p = p.add(1);
        }
        log::warn!("hardware format not offered by the decoder; decoding in software");
        first_software
    }
}

/// Attaches `device` to a decoder context that has not been opened yet.
pub(crate) fn attach_hw_device(
    ctx: &mut ff::codec::Context,
    device: &HwDevice,
    hw_format: sys::AVPixelFormat,
) -> Result<(), ff::Error> {
    // SAFETY: `ctx` owns an AVCodecContext that is not open yet, so its fields may be set. The new
    // buffer reference is owned by the context and released by avcodec_free_context. `opaque`
    // carries a plain integer read back by `get_hw_format` only.
    unsafe {
        let raw = ctx.as_mut_ptr();
        let r = sys::av_buffer_ref(device.buf);
        if r.is_null() {
            return Err(ff::Error::from(sys::AVERROR(sys::ENOMEM)));
        }
        (*raw).hw_device_ctx = r;
        (*raw).opaque = hw_format as c_int as isize as *mut std::ffi::c_void;
        (*raw).get_format = Some(get_hw_format);
    }
    Ok(())
}

/// Copies a hardware frame into system memory (NV12, P010, ...), keeping its timestamps and
/// colour properties.
pub(crate) fn download_hw_frame(src: &ff::frame::Video) -> Result<ff::frame::Video, ff::Error> {
    let mut dst = ff::frame::Video::empty();
    // SAFETY: `src` is a decoded hardware frame with a valid hw_frames_ctx; `dst` is a freshly
    // allocated, empty AVFrame which av_hwframe_transfer_data allocates buffers for. Both stay
    // owned by their wrappers.
    unsafe {
        let ret = sys::av_hwframe_transfer_data(dst.as_mut_ptr(), src.as_ptr(), 0);
        if ret < 0 {
            return Err(ff::Error::from(ret));
        }
        let ret = sys::av_frame_copy_props(dst.as_mut_ptr(), src.as_ptr());
        if ret < 0 {
            return Err(ff::Error::from(ret));
        }
    }
    Ok(dst)
}

/// One DMA-BUF plane of a hardware frame mapped to DRM PRIME.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct DmabufPlane {
    /// The object's file descriptor (a duplicate, owned by the caller).
    pub fd: std::os::fd::OwnedFd,
    pub drm_format: u32,
    pub modifier: u64,
    pub offset: u64,
    pub pitch: u64,
}

/// A hardware frame exported as DMA-BUF planes (one per DRM layer). The mapping is held until
/// this is dropped.
#[cfg(target_os = "linux")]
pub struct DmabufFrame {
    mapped: ff::frame::Video,
    pub planes: Vec<DmabufPlane>,
    pub width: u32,
    pub height: u32,
    /// The software format the surface holds (NV12, P010, ...).
    pub sw_format: ff::format::Pixel,
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for DmabufFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DmabufFrame")
            .field("planes", &self.planes)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("mapped_format", &self.mapped.format())
            .finish()
    }
}

/// Maps a VAAPI frame to DRM PRIME (`av_hwframe_map`) and duplicates each layer's DMA-BUF fd.
#[cfg(target_os = "linux")]
pub(crate) fn map_dmabuf(src: &ff::frame::Video) -> Result<DmabufFrame, ff::Error> {
    use std::os::fd::{BorrowedFd, OwnedFd};
    const MAP_READ: c_int = 1; // AV_HWFRAME_MAP_READ
    let mut mapped = ff::frame::Video::empty();
    // SAFETY: `src` is a decoded VAAPI frame; `mapped` is an empty frame whose format is set to
    // DRM_PRIME before mapping, as av_hwframe_map requires. After success `data[0]` points to an
    // AVDRMFrameDescriptor owned by the mapping, which `mapped` keeps alive; every fd in it is
    // open for that lifetime, so borrowing it to dup is sound.
    unsafe {
        (*mapped.as_mut_ptr()).format = sys::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as c_int;
        let ret = sys::av_hwframe_map(mapped.as_mut_ptr(), src.as_ptr(), MAP_READ);
        if ret < 0 {
            return Err(ff::Error::from(ret));
        }
        let desc = &*((*mapped.as_ptr()).data[0] as *const sys::AVDRMFrameDescriptor);
        let mut planes = Vec::new();
        for layer in &desc.layers[..desc.nb_layers.clamp(0, 4) as usize] {
            if layer.nb_planes < 1 {
                continue;
            }
            let plane = &layer.planes[0];
            let object = &desc.objects[plane.object_index.clamp(0, 3) as usize];
            let fd: OwnedFd = BorrowedFd::borrow_raw(object.fd)
                .try_clone_to_owned()
                .map_err(|_| ff::Error::from(sys::AVERROR(sys::EBADF)))?;
            planes.push(DmabufPlane {
                fd,
                drm_format: layer.format,
                modifier: object.format_modifier,
                offset: plane.offset as u64,
                pitch: plane.pitch as u64,
            });
        }
        let width = (*src.as_ptr()).width as u32;
        let height = (*src.as_ptr()).height as u32;
        // The source is a hardware frame, so hw_frames_ctx is set and its data is the
        // AVHWFramesContext FFmpeg allocated for the decoder.
        let frames = (*(*src.as_ptr()).hw_frames_ctx).data as *const sys::AVHWFramesContext;
        let sw_format: ff::format::Pixel = (*frames).sw_format.into();
        Ok(DmabufFrame { mapped, planes, width, height, sw_format })
    }
}

/// One entry of a stream's container index (`AVIndexEntry`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct IndexEntry {
    pub timestamp: i64,
    pub pos: i64,
    pub keyframe: bool,
    pub discard: bool,
}

/// The container's own index of a stream (MOV/MP4 sample tables; empty for formats without
/// one), read without touching any packet data.
pub(crate) fn stream_index_entries(input: &mut ff::format::context::Input, stream: usize) -> Vec<IndexEntry> {
    const KEYFRAME: c_int = 0x0001; // AVINDEX_KEYFRAME
    const DISCARD: c_int = 0x0002; // AVINDEX_DISCARD_FRAME
    // SAFETY: `input` owns an open AVFormatContext and `stream` indexes its stream array (the
    // caller took it from that context). Each entry pointer is read immediately, before any other
    // call on the context, as avformat_index_get_entry requires.
    unsafe {
        let ctx = input.as_mut_ptr();
        if stream >= (*ctx).nb_streams as usize {
            return Vec::new();
        }
        let st = *(*ctx).streams.add(stream);
        let count = sys::avformat_index_get_entries_count(st);
        let mut out = Vec::with_capacity(count.max(0) as usize);
        for i in 0..count {
            let Some(e) = sys::avformat_index_get_entry(st, i).as_ref() else { break };
            let flags = e.flags();
            out.push(IndexEntry {
                timestamp: e.timestamp,
                pos: e.pos,
                keyframe: flags & KEYFRAME != 0,
                discard: flags & DISCARD != 0,
            });
        }
        out
    }
}

/// Whether the codec is intra-only (every frame a keyframe: ProRes, DNxHR, ...).
pub(crate) fn codec_intra_only(id: ff::codec::Id) -> bool {
    const PROP_INTRA_ONLY: c_int = 1 << 0; // AV_CODEC_PROP_INTRA_ONLY
    let raw: sys::AVCodecID = id.into();
    // SAFETY: avcodec_descriptor_get accepts any codec id and returns null or a pointer to a
    // static descriptor.
    unsafe { sys::avcodec_descriptor_get(raw).as_ref() }.is_some_and(|d| d.props & PROP_INTRA_ONLY != 0)
}

/// The container's start time in AV_TIME_BASE units, if it has one.
pub(crate) fn input_start_time(input: &ff::format::context::Input) -> Option<i64> {
    // SAFETY: `input` owns an open AVFormatContext; start_time is a plain integer field.
    let t = unsafe { (*input.as_ptr()).start_time };
    (t != sys::AV_NOPTS_VALUE).then_some(t)
}

/// An swscale context that can move between threads with the decoder that owns it.
pub(crate) struct Scaler(pub ff::software::scaling::Context);

// SAFETY: an SwsContext has no thread affinity; it is only unsafe to use from two threads at
// once. `Scaler` is owned by one `VideoDecoder` and only reached through `&mut self`, so it is
// used by one thread at a time.
unsafe impl Send for Scaler {}

// ---------------------------------------------------------------- library information

/// Licence, version and configuration of the FFmpeg libraries this process loaded.
#[derive(Clone, Debug, serde::Serialize)]
pub struct LibraryInfo {
    pub avcodec_license: String,
    pub avcodec_version: String,
    pub configuration: String,
}

pub fn library_info() -> LibraryInfo {
    // SAFETY: these functions return static NUL-terminated strings or a plain integer.
    unsafe {
        let license = CStr::from_ptr(sys::avcodec_license()).to_string_lossy().into_owned();
        let configuration = CStr::from_ptr(sys::avcodec_configuration()).to_string_lossy().into_owned();
        let v = sys::avcodec_version();
        LibraryInfo {
            avcodec_license: license,
            avcodec_version: format!("{}.{}.{}", v >> 16, (v >> 8) & 0xff, v & 0xff),
            configuration,
        }
    }
}

/// Converts an integer pixel format read from an AVFrame into the safe enum.
pub(crate) fn pixel_from_raw(format: c_int) -> ff::format::Pixel {
    if format < 0 {
        return ff::format::Pixel::None;
    }
    // SAFETY: FFmpeg only stores valid AVPixelFormat values in AVFrame.format (or -1, handled
    // above), so the integer is a valid discriminant of the bindgen enum.
    let raw: sys::AVPixelFormat = unsafe { std::mem::transmute::<c_int, sys::AVPixelFormat>(format) };
    raw.into()
}

pub(crate) fn frame_format_raw(frame: &ff::frame::Video) -> c_int {
    // SAFETY: `frame` owns a valid AVFrame; `format` is a plain integer field.
    unsafe { (*frame.as_ptr()).format }
}
