//! The FFmpeg boundary. Every `unsafe` block in this crate is in this module, and each one
//! states the invariant it relies on. The rest of the crate uses the safe `ffmpeg-next` types
//! and the plain-data values returned from here.

use std::ffi::{CStr, CString};
use std::os::raw::c_int;
use std::ptr;

use ff::ffi as sys;
use ff::packet::Mut as _;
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
/// Every pixel format this FFmpeg build describes, in table order.
pub(crate) fn all_pix_fmts() -> Vec<ff::format::Pixel> {
    let mut out = Vec::new();
    let mut d: *const sys::AVPixFmtDescriptor = std::ptr::null();
    loop {
        // SAFETY: av_pix_fmt_desc_next takes null or a descriptor it returned, and returns the
        // next entry of FFmpeg's static descriptor table or null after the last one.
        d = unsafe { sys::av_pix_fmt_desc_next(d) };
        if d.is_null() {
            return out;
        }
        // SAFETY: `d` is a non-null entry of that static table.
        out.push(unsafe { sys::av_pix_fmt_desc_get_id(d) }.into());
    }
}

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
    pub interlaced: bool,
    pub top_field_first: bool,
    pub sample_aspect_ratio: (i32, i32),
    /// In the stream time base; 0 if unknown.
    pub duration: i64,
    /// `AVFrame.alpha_mode` (FFmpeg ≥ 8.1): 0 unspecified, 1 premultiplied, 2 straight.
    pub alpha_mode: i32,
    pub display_matrix: Option<[i32; 9]>,
    pub mastering: Option<crate::frame::MasteringDisplay>,
    pub content_light: Option<crate::frame::ContentLight>,
}

/// `AVMasteringDisplayMetadata` (libavutil/mastering_display_metadata.h, not in the bindings).
#[repr(C)]
#[derive(Clone, Copy)]
struct RawMastering {
    display_primaries: [[sys::AVRational; 2]; 3],
    white_point: [sys::AVRational; 2],
    min_luminance: sys::AVRational,
    max_luminance: sys::AVRational,
    has_primaries: c_int,
    has_luminance: c_int,
}

/// `AVContentLightMetadata`.
#[repr(C)]
#[derive(Clone, Copy)]
struct RawContentLight {
    max_cll: std::os::raw::c_uint,
    max_fall: std::os::raw::c_uint,
}

fn rational(r: sys::AVRational) -> Option<crate::Rational> {
    crate::Rational::new(r.num as i64, r.den as i64)
}

/// Decodes side data bytes: `data` must point to `size` readable bytes.
unsafe fn parse_mastering(data: *const u8, size: usize) -> Option<crate::frame::MasteringDisplay> {
    if data.is_null() || size < std::mem::size_of::<RawMastering>() {
        return None;
    }
    // SAFETY: the caller guarantees `size` readable bytes, checked to hold the struct; FFmpeg
    // allocates side data with av_malloc (suitably aligned), but read unaligned regardless.
    let m = unsafe { std::ptr::read_unaligned(data as *const RawMastering) };
    let primaries = (m.has_primaries != 0)
        .then(|| {
            let p = |c: usize, i: usize| rational(m.display_primaries[c][i]);
            Some([[p(0, 0)?, p(0, 1)?], [p(1, 0)?, p(1, 1)?], [p(2, 0)?, p(2, 1)?]])
        })
        .flatten();
    let white_point =
        (m.has_primaries != 0).then(|| Some([rational(m.white_point[0])?, rational(m.white_point[1])?])).flatten();
    let (min_luminance, max_luminance) =
        if m.has_luminance != 0 { (rational(m.min_luminance), rational(m.max_luminance)) } else { (None, None) };
    if primaries.is_none() && max_luminance.is_none() {
        return None;
    }
    Some(crate::frame::MasteringDisplay { primaries, white_point, min_luminance, max_luminance })
}

unsafe fn parse_content_light(data: *const u8, size: usize) -> Option<crate::frame::ContentLight> {
    if data.is_null() || size < std::mem::size_of::<RawContentLight>() {
        return None;
    }
    // SAFETY: as for parse_mastering.
    let c = unsafe { std::ptr::read_unaligned(data as *const RawContentLight) };
    Some(crate::frame::ContentLight { max_cll: c.max_cll, max_fall: c.max_fall })
}

unsafe fn parse_display_matrix(data: *const u8, size: usize) -> Option<[i32; 9]> {
    if data.is_null() || size < 36 {
        return None;
    }
    // SAFETY: 36 readable bytes (checked) hold the nine 32-bit matrix entries.
    Some(unsafe { std::ptr::read_unaligned(data as *const [i32; 9]) })
}

fn frame_side_data(frame: &ff::frame::Video, kind: sys::AVFrameSideDataType) -> Option<(*const u8, usize)> {
    // SAFETY: `frame` owns a valid AVFrame; av_frame_get_side_data returns null or a pointer to
    // side data owned by the frame, valid while the borrow lasts (the caller copies it out).
    let sd = unsafe { sys::av_frame_get_side_data(frame.as_ptr(), kind).as_ref() }?;
    Some((sd.data as *const u8, sd.size))
}

#[cfg(splice_ffmpeg_alpha_mode)]
fn frame_alpha_mode(f: &sys::AVFrame) -> i32 {
    f.alpha_mode as i32
}

#[cfg(not(splice_ffmpeg_alpha_mode))]
fn frame_alpha_mode(_: &sys::AVFrame) -> i32 {
    0
}

pub(crate) fn frame_props(frame: &ff::frame::Video) -> RawFrameProps {
    use sys::AVFrameSideDataType as T;
    // SAFETY: `frame` owns a valid, initialised AVFrame for as long as the borrow lasts; these
    // are plain integer fields and a pointer that is only compared with null.
    let f = unsafe { &*frame.as_ptr() };
    let side = |t| frame_side_data(frame, t);
    let display_matrix = side(T::AV_FRAME_DATA_DISPLAYMATRIX).and_then(|(d, n)| {
        // SAFETY: the pointer and size describe the frame's own side data, alive while borrowed.
        unsafe { parse_display_matrix(d, n) }
    });
    let mastering = side(T::AV_FRAME_DATA_MASTERING_DISPLAY_METADATA).and_then(|(d, n)| {
        // SAFETY: as above.
        unsafe { parse_mastering(d, n) }
    });
    let content_light = side(T::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL).and_then(|(d, n)| {
        // SAFETY: as above.
        unsafe { parse_content_light(d, n) }
    });
    RawFrameProps {
        color_space: f.colorspace as i32,
        color_range: f.color_range as i32,
        color_primaries: f.color_primaries as i32,
        color_trc: f.color_trc as i32,
        chroma_location: f.chroma_location as i32,
        has_hw_frames: !f.hw_frames_ctx.is_null(),
        interlaced: f.flags & sys::AV_FRAME_FLAG_INTERLACED != 0,
        top_field_first: f.flags & sys::AV_FRAME_FLAG_TOP_FIELD_FIRST != 0,
        sample_aspect_ratio: (f.sample_aspect_ratio.num, f.sample_aspect_ratio.den),
        duration: f.duration,
        alpha_mode: frame_alpha_mode(f),
        display_matrix,
        mastering,
        content_light,
    }
}

