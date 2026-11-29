//! Video decoding with frame-exact seeking and optional hardware decode.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ffmpeg_next as ff;
use serde::Serialize;

use crate::color::{ColorInfo, RawColor};
use crate::ffi::{self, HwApi, HwDevice};
use crate::frame::{DecoderKind, Family, PixelLayout, Plane, VideoFrame, layout_of};
use crate::index::{FrameIndex, Numbering};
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

/// Options for opening a video decoder.
#[derive(Clone, Debug, Default)]
pub struct VideoOptions {
    pub hw: HwPreference,
    /// Decoder threads (0: FFmpeg picks).
    pub threads: usize,
    /// Keep hardware frames on the GPU side for DMA-BUF export instead of downloading them.
    pub keep_hw_frames: bool,
}

/// Static facts about the video stream.
#[derive(Clone, Debug, Serialize)]
pub struct VideoInfo {
    pub stream_index: usize,
    pub codec: String,
    pub profile: String,
    pub width: u32,
    pub height: u32,
    /// Average frame rate (numerator, denominator).
    pub frame_rate: (i32, i32),
    pub time_base: (i32, i32),
    /// First shown frame's pts.
    pub start_pts: i64,
    /// Seconds from the container's start time to the first shown frame.
    pub start_offset: f64,
    /// The first shown frame's time on the container clock (seconds): the timeline origin
    /// to pass to [`crate::AudioDecoder::open`].
    pub start_seconds: f64,
    pub frame_count: usize,
    pub keyframe_count: usize,
    /// FFmpeg pixel format the software decoder reports.
    pub pix_fmt: String,
    pub intra_only: bool,
}

/// Why a decoder fell back to software.
#[derive(Clone, Debug, Serialize)]
pub struct HwStatus {
    pub active: Option<HwApi>,
    pub attempts: Vec<String>,
}

pub struct VideoDecoder {
    path: PathBuf,
    input: ff::format::context::Input,
    stream: usize,
    decoder: ff::decoder::Video,
    index: Arc<FrameIndex>,
    info: VideoInfo,
    hw: Option<HwDevice>,
    hw_status: HwStatus,
    keep_hw: bool,
    stream_format: bool,
    eof_sent: bool,
    finished: bool,
    queued: std::collections::VecDeque<ff::frame::Video>,
    scaler: Option<(ff::format::Pixel, u32, u32, ffi::Scaler)>,
    /// Output-order numbering: the number of the next frame the decoder outputs.
    next_output: u64,
    /// Statistics of the last seek.
    pub last_seek: SeekStats,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct SeekStats {
    pub attempts: u32,
    pub frames_decoded: u32,
    pub seconds: f64,
}

fn open_decoder(
    input: &ff::format::context::Input,
    stream: usize,
    hw: Option<&HwDevice>,
    threads: usize,
) -> Result<ff::decoder::Video> {
    let st = input.stream(stream).ok_or(Error::NoVideo)?;
    let mut ctx = ff::codec::Context::from_parameters(st.parameters())?;
    if let Some(device) = hw {
        let codec = ff::decoder::find(ctx.id()).ok_or(Error::Unsupported("no decoder".into()))?;
        let fmt = ffi::hw_pix_fmt(&codec, device.api)
            .ok_or_else(|| Error::Unsupported(format!("{:?} cannot decode {:?}", device.api, ctx.id())))?;
        ffi::attach_hw_device(&mut ctx, device, fmt)?;
    }
    // Hardware decoders run single-threaded: with frame threads, a flush after a seek can hand
    // back surfaces whose decode was abandoned ("Failed to sync surface" on Intel VAAPI).
    ctx.set_threading(ff::codec::threading::Config {
        kind: ff::codec::threading::Type::Frame,
        count: if hw.is_some() { 1 } else { threads },
    });
    // Packet timestamps are in the stream time base. FFmpeg 8.1 decoders drop frame timestamps
    // unless pkt_timebase says what they are in.
    ctx.set_time_base(st.time_base());
    let mut decoder = ctx.decoder();
    decoder.set_packet_time_base(st.time_base());
    Ok(decoder.video()?)
}

impl VideoDecoder {
    pub fn open(path: impl AsRef<Path>, options: &VideoOptions) -> Result<VideoDecoder> {
        crate::init();
        let path = path.as_ref().to_path_buf();
        let input = ff::format::input(&path)?;
        let st = input.streams().best(ff::media::Type::Video).ok_or(Error::NoVideo)?;
        let stream = st.index();
        let intra_only = ffi::codec_intra_only(st.parameters().id());
        let index = Arc::new(FrameIndex::build(&path, stream, intra_only)?);
        if index.is_empty() {
            return Err(Error::NoVideo);
        }
        Self::open_with_index(path, input, stream, index, options)
    }

