//! Camera RAW clips read outside a frame: for proxies of them and for thumbnails.
//!
//! A proxy is of a file in one *look*: the RAW settings that change the developed numbers
//! ([`look`]). It holds the decoder's own numbers, not turned into the sequence's colours: a clip
//! developed into log has a log proxy with the sensor's whole range, and it is read as the original
//! is, by the same rule, when a frame is drawn ([`crate::EngineOptions::raw_stand_ins`]).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use splice_media::proxy::{self, Developed, Film, NO_PAIR};
use splice_media::{ColorInfo, VideoFrame};
use splice_model::FrameRate;
use splice_model::schema::{Clip, Media};
use splice_raw::bridge;
use splice_raw::sequence::Sequence;
use splice_raw::settings::{Debayer, RawFormat, RawSettings};
use splice_raw::vendor::Tool;

use crate::camera_raw::{effective, format_of, read_as, turned};
use crate::raw::{self, Kind, RawState};

/// What stands for a camera RAW clip on a monitor.
#[derive(Clone, Debug, PartialEq)]
pub struct StandIn {
    pub path: PathBuf,
    pub of: StandInOf,
}

/// How a stand-in's picture is to the clip's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StandInOf {
    /// Splice made it with the clip's settings.
    Same,
    /// Splice made it with other settings, or of an earlier file.
    Another,
    /// Somebody else's, attached by the user: its look is its own.
    Attached,
}

/// What is asked of whoever knows the proxies ([`crate::EngineOptions::raw_stand_ins`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StandInFor {
    /// The clip's look ([`look`]).
    pub look: u64,
    /// It is the look the file itself has.
    pub own: bool,
    /// The original's picture can be shown, as far as is known.
    pub readable: bool,
}

/// Finds the stand-in of a camera RAW item.
pub type StandIns = Arc<dyn Fn(&Media, StandInFor) -> Option<StandIn> + Send + Sync>;

/// A key of what a clip's settings make of its file: everything that changes the developed numbers
/// and which picture is at which time, not the debayer quality, nor what is done with the numbers
/// afterwards.
pub fn look(m: &Media, s: &RawSettings) -> u64 {
    // (With the camera's own look a decoder is given its colour space and curve only.)
    let camera = RawSettings { debayer: Debayer::Full, ..s.clone() };
    let plain =
        RawSettings { iso: 0, exposure: 0.0, kelvin: 0, tint: 0.0, highlight_recovery: false, ..camera.clone() };
    let of = if s.decode_using_clip { camera } else { plain };
    let rate = raw::media_rate(m).map_or((0, 0), |r| (r.num(), r.den()));
    splice_raw::fnv1a(of.key(), format!("{}/{}", rate.0, rate.1).as_bytes())
}

/// The look of a clip of `m`, and whether it is the file's own.
pub fn look_of(clip: Option<&Clip>, m: &Media) -> (u64, bool) {
    let format = format_of(m);
    let of = |c| look(m, &effective(c, m, format));
    let (this, own) = (of(clip), of(None));
    (this, this == own)
}

/// An item's own rate, as it is recorded.
pub fn rate(m: &Media) -> Option<FrameRate> {
    raw::media_rate(m)
}

/// The whole size of an item's pictures, as it is recorded.
pub fn size(m: &Media) -> Option<(u32, u32)> {
    raw::media_size(m)
}

/// Why a clip in this look has no proxy.
pub fn no_proxy(s: &RawSettings) -> Option<&'static str> {
    (s.gamma == "linear").then_some(
        "Clips developed as linear light have no proxies: their dark parts would show steps. The original is shown.",
    )
}

/// What a clip's files are now: every frame's name, size and time of change, or the file's and that
/// of the settings file beside it.
pub fn version(path: &Path) -> Option<u64> {
    let of = |h: u64, p: &Path| {
        let m = std::fs::metadata(p).ok()?;
        let at = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let name = p.file_name().unwrap_or_default().as_encoded_bytes();
        Some(splice_raw::fnv1a(splice_raw::fnv1a(h, name), format!("|{}|{at};", m.len()).as_bytes()))
    };
    if is_frames(path) {
        return frames(path)?.iter().try_fold(0, |h, f| of(h, f));
    }
    let beside = [bridge::settings_file(path), path.with_extension("RMD"), path.with_extension("rmd")];
    Some(beside.iter().fold(of(0, path)?, |h, f| of(h, f).unwrap_or(h)))
}