/// Stream-level properties from the codec parameters and the container.
#[derive(Clone, Debug, Default)]
pub(crate) struct RawStreamProps {
    pub display_matrix: Option<[i32; 9]>,
    pub mastering: Option<crate::frame::MasteringDisplay>,
    pub content_light: Option<crate::frame::ContentLight>,
    /// What the container takes off the picture (a MOV or MP4 file's clean aperture).
    pub border: Option<crate::frame::Border>,
    /// `AVFieldOrder`: 0 unknown, 1 progressive, 2 TT, 3 BB, 4 TB, 5 BT.
    pub field_order: i32,
    pub sample_aspect_ratio: (i32, i32),
    /// The stream's colour tags (`AVColorSpace`, `AVColorRange`, `AVColorPrimaries`,
    /// `AVColorTransferCharacteristic`): a container's `colr` atom or the codec header.
    pub color_space: i32,
    pub color_range: i32,
    pub color_primaries: i32,
    pub color_trc: i32,
    /// Pictures the decoder holds back to put them in order: 0 where they come in order.
    pub video_delay: i32,
}

pub(crate) fn stream_props(input: &ff::format::context::Input, stream: usize) -> RawStreamProps {
    use sys::AVPacketSideDataType as T;
    // SAFETY: `input` owns an open AVFormatContext and `stream` indexes its stream array (checked
    // against nb_streams). codecpar is owned by the stream; its coded side data array holds
    // nb_coded_side_data entries, each pointing at `size` bytes, alive while `input` is borrowed.
    unsafe {
        let ctx = input.as_ptr();
        if stream >= (*ctx).nb_streams as usize {
            return RawStreamProps::default();
        }
        let st = *(*ctx).streams.add(stream);
        let par = &*(*st).codecpar;
        let get = |t| {
            let sd = sys::av_packet_side_data_get(par.coded_side_data, par.nb_coded_side_data, t).as_ref()?;
            Some((sd.data as *const u8, sd.size))
        };
        let sar = if (*st).sample_aspect_ratio.num > 0 { (*st).sample_aspect_ratio } else { par.sample_aspect_ratio };
        RawStreamProps {
            display_matrix: get(T::AV_PKT_DATA_DISPLAYMATRIX).and_then(|(d, n)| parse_display_matrix(d, n)),
            mastering: get(T::AV_PKT_DATA_MASTERING_DISPLAY_METADATA).and_then(|(d, n)| parse_mastering(d, n)),
            content_light: get(T::AV_PKT_DATA_CONTENT_LIGHT_LEVEL).and_then(|(d, n)| parse_content_light(d, n)),
            border: get(T::AV_PKT_DATA_FRAME_CROPPING).and_then(|(d, n)| parse_border(d, n)),
            field_order: par.field_order as i32,
            sample_aspect_ratio: (sar.num, sar.den),
            color_space: par.color_space as i32,
            color_range: par.color_range as i32,
            color_primaries: par.color_primaries as i32,
            color_trc: par.color_trc as i32,
            video_delay: par.video_delay,
        }
    }
}

/// `AV_PKT_DATA_FRAME_CROPPING`: pixels off the top, bottom, left and right, 32-bit little-endian each.
///
/// # Safety
/// `data` is null or points at `size` readable bytes.
unsafe fn parse_border(data: *const u8, size: usize) -> Option<crate::frame::Border> {
    if data.is_null() || size < 16 {
        return None;
    }
    // SAFETY: checked above.
    let b = unsafe { std::slice::from_raw_parts(data, 16) };
    let at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    Some(crate::frame::Border { top: at(0), bottom: at(4), left: at(8), right: at(12) })
        .filter(|b| *b != Default::default())
}

/// The same picture without its border: another reference to its buffers. `None` if FFmpeg refuses.
pub(crate) fn without(frame: &ff::frame::Video, b: &crate::frame::Border) -> Option<ff::frame::Video> {
    let mut out = ff::frame::Video::empty();
    // SAFETY: both frames are valid AVFrames; av_frame_ref gives `out` references of its own to the
    // buffers of a refcounted frame (or copies). av_frame_apply_cropping checks the border against
    // the frame's size, and moves its data pointers within those buffers.
    unsafe {
        let to = out.as_mut_ptr();
        if sys::av_frame_ref(to, frame.as_ptr()) < 0 {
            return None;
        }
        ((*to).crop_top, (*to).crop_bottom) = (b.top as usize, b.bottom as usize);
        ((*to).crop_left, (*to).crop_right) = (b.left as usize, b.right as usize);
        if sys::av_frame_apply_cropping(to, sys::AV_FRAME_CROP_UNALIGNED as i32) < 0 {
            return None;
        }
    }
    Some(out)
}

/// Rotation (counter-clockwise degrees) and horizontal flip of a display matrix.
pub(crate) fn orientation(matrix: &[i32; 9]) -> crate::frame::Orientation {
    // SAFETY: av_display_rotation_get reads the nine entries of the array it is given.
    let rotation = unsafe { sys::av_display_rotation_get(matrix.as_ptr()) };
    // The 2×2 part (16.16 fixed point) mirrors when its determinant is negative.
    let det = matrix[0] as i64 * matrix[4] as i64 - matrix[1] as i64 * matrix[3] as i64;
    let rotation = if rotation.is_finite() { rotation } else { 0.0 };
    // A mirrored matrix's rotation is reported for the flipped picture; normalise -0 to 0.
    crate::frame::Orientation { rotation_ccw: rotation + 0.0, hflip: det < 0 }
}

/// Gives an output stream the display matrix of an orientation, before the header is written.
pub(crate) fn set_orientation(
    output: &mut ff::format::context::Output,
    stream: usize,
    o: crate::frame::Orientation,
) -> Result<(), ff::Error> {
    if o == crate::frame::Orientation::default() {
        return Ok(());
    }
    let mut m = [0i32; 9];
    // SAFETY: both functions write or change the nine entries of the array they are given.
    unsafe {
        sys::av_display_rotation_set(m.as_mut_ptr(), -o.rotation_ccw);
        sys::av_display_matrix_flip(m.as_mut_ptr(), c_int::from(o.hflip), 0);
    }
    let Some(mut s) = output.stream_mut(stream) else { return Err(ff::Error::StreamNotFound) };
    // SAFETY: the stream's codec parameters are valid and owned by the stream, whose header has
    // not been written; av_packet_side_data_new adds an entry of the size asked for (or returns
    // null), and exactly that many bytes are written to it.
    unsafe {
        let par = (*s.as_mut_ptr()).codecpar;
        let sd = sys::av_packet_side_data_new(
            &mut (*par).coded_side_data,
            &mut (*par).nb_coded_side_data,
            sys::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
            std::mem::size_of_val(&m),
            0,
        );
        if sd.is_null() {
            return Err(ff::Error::Other { errno: sys::ENOMEM });
        }
        std::ptr::copy_nonoverlapping(m.as_ptr().cast(), (*sd).data, std::mem::size_of_val(&m));
    }
    Ok(())
}

/// Marks an output stream as the one of its kind to play, or as not.
pub(crate) fn set_default(output: &mut ff::format::context::Output, stream: usize, yes: bool) {
    if let Some(mut s) = output.stream_mut(stream) {
        // SAFETY: a valid AVStream of `output`; `disposition` is a plain integer field.
        unsafe { (*s.as_mut_ptr()).disposition = if yes { sys::AV_DISPOSITION_DEFAULT as c_int } else { 0 } };
    }
}

/// `AV_PKT_FLAG_DISCARD`: the demuxer marks packets that exist only to prime the decoder (an
/// edit list starting after a keyframe). Their frames are never shown.
pub(crate) fn packet_is_discard(packet: &ff::Packet) -> bool {
    // SAFETY: `packet` owns a valid AVPacket; `flags` is a plain integer field.
    let flags = unsafe { (*packet.as_ptr()).flags };
    flags & sys::AV_PKT_FLAG_DISCARD as c_int != 0
}

