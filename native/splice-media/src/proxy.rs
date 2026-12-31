//! Proxies: a small, quickly decoded copy of a clip that stands for it in the monitors.
//!
//! [`make`] writes ProRes 422 Proxy in MOV, at a half or a quarter of the original's width and
//! height. It has a picture for each of the original's, at the same times (variable frame rate
//! included), its colour tags, orientation, pixel aspect ratio and timecode, and every sound
//! stream, sample for sample, as PCM.
//!
//! What its own streams cannot say of the original the file says in its comment ([`Original`]),
//! and a decoder answers with that: the size its pictures stand for
//! ([`crate::VideoFrame::full`]), so they are placed as the original's are; how long after the
//! file's start the first picture comes ([`crate::VideoInfo::start_offset`]), so every time of a
//! clip picks the same picture; and how the colour was read, with what of it was only guessed, so
//! whatever a project says of it later does the same to both. Only sharpness differs.
//!
//! A proxy appears under its name only when it is finished, on disk, and has as many pictures as
//! the original; a run that ends early leaves at most a [`PART`] file. Names say which version of
//! which original a proxy is of ([`name`]), so a changed original has none.
//!
//! Camera RAW is developed elsewhere and handed over picture by picture ([`Film`], [`make_of`]).
//! Such a proxy is of a file in one look: its name says which ([`raw_name`]), and its comment what
//! its numbers are ([`Developed`]). They are as they were developed, a log picture in log.

use std::path::{Path, PathBuf};

use ffmpeg_next as ff;

use crate::color::{ColorInfo, RawColor};
use crate::encode::{OutputColor, color_tags};
use crate::ffi;
use crate::frame::VideoFrame;
use crate::input::InputOptions;
use crate::{AudioDecoder, Error, Matrix, Primaries, Range, Rational, Result, ScanType, VideoDecoder, VideoOptions};

/// The extension of a proxy being written.
pub const PART: &str = "part";
const MARK: &str = "Splice proxy of ";
/// Pictures larger than this are not a size a proxy may claim to stand for.
const MAX_SIDE: u32 = 32_768;
/// A first picture later than this in its file (seconds) is not one of a clip.
const MAX_START: f64 = 1e6;
/// What a proxy is made like: another number, and those made before are made again.
const VERSION: u8 = 3;
/// Silence filled in for a gap in a sound stream, at most (a broken timestamp is not hours of it).
const MAX_GAP_SECONDS: i64 = 3600;

/// The size of a proxy: `full` halved `halvings` times, up to even numbers.
pub fn size(full: (u32, u32), halvings: u8) -> (u32, u32) {
    let part = |v: u32| v.div_ceil(1 << halvings.clamp(1, 2)).next_multiple_of(2).max(2);
    (part(full.0), part(full.1))
}

/// What a proxy says of its original.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Original {
    pub size: (u32, u32),
    /// Seconds from the file's start to its first picture.
    pub start_offset: Rational,
    /// How its pictures' colour was read (as the proxy has them: one matrix less, see
    /// [`kept_colour`]).
    pub color: ColorInfo,
}

impl Original {
    fn comment(&self) -> String {
        let (c, g, t) = (self.color.codes(), self.color.guessed, self.start_offset);
        let guessed = [g.matrix, g.range, g.primaries, g.transfer].map(|g| if g { '1' } else { '0' });
        format!(
            "{MARK}{}x{} from {}/{} colour {}.{}.{}.{} guessed {}",
            self.size.0,
            self.size.1,
            t.num,
            t.den,
            c.space,
            c.range,
            c.primaries,
            c.trc,
            guessed.iter().collect::<String>()
        )
    }