/// The files of the clip `path` is a frame of, where a clip has one for each.
pub fn frames(path: &Path) -> Option<Vec<PathBuf>> {
    is_frames(path).then(|| Sequence::detect(path).ok().map(|s| s.frames))?
}

/// A file for each frame.
fn is_frames(path: &Path) -> bool {
    let frames = ["dng", "ari", "arx"];
    path.extension().is_some_and(|e| frames.iter().any(|f| e.eq_ignore_ascii_case(f)))
}

/// What a clip is read for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum For {
    /// A proxy, its width and height halved so often.
    Proxy(u8),
    /// A picture as small as the decoder gives.
    Thumbnail,
}

/// A camera RAW clip being read, picture by picture, in one look.
pub struct Reader {
    raw: RawState,
    path: PathBuf,
    format: RawFormat,
    settings: RawSettings,
    of: For,
    threads: usize,
    pub frames: u64,
    pub rate: FrameRate,
    pub still: bool,
    /// The whole size of its pictures.
    size: Option<(u32, u32)>,
    /// Pictures developed at once and not asked for yet.
    ready: VecDeque<(u64, VideoFrame)>,
    /// What the pictures are, known with the first.
    developed: Option<Developed>,
    /// The bridge's clip, when its process was started for this.
    started: Option<bridge::Clip>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        if let Some(c) = &self.started {
            bridge::pool().end(c);
        }
    }
}

impl Reader {
    /// Opens the original of `m` at `path`; `cancel` ends what a decoder is at. What cannot be read
    /// says why.
    pub fn open(
        m: &Media,
        path: &Path,
        settings: &RawSettings,
        of: For,
        threads: usize,
        cancel: Arc<AtomicBool>,
    ) -> Result<Reader, String> {
        // (A few planes of 6K beside the ones being developed.)
        let mut raw = RawState::new(256 << 20);
        raw.cancel = Some(cancel);
        let format = raw.format(m, path).ok_or("It is no camera RAW clip.")?;
        let before = bridge::pool().running();
        let src = raw.open(m, path, format).map_err(|e| e.to_string())?;
        let mut started = None;
        match &src.kind {
            Kind::Missing(why) | Kind::Unreadable(why) => return Err(why.clone()),
            Kind::Bridge(c) => started = (!before.iter().any(|(_, p)| *p == c.path)).then(|| c.clone()),
            _ => {}
        }
        let (frames, rate, still, mut size) = (src.frames, src.rate, src.still, src.size);
        if let Kind::Vendor { size: s, .. } = &src.kind {
            size = *s;
        }
        Ok(Reader {
            raw,
            path: path.to_path_buf(),
            format,
            settings: settings.clone(),
            of,
            threads: threads.max(1),
            frames,
            rate,
            still,
            size,
            ready: VecDeque::new(),
            developed: None,
            started,
        })
    }