/// Makes an unopened decoder copy each packet's `opaque` value to the frames it produces
/// (`AV_CODEC_FLAG_COPY_OPAQUE`), so a picture can be traced to its packet.
pub(crate) fn set_copy_opaque(ctx: &mut ff::codec::Context) {
    // SAFETY: `ctx` owns an AVCodecContext that is not open yet, so its flags may be set.
    unsafe { (*ctx.as_mut_ptr()).flags |= sys::AV_CODEC_FLAG_COPY_OPAQUE as c_int };
}

/// Leaves the deblocking filter of H.264 and HEVC out of an unopened decoder, for pictures shown
/// at a fraction of their size: it is up to a quarter of the decoding, and once the picture is
/// averaged down its work is not seen. (Against the filtered picture at half size: 53 to 58 dB with
/// a keyframe a second. What is left out adds up from one keyframe to the next: 41 to 44 dB with
/// one in ten seconds.)
pub(crate) fn skip_loop_filter(ctx: &mut ff::codec::Context) {
    // SAFETY: `ctx` owns an AVCodecContext that is not open yet, so its options may be set.
    unsafe { (*ctx.as_mut_ptr()).skip_loop_filter = sys::AVDiscard::AVDISCARD_ALL };
}

/// Tags a packet with a plain integer (its ordinal), carried to its frames.
pub(crate) fn set_packet_tag(packet: &mut ff::Packet, tag: u64) {
    // SAFETY: `packet` owns a valid AVPacket; `opaque` is a plain user field FFmpeg never
    // dereferences (it is only copied to frames); an integer stored in it is never used as a
    // pointer.
    unsafe { (*packet.as_mut_ptr()).opaque = tag as usize as *mut std::ffi::c_void };
}

/// The integer a frame inherited from its packet with [`set_packet_tag`].
pub(crate) fn frame_tag(frame: &ff::frame::Video) -> u64 {
    // SAFETY: `frame` owns a valid AVFrame; `opaque` is read as a plain value, not dereferenced.
    unsafe { (*frame.as_ptr()).opaque as usize as u64 }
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
    ["mpegts", "mpeg", "mpegvideo", "h264", "hevc"].iter().any(|n| input_is(input, n))
}