    /// What a file's comment says it stands for, when its own size is right for that.
    pub fn of(comment: &str, own: (u32, u32)) -> Option<Original> {
        let mut words = comment.strip_prefix(MARK)?.split(' ');
        let mut word = |label: &str| (label.is_empty() || words.next() == Some(label)).then(|| words.next()).flatten();
        let (w, h) = word("")?.split_once('x')?;
        let size = (w.parse().ok()?, h.parse().ok()?);
        let sane = (1..=MAX_SIDE).contains(&size.0) && (1..=MAX_SIDE).contains(&size.1);
        if !sane || !(self::size(size, 1) == own || self::size(size, 2) == own) {
            return None;
        }
        let (num, den) = word("from")?.split_once('/')?;
        let start_offset = Rational::new(num.parse().ok()?, den.parse().ok().filter(|d| *d > 0)?)?;
        if start_offset.to_f64().abs() > MAX_START {
            return None;
        }
        let codes: Vec<i32> = word("colour")?.split('.').map(|c| c.parse().ok()).collect::<Option<_>>()?;
        let [space, range, primaries, trc] = codes[..] else { return None };
        let guessed: Vec<bool> = word("guessed")?.chars().map(|c| c == '1').collect();
        let [matrix, by_range, by_primaries, transfer] = guessed[..] else { return None };
        let raw = RawColor { space, range, primaries, trc, chroma_location: 0 };
        let mut color = ColorInfo::from_raw(raw, false, false, size.1);
        color.guessed = crate::color::Guessed { matrix, range: by_range, primaries: by_primaries, transfer };
        Some(Original { size, start_offset, color })
    }
}

/// What the pictures of a camera RAW clip's proxy were developed into.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Developed {
    /// The colour space and the curve, as a project names them ([`NO_PAIR`]: the decoder took no such
    /// choice, and it is a finished picture).
    pub space: String,
    pub gamma: String,
    /// Blackmagic's library made it, whose log pictures are read as log unless a project says otherwise.
    pub library: bool,
}

/// See [`Developed::space`].
pub const NO_PAIR: &str = "none";

impl Developed {
    fn words(&self) -> String {
        format!(" developed {} {} {}", self.space, self.gamma, if self.library { "library" } else { "decoder" })
    }

    /// What a proxy's comment says of it.
    pub(crate) fn of(comment: &str) -> Option<Developed> {
        let (_, tail) = comment.strip_prefix(MARK)?.split_once(" developed ")?;
        let mut words = tail.split(' ').map(str::to_owned);
        let mut name = || words.next().filter(|w| w.len() <= 40 && w.bytes().all(is_name));
        let (space, gamma, by) = (name()?, name()?, name()?);
        Some(Developed { space, gamma, library: by == "library" })
    }
}

fn is_name(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'
}

/// A clip whose pictures come from elsewhere than a file FFmpeg reads.
pub struct Film<'a> {
    /// The whole size of its pictures, and how many there are.
    pub size: (u32, u32),
    pub pictures: u64,
    pub rate: (u32, u32),
    pub timecode: Option<String>,
    /// The file its sound is in.
    pub sound: Option<&'a Path>,
    pub developed: Developed,
    /// The picture of a number, asked for in order, of any size (`None`: the clip has none there, and
    /// the one before it is held).
    pub picture: &'a mut dyn FnMut(u64) -> Result<Option<VideoFrame>>,
}

/// The original's colour as its proxy has it: the samples keep their meaning, those of a matrix
/// ProRes has no pictures in (R'G'B', constant luminance) are written in the nearest it has.
fn kept_colour(c: &ColorInfo) -> ColorInfo {
    let matrix = match c.matrix {
        Matrix::Rgb => Matrix::Bt709,
        Matrix::Bt2020Cl => Matrix::Bt2020Ncl,
        m => m,
    };
    ColorInfo { matrix, ..*c }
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
    let version = [&m.len().to_le_bytes()[..], &changed.to_le_bytes()[..], &[VERSION]].concat();
    Some(format!("{}{:016x}-{}.mov", prefix(original), crate::index_cache::fnv64(&version), 1u32 << halvings))
}

/// What the names of all of `original`'s proxies start with, whichever version they are of.
pub fn prefix(original: &Path) -> String {
    let stem: String = original
        .file_stem()
        .map(|s| s.to_string_lossy().chars().filter(|c| c.is_alphanumeric() || " _.-".contains(*c)).take(60).collect())
        .unwrap_or_default();
    format!("{stem}-{}-", path_part(original))
}

/// The file name of the proxy of `original`, a camera RAW clip, in the look `look`: `version` is what
/// the clip's files are now.
pub fn raw_name(original: &Path, look: u64, version: u64, halvings: u8) -> String {
    let plain = prefix(original);
    let (stem, path) = plain.trim_end_matches('-').rsplit_once('-').unwrap_or(("", ""));
    let version = crate::index_cache::fnv64(&[&version.to_le_bytes()[..], &[VERSION]].concat());
    format!("{stem}-{look:016x}-{path}-{version:016x}-{}.mov", 1u32 << halvings)
}