    /// Opens another decoder on the same file reusing an index (no demux pass).
    pub fn reopen(&self, options: &VideoOptions) -> Result<VideoDecoder> {
        let input = ff::format::input(&self.path)?;
        Self::open_with_index(self.path.clone(), input, self.stream, self.index.clone(), options)
    }

    fn open_with_index(
        path: PathBuf,
        input: ff::format::context::Input,
        stream: usize,
        index: Arc<FrameIndex>,
        options: &VideoOptions,
    ) -> Result<VideoDecoder> {
        let mut attempts = Vec::new();
        let mut chosen = None;
        for (api, device) in options.hw.candidates() {
            match HwDevice::open(api, device.as_deref()) {
                Ok(dev) => match open_decoder(&input, stream, Some(&dev), options.threads) {
                    Ok(d) => {
                        attempts.push(format!("{api:?}: opened"));
                        chosen = Some((d, dev));
                        break;
                    }
                    Err(e) => attempts.push(format!("{api:?}: {e}")),
                },
                Err(e) => attempts.push(format!("{api:?}: device: {e}")),
            }
        }
        let (decoder, hw) = match chosen {
            Some((d, dev)) => (d, Some(dev)),
            None => (open_decoder(&input, stream, None, options.threads)?, None),
        };
        let st = input.stream(stream).ok_or(Error::NoVideo)?;
        let tb = st.time_base();
        let codec_name = decoder.codec().map(|c| c.name().to_string()).unwrap_or_default();
        let intra_only = ffi::codec_intra_only(decoder.id());
        let rate = st.avg_frame_rate();
        let container_start = ffi::input_start_time(&input);
        let start_pts = index.pts[0];
        let start_secs = start_pts as f64 * tb.numerator() as f64 / tb.denominator() as f64;
        let container_secs = container_start.map_or(0.0, |t| t as f64 / ff::ffi::AV_TIME_BASE as f64);
        let info = VideoInfo {
            stream_index: stream,
            codec: codec_name,
            profile: format!("{:?}", decoder.profile()),
            width: decoder.width(),
            height: decoder.height(),
            frame_rate: (rate.numerator(), rate.denominator()),
            time_base: (tb.numerator(), tb.denominator()),
            start_pts,
            start_offset: start_secs - container_secs,
            start_seconds: start_secs,
            frame_count: index.len(),
            keyframe_count: index.keyframes.len(),
            pix_fmt: format!("{:?}", decoder.format()),
            intra_only,
        };
        let hw_status = HwStatus { active: hw.as_ref().map(|h| h.api), attempts };
        let stream_format = ffi::input_is_stream_format(&input);
        Ok(VideoDecoder {
            path,
            input,
            stream,
            decoder,
            index,
            info,
            hw,
            hw_status,
            keep_hw: options.keep_hw_frames,
            stream_format,
            eof_sent: false,
            finished: false,
            queued: Default::default(),
            scaler: None,
            next_output: 0,
            last_seek: SeekStats::default(),
        })
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    pub fn index(&self) -> &Arc<FrameIndex> {
        &self.index
    }

    pub fn hw_status(&self) -> &HwStatus {
        &self.hw_status
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Decodes the next FFmpeg frame in presentation order, or `None` at the end.
    fn next_raw(&mut self) -> Result<Option<ff::frame::Video>> {
        if let Some(f) = self.queued.pop_front() {
            return Ok(Some(f));
        }
        loop {
            let mut frame = ff::frame::Video::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => return Ok(Some(frame)),
                Err(ff::Error::Eof) => {
                    self.finished = true;
                    return Ok(None);
                }
                Err(ff::Error::Other { errno }) if errno == ff::ffi::EAGAIN => {}
                Err(e) => return Err(e.into()),
            }
            if self.eof_sent {
                self.finished = true;
                return Ok(None);
            }
            // Feed one packet of our stream.
            let mut packet = ff::Packet::empty();
            loop {
                match packet.read(&mut self.input) {
                    Ok(()) => {
                        if packet.stream() == self.stream {
                            self.decoder.send_packet(&packet)?;
                            break;
                        }
                    }
                    Err(ff::Error::Eof) => {
                        self.decoder.send_eof()?;
                        self.eof_sent = true;
                        break;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }

    fn frame_pts(frame: &ff::frame::Video) -> Option<i64> {
        frame.timestamp().or(frame.pts())
    }

    /// The number and pts of a frame just output by the decoder.
    fn number_frame(&mut self, frame: &ff::frame::Video) -> Option<(u64, i64)> {
        match self.index.numbering {
            Numbering::Timestamps => {
                let pts = Self::frame_pts(frame)?;
                Some((self.index.shown_at(pts) as u64, pts))
            }
            Numbering::OutputOrder => {
                let n = self.next_output;
                self.next_output += 1;
                let pts = *self.index.pts.get(n as usize)?;
                Some((n, pts))
            }
        }
    }

    /// The next frame in presentation order.
    pub fn next_frame(&mut self) -> Result<Option<VideoFrame>> {
        loop {
            let Some(f) = self.next_raw()? else { return Ok(None) };
            if let Some((n, pts)) = self.number_frame(&f) {
                return Ok(Some(self.convert(f, n, pts)?));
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
                    RawColor {
                        space: props.color_space,
                        range: props.color_range,
                        primaries: props.color_primaries,
                        trc: props.color_trc,
                        chroma_location: props.chroma_location,
                    },
                    false,
                    false,
                    f.height(),
                );
                Ok(Some((ffi::map_dmabuf(&f)?, n, color)))
            }
            None => Ok(None),
        }
    }

    fn reset_decoder(&mut self) {
        self.decoder.flush();
        self.queued.clear();
        self.eof_sent = false;
        self.finished = false;
    }

    fn seek_to_keyframe(&mut self, k: usize) -> Result<()> {
        let kf = self.index.keyframes[k];
        self.next_output = kf.decode_index as u64;
        if self.stream_format && kf.pos >= 0 {
            // MPEG-TS/PS seek by timestamp lands on the keyframe after the byte position the
            // timestamp maps to (up to a whole GOP late), so seek by byte position instead.
            ffi::seek_stream(&mut self.input, self.stream, kf.pos, ffi::SEEK_BYTE)?;
        } else {
            ffi::seek_stream(&mut self.input, self.stream, kf.dts, ffi::SEEK_BACKWARD)?;
        }
        self.reset_decoder();
        Ok(())
    }

    fn rewind(&mut self) -> Result<()> {
        if ffi::seek_stream(&mut self.input, self.stream, i64::MIN / 2, ffi::SEEK_BACKWARD).is_err() {
            self.input = ff::format::input(&self.path)?;
        }
        self.reset_decoder();
        self.next_output = 0;
        Ok(())
    }

    /// Positions the decoder so that the next frame returned is exactly frame `n`, and
    /// returns it.
    pub fn seek_frame(&mut self, n: u64) -> Result<VideoFrame> {
        let started = std::time::Instant::now();
        let target = *self.index.pts.get(n as usize).ok_or(Error::OutOfRange(n))?;
        let mut k = match self.index.numbering {
            Numbering::Timestamps => self.index.keyframe_before(target),
            Numbering::OutputOrder => self.index.keyframe_before_number(n as usize),
        };
        let mut stats = SeekStats::default();
        loop {
            stats.attempts += 1;
            match k {
                Some(i) => self.seek_to_keyframe(i)?,
                None => self.rewind()?,
            }
            loop {
                let Some(frame) = self.next_raw()? else { break };
                stats.frames_decoded += 1;
                let Some((number, pts)) = self.number_frame(&frame) else { continue };
                if number == n && pts == target {
                    stats.seconds = started.elapsed().as_secs_f64();
                    self.last_seek = stats;
                    return self.convert(frame, number, pts);
                }
                if pts > target {
                    // Landed after the target (a late keyframe, or leading pictures the decoder
                    // dropped), or passed it without seeing it. Back off further.
                    break;
                }
            }
            k = match k {
                // Step back twice as far each time (by keyframes).
                Some(i) if i > 0 && stats.attempts < 12 => {
                    Some(i.saturating_sub(1usize << (stats.attempts - 1).min(10)))
                }
                Some(_) => None,
                None => return Err(Error::SeekFailed(n)),
            };
        }
    }

    /// Seeks to the frame shown at `seconds` from the first frame.
    pub fn seek_seconds(&mut self, seconds: f64) -> Result<VideoFrame> {
        let (num, den) = self.index.time_base;
        let pts = self.index.pts[0] + (seconds * den as f64 / num as f64).round() as i64;
        let n = self.index.shown_at(pts);
        self.seek_frame(n as u64)
    }

    fn convert(&mut self, frame: ff::frame::Video, frame_number: u64, pts: i64) -> Result<VideoFrame> {
        let props = ffi::frame_props(&frame);
        let (frame, decoder) = if props.has_hw_frames {
            let api = self.hw.as_ref().map(|h| h.api).unwrap_or(HwApi::Vaapi);
            (ffi::download_hw_frame(&frame)?, DecoderKind::Hardware(api))
        } else {
            (frame, DecoderKind::Software)
        };
        let _ = self.keep_hw;
        let format = ffi::pixel_from_raw(ffi::frame_format_raw(&frame));
        let decoded_format = ffi::pix_fmt_desc(format).map(|d| d.name).unwrap_or_default();
        let jpeg = decoded_format.starts_with("yuvj");
        let (frame, layout) = match layout_of(format) {
            Some(l) => (frame, l),
            None => self.make_supported(frame, format)?,
        };
        let color = ColorInfo::from_raw(
            RawColor {
                space: props.color_space,
                range: props.color_range,
                primaries: props.color_primaries,
                trc: props.color_trc,
                chroma_location: props.chroma_location,
            },
            layout.family == Family::Rgb,
            jpeg,
            frame.height(),
        );
        let planes = copy_planes(&frame, &layout);
        Ok(VideoFrame {
            width: frame.width(),
            height: frame.height(),
            layout,
            planes,
            color,
            pts,
            time: self.index.seconds(pts),
            frame_number,
            decoder,
            decoded_format,
        })
    }

    /// Converts a frame whose layout the GPU path cannot read into the nearest one it can,
    /// without losing precision (16-bit planar).
    fn make_supported(
        &mut self,
        frame: ff::frame::Video,
        format: ff::format::Pixel,
    ) -> Result<(ff::frame::Video, PixelLayout)> {
        use ff::format::Pixel as P;
        let desc = ffi::pix_fmt_desc(format).ok_or(Error::Unsupported(format!("{format:?}")))?;
        let rgb = desc.flags & ffi::pixflag::RGB != 0;
        let alpha = desc.flags & ffi::pixflag::ALPHA != 0;
        let target = match (rgb, alpha) {
            (true, true) => P::RGBA64LE,
            (true, false) => P::GBRP16LE,
            (false, true) => P::YUVA444P16LE,
            (false, false) => P::YUV444P16LE,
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
        let mut out = ff::frame::Video::empty();
        if let Some((_, _, _, ctx)) = self.scaler.as_mut() {
            ctx.0.run(&frame, &mut out)?;
        }
        out.set_color_space(frame.color_space());
        out.set_color_range(frame.color_range());
        out.set_color_primaries(frame.color_primaries());
        out.set_color_transfer_characteristic(frame.color_transfer_characteristic());
        let layout = layout_of(target).ok_or(Error::Unsupported(format!("{target:?}")))?;
        Ok((out, layout))
    }
}

fn copy_planes(frame: &ff::frame::Video, layout: &PixelLayout) -> Vec<Plane> {
    let (w, h) = (frame.width(), frame.height());
    layout
        .planes
        .iter()
        .enumerate()
        .map(|(i, pl)| {
            let pw = w.div_ceil(1 << pl.log2_w);
            let ph = h.div_ceil(1 << pl.log2_h);
            let row_bytes = pw as usize * pl.channels as usize * pl.bytes_per_sample as usize;
            let stride = frame.stride(i);
            let src = frame.data(i);
            let mut data = Vec::with_capacity(row_bytes * ph as usize);
            for y in 0..ph as usize {
                data.extend_from_slice(&src[y * stride..y * stride + row_bytes]);
            }
            Plane { data, width: pw, height: ph, row_bytes }
        })
        .collect()
}