/// Whether the container is read by the demuxer of format `name`.
pub(crate) fn input_is(input: &ff::format::context::Input, name: &str) -> bool {
    input.format().name().split(',').any(|n| n == name)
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
        crate::init();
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

/// A hardware frames pool (`AVHWFramesContext`) for an encoder: system-memory frames are
/// uploaded into its surfaces.
pub(crate) struct HwFrames {
    buf: *mut sys::AVBufferRef,
}

// SAFETY: an AVHWFramesContext is reference counted with atomic counters and usable from any
// thread; this wrapper refs, unrefs and allocates frames from it through FFmpeg's API only.
unsafe impl Send for HwFrames {}

/// The VAAPI surface pixel format, for encoders that take surfaces.
pub(crate) fn vaapi_pixel() -> ff::format::Pixel {
    ff::format::Pixel::VAAPI
}

impl HwFrames {
    /// A pool of `pool` surfaces of `sw_format` at `width`×`height` on `device`.
    pub fn new(
        device: &HwDevice,
        sw_format: ff::format::Pixel,
        width: u32,
        height: u32,
        pool: u32,
    ) -> Result<HwFrames, String> {
        // SAFETY: `device.buf` is a live device context reference. av_hwframe_ctx_alloc returns a
        // new reference (or null) to a frames context whose fields are set before
        // av_hwframe_ctx_init, as FFmpeg requires; on failure the reference is released here.
        unsafe {
            let mut buf = sys::av_hwframe_ctx_alloc(device.buf);
            if buf.is_null() {
                return Err("could not allocate a hardware frames context".into());
            }
            let ctx = &mut *((*buf).data as *mut sys::AVHWFramesContext);
            ctx.format = match device.api {
                HwApi::Vaapi => sys::AVPixelFormat::AV_PIX_FMT_VAAPI,
                HwApi::D3d11va => sys::AVPixelFormat::AV_PIX_FMT_D3D11,
                HwApi::D3d12va => sys::AVPixelFormat::AV_PIX_FMT_D3D12,
            };
            ctx.sw_format = sw_format.into();
            ctx.width = width as c_int;
            ctx.height = height as c_int;
            ctx.initial_pool_size = pool as c_int;
            let ret = sys::av_hwframe_ctx_init(buf);
            if ret < 0 {
                sys::av_buffer_unref(&mut buf);
                return Err(format!("hardware frames context: {}", ff::Error::from(ret)));
            }
            Ok(HwFrames { buf })
        }
    }

    /// Copies a system-memory frame into a new surface from the pool, keeping its timestamps
    /// and colour properties.
    pub fn upload(&self, src: &ff::frame::Video) -> Result<ff::frame::Video, ff::Error> {
        let mut dst = ff::frame::Video::empty();
        // SAFETY: `self.buf` is an initialised frames context; av_hwframe_get_buffer fills the
        // empty frame `dst` owns with a surface from it, av_hwframe_transfer_data copies the
        // system-memory picture `src` (same size and software format) into that surface, and
        // av_frame_copy_props copies plain properties. Both frames stay owned by their wrappers.
        unsafe {
            let ret = sys::av_hwframe_get_buffer(self.buf, dst.as_mut_ptr(), 0);
            if ret < 0 {
                return Err(ff::Error::from(ret));
            }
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
}

impl Drop for HwFrames {
    fn drop(&mut self) {
        // SAFETY: `buf` came from av_hwframe_ctx_alloc and this wrapper holds one reference.
        unsafe { sys::av_buffer_unref(&mut self.buf) };
    }
}

/// Sets a stream's codec tag (`hvc1` for HEVC in MP4/MOV, as Apple players need) before the
/// header is written.
pub(crate) fn set_codec_tag(output: &mut ff::format::context::Output, stream: usize, tag: [u8; 4]) {
    if let Some(mut s) = output.stream_mut(stream) {
        // SAFETY: the stream belongs to `output`, whose header has not been written; its codec
        // parameters are a valid AVCodecParameters owned by the stream, and codec_tag is a plain
        // integer field the muxer reads when it writes the header.
        unsafe {
            let par = (*s.as_mut_ptr()).codecpar;
            if !par.is_null() {
                (*par).codec_tag = u32::from_le_bytes(tag);
            }
        }
    }
}

/// Labels a stream whose packets came from another program with the colour and pixel aspect it
/// was asked to encode, and leaves its codec tag to the muxer.
pub(crate) fn label_stream(
    output: &mut ff::format::context::Output,
    stream: usize,
    (space, range, primaries, transfer): (
        ff::color::Space,
        ff::color::Range,
        ff::color::Primaries,
        ff::color::TransferCharacteristic,
    ),
    aspect: Option<crate::Rational>,
) {
    if let Some(mut s) = output.stream_mut(stream) {
        // SAFETY: the stream belongs to `output`, whose header has not been written; its codec
        // parameters are a valid AVCodecParameters owned by the stream, and these are plain
        // integer fields the muxer reads when it writes the header.
        unsafe {
            let par = (*s.as_mut_ptr()).codecpar;
            if !par.is_null() {
                (*par).codec_tag = 0;
                (*par).color_space = space.into();
                (*par).color_range = range.into();
                (*par).color_primaries = primaries.into();
                (*par).color_trc = transfer.into();
                if let Some(a) = aspect {
                    (*par).sample_aspect_ratio = sys::AVRational { num: a.num as c_int, den: a.den as c_int };
                    (*s.as_mut_ptr()).sample_aspect_ratio = (*par).sample_aspect_ratio;
                }
            }
        }
    }
}

/// Kills every process of a group this process made (`process_group(0)`), by its leader.
#[cfg(unix)]
pub(crate) fn kill_group(leader: u32) {
    let Ok(id) = libc::pid_t::try_from(leader) else { return };
    if id > 1 {
        // SAFETY: kill(2) takes any process id and signal. The caller has just seen the leader
        // running and has not reaped it, so its id still names that group.
        unsafe { libc::kill(-id, libc::SIGKILL) };
    }
}

/// Gives an encoder context that has not been opened yet the frames pool it encodes from.
pub(crate) fn attach_hw_frames(ctx: &mut ff::encoder::video::Video, frames: &HwFrames) -> Result<(), ff::Error> {
    // SAFETY: the context is not open yet, so `hw_frames_ctx` may be set; the new reference is
    // owned by the context and released by avcodec_free_context.
    unsafe {
        let r = sys::av_buffer_ref(frames.buf);
        if r.is_null() {
            return Err(ff::Error::from(sys::AVERROR(sys::ENOMEM)));
        }
        (*ctx.as_mut_ptr()).hw_frames_ctx = r;
    }
    Ok(())
}

/// The Splice SDK requires libva at load time. User replacements may load VAAPI
/// lazily, so probe the runtime before creating a device with those builds.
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
    extra_frames: u32,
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
        // Surfaces the caller may hold beyond what the decoder needs for references (frames
        // kept as hardware surfaces in a read-ahead queue).
        (*raw).extra_hw_frames = extra_frames.min(64) as c_int;
    }
    Ok(())
}

/// The software format and the allocated (coded) size of a hardware frame's surfaces, from
/// its `AVHWFramesContext`: a 1920×1080 H.264 picture lives in a 1920×1088 surface.
pub(crate) fn hw_frames_geometry(frame: &ff::frame::Video) -> Option<(ff::format::Pixel, u32, u32)> {
    // SAFETY: `frame` owns a valid AVFrame. When hw_frames_ctx is set its data is the
    // AVHWFramesContext the decoder allocated, which the frame keeps alive; only plain fields
    // are read.
    unsafe {
        let ctx = (*frame.as_ptr()).hw_frames_ctx.as_ref()?;
        let frames = &*(ctx.data as *const sys::AVHWFramesContext);
        Some((frames.sw_format.into(), frames.width.max(0) as u32, frames.height.max(0) as u32))
    }
}

/// An output whose muxer opens its files itself (`image2`: one for each packet).
pub(crate) fn output_of_files(
    pattern: &std::path::Path,
    muxer: &str,
) -> Result<ff::format::context::Output, ff::Error> {
    let name = pattern.to_str().and_then(|p| CString::new(p).ok()).ok_or(ff::Error::InvalidData)?;
    let muxer = CString::new(muxer).map_err(|_| ff::Error::InvalidData)?;
    let mut context = ptr::null_mut();
    // SAFETY: two C strings that live through the call, and a null pointer to be filled in. When it
    // succeeds the context is a fresh one that nothing else has; `Output` frees it, and closes its
    // `pb`, which stays null (allowed there).
    unsafe {
        match sys::avformat_alloc_output_context2(&mut context, ptr::null(), muxer.as_ptr(), name.as_ptr()) {
            e if e < 0 => Err(ff::Error::from(e)),
            _ => Ok(ff::format::context::Output::wrap(context)),
        }
    }
}

/// Copies a hardware frame into system memory (NV12, P010, ...) in a pooled buffer, keeping its
/// timestamps and colour properties.
///
/// `av_hwframe_transfer_data` requires the destination to be allocated at the *frames
/// context's* size, not the displayed size: the buffer comes from a pool of that size, and the
/// result is cropped to the displayed size afterwards (bottom and right; the plane pointers do
/// not move).
pub(crate) fn download_hw_frame(src: &ff::frame::Video) -> Result<ff::frame::Video, ff::Error> {
    let (sw, coded_w, coded_h) = hw_frames_geometry(src).ok_or_else(|| ff::Error::from(sys::AVERROR(sys::EINVAL)))?;
    let (w, h) = (src.width(), src.height());
    if w == 0 || h == 0 || w > coded_w || h > coded_h {
        return Err(ff::Error::from(sys::AVERROR(sys::EINVAL)));
    }
    let pool = frame_pool(sw, coded_w, coded_h)?;
    let mut dst = pool.get()?;
    // SAFETY: `src` is a decoded hardware frame with a valid hw_frames_ctx; `dst` has buffers of
    // the surface's software format at the frames context's size (from the pool), as
    // av_hwframe_transfer_data requires, which it fills. Shrinking width and height afterwards
    // only narrows what is read from the same buffers. Both frames stay owned by their wrappers.
    unsafe {
        let ret = sys::av_hwframe_transfer_data(dst.as_mut_ptr(), src.as_ptr(), 0);
        if ret < 0 {
            return Err(ff::Error::from(ret));
        }
        let ret = sys::av_frame_copy_props(dst.as_mut_ptr(), src.as_ptr());
        if ret < 0 {
            return Err(ff::Error::from(ret));
        }
        (*dst.as_mut_ptr()).width = w as c_int;
        (*dst.as_mut_ptr()).height = h as c_int;
    }
    Ok(dst)
}

/// One DMA-BUF plane of a hardware frame mapped to DRM PRIME.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct DmabufPlane {
    /// The object's file descriptor (a duplicate, owned by the frame).
    pub(crate) fd: std::os::fd::OwnedFd,
    pub(crate) drm_format: u32,
    pub(crate) modifier: u64,
    pub(crate) offset: u64,
    pub(crate) pitch: u64,
}

#[cfg(target_os = "linux")]
impl DmabufPlane {
    pub fn fd(&self) -> std::os::fd::BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.fd.as_fd()
    }
    pub fn drm_format(&self) -> u32 {
        self.drm_format
    }
    pub fn modifier(&self) -> u64 {
        self.modifier
    }
    pub fn offset(&self) -> u64 {
        self.offset
    }
    pub fn pitch(&self) -> u64 {
        self.pitch
    }
}

/// A hardware frame exported as DMA-BUF planes (one per DRM layer). The mapping is held until
/// this is dropped.
#[cfg(target_os = "linux")]
pub struct DmabufFrame {
    mapped: ff::frame::Video,
    // Private: importing trusts these to describe `mapped` exactly (they come from its DRM
    // descriptor), so safe code must not be able to change them.
    planes: Vec<DmabufPlane>,
    width: u32,
    height: u32,
    sw_format: ff::format::Pixel,
}

#[cfg(target_os = "linux")]
impl DmabufFrame {
    /// One entry per DRM layer, as FFmpeg's descriptor gives them.
    pub fn planes(&self) -> &[DmabufPlane] {
        &self.planes
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The software format the surface holds (NV12, P010, ...).
    pub fn sw_format(&self) -> ff::format::Pixel {
        self.sw_format
    }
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
            // FFmpeg's VAAPI mapping exports one layer per plane (separate layers). A driver that
            // exports composed layers (one NV12 layer with two planes) would need a multi-planar
            // import; refuse it so the caller uses the copying path rather than read luma only.
            if layer.nb_planes != 1 {
                return Err(ff::Error::from(sys::AVERROR(sys::ENOSYS)));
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
    pub size: i32,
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
                size: e.size(),
                keyframe: flags & KEYFRAME != 0,
                discard: flags & DISCARD != 0,
            });
        }
        out
    }
}

