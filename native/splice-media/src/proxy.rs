//! Proxies: a small, quickly decoded copy of a clip that stands for it in the monitors.
//!
//! [`make`] writes ProRes 422 Proxy in MOV, at a half or a quarter of the original's width and
//! height. It has a picture for each of the original's, at the same times (variable frame rate
//! included), its colour tags, orientation, pixel aspect ratio and timecode, and every sound
//! stream, sample for sample, as PCM. The file says what it stands for: decoded, its pictures
//! report the original's size ([`crate::VideoFrame::full`]), so they are placed as the original's
//! are, and only sharpness differs.
//!
//! A proxy appears under its name only when it is finished, on disk, and has as many pictures as
//! the original; a run that ends early leaves at most a [`PART`] file. Names say which version of
//! which original a proxy is of ([`name`]), so a changed original has none.

use std::path::{Path, PathBuf};

use ffmpeg_next as ff;

use crate::encode::{OutputColor, color_tags};
use crate::ffi;
use crate::frame::VideoFrame;
use crate::input::InputOptions;
use crate::{AudioDecoder, Error, Matrix, Primaries, Range, Result, VideoDecoder, VideoOptions};

/// The extension of a proxy being written.
pub const PART: &str = "part";
const MARK: &str = "Splice proxy of ";
/// Pictures larger than this are not a size a proxy may claim to stand for.
const MAX_SIDE: u32 = 32_768;
/// Silence filled in for a gap in a sound stream, at most (a broken timestamp is not hours of it).
const MAX_GAP_SECONDS: i64 = 3600;

/// The size of a proxy: `full` halved `halvings` times, up to even numbers.
pub fn size(full: (u32, u32), halvings: u8) -> (u32, u32) {
    let part = |v: u32| v.div_ceil(1 << halvings.clamp(1, 2)).next_multiple_of(2).max(2);
    (part(full.0), part(full.1))
}

/// What a file's comment says it stands for, when its own size is right for that.
pub(crate) fn stands_for(comment: &str, own: (u32, u32)) -> Option<(u32, u32)> {
    let (w, h) = comment.strip_prefix(MARK)?.split_once('x')?;
    let full = (w.parse().ok()?, h.parse().ok()?);
    let sane = (1..=MAX_SIDE).contains(&full.0) && (1..=MAX_SIDE).contains(&full.1);
    (sane && (size(full, 1) == own || size(full, 2) == own)).then_some(full)
}

/// The file name of `original`'s proxy as the original is now (its size and time of change);
/// `None` when it cannot be read.
pub fn name(original: &Path, halvings: u8) -> Option<String> {
    let m = std::fs::metadata(original).ok().filter(|m| m.is_file())?;
    let changed = m.modified().ok()?;
    let changed = match changed.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    };
    let version = [&m.len().to_le_bytes()[..], &changed.to_le_bytes()[..]].concat();
    Some(format!("{}{:016x}-{}.mov", prefix(original), crate::index_cache::fnv64(&version), 1u32 << halvings))
}

/// What the names of all of `original`'s proxies start with, whichever version they are of.
pub fn prefix(original: &Path) -> String {
    let stem: String = original
        .file_stem()
        .map(|s| s.to_string_lossy().chars().filter(|c| c.is_alphanumeric() || " _.-".contains(*c)).take(60).collect())
        .unwrap_or_default();
    format!("{stem}-{:016x}-", crate::index_cache::fnv64(original.as_os_str().as_encoded_bytes()))
}

/// The process writing it, when a file name is one [`make`] gives a proxy being written.
pub fn writer(name: &str) -> Option<u32> {
    let (name, pid) = name.strip_suffix(PART)?.strip_suffix('.')?.rsplit_once('.')?;
    pid.parse().ok().filter(|_| is_finished(name))
}

/// Whether a file name is one [`make`] gives: a proxy, or one that was being written.
pub fn is_ours(name: &str) -> bool {
    is_finished(name) || writer(name).is_some()
}