    /// Picture `n`, its numbers as developed (`None`: the camera dropped it).
    pub fn picture(&mut self, n: u64) -> Result<Option<VideoFrame>, String> {
        let color = splice_render::debayer::developed_color();
        let kind = self.raw.source(&self.path).map(|s| &s.kind);
        // How much smaller a maker's decoder makes it. Splice's own development at a quarter leaves
        // three of four sensor cells out: a proxy is made of the half.
        let (own, theirs) = match self.of {
            For::Proxy(h) => (2, 1 << h.clamp(1, 2)),
            For::Thumbnail => (8, 8),
        };
        let many = self.of != For::Thumbnail;
        match kind {
            Some(Kind::Bridge(_)) => {
                let got = self.raw.bridge_frame(&self.path, &self.settings, theirs, n, n, many, |_| !many);
                let Some(p) = got.map_err(|e| e.to_string())? else { return Ok(None) };
                self.say(!p.unapplied.iter().any(|k| matches!(*k, "gamma" | "colorSpace")), true);
                Ok(Some(raw::bridge_video(p, color)))
            }
            Some(Kind::Vendor { exe, .. }) => {
                let refused = splice_raw::vendor::unapplied(Tool::of(exe), &self.settings, &["colorSpace", "gamma"]);
                self.say(refused.is_empty(), false);
                let quality = match theirs {
                    1 => Debayer::Full,
                    2 => Debayer::Half,
                    4 => Debayer::Quarter,
                    _ => Debayer::Eighth,
                };
                let chunk = if many { 12 } else { 1 };
                let f = self.raw.vendor_frame(&self.path, &self.settings, quality, n, chunk);
                f.map(|f| Some((*f).clone())).map_err(|e| e.to_string())
            }
            Some(Kind::Dng { .. } | Kind::Bayer) => {
                self.say(true, false);
                if let Some(at) = self.ready.iter().position(|(k, _)| *k == n) {
                    self.ready.drain(..at);
                    return Ok(self.ready.pop_front().map(|(_, f)| f));
                }
                self.develop(n, own, if many { self.threads as u64 } else { 1 })?;
                Ok(self.ready.pop_front().map(|(_, f)| f))
            }
            _ => Err("The clip cannot be read any more.".into()),
        }
    }

    /// Develops `count` pictures from `n` on, side by side.
    fn develop(&mut self, n: u64, step: u32, count: u64) -> Result<(), String> {
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let last = self.frames.saturating_sub(1);
        let wanted: Vec<u64> = (n..n + count).filter(|k| *k <= last || *k == n).collect();
        let next: Vec<u64> = (n + count..n + 2 * count).filter(|k| count > 1 && *k <= last).collect();
        let mut jobs = Vec::new();
        for k in &wanted {
            let ahead: Vec<u64> = wanted.iter().chain(&next).copied().filter(|a| a > k).collect();
            jobs.push(if self.format == RawFormat::ProresRaw {
                let f = self.raw.bayer_frame(&self.path, *k, 12.min(4 * count)).map_err(|e| e.to_string())?;
                let d = splice_raw::Develop::prores_raw(f.width, f.height, f.cfa, &self.settings, step);
                let plane = splice_raw::Plane { width: f.width, height: f.height, data: f.data.clone() };
                (*k, d.map_err(|e| e.to_string())?, Plane::Own(plane))
            } else {
                let d = self.raw.plane(&self.path, *k, &ahead).map_err(|e| e.to_string())?;
                let read = d.as_ref().as_ref().map_err(Clone::clone)?;
                let size = (read.meta.width, read.meta.height);
                if self.size.is_some_and(|s| s != size) {
                    return Err(format!("{name}: frame {k} has another size than the first."));
                }
                (*k, raw::develop(read, &self.settings, step, &name).map_err(|e| e.to_string())?, Plane::Shared(d))
            });
        }
        let made: Vec<Result<(u64, VideoFrame), String>> = std::thread::scope(|s| {
            let at_work: Vec<_> = jobs
                .iter()
                .map(|(k, d, plane)| {
                    s.spawn(move || {
                        let plane = match plane {
                            Plane::Own(p) => p,
                            Plane::Shared(d) => &d.as_ref().as_ref().map_err(Clone::clone)?.plane,
                        };
                        let rgb = d.develop_cpu(plane).map_err(|e| e.to_string())?;
                        Ok((*k, raw::rgb_frame(d.out_width, d.out_height, &rgb)))
                    })
                })
                .collect();
            at_work.into_iter().map(|t| t.join().unwrap_or_else(|_| Err("Developing it failed.".into()))).collect()
        });
        self.ready = made.into_iter().collect::<Result<_, _>>()?;
        Ok(())
    }