/// Makes `input` pass over every stream but `keep`. A demuxer that knows where each packet is does
/// not even read the others: beside the sound of a camera file lie gigabytes of its pictures.
pub(crate) fn read_only(input: &mut ff::format::context::Input, keep: usize) {
    // SAFETY: `input` owns an open AVFormatContext whose stream array holds `nb_streams` valid
    // pointers; `discard` is a plain field callers may set at any time.
    unsafe {
        let ctx = input.as_mut_ptr();
        for i in (0..(*ctx).nb_streams as usize).filter(|i| *i != keep) {
            (**(*ctx).streams.add(i)).discard = sys::AVDiscard::AVDISCARD_ALL;
        }
    }
}

/// The names of FFmpeg's sound decoders, as its `codec_whitelist` takes them.
pub(crate) fn sound_decoders() -> &'static str {
    static NAMES: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        let (mut names, mut at) = (Vec::new(), std::ptr::null_mut());
        loop {
            // SAFETY: av_codec_iterate keeps its place in `at` and returns static descriptions, or null
            // after the last; their names are static strings.
            let codec = unsafe { sys::av_codec_iterate(&raw mut at) };
            if codec.is_null() {
                return names.join(",");
            }
            // SAFETY: as above.
            unsafe {
                if sys::av_codec_is_decoder(codec) != 0 && (*codec).type_ == sys::AVMediaType::AVMEDIA_TYPE_AUDIO {
                    names.push(std::ffi::CStr::from_ptr((*codec).name).to_string_lossy());
                }
            }
        }
    })
}

/// Whether the codec is intra-only (every frame a keyframe: ProRes, DNxHR, ...).
pub(crate) fn codec_intra_only(id: ff::codec::Id) -> bool {
    codec_has(id, 1 << 0) // AV_CODEC_PROP_INTRA_ONLY
}

/// Whether the codec's packets can come in another order than their pictures are shown in.
pub(crate) fn codec_reorders(id: ff::codec::Id) -> bool {
    codec_has(id, 1 << 3) // AV_CODEC_PROP_REORDER
}

fn codec_has(id: ff::codec::Id, property: c_int) -> bool {
    let raw: sys::AVCodecID = id.into();
    // SAFETY: avcodec_descriptor_get accepts any codec id and returns null or a pointer to a
    // static descriptor.
    unsafe { sys::avcodec_descriptor_get(raw).as_ref() }.is_some_and(|d| d.props & property != 0)
}

/// Whether a packet makes a picture that is shown. VP8 and VP9 have ones that are only there for
/// others to be predicted from, and say so in the first bits. (Those of VP9 are mostly in one
/// packet with a picture that is shown, as AV1's always are.)
pub(crate) fn packet_is_shown(codec: ff::codec::Id, packet: &ff::Packet) -> bool {
    let data = packet.data().unwrap_or_default();
    match (codec, data) {
        (ff::codec::Id::VP8, [first, ..]) => first & 0x10 != 0,
        // (Several frames in one packet end in a list of them, which begins as it ends.)
        (ff::codec::Id::VP9, [.., last])
            if last & 0xe0 == 0xc0
                && data.iter().nth_back(1 + (1 + (*last as usize >> 3 & 3)) * (1 + (*last as usize & 7)))
                    == Some(last) =>
        {
            true
        }
        (ff::codec::Id::VP9, [first, ..]) => {
            // The marker (2 bits), the profile (2, and one more of profile 3), then: an earlier
            // picture shown again, whether it is no keyframe, whether it is shown.
            let bits = if first & 0x30 == 0x30 { first << 5 } else { first << 4 };
            bits & 0x80 != 0 || bits & 0x20 != 0
        }
        _ => true,
    }
}

/// The coded picture size an unopened decoder context was given by its stream parameters.
pub(crate) fn context_size(ctx: &ff::codec::Context) -> (u32, u32) {
    // SAFETY: `ctx` owns a valid AVCodecContext; width and height are plain integer fields.
    let (w, h) = unsafe { ((*ctx.as_ptr()).width, (*ctx.as_ptr()).height) };
    (w.max(0) as u32, h.max(0) as u32)
}

/// The container's start time in AV_TIME_BASE units, if it has one.
pub(crate) fn input_start_time(input: &ff::format::context::Input) -> Option<i64> {
    // SAFETY: `input` owns an open AVFormatContext; start_time is a plain integer field.
    let t = unsafe { (*input.as_ptr()).start_time };
    (t != sys::AV_NOPTS_VALUE).then_some(t)
}

/// An swscale context that can move between threads with the decoder that owns it.
pub(crate) struct Scaler(pub ff::software::scaling::Context);

impl Scaler {
    /// A same-size format conversion without filtering (planar to semi-planar and the like).
    pub fn new(from: ff::format::Pixel, to: ff::format::Pixel, width: u32, height: u32) -> Result<Scaler, ff::Error> {
        let ctx = ff::software::scaling::Context::get(
            from,
            width,
            height,
            to,
            width,
            height,
            ff::software::scaling::Flags::POINT | ff::software::scaling::Flags::ACCURATE_RND,
        )?;
        Ok(Scaler(ctx))
    }

    /// A conversion to a smaller size, each sample the mean of those it covers.
    pub fn reducing(
        from: ff::format::Pixel,
        (w, h): (u32, u32),
        to: ff::format::Pixel,
        (out_w, out_h): (u32, u32),
    ) -> Result<Scaler, ff::Error> {
        let flags = ff::software::scaling::Flags::AREA | ff::software::scaling::Flags::ACCURATE_RND;
        ff::software::scaling::Context::get(from, w, h, to, out_w, out_h, flags).map(Scaler)
    }

    /// The matrices and ranges (whether full) it converts between. The same ones: samples stay
    /// what they are.
    pub fn colours(&mut self, (from, from_full): (crate::Matrix, bool), (to, to_full): (crate::Matrix, bool)) {
        let table = |m: crate::Matrix| match m {
            crate::Matrix::Bt601 => sys::SWS_CS_ITU601,
            crate::Matrix::Bt2020Ncl | crate::Matrix::Bt2020Cl => sys::SWS_CS_BT2020,
            crate::Matrix::Smpte240m => sys::SWS_CS_SMPTE240M,
            crate::Matrix::Fcc => sys::SWS_CS_FCC,
            _ => sys::SWS_CS_ITU709,
        };
        // SAFETY: the context is a valid SwsContext owned by `self`; the tables are FFmpeg's own
        // static ones of four coefficients each, which it copies. A negative result means the
        // pair of formats has no such setting, and changes nothing.
        unsafe {
            let (a, b) = (sys::sws_getCoefficients(table(from) as c_int), sys::sws_getCoefficients(table(to) as c_int));
            sys::sws_setColorspaceDetails(
                self.0.as_mut_ptr(),
                a,
                c_int::from(from_full),
                b,
                c_int::from(to_full),
                0,
                1 << 16,
                1 << 16,
            );
        }
    }
}

// SAFETY: an SwsContext has no thread affinity; it is only unsafe to use from two threads at
// once. `Scaler` is owned by one `VideoDecoder` and only reached through `&mut self`, so it is
// used by one thread at a time.
unsafe impl Send for Scaler {}