/// The part of the names of `original`'s proxies that stands for its path.
pub fn path_part(original: &Path) -> String {
    format!("{:016x}", crate::index_cache::fnv64(original.as_os_str().as_encoded_bytes()))
}

/// The part that stands for the original's path in a finished proxy's name, where it is one
/// [`raw_name`] gives.
pub fn raw_path_part(name: &str) -> Option<&str> {
    let mut parts = name.rsplitn(5, '-');
    let path = is_finished(name).then(|| parts.nth(2)).flatten()?;
    let look = parts.next()?;
    (look.len() == 16 && look.bytes().all(|b| b.is_ascii_hexdigit())).then_some(path)
}

/// The look a finished proxy named by [`raw_name`] is in, if it is one of `original`, whichever
/// version of it.
pub fn raw_look(name: &str, original: &Path) -> Option<u64> {
    let plain = prefix(original);
    let (stem, path) = plain.trim_end_matches('-').rsplit_once('-')?;
    let rest = is_finished(name).then(|| name.strip_prefix(stem)?.strip_prefix('-')).flatten()?;
    let (look, rest) = rest.split_once('-')?;
    let ours = look.len() == 16 && rest.strip_prefix(path)?.starts_with('-');
    ours.then(|| u64::from_str_radix(look, 16).ok()).flatten()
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

/// The file `dest` is written as until it is finished, by this process (another copy of the program
/// may be making the same one).
pub fn part(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.{PART}", std::process::id()));
    dest.with_file_name(name)
}

/// Makes a proxy of `original` as `dest`, a file only the user can read. `step` is called before each picture with how many are
/// done and how many there are; it may wait, and `false` gives up (the answer is then `false`).
pub fn make(
    original: &Path,
    dest: &Path,
    halvings: u8,
    threads: usize,
    step: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<bool> {
    crate::init();
    let source = VideoDecoder::open(original, &VideoOptions { threads: Some(threads), ..Default::default() })?;
    let about = About {
        index: source.index().clone(),
        frame_rate: source.info().frame_rate,
        timecode: source.info().timecode.as_ref().map(|t| t.text.clone()),
        start_offset: source.info().start_offset,
        sample_aspect_ratio: source.info().sample_aspect_ratio,
        sound: Some((original, Some(source.info().start))),
        developed: None,
    };
    finish(Source::File(Box::new(source)), about, dest, halvings, threads, step)
}

/// [`make`] of pictures developed elsewhere.
pub fn make_of(
    film: Film<'_>,
    dest: &Path,
    halvings: u8,
    threads: usize,
    step: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<bool> {
    crate::init();
    let (num, den) = (i64::from(film.rate.0.max(1)), i64::from(film.rate.1.max(1)));
    let index = crate::FrameIndex {
        pts: (0..film.pictures as i64).map(|n| n * den).collect(),
        covered: Vec::new(),
        keyframes: Vec::new(),
        time_base: Rational::new(1, num).unwrap_or(Rational::ONE),
        missing_timestamps: 0,
        leading_dropped: 0,
        numbering: crate::index::Numbering::Timestamps,
        source: crate::index::IndexSource::Container,
        build_time: Default::default(),
        cached: false,
        packet_pictures: Vec::new(),
        packet_marks: Default::default(),
        early: Vec::new(),
    };
    let about = About {
        index: index.into(),
        frame_rate: Rational::new(num, den),
        timecode: film.timecode,
        start_offset: Rational::ZERO,
        sample_aspect_ratio: None,
        sound: film.sound.map(|s| (s, None)),
        developed: Some(film.developed),
    };
    let source = Source::Film { picture: film.picture, size: film.size, next: 0, pictures: film.pictures };
    finish(source, about, dest, halvings, threads, step)
}

fn finish(
    source: Source<'_>,
    about: About<'_>,
    dest: &Path,
    halvings: u8,
    threads: usize,
    step: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<bool> {
    let io = |e: std::io::Error| Error::Io(dest.to_path_buf(), e.kind());
    // (Made before the output, so it is taken away after the output has closed the file.)
    let part = Part(part(dest));
    let _ = std::fs::remove_file(&part.0);
    let mut options = std::fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&part.0).map_err(io)?;
    let Some(total) = write(source, &about, &part.0, halvings, threads, step)? else { return Ok(false) };
    std::fs::File::options().write(true).open(&part.0).and_then(|f| f.sync_all()).map_err(io)?;
    let made = VideoDecoder::open(&part.0, &VideoOptions { threads: Some(1), ..Default::default() })?;
    if made.index().len() as u64 != total {
        return Err(Error::Unsupported(format!("the proxy has {} pictures, not {total}", made.index().len())));
    }
    drop(made);
    std::fs::rename(&part.0, dest).map_err(io)?;
    Ok(true)
}

/// What is known of a proxy's original beside its pictures.
struct About<'a> {
    index: std::sync::Arc<crate::FrameIndex>,
    frame_rate: Option<Rational>,
    timecode: Option<String>,
    start_offset: Rational,
    sample_aspect_ratio: Option<Rational>,
    /// The file with its sound, and when its picture begins there.
    sound: Option<(&'a Path, Option<crate::Timestamp>)>,
    developed: Option<Developed>,
}

enum Source<'a> {
    File(Box<VideoDecoder>),
    Film { picture: &'a mut dyn FnMut(u64) -> Result<Option<VideoFrame>>, size: (u32, u32), next: u64, pictures: u64 },
}

fn write(
    mut source: Source<'_>,
    about: &About<'_>,
    part: &Path,
    halvings: u8,
    threads: usize,
    step: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Option<u64>> {
    let index = about.index.clone();
    let total = index.len() as u64;
    if total < 2 {
        return Err(Error::Unsupported("a still picture needs no proxy".into()));
    }
    let mut next = following(&mut source)?;
    let first = next.as_ref().ok_or(Error::NoVideo)?;
    // (A developed picture is opaque, though it comes with four channels.)
    if first.layout.has_alpha && about.developed.is_none() {
        return Err(Error::Unsupported("it has transparency, which a proxy would lose".into()));
    }
    if matches!(first.color.matrix, Matrix::YCgCo | Matrix::Unsupported(_)) {
        return Err(Error::Unsupported("this kind of video has no proxies".into()));
    }
    whole_pictures(first)?;
    let mut color = kept_colour(&first.color);
    if about.developed.is_some() {
        color.range = Range::Limited;
    }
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
        let (space, range, primaries, transfer) = color_tags(tags(&color));
        ctx.set_colorspace(space);
        ctx.set_color_range(range);
        ctx.set_color_primaries(primaries);
        ctx.set_color_transfer_characteristic(transfer);
        if let Some(sar) = first.sample_aspect_ratio.or(about.sample_aspect_ratio) {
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
        if let Some(r) = about.frame_rate.filter(|r| r.num <= i64::from(i32::MAX) && r.den <= i64::from(i32::MAX)) {
            stream.set_avg_frame_rate(ff::Rational::new(r.num as i32, r.den as i32));
            if let Some(tc) = &about.timecode {
                let mut meta = ff::Dictionary::new();
                meta.set("timecode", tc);
                stream.set_metadata(meta);
            }
        }
        stream.index()
    };
    ffi::set_orientation(&mut output, video, first.orientation)?;
    let mut sounds = match about.sound {
        // (A camera RAW file only its maker's program can open has no sound that is heard anywhere.)
        Some((file, origin)) => match crate::input::open(file, &InputOptions::default()) {
            Err(e) if about.developed.is_some() => {
                log::debug!("proxy without sound: {e}");
                Vec::new()
            }
            input => sounds(file, input?, origin, &mut output)?,
        },
        None => Vec::new(),
    };
    let mut meta = ff::Dictionary::new();
    let said = Original { size: first.full, start_offset: about.start_offset, color }.comment();
    meta.set("comment", &(said + &about.developed.as_ref().map(Developed::words).unwrap_or_default()));
    output.set_metadata(meta);
    let mut opts = ff::Dictionary::new();
    opts.set("movflags", "+write_colr");
    output.write_header_with(opts)?;

    let zero = index.pts[0];
    let mut last_pts = -1;
    let mut picture = Picture { size: (w, h), color, scaler: None, frame: None };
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
            whole_pictures(f)?;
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
fn following(source: &mut Source<'_>) -> Result<Option<VideoFrame>> {
    match source {
        Source::File(source) => loop {
            match source.next_frame() {
                Err(Error::Decode(e)) => log::debug!("proxy: a picture was left out: {e}"),
                r => return r,
            }
        },
        Source::Film { picture, size, next, pictures } => {
            while *next < *pictures {
                let n = std::mem::replace(next, *next + 1);
                if let Some(mut f) = picture(n)? {
                    (f.frame_number, f.full) = (n, *size);
                    return Ok(Some(f));
                }
            }
            Ok(None)
        }
    }
}

/// Refuses fields: halving a picture woven of two mixes moments a frame apart.
fn whole_pictures(f: &VideoFrame) -> Result<()> {
    match f.scan {
        ScanType::Progressive => Ok(()),
        _ => Err(Error::Unsupported("interlaced video has no proxies".into())),
    }
}

/// The colour as ProRes says it, for other programs (Splice reads [`Original`]).
fn tags(c: &ColorInfo) -> OutputColor {
    OutputColor {
        matrix: c.matrix,
        range: c.range,
        primaries: if c.primaries == Primaries::Unknown { Primaries::Bt709 } else { c.primaries },
        transfer: c.transfer,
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
    color: ColorInfo,
    scaler: Option<((ff::format::Pixel, u32, u32), ffi::Scaler)>,
    frame: Option<ff::frame::Video>,
}

impl Picture {
    fn convert(&mut self, f: &VideoFrame) -> Result<()> {
        if let Some(rgb) = developed_picture(f) {
            self.frame = Some(self.of_rgb(rgb)?);
            return Ok(());
        }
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
        // (Where the stream's own colour changes on the way, to the one the proxy tells.)
        let of = |c: &ColorInfo| (c.matrix, c.range == Range::Full);
        scaler.colours(of(&f.color), of(&self.color));
        let mut out = ff::frame::Video::empty();
        scaler.0.run(from, &mut out)?;
        self.frame = Some(out);
        Ok(())
    }
}

impl Picture {
    /// A developed picture as Y'CbCr of BT.709, video range: ProRes has no codes below 4 or above 1019,
    /// so in full range black would come back as 1 of 255. Not by FFmpeg's converter, whose colour
    /// differences come out up to a step low: a log picture turned into a finished one makes a
    /// green tint of that.
    fn of_rgb(&mut self, mut rgb: ff::frame::Video) -> Result<ff::frame::Video> {
        let (w, h) = self.size;
        let key = (rgb.format(), rgb.width(), rgb.height());
        if (key.1, key.2) != (w, h) {
            if self.scaler.as_ref().is_none_or(|(k, _)| *k != key) {
                let scaler = ffi::Scaler::reducing(key.0, (key.1, key.2), key.0, (w, h))?;
                self.scaler = Some((key, scaler));
            }
            let mut small = ff::frame::Video::empty();
            self.scaler.as_mut().expect("made above").1.0.run(&rgb, &mut small)?;
            rgb = small;
        }
        let mut out = ff::frame::Video::new(ff::format::Pixel::YUV422P10LE, w, h);
        let (w, h) = (w as usize, h as usize);
        let from = rgb.stride(0);
        let mut line = vec![[0f32; 3]; w];
        for y in 0..h {
            let row = &rgb.data(0)[y * from..][..w * 8];
            for (to, px) in line.iter_mut().zip(row.as_chunks::<8>().0) {
                let [r, g, b] = [0, 2, 4].map(|i| f32::from(u16::from_le_bytes([px[i], px[i + 1]])) / 65535.0);
                let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                *to = [y, (b - y) / 1.8556, (r - y) / 1.5748];
            }
            let mut put = |plane: usize, at: usize, v: f32| {
                let i = y * out.stride(plane) + at * 2;
                let code = (v + 0.5).clamp(0.0, 1023.0) as u16;
                out.data_mut(plane)[i..i + 2].copy_from_slice(&code.to_le_bytes());
            };
            for (x, v) in line.iter().enumerate() {
                put(0, x, 64.0 + 876.0 * v[0]);
            }
            for x in (0..w).step_by(2) {
                // (A colour sample lies on the left one of its two pixels.)
                let (left, right) = (line[x.saturating_sub(1)], line[(x + 1).min(w - 1)]);
                for c in [1, 2] {
                    put(c, x / 2, 512.0 + 224.0 * (left[c] + 2.0 * line[x][c] + right[c]));
                }
            }
        }
        Ok(out)
    }
}

/// A picture of 16-bit R'G'B'A in memory of its own as FFmpeg has them.
fn developed_picture(f: &VideoFrame) -> Option<ff::frame::Video> {
    let format = ff::format::Pixel::RGBA64LE;
    let plane = f.plane(0).filter(|_| crate::frame::layout_of(format).as_ref() == Some(&f.layout))?;
    let mut out = ff::frame::Video::new(format, f.width, f.height);
    let (stride, row) = (out.stride(0), f.width as usize * 8);
    for (y, line) in out.data_mut(0).chunks_mut(stride).take(f.height as usize).enumerate() {
        line.get_mut(..row)?.copy_from_slice(plane.row(y as u32).get(..row)?);
    }
    Some(out)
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
fn sounds(
    original: &Path,
    input: crate::input::MediaInput,
    origin: Option<crate::Timestamp>,
    output: &mut ff::format::context::Output,
) -> Result<Vec<Sound>> {
    let plays = input.streams().best(ff::media::Type::Audio).map(|s| s.index());
    let streams: Vec<usize> =
        input.streams().filter(|s| s.parameters().medium() == ff::media::Type::Audio).map(|s| s.index()).collect();
    let mut out = Vec::new();
    for from in streams {
        // (A sound stream nothing here decodes is not heard from the original either.)
        let Ok(decoder) = AudioDecoder::open_stream(original, origin, &InputOptions::default(), Some(from)) else {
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
    fn a_file_stands_only_for_what_fits_it() {
        assert_eq!(size((3840, 2160), 1), (1920, 1080));
        assert_eq!(size((3841, 2161), 2), (962, 542));
        let raw = RawColor { space: 2, range: 2, primaries: 9, trc: 16, chroma_location: 0 };
        let color = ColorInfo::from_raw(raw, false, false, 2160);
        let one = Original { size: (3840, 2160), start_offset: Rational::new(-3600, 90_000).unwrap(), color };
        let text = one.comment();
        assert_eq!(text, "Splice proxy of 3840x2160 from -1/25 colour 1.2.9.16 guessed 1000");
        assert_eq!(Original::of(&text, (1920, 1080)), Some(one));
        assert_eq!(Original::of(&text, (960, 540)), Some(one));
        assert_eq!(Original::of(&text, (1280, 720)), None);
        for (from, to) in [
            ("3840x2160", "0x0"),
            ("3840x2160", "4000000000x2"),
            ("-1/25", "1/0"),
            ("-1/25", "9000000/1"),
            ("-1/25", "x"),
            (" from", " to"),
            ("1.2.9.16", "1.2.9"),
            ("1000", "10"),
            (" guessed 1000", ""),
            ("Splice proxy of", "shot on"),
        ] {
            let other = text.replace(from, to);
            assert_ne!(other, text);
            assert_eq!(Original::of(&other, (1920, 1080)), None, "{other}");
        }
    }

    #[test]
    fn a_raw_proxy_says_what_it_is_of() {
        let d = Developed { space: "rec2020".into(), gamma: "log3g10".into(), library: true };
        let raw = RawColor { space: 1, range: 2, primaries: 1, trc: 1, chroma_location: 0 };
        let color = ColorInfo::from_raw(raw, false, false, 2160);
        let one = Original { size: (3840, 2160), start_offset: Rational::ZERO, color };
        let text = one.comment() + &d.words();
        assert_eq!(Developed::of(&text), Some(d));
        assert_eq!(Original::of(&text, (1920, 1080)), Some(one), "it is a proxy like any other");
        assert_eq!(Developed::of(&one.comment()), None);
        for bad in ["", "rec709", "rec709 rec709", "REC709 rec709 decoder", "a/b c decoder", &"x".repeat(99)] {
            assert_eq!(Developed::of(&format!("{} developed {bad}", one.comment())), None, "{bad}");
        }
        let (a, b) = (Path::new("/x/A-1.braw"), Path::new("/y/A-1.braw"));
        let name = raw_name(a, 0xab, 7, 1);
        assert!(is_ours(&name) && raw_look(&name, a) == Some(0xab) && raw_look(&name, b).is_none(), "{name}");
        assert_ne!(name, raw_name(a, 0xab, 8, 1), "another version of the file");
        assert_eq!(raw_look(&format!("{name}.12.{PART}"), a), None, "not finished");
        assert_eq!(raw_look(&format!("{}{:016x}-2.mov", prefix(a), 1), a), None, "of no look");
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