    fn say(&mut self, pair: bool, library: bool) {
        let of = |v: &str| if pair { v.to_owned() } else { NO_PAIR.to_owned() };
        self.developed.get_or_insert_with(|| Developed {
            space: of(&self.settings.color_space),
            gamma: of(&self.settings.gamma),
            library,
        });
    }

    /// What the last picture's numbers are.
    pub fn developed(&self) -> Option<&Developed> {
        self.developed.as_ref()
    }

    /// How the monitors read the pictures for `clip` of `m`.
    pub fn color(&self, clip: Option<&Clip>, m: &Media) -> ColorInfo {
        match &self.developed {
            Some(d) => color_of(d, clip, m, &self.settings, false, false),
            None => splice_render::debayer::developed_color(),
        }
    }
}

enum Plane {
    Own(splice_raw::Plane),
    Shared(Arc<std::result::Result<raw::Decoded, String>>),
}

/// How the monitors read a picture developed into `d` for `clip` of `m` (`lut`: an input LUT turns
/// it; `hdr`: for an HDR programme).
pub fn color(d: &Developed, clip: Option<&Clip>, m: &Media, lut: bool, hdr: bool) -> ColorInfo {
    color_of(d, clip, m, &effective(clip, m, format_of(m)), lut, hdr)
}

/// How a picture developed into `d` is read for a clip of `m` with the settings `s` (`lut`: an input
/// LUT turns it; `hdr`: for an HDR programme).
pub(crate) fn color_of(
    d: &Developed,
    clip: Option<&Clip>,
    m: &Media,
    s: &RawSettings,
    lut: bool,
    hdr: bool,
) -> ColorInfo {
    let s = RawSettings { color_space: d.space.clone(), gamma: d.gamma.clone(), ..s.clone() };
    read_as(format_of(m), &s, turned(clip, m, d.library, &s), &[], lut, hdr)
}

/// Makes the proxy `dest` of the original of `m` at `path` in the look of `settings`, as
/// [`proxy::make`] does of other clips.
#[allow(clippy::too_many_arguments)]
pub fn make(
    m: &Media,
    path: &Path,
    settings: &RawSettings,
    dest: &Path,
    halvings: u8,
    threads: usize,
    cancel: Arc<AtomicBool>,
    step: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<bool, String> {
    if let Some(why) = no_proxy(settings) {
        return Err(why.into());
    }
    let mut clip = Reader::open(m, path, settings, For::Proxy(halvings), threads, cancel.clone())?;
    if clip.still || clip.frames < 2 {
        return Err("A still picture needs no proxy.".into());
    }
    let size = clip.size.ok_or("The size of its pictures is not known.")?;
    let first = match clip.picture(0) {
        Err(_) if cancel.load(Ordering::Relaxed) => return Ok(false),
        r => r?,
    };
    let Some(developed) = clip.developed.clone().or_else(|| {
        // (The camera dropped the first frame: the next that is there says what they are.)
        (1..clip.frames.min(256)).find_map(|n| clip.picture(n).ok()?.and(clip.developed.clone()))
    }) else {
        return Err("None of its frames could be read.".into());
    };
    let timecode = splice_raw::probe::probe_until(path, Some(clip.format), &cancel).ok().and_then(|p| p.timecode);
    let (frames, rate) = (clip.frames, clip.rate);
    let mut first = Some(first);
    let mut why = None;
    let mut picture = |n: u64| {
        let got = match first.take().filter(|_| n == 0) {
            Some(f) => Ok(f),
            None => clip.picture(n),
        };
        got.map_err(|e| {
            why = Some(e);
            splice_media::Error::NoVideo
        })
    };
    let film = Film {
        size,
        pictures: frames,
        rate: (rate.num(), rate.den()),
        timecode,
        sound: (!is_frames(path)).then_some(path),
        developed,
        picture: &mut picture,
    };
    let made = proxy::make_of(film, dest, halvings, threads, step);
    match made {
        Err(_) if cancel.load(Ordering::Relaxed) => Ok(false),
        Err(e) => Err(why.unwrap_or_else(|| e.to_string())),
        Ok(done) => Ok(done),
    }
}