// ---------------------------------------------------------------- library information

/// Licence, version and configuration of one FFmpeg library this process loaded.
#[derive(Clone, Debug, serde::Serialize)]
pub struct LibraryLicence {
    pub name: &'static str,
    pub license: String,
    pub version: String,
    pub configuration: String,
}

impl LibraryLicence {
    /// Why this library is not an LGPL build without GPL or non-free parts, if it is not.
    pub fn gpl_reason(&self) -> Option<String> {
        if self.license != "LGPL version 2.1 or later" {
            return Some(format!("{} is licensed {:?}", self.name, self.license));
        }
        for flag in ["--enable-gpl", "--enable-nonfree", "--enable-version3"] {
            if self.configuration.contains(flag) {
                return Some(format!("{} was configured with {flag}", self.name));
            }
        }
        None
    }
}

/// Licence, version and configuration of every FFmpeg library this process loaded
/// (libavcodec, libavformat, libavutil, libswscale, libswresample; libavfilter is not used).
#[derive(Clone, Debug, serde::Serialize)]
pub struct LibraryInfo {
    pub libraries: Vec<LibraryLicence>,
}

impl LibraryInfo {
    /// Every reason the loaded set is not one LGPL build: a GPL or non-free library, or
    /// libraries from different builds (a mixed set, e.g. LGPL libavcodec beside a system GPL
    /// libavformat). Empty when the set is clean.
    pub fn lgpl_violations(&self) -> Vec<String> {
        let mut out: Vec<String> = self.libraries.iter().filter_map(|l| l.gpl_reason()).collect();
        if let Some(first) = self.libraries.first() {
            for l in &self.libraries[1..] {
                if l.configuration != first.configuration {
                    out.push(format!(
                        "{} and {} come from different builds (configurations differ)",
                        first.name, l.name
                    ));
                }
            }
        }
        out
    }

    pub fn get(&self, name: &str) -> Option<&LibraryLicence> {
        self.libraries.iter().find(|l| l.name == name)
    }
}