fn is_finished(name: &str) -> bool {
    let Some(rest) = name.strip_suffix("-2.mov").or(name.strip_suffix("-4.mov")) else { return false };
    let hex = |s: &str| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let mut parts = rest.rsplitn(3, '-');
    parts.next().is_some_and(hex) && parts.next().is_some_and(hex) && parts.next().is_some()
}

/// The file being written; taken away again unless it is finished.
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The calling thread, and those it starts from now on, give way to the rest of the program
/// (Linux; other systems have no such thing for threads a library starts).
pub fn give_way() {
    #[cfg(target_os = "linux")]
    // SAFETY: a plain call on the calling thread (0); it touches no memory.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}

/// Makes a proxy of `original` as `dest`. `step` is called before each picture with how many are
/// done and how many there are; it may wait, and `false` gives up (the answer is then `false`).
pub fn make(
    original: &Path,
    dest: &Path,
    halvings: u8,
    threads: usize,
    step: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<bool> {
    crate::init();
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    // (Another copy of the program may be making the same one.)
    name.push(format!(".{}.{PART}", std::process::id()));
    // (Made before the output, so it is taken away after the output has closed the file.)
    let part = Part(dest.with_file_name(name));
    let Some(total) = write(original, &part.0, halvings, threads, step)? else { return Ok(false) };
    let io = |e: std::io::Error| Error::Io(dest.to_path_buf(), e.kind());
    std::fs::File::options().write(true).open(&part.0).and_then(|f| f.sync_all()).map_err(io)?;
    let made = VideoDecoder::open(&part.0, &VideoOptions { threads: Some(1), ..Default::default() })?;
    if made.index().len() as u64 != total {
        return Err(Error::Unsupported(format!("the proxy has {} pictures, not {total}", made.index().len())));
    }
    drop(made);
    std::fs::rename(&part.0, dest).map_err(io)?;
    Ok(true)
}

fn write(
    original: &Path,
    part: &Path,
    halvings: u8,
    threads: usize,
    step: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Option<u64>> {
    let mut source = VideoDecoder::open(original, &VideoOptions { threads: Some(threads), ..Default::default() })?;
    let index = source.index().clone();
    let total = index.len() as u64;
    if total < 2 {
        return Err(Error::Unsupported("a still picture needs no proxy".into()));
    }
    let mut next = following(&mut source)?;
    let first = next.as_ref().ok_or(Error::NoVideo)?;
    if first.layout.has_alpha {
        return Err(Error::Unsupported("it has transparency, which a proxy would lose".into()));
    }
    if source.info().field_coded || matches!(first.color.matrix, Matrix::YCgCo | Matrix::Unsupported(_)) {
        return Err(Error::Unsupported("this kind of video has no proxies".into()));
    }
    let info = source.info().clone();
    let (w, h) = size(first.full, halvings);
    // MOV counts in whole parts of a second.
    let (scale, den) = (index.time_base.num, index.time_base.den);
    let den = i32::try_from(den).map_err(|_| Error::Unsupported("its time base is too fine".into()))?;
    let time_base = ff::Rational::new(1, den);

    let mut output = ff::format::output_as(part, "mov")?;
    let global = output.format().flags().contains(ff::format::Flags::GLOBAL_HEADER);
    let mut encoder = {
        let codec = ff::encoder::find_by_name("prores_ks").ok_or(Error::Unsupported("no ProRes encoder".into()))?;
        let mut ctx = ff::codec::Context::new_with_codec(codec).encoder().video()?;
        ctx.set_width(w);
        ctx.set_height(h);
        ctx.set_format(ff::format::Pixel::YUV422P10LE);
        ctx.set_time_base(time_base);
        let (space, range, primaries, transfer) = color_tags(colour_of(first));
        ctx.set_colorspace(space);
        ctx.set_color_range(range);
        ctx.set_color_primaries(primaries);
        ctx.set_color_transfer_characteristic(transfer);
        if let Some(sar) = first.sample_aspect_ratio.or(info.sample_aspect_ratio) {
            ctx.set_aspect_ratio(ff::Rational::new(sar.num as i32, sar.den as i32));
        }
        if global {
            ctx.set_flags(ff::codec::Flags::GLOBAL_HEADER);
        }
        ctx.set_threading(ff::threading::Config { kind: ff::threading::Type::Frame, count: threads });
        let mut opts = ff::Dictionary::new();
        opts.set("profile", "0");
        opts.set("vendor", "apl0");
        ctx.open_as_with(codec, opts)?
    };
    let video = {
        let mut stream = output.add_stream(encoder.codec())?;
        stream.set_parameters(&encoder);
        stream.set_time_base(time_base);
        if let Some(r) = info.frame_rate.filter(|r| r.num <= i64::from(i32::MAX) && r.den <= i64::from(i32::MAX)) {
            stream.set_avg_frame_rate(ff::Rational::new(r.num as i32, r.den as i32));
            if let Some(tc) = &info.timecode {
                let mut meta = ff::Dictionary::new();
                meta.set("timecode", &tc.text);
                stream.set_metadata(meta);
            }
        }
        stream.index()
    };
    ffi::set_orientation(&mut output, video, first.orientation)?;
    let mut sounds = sounds(original, info.start, &mut output)?;
    let mut meta = ff::Dictionary::new();
    meta.set("comment", &format!("{MARK}{}x{}", first.full.0, first.full.1));
    output.set_metadata(meta);
    let mut opts = ff::Dictionary::new();
    opts.set("movflags", "+write_colr");
    output.write_header_with(opts)?;

    let zero = index.pts[0];
    let mut last_pts = -1;
    let mut picture = Picture::new(w, h);
    let mut from = None;
    for n in 0..total {
        if !step(n, total) {
            return Ok(None);
        }
        // A picture that cannot be decoded shows the one before it (the first, the one after):
        // the ones that follow keep their numbers.
        while next.as_ref().is_some_and(|f| f.frame_number < n) {
            next = following(&mut source)?;
        }
        if let Some(f) = next.as_ref().filter(|f| f.frame_number == n || from.is_none())
            && from != Some(f.frame_number)
        {
            picture.convert(f)?;
            from = Some(f.frame_number);
        }
        let pts = ((index.pts[n as usize] - zero) * scale).max(last_pts + 1);
        last_pts = pts;
        let frame = picture.frame.as_mut().ok_or(Error::NoVideo)?;
        frame.set_pts(Some(pts));
        encoder.send_frame(frame)?;
        drain(&mut encoder, &mut output, video, time_base, &index, scale)?;
        let t = index.time_of(index.pts[n as usize]);
        for s in &mut sounds {
            s.up_to(&mut output, t.num as f64 / t.den as f64 + 0.5)?;
        }
    }
    encoder.send_eof()?;
    drain(&mut encoder, &mut output, video, time_base, &index, scale)?;
    for s in &mut sounds {
        while !s.done {
            if !step(total, total) {
                return Ok(None);
            }
            let to = s.next as f64 / f64::from(s.rate) + 1.0;
            s.up_to(&mut output, to)?;
        }
    }
    output.write_trailer()?;
    Ok(Some(total))
}

/// The next picture that decodes, `None` at the end.
fn following(source: &mut VideoDecoder) -> Result<Option<VideoFrame>> {
    loop {
        match source.next_frame() {
            Err(Error::Decode(e)) => log::debug!("proxy: a picture was left out: {e}"),
            r => return r,
        }
    }
}

/// The original's colour as ProRes says it. What had no tag is written as it was read, so the
/// proxy is not guessed about again at another size.
fn colour_of(f: &VideoFrame) -> OutputColor {
    OutputColor {
        matrix: match f.color.matrix {
            Matrix::Bt2020Cl => Matrix::Bt2020Ncl,
            m @ (Matrix::Bt601 | Matrix::Bt2020Ncl) => m,
            _ => Matrix::Bt709,
        },
        range: Range::Limited,
        primaries: if f.color.primaries == Primaries::Unknown { Primaries::Bt709 } else { f.color.primaries },
        transfer: f.color.transfer,
    }
}

/// Writes the pictures the encoder has ready.
fn drain(
    encoder: &mut ff::encoder::Video,
    output: &mut ff::format::context::Output,
    stream: usize,
    time_base: ff::Rational,
    index: &crate::FrameIndex,
    scale: i64,
) -> Result<()> {
    let mut packet = ff::Packet::empty();
    while encoder.receive_packet(&mut packet).is_ok() {
        // The last picture is shown as long as the one before it.
        let n = index.pts.len();
        packet.set_duration(((index.pts[n - 1] - index.pts[n - 2]) * scale).max(1));
        packet.set_stream(stream);
        let to = output.stream(stream).map_or(time_base, |s| s.time_base());
        packet.rescale_ts(time_base, to);
        packet.write_interleaved(output)?;
    }
    Ok(())
}

/// The proxy's picture, scaled from the source's (whose size and format may change half way).
struct Picture {
    size: (u32, u32),
    scaler: Option<((ff::format::Pixel, u32, u32), ffi::Scaler)>,
    frame: Option<ff::frame::Video>,
}

impl Picture {
    fn new(w: u32, h: u32) -> Picture {
        Picture { size: (w, h), scaler: None, frame: None }
    }

    fn convert(&mut self, f: &VideoFrame) -> Result<()> {
        let from = match &f.pixels {
            crate::Pixels::Cpu(p) => p.frame(),
            crate::Pixels::Hardware(_) => None,
        }
        .ok_or(Error::Unsupported("a picture that is not in memory".into()))?;
        let key = (from.format(), from.width(), from.height());
        if self.scaler.as_ref().is_none_or(|(k, _)| *k != key) {
            let to = ff::format::Pixel::YUV422P10LE;
            let scaler = ffi::Scaler::reducing(key.0, (key.1, key.2), to, self.size)?;
            self.scaler = Some((key, scaler));
        }
        let (_, scaler) = self.scaler.as_mut().expect("made above");
        scaler.colours(f.color.matrix, colour_of(f).matrix, f.color.range == Range::Full);
        let mut out = ff::frame::Video::empty();
        scaler.0.run(from, &mut out)?;
        self.frame = Some(out);
        Ok(())
    }
}

/// One sound stream on its way into the proxy.
struct Sound {
    decoder: AudioDecoder,
    stream: usize,
    channels: usize,
    rate: u32,
    /// Samples (per channel) written.
    next: i64,
    done: bool,
}

/// Adds a PCM stream for each of the original's sound streams.
fn sounds(original: &Path, origin: crate::Timestamp, output: &mut ff::format::context::Output) -> Result<Vec<Sound>> {
    let input = crate::input::open(original, &InputOptions::default())?;
    let plays = input.streams().best(ff::media::Type::Audio).map(|s| s.index());
    let streams: Vec<usize> =
        input.streams().filter(|s| s.parameters().medium() == ff::media::Type::Audio).map(|s| s.index()).collect();
    let mut out = Vec::new();
    for from in streams {
        // (A sound stream nothing here decodes is not heard from the original either.)
        let Ok(decoder) = AudioDecoder::open_stream(original, Some(origin), &InputOptions::default(), Some(from))
        else {
            continue;
        };
        let (rate, channels) = (decoder.info().rate, usize::from(decoder.info().channels.max(1)));
        let codec = ff::encoder::find_by_name("pcm_f32le").ok_or(Error::Unsupported("no PCM encoder".into()))?;
        let mut ctx = ff::codec::Context::new_with_codec(codec).encoder().audio()?;
        ctx.set_rate(rate as i32);
        ctx.set_format(ff::format::Sample::F32(ff::format::sample::Type::Packed));
        ctx.set_channel_layout(decoder.channel_layout());
        ctx.set_time_base(ff::Rational::new(1, rate as i32));
        let encoder = ctx.open_as(codec)?;
        let stream = {
            let mut s = output.add_stream(codec)?;
            s.set_parameters(&encoder);
            s.set_time_base(ff::Rational::new(1, rate as i32));
            s.index()
        };
        // The stream the original is heard from is the one the proxy is.
        ffi::set_default(output, stream, Some(from) == plays);
        out.push(Sound { decoder, stream, channels, rate, next: 0, done: false });
    }
    Ok(out)
}

impl Sound {
    /// Copies the sound up to `seconds` (or its end).
    fn up_to(&mut self, output: &mut ff::format::context::Output, seconds: f64) -> Result<()> {
        while !self.done && (self.next as f64) < seconds * f64::from(self.rate) {
            let block = match self.decoder.next_block() {
                Ok(Some(b)) => b,
                Ok(None) => {
                    self.done = true;
                    break;
                }
                // Sound that does not decode is silence, filled in before what follows it.
                Err(Error::Decode(_)) => continue,
                Err(e) => return Err(e),
            };
            let gap = block.first_sample - self.next;
            if usize::from(block.channels) != self.channels
                || block.rate != self.rate
                || gap > MAX_GAP_SECONDS * i64::from(self.rate)
            {
                continue;
            }
            let mut left = gap.max(0);
            while left > 0 {
                let n = left.min(i64::from(self.rate));
                self.write(output, &vec![0.0; n as usize * self.channels])?;
                left -= n;
            }
            let skip = (-gap).max(0) as usize * self.channels;
            if skip < block.samples.len() {
                self.write(output, &block.samples[skip..])?;
            }
        }
        Ok(())
    }

    fn write(&mut self, output: &mut ff::format::context::Output, samples: &[f32]) -> Result<()> {
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let n = (samples.len() / self.channels) as i64;
        let mut packet = ff::Packet::copy(&bytes);
        packet.set_pts(Some(self.next));
        packet.set_dts(Some(self.next));
        packet.set_duration(n);
        packet.set_stream(self.stream);
        let own = ff::Rational::new(1, self.rate as i32);
        let to = output.stream(self.stream).map_or(own, |s| s.time_base());
        packet.rescale_ts(own, to);
        packet.write_interleaved(output)?;
        self.next += n;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_stands_only_for_a_size_that_fits_it() {
        assert_eq!(size((3840, 2160), 1), (1920, 1080));
        assert_eq!(size((3841, 2161), 2), (962, 542));
        let mark = |w: u32, h: u32| format!("{MARK}{w}x{h}");
        assert_eq!(stands_for(&mark(3840, 2160), (1920, 1080)), Some((3840, 2160)));
        assert_eq!(stands_for(&mark(3840, 2160), (960, 540)), Some((3840, 2160)));
        for (text, own) in [
            (mark(3840, 2160), (1280, 720)),
            (mark(0, 0), (2, 2)),
            (mark(4_000_000_000, 2), (2_000_000_000, 2)),
            ("Splice proxy of axb".into(), (2, 2)),
            ("shot on a phone".into(), (1920, 1080)),
        ] {
            assert_eq!(stands_for(&text, own), None, "{text} at {own:?}");
        }
    }

    #[test]
    fn names_are_told_from_other_files() {
        let hex = "0123456789abcdef";
        assert!(is_ours(&format!("A clip-1-{hex}-{hex}-2.mov")));
        let part = format!("-{hex}-{hex}-4.mov.123.{PART}");
        assert!(is_ours(&part) && writer(&part) == Some(123) && writer(&format!("-{hex}-{hex}-4.mov")).is_none());
        for other in
            ["holiday-2.mov", "a-b-c-2.mov", &format!("x-{hex}-2.mov"), &format!("x-{hex}-{hex}-2.mp4"), "part"]
        {
            assert!(!is_ours(other), "{other}");
        }
    }
}