pub fn library_info() -> LibraryInfo {
    type Text = unsafe extern "C" fn() -> *const std::os::raw::c_char;
    type Version = unsafe extern "C" fn() -> std::os::raw::c_uint;
    let libs: [(&'static str, Text, Text, Version); 5] = [
        ("libavcodec", sys::avcodec_license, sys::avcodec_configuration, sys::avcodec_version),
        ("libavformat", sys::avformat_license, sys::avformat_configuration, sys::avformat_version),
        ("libavutil", sys::avutil_license, sys::avutil_configuration, sys::avutil_version),
        ("libswscale", sys::swscale_license, sys::swscale_configuration, sys::swscale_version),
        ("libswresample", sys::swresample_license, sys::swresample_configuration, sys::swresample_version),
    ];
    let libraries = libs
        .into_iter()
        .map(|(name, license, configuration, version)| {
            // SAFETY: each library's *_license / *_configuration returns a static NUL-terminated
            // string and *_version a plain integer.
            unsafe {
                let v = version();
                LibraryLicence {
                    name,
                    license: CStr::from_ptr(license()).to_string_lossy().into_owned(),
                    version: format!("{}.{}.{}", v >> 16, (v >> 8) & 0xff, v & 0xff),
                    configuration: CStr::from_ptr(configuration()).to_string_lossy().into_owned(),
                }
            }
        })
        .collect();
    LibraryInfo { libraries }
}

/// Converts an integer pixel format read from an AVFrame into the safe enum, or `None` if this
/// build does not know it.
///
/// The FFmpeg loaded at run time can be newer than the headers this crate was built against
/// (the LGPL libraries are replaceable), and a newer libavutil can return pixel formats past the
/// compiled enum's last value. Only values the compiled enum has are converted: `AVPixelFormat`
/// is numbered contiguously from `AV_PIX_FMT_NONE` (−1) to `AV_PIX_FMT_NB` with no explicit
/// values in between (checked by the `pixel_formats_are_contiguous` test), so the known values
/// are exactly `-1..AV_PIX_FMT_NB`.
pub(crate) fn pixel_from_raw(format: c_int) -> Option<ff::format::Pixel> {
    const NB: c_int = sys::AVPixelFormat::AV_PIX_FMT_NB as c_int;
    if format == -1 {
        return Some(ff::format::Pixel::None);
    }
    if !(0..NB).contains(&format) {
        return None;
    }
    // SAFETY: `format` is in 0..AV_PIX_FMT_NB, and every integer in that range is a declared
    // discriminant of the (contiguous, `repr(i32)`) bindgen enum.
    let raw: sys::AVPixelFormat = unsafe { std::mem::transmute::<c_int, sys::AVPixelFormat>(format) };
    Some(raw.into())
}

pub(crate) fn frame_format_raw(frame: &ff::frame::Video) -> c_int {
    // SAFETY: `frame` owns a valid AVFrame; `format` is a plain integer field.
    unsafe { (*frame.as_ptr()).format }
}

/// Rows plane `plane` of a software frame holds, from the frame itself: its height, shifted
/// down by the format's vertical chroma subsampling when the plane carries chroma.
fn rows_of_plane(frame: &ff::frame::Video, plane: usize) -> usize {
    // SAFETY: `frame` owns a valid AVFrame; height and format are plain fields.
    let (height, format) = unsafe { ((*frame.as_ptr()).height.max(0) as usize, (*frame.as_ptr()).format) };
    // Called for every row read: FFmpeg's static descriptor directly (`pix_fmt_desc` copies
    // the format's name, an allocation per row).
    let Some(raw) = pixel_from_raw(format) else { return 0 };
    // SAFETY: av_pix_fmt_desc_get accepts any AVPixelFormat value and returns either null or a
    // pointer to a static, immutable descriptor table entry that lives for the whole program.
    let Some(desc) = (unsafe { sys::av_pix_fmt_desc_get(raw.into()).as_ref() }) else { return 0 };
    let rgb = desc.flags & pixflag::RGB != 0;
    let n = (desc.nb_components as usize).min(4);
    let chroma = !rgb && n >= 3 && desc.comp[1..3].iter().any(|c| c.plane as usize == plane);
    if chroma { height.div_ceil(1 << desc.log2_chroma_h) } else { height }
}

/// One row of plane `plane` of a software frame: `row_bytes` bytes starting at
/// `data[plane] + y * linesize[plane]` (negative line sizes, for bottom-up images, included).
///
/// Every bound comes from the frame itself, not from the caller: the row must be inside the
/// rows the frame's height and format give that plane, and `row_bytes` within its line size.
/// Otherwise (or for a null plane) the slice is empty. `rows` only narrows the range further.
pub(crate) fn plane_row(frame: &ff::frame::Video, plane: usize, row_bytes: usize, rows: usize, y: usize) -> &[u8] {
    if plane >= 8 || y >= rows || y >= rows_of_plane(frame, plane) {
        return &[];
    }
    // SAFETY: `frame` owns a decoded software frame (its buffers are reference counted and not
    // written while any reference, ours included, is held). For a plane FFmpeg filled, the rows
    // its height and pixel format give that plane (computed above from the frame's own fields,
    // so nothing outside this function can widen it) each start at data[plane] + y * linesize
    // and hold at least |linesize| bytes: FFmpeg allocates and initialises that much for every
    // frame it returns. `y` is below that row count and `row_bytes` at most |linesize| (checked
    // below). The slice borrows `frame`, so the buffer outlives it.
    unsafe {
        let f = &*frame.as_ptr();
        let base = f.data[plane];
        let stride = f.linesize[plane] as isize;
        if base.is_null() || stride.unsigned_abs() < row_bytes {
            return &[];
        }
        std::slice::from_raw_parts(base.offset(y as isize * stride), row_bytes)
    }
}

/// Whether plane `plane` of a software frame holds `rows` rows of `row_bytes` bytes, and its
/// line size (negative for bottom-up images).
pub(crate) fn plane_geometry(frame: &ff::frame::Video, plane: usize, row_bytes: usize) -> Option<isize> {
    if plane >= 8 {
        return None;
    }
    // SAFETY: `frame` owns a valid AVFrame; data and linesize are plain fields read, not
    // dereferenced.
    let (base, stride) = unsafe {
        let f = &*frame.as_ptr();
        (f.data[plane], f.linesize[plane] as isize)
    };
    (!base.is_null() && stride.unsigned_abs() >= row_bytes).then_some(stride)
}

/// The address of the buffer backing a software frame's first plane (`buf[0]->data`), as an
/// identity for diagnostics: a decoder that recycles pooled buffers hands back the same few
/// addresses over and over.
pub(crate) fn frame_buffer_id(frame: &ff::frame::Video) -> Option<usize> {
    // SAFETY: `frame` owns a valid AVFrame; buf[0] is null or a buffer reference the frame owns,
    // and only its data pointer value is read.
    unsafe {
        let f = &*frame.as_ptr();
        f.buf[0].as_ref().map(|b| b.data as usize)
    }
}

// ---------------------------------------------------------------- pooled picture buffers

/// Picture buffers this crate allocated from its pools (new buffers only, not reuses): stays
/// flat in steady-state playback. FFmpeg's own decoder pools are separate (see
/// [`frame_buffer_id`] for how those are observed).
pub(crate) static POOL_ALLOCATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

unsafe extern "C" fn counting_alloc(size: usize) -> *mut sys::AVBufferRef {
    POOL_ALLOCATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // SAFETY: av_buffer_alloc accepts any size and returns null on failure.
    unsafe { sys::av_buffer_alloc(size) }
}

/// A pool of picture buffers for one pixel format and size. Frames taken from it reuse the
/// buffers earlier frames released, so converting or downloading frame after frame makes no
/// new picture allocation once the pool holds as many buffers as are in flight.
pub(crate) struct FramePool {
    pool: *mut sys::AVBufferPool,
    // Private and fixed at construction: `get` hands out frames of exactly this format and
    // size, laid out by `linesizes` and `offsets` computed from them.
    format: ff::format::Pixel,
    width: u32,
    height: u32,
    linesizes: [c_int; 4],
    offsets: [usize; 4],
    planes: usize,
}

// SAFETY: AVBufferPool is thread-safe (av_buffer_pool_get and the release of its buffers lock
// the pool internally). The other fields are plain data.
unsafe impl Send for FramePool {}
// SAFETY: as above; `get` only calls av_buffer_pool_get.
unsafe impl Sync for FramePool {}

impl FramePool {
    pub(crate) fn new(format: ff::format::Pixel, width: u32, height: u32) -> Result<FramePool, ff::Error> {
        let raw: sys::AVPixelFormat = format.into();
        let enomem = || ff::Error::from(sys::AVERROR(sys::ENOMEM));
        if width == 0 || height == 0 || width > 1 << 16 || height > 1 << 16 {
            return Err(ff::Error::from(sys::AVERROR(sys::EINVAL)));
        }
        let mut linesizes = [0 as c_int; 4];
        // Lines start 64-byte aligned (what FFmpeg's SIMD and the GPU upload like best).
        let aligned_width = width.next_multiple_of(64) as c_int;
        // SAFETY: `linesizes` has the four entries av_image_fill_linesizes writes.
        let ret = unsafe { sys::av_image_fill_linesizes(linesizes.as_mut_ptr(), raw, aligned_width) };
        if ret < 0 {
            return Err(ff::Error::from(ret));
        }
        for l in &mut linesizes {
            *l = (*l as u32).next_multiple_of(64) as c_int;
        }
        let wide: [isize; 4] = linesizes.map(|l| l as isize);
        let mut sizes = [0usize; 4];
        // SAFETY: `sizes` has four entries and `wide` the four line sizes for this format.
        let ret = unsafe { sys::av_image_fill_plane_sizes(sizes.as_mut_ptr(), raw, height as c_int, wide.as_ptr()) };
        if ret < 0 {
            return Err(ff::Error::from(ret));
        }
        let mut offsets = [0usize; 4];
        let mut total = 0usize;
        let mut planes = 0;
        for i in 0..4 {
            if sizes[i] == 0 {
                break;
            }
            offsets[i] = total;
            total = total.checked_add(sizes[i].next_multiple_of(64)).ok_or_else(enomem)?;
            planes += 1;
        }
        // Padding past the last plane for SIMD over-reads (FFmpeg's AV_INPUT_BUFFER_PADDING_SIZE).
        total += 64;
        // SAFETY: `counting_alloc` has the signature av_buffer_pool_init expects.
        let pool = unsafe { sys::av_buffer_pool_init(total, Some(counting_alloc)) };
        if pool.is_null() {
            return Err(enomem());
        }
        Ok(FramePool { pool, format, width, height, linesizes, offsets, planes })
    }

    /// A frame of this pool's format and size whose planes point into one pooled buffer.
    pub(crate) fn get(&self) -> Result<ff::frame::Video, ff::Error> {
        let mut frame = ff::frame::Video::empty();
        // SAFETY: `frame` is a freshly allocated, empty AVFrame. The buffer reference from the
        // pool is handed to the frame (buf[0]), which releases it back to the pool when the
        // frame is freed. Plane pointers stay inside that buffer: `offsets` and `linesizes` were
        // computed by av_image_fill_plane_sizes for this format, width and height, and the
        // buffer holds their sum (each rounded up to 64) plus padding.
        unsafe {
            let buf = sys::av_buffer_pool_get(self.pool);
            if buf.is_null() {
                return Err(ff::Error::from(sys::AVERROR(sys::ENOMEM)));
            }
            let f = frame.as_mut_ptr();
            (*f).buf[0] = buf;
            (*f).format = sys::AVPixelFormat::from(self.format) as c_int;
            (*f).width = self.width as c_int;
            (*f).height = self.height as c_int;
            for i in 0..self.planes {
                (*f).data[i] = (*buf).data.add(self.offsets[i]);
                (*f).linesize[i] = self.linesizes[i];
            }
            (*f).extended_data = (*f).data.as_mut_ptr();
        }
        Ok(frame)
    }
}

impl Drop for FramePool {
    fn drop(&mut self) {
        // SAFETY: `pool` came from av_buffer_pool_init. Uninit frees it once every buffer taken
        // from it has been released, so frames still alive stay valid.
        unsafe { sys::av_buffer_pool_uninit(&mut self.pool) };
    }
}

/// A small process-wide cache of frame pools by (format, width, height), most recent first.
static POOLS: std::sync::Mutex<Vec<std::sync::Arc<FramePool>>> = std::sync::Mutex::new(Vec::new());
const MAX_POOLS: usize = 16;

/// The shared pool for this format and size.
pub(crate) fn frame_pool(
    format: ff::format::Pixel,
    width: u32,
    height: u32,
) -> Result<std::sync::Arc<FramePool>, ff::Error> {
    let mut pools = POOLS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = pools.iter().position(|p| p.format == format && p.width == width && p.height == height) {
        let p = pools.remove(i);
        pools.insert(0, p.clone());
        return Ok(p);
    }
    let p = std::sync::Arc::new(FramePool::new(format, width, height)?);
    pools.insert(0, p.clone());
    pools.truncate(MAX_POOLS);
    Ok(p)
}

/// The software format a hardware frame's surface holds (NV12, P010, ...).
pub(crate) fn hw_sw_format(frame: &ff::frame::Video) -> Option<ff::format::Pixel> {
    // SAFETY: `frame` owns a valid AVFrame. When hw_frames_ctx is set its data is the
    // AVHWFramesContext the decoder allocated, which the frame keeps alive.
    unsafe {
        let ctx = (*frame.as_ptr()).hw_frames_ctx.as_ref()?;
        let frames = ctx.data as *const sys::AVHWFramesContext;
        Some((*frames).sw_format.into())
    }
}

/// The Direct3D 11 texture and array slice of a D3D11VA frame (`data[0]`, `data[1]`), as raw
/// values. Valid while the frame is alive.
pub(crate) fn hw_d3d11_texture(frame: &ff::frame::Video) -> (usize, usize) {
    // SAFETY: `frame` owns a valid AVFrame; data[0] and data[1] are read as plain values. For a
    // D3D11VA frame FFmpeg documents them as the ID3D11Texture2D pointer and the slice index.
    unsafe {
        let f = &*frame.as_ptr();
        (f.data[0] as usize, f.data[1] as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `pixel_from_raw` relies on `AVPixelFormat` being numbered contiguously: every value from
    /// 0 to AV_PIX_FMT_NB must be a format the linked libavutil has a descriptor for, with a
    /// name that maps back to the same value.
    #[test]
    fn pixel_formats_are_contiguous() {
        const NB: c_int = sys::AVPixelFormat::AV_PIX_FMT_NB as c_int;
        for v in 0..NB {
            let p = pixel_from_raw(v).expect("known value");
            let desc = pix_fmt_desc(p).unwrap_or_else(|| panic!("pixel format {v} has no descriptor"));
            let name = CString::new(desc.name.clone()).unwrap();
            // SAFETY: `name` is a NUL-terminated string that outlives the call.
            let back = unsafe { sys::av_get_pix_fmt(name.as_ptr()) };
            assert_eq!(back as c_int, v, "{}", desc.name);
        }
        assert!(pixel_from_raw(NB).is_none());
        assert!(pixel_from_raw(NB + 1000).is_none());
        assert!(pixel_from_raw(-2).is_none());
        assert_eq!(pixel_from_raw(-1), Some(ff::format::Pixel::None));
    }

    /// Conversions and downloads of one format and size share one pool, and frames taken from
    /// it reuse its buffers (a mutation that dropped the pool cache survived the review).
    #[test]
    fn frame_pools_are_kept_and_recycle_their_buffers() {
        let a = frame_pool(ff::format::Pixel::YUV444P16LE, 72, 40).unwrap();
        let b = frame_pool(ff::format::Pixel::YUV444P16LE, 72, 40).unwrap();
        assert!(std::sync::Arc::ptr_eq(&a, &b), "the same pool for the same format and size");
        let first = a.get().unwrap();
        let id = frame_buffer_id(&first);
        drop(first);
        for _ in 0..20 {
            let f = b.get().unwrap();
            assert_eq!(frame_buffer_id(&f), id, "a released buffer is handed out again");
        }
    }

    /// The raw row access takes its bounds from the frame, not the caller: claiming a 4:2:0
    /// chroma plane has as many rows as luma does not reach past the rows it has.
    #[test]
    fn row_access_is_bounded_by_the_frame_itself() {
        let pool = FramePool::new(ff::format::Pixel::YUV420P, 64, 64).unwrap();
        let frame = pool.get().unwrap();
        assert_eq!(rows_of_plane(&frame, 0), 64);
        assert_eq!(rows_of_plane(&frame, 1), 32);
        assert_eq!(plane_row(&frame, 1, 32, 64, 31).len(), 32);
        assert!(plane_row(&frame, 1, 32, 64, 32).is_empty(), "row 32 of a 32-row plane");
        assert!(plane_row(&frame, 1, 32, 64, 63).is_empty());
        assert!(plane_row(&frame, 0, 1 << 20, 64, 0).is_empty(), "wider than the line");
        assert!(plane_row(&frame, 5, 1, 64, 0).is_empty(), "no such plane");
    }

    #[test]
    fn a_mixed_library_set_is_refused() {
        let lgpl = |name| LibraryLicence {
            name,
            license: "LGPL version 2.1 or later".into(),
            version: "1.0.0".into(),
            configuration: "--enable-shared".into(),
        };
        let clean = LibraryInfo { libraries: vec![lgpl("libavcodec"), lgpl("libavformat"), lgpl("libavutil")] };
        assert!(clean.lgpl_violations().is_empty());
        let mut v3 = clean.clone();
        v3.libraries[0].license = "LGPL version 3 or later".into();
        assert!(v3.libraries[0].gpl_reason().unwrap().contains("licensed"));
        v3.libraries[0].license = clean.libraries[0].license.clone();
        v3.libraries[0].configuration.push_str(" --enable-version3");
        assert!(v3.libraries[0].gpl_reason().unwrap().contains("--enable-version3"));
        let mut mixed = clean.clone();
        mixed.libraries[1].license = "GPL version 2 or later".into();
        mixed.libraries[1].configuration = "--enable-gpl --enable-shared".into();
        let v = mixed.lgpl_violations();
        assert!(v.iter().any(|m| m.contains("libavformat is licensed")), "{v:?}");
        assert!(v.iter().any(|m| m.contains("different builds")), "{v:?}");
        // A GPL configuration is caught even when the licence string says LGPL.
        let mut gpl_config = clean.clone();
        gpl_config.libraries[0].configuration = "--enable-gpl --enable-shared --enable-version3".into();
        let v = gpl_config.lgpl_violations();
        assert!(v.iter().any(|m| m.contains("configured with --enable-gpl")), "{v:?}");
        let mut nonfree = clean.clone();
        nonfree.libraries[2].configuration.push_str(" --enable-nonfree");
        assert!(!nonfree.lgpl_violations().is_empty());
    }

    /// The first bits of a VP8 and a VP9 packet, and VP9's list at the end of several frames.
    #[test]
    fn packets_say_whether_their_picture_is_shown() {
        use ff::codec::Id::{H264, VP8, VP9};
        for (codec, data, shown) in [
            (VP8, &[0x10u8, 0, 0][..], true),
            (VP8, &[0x01, 0xff, 0xff], false),
            // Shown and not, in profile 0 and in profile 3 (one bit more); shown again.
            (VP9, &[0b1000_0110, 0, 0], true),
            (VP9, &[0b1000_0100, 0, 0], false),
            (VP9, &[0b1011_0011, 0, 0], true),
            (VP9, &[0b1011_0010, 0, 0], false),
            (VP9, &[0b1000_1000, 0, 0], true),
            // Two frames of two bytes and of one, the first not shown; then no such list.
            (VP9, &[0b1000_0100, 0, 0b1000_0110, 0xc1, 2, 1, 0xc1], true),
            (VP9, &[0b1000_0100, 0, 0, 0, 0xc1], false),
            (H264, &[0, 0, 0], true),
        ] {
            assert_eq!(packet_is_shown(codec, &ff::Packet::copy(data)), shown, "{codec:?} {data:x?}");
        }
    }
}
