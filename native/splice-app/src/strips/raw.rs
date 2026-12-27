//! Thumbnails of camera RAW clips.
//!
//! One worker makes them, newest first, and only while nothing plays and nothing is exported: a
//! decoder is told to stop when something begins, and its picture is made afterwards. One that is not
//! drawn any more (another look, scrolled past) is given up in the same way. A picture
//! comes from the first of these that has it: the store on disk, the clip's proxy, the original,
//! developed as small as its decoder gives it. The store keeps the decoder's own numbers, 160 wide,
//! by the file as it is now and the clip's look; how they are read is worked out each time.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime};

use splice_engine::raw_proxy::{self, For, Reader, StandIn, StandInOf};
use splice_media::proxy::{Developed, NO_PAIR};
use splice_media::{HwPreference, VideoDecoder, VideoOptions};
use splice_model::schema::{Clip, Media};

use super::{Done, Job, OPEN_DECODERS, Queue, ThumbKey, cover};
use crate::input_colour::Reading;
use crate::probe::{Sampled, Thumb};
use crate::proxies::View;

/// How wide a picture in the store is.
const WIDTH: u32 = 160;
/// The store's size at most, and how many pictures are written between looks at it.
const STORE_BYTES: u64 = 256 << 20;
const LOOK_EVERY: usize = 200;
/// How long the last clip's decoder is kept for its next picture.
const KEEP: Duration = Duration::from_secs(3);
const MAGIC: &[u8; 8] = b"SPLRTH01";

/// The camera RAW clip a thumbnail is of. Two are the same when their pictures are.
#[derive(Clone, Debug)]
pub struct RawOf {
    clip: Option<Arc<Clip>>,
    media: Arc<Media>,
    look: u64,
    turned: Option<bool>,
    /// What the monitors show in its place.
    stand_in: Option<StandIn>,
    /// The original is there.
    here: bool,
    /// Its files, as last looked at: another take under the same name has other pictures.
    version: Option<u64>,
}

impl PartialEq for RawOf {
    fn eq(&self, o: &RawOf) -> bool {
        self.told_by() == o.told_by()
    }
}

impl Eq for RawOf {}

impl Hash for RawOf {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.told_by().hash(h);
    }
}

impl RawOf {
    /// What its picture depends on. (With the original it is that one's, also from a proxy; without
    /// it, the proxy's: one asked for before a decoder or a proxy was there is another.)
    fn told_by(&self) -> (u64, Option<bool>, Option<u64>, Option<Option<&Path>>) {
        let instead = (!self.here).then(|| self.stand_in.as_ref().map(|s| &*s.path));
        (self.look, self.turned, self.version, instead)
    }

    /// `stand_in`: what is shown for want of the original, or a proxy in the same look.
    pub fn new(
        clip: Option<Arc<Clip>>,
        media: Arc<Media>,
        stand_in: Option<StandIn>,
        here: bool,
        version: Option<u64>,
    ) -> RawOf {
        let look = raw_proxy::look_of(clip.as_deref(), &media).0;
        let turned = clip.as_ref().and_then(|c| c.raw_settings.as_ref());
        let turned = turned.and_then(|s| s.extra.get(splice_model::camera_raw::TRANSFORM)?.as_bool());
        // (The attached one is not quite the clip's: the original is, where it can be read.)
        let stand_in = stand_in.filter(|s| s.of == StandInOf::Same || !here);
        RawOf { clip, media, look, turned, stand_in, here, version }
    }
}

/// The pictures kept on disk.
pub(super) struct Store {
    dir: PathBuf,
    /// Written since the folder was last looked at.
    written: usize,
}

impl Store {
    fn file(&self, path: &Path, version: u64, look: u64, n: u64) -> PathBuf {
        self.dir.join(format!("{}-{version:016x}-{look:016x}-{n}.thumb", splice_media::proxy::path_part(path)))
    }

    fn read(&self, file: &Path) -> Option<(Sampled, bool, bool)> {
        // (No more than one of ours holds.)
        let size = std::fs::metadata(file).ok()?.len();
        if size > 1 << 20 {
            return None;
        }
        let b = std::fs::read(file).ok()?;
        let (head, body) = b.split_at_checked(24)?;
        let word = |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
        let (w, h) = (word(8), word(12));
        let fits = head[..8] == *MAGIC && w == WIDTH && (4..=4 * WIDTH).contains(&h);
        if !fits || body.len() != (w * h * 6) as usize || word(16) != check(body) || head[21..24] != [0; 3] {
            return None;
        }
        let codes =
            body.as_chunks::<6>().0.iter().map(|c| [0, 2, 4].map(|i| u16::from_le_bytes([c[i], c[i + 1]]))).collect();
        Some((Sampled::of_rgb(w, h, codes), head[20] & 1 != 0, head[20] & 2 != 0))
    }

    /// Keeps a picture; what cannot be written is made again another time.
    fn write(&mut self, file: &Path, s: &Sampled, pair: bool, library: bool) {
        let mut b = Vec::with_capacity(24 + s.codes().len() * 6);
        let body: Vec<u8> = s.codes().iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
        b.extend_from_slice(MAGIC);
        b.extend_from_slice(&s.width.to_le_bytes());
        b.extend_from_slice(&s.height.to_le_bytes());
        b.extend_from_slice(&check(&body).to_le_bytes());
        b.extend_from_slice(&[u8::from(pair) | u8::from(library) << 1, 0, 0, 0]);
        b.extend_from_slice(&body);
        let _ = std::fs::create_dir_all(&self.dir);
        if self.written.is_multiple_of(LOOK_EVERY) {
            self.prune();
        }
        self.written += 1;
        if let Err(e) = crate::prefs::write_private(file, &b) {
            log::debug!("a thumbnail was not kept: {e}");
        }
    }

    /// The oldest go once the store is larger than it may be.
    fn prune(&self) {
        let Ok(list) = std::fs::read_dir(&self.dir) else { return };
        let mut all: Vec<(SystemTime, u64, PathBuf)> = list
            .flatten()
            .filter(|e| Path::new(&e.file_name()).extension().is_some_and(|x| x == "thumb"))
            .filter_map(|e| {
                let m = e.metadata().ok()?;
                Some((m.modified().ok()?, m.len(), e.path()))
            })
            .collect();
        let mut bytes: u64 = all.iter().map(|f| f.1).sum();
        if bytes <= STORE_BYTES {
            return;
        }
        all.sort_unstable();
        for (_, len, f) in all {
            // (Not every time by one.)
            if bytes <= STORE_BYTES / 4 * 3 {
                break;
            }
            if std::fs::remove_file(f).is_ok() {
                bytes = bytes.saturating_sub(len);
            }
        }
    }
}

fn check(b: &[u8]) -> u32 {
    let h = splice_raw::fnv1a(0, b);
    (h ^ h >> 32) as u32
}

/// What the worker keeps open between pictures.
struct Open {
    reader: Option<(PathBuf, u64, Reader)>,
    films: Vec<(PathBuf, VideoDecoder)>,
}

pub(super) fn work(q: &Queue, tx: &Sender<super::Sent>, view: &View, dir: PathBuf) {
    let mut store = Store { dir, written: 0 };
    let mut open = Open { reader: None, films: Vec::new() };
    loop {
        let job = {
            let Ok(mut jobs) = q.jobs.lock() else { return };
            loop {
                if jobs.1 {
                    return;
                }
                if !q.held.load(Ordering::Acquire)
                    && let Some(j) = jobs.0.pop_front()
                {
                    let Ok(mut now) = q.now.lock() else { return };
                    *now = if let Job::Thumb(k) = &j { Some(k.clone()) } else { None };
                    q.cancel.store(false, Ordering::Release);
                    break j;
                }
                let Ok((j, waited)) = q.ready.wait_timeout(jobs, KEEP) else { return };
                jobs = j;
                if waited.timed_out() && (open.reader.is_some() || !open.films.is_empty()) {
                    // (Its decoder's process ends with it.)
                    drop(jobs);
                    open = Open { reader: None, films: Vec::new() };
                    let Ok(j) = q.jobs.lock() else { return };
                    jobs = j;
                }
            }
        };
        let Job::Thumb(key) = job else { continue };
        let thumb = if q.held.load(Ordering::Acquire) {
            None
        } else {
            let made = std::panic::AssertUnwindSafe(|| picture(q, view, &mut store, &mut open, &key));
            std::panic::catch_unwind(made).unwrap_or(None)
        };
        if thumb.is_none() && q.cancel.load(Ordering::Acquire) | q.held.load(Ordering::Acquire) {
            open.reader = None;
            let (Ok(mut jobs), Ok(now)) = (q.jobs.lock(), q.now.lock()) else { return };
            // Something began to play: again, afterwards. Or nobody wants it any more.
            if now.is_some() {
                jobs.0.push_front(Job::Thumb(key));
            }
            continue;
        }
        if tx.send((Done::Thumb(key, thumb), u64::MAX)).is_err() {
            return;
        }
        q.repaint();
    }
}

fn picture(q: &Queue, view: &View, store: &mut Store, open: &mut Open, key: &ThumbKey) -> Option<Thumb> {
    let of = key.raw.as_deref()?;
    let recorded = raw_proxy::rate(&of.media);
    let number = |rate: splice_model::FrameRate| {
        let at = splice_model::Time::from_ratio_round(i128::from(key.ms), 1000).unwrap_or_default();
        rate.frame_floor(at + splice_model::Time::from_ratio_round(1, 2000).unwrap_or_default()).max(0) as u64
    };
    let original = splice_model::paths::plain(&key.path);
    // (Also where nothing reads the clip now.)
    let kept =
        recorded.and_then(|rate| Some(store.file(&original, view.raw_version(&original)?, of.look, number(rate))));
    let known = kept.as_ref().and_then(|f| store.read(f));
    let (sampled, developed) = match known {
        Some((s, pair, library)) => (s, Some(developed(of, pair, library))),
        None => {
            let same = of.stand_in.as_ref().filter(|s| s.of == StandInOf::Same);
            let film = |s: &StandIn, open: &mut Open| film(&mut open.films, &s.path, number, recorded);
            let mut made = same.and_then(|s| film(s, open));
            if made.is_none() && of.here {
                made = from_original(q, open, of, &original, number);
            }
            let keep = made.as_ref().is_some_and(|(_, d)| d.is_some());
            if made.is_none()
                && !q.cancel.load(Ordering::Acquire)
                && let Some(s) = &of.stand_in
            {
                made = film(s, open);
            }
            let (s, d) = made?;
            if let (Some(f), Some(d), true) = (&kept, &d, keep) {
                store.write(f, &s, d.gamma != NO_PAIR, d.library);
            }
            (s, d)
        }
    };
    let mut thumb = show(sampled, developed.as_ref(), of, &key.reading);
    if key.hidden {
        cover(&mut thumb);
    }
    Some(thumb)
}

/// What a kept picture's numbers are.
fn developed(of: &RawOf, pair: bool, library: bool) -> Developed {
    let s = splice_engine::camera_raw::settings_of(of.clip.as_ref().and_then(|c| c.raw_settings.as_ref()), &of.media);
    let named = |v: String| if pair { v } else { NO_PAIR.to_owned() };
    Developed { space: named(s.color_space), gamma: named(s.gamma), library }
}

/// The picture as the monitors read it.
fn show(mut s: Sampled, developed: Option<&Developed>, of: &RawOf, reading: &Reading) -> Thumb {
    let Some(d) = developed else { return s.show(&Reading { lut: reading.lut.clone(), ..Default::default() }) };
    // (An input colour is read into the library's pictures only, as in the program.)
    let input = reading.color.clone().filter(|_| d.library);
    if input.is_none() {
        s.color = raw_proxy::color(d, of.clip.as_deref(), &of.media, reading.lut.is_some(), false);
    }
    s.show(&Reading { color: input, lut: reading.lut.clone(), ..Default::default() })
}

type Made = Option<(Sampled, Option<Developed>)>;

/// From a proxy.
fn film(
    films: &mut Vec<(PathBuf, VideoDecoder)>,
    path: &Path,
    number: impl Fn(splice_model::FrameRate) -> u64,
    rate: Option<splice_model::FrameRate>,
) -> Made {
    let i = match films.iter().position(|(p, _)| p == path) {
        Some(i) => i,
        None => {
            let options = VideoOptions { hw: HwPreference::Software, threads: Some(2), ..Default::default() };
            let film = VideoDecoder::open(path, &options).ok()?;
            films.truncate(OPEN_DECODERS - 1);
            films.insert(0, (path.to_path_buf(), film));
            0
        }
    };
    let film = &mut films[i].1;
    let own = film.info().frame_rate;
    let own = own.and_then(|r| splice_model::FrameRate::new(u32::try_from(r.num).ok()?, u32::try_from(r.den).ok()?));
    let n = number(rate.or(own)?);
    let developed = film.info().developed.clone();
    let f = film.seek_frame(n).ok()?;
    let s = Sampled::of(&f, WIDTH)?;
    Some((s.to_rgb(), developed))
}

/// From the original.
fn from_original(
    q: &Queue,
    open: &mut Open,
    of: &RawOf,
    path: &Path,
    number: impl Fn(splice_model::FrameRate) -> u64,
) -> Made {
    if !open.reader.as_ref().is_some_and(|(p, look, _)| p == path && *look == of.look) {
        open.reader = None;
        let own = of.clip.as_ref().and_then(|c| c.raw_settings.as_ref());
        let s = splice_engine::camera_raw::settings_of(own, &of.media);
        let r = Reader::open(&of.media, path, &s, For::Thumbnail, 1, q.cancel.clone()).ok()?;
        open.reader = Some((path.to_path_buf(), of.look, r));
    }
    let r = &mut open.reader.as_mut()?.2;
    let n = if r.still { 0 } else { number(r.rate) };
    if n >= r.frames.max(1) {
        return None;
    }
    // (One the camera dropped shows as the one before it. One given up is not asked for again: each may
    // start a maker's program.)
    let mut before = (0..4).filter_map(|back| n.checked_sub(back)).take_while(|_| !q.cancel.load(Ordering::Acquire));
    let f = before.find_map(|n| r.picture(n).ok().flatten())?;
    Some((Sampled::of(&f, WIDTH)?.to_rgb(), r.developed().cloned()))
}

/// The memory a worker of these shares with [`super::Strips`].
pub(super) type Cancel = Arc<AtomicBool>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_picture_is_read_back_and_a_damaged_one_is_not() {
        let dir = splice_testmedia::scratch("raw-thumbs");
        let mut store = Store { dir: dir.clone(), written: 0 };
        let codes: Vec<[u16; 3]> = (0..WIDTH * 90).map(|i| [i as u16, 7, 65_535 - i as u16]).collect();
        let s = Sampled::of_rgb(WIDTH, 90, codes.clone());
        let f = store.file(Path::new("/a/b.dng"), 1, 2, 3);
        store.write(&f, &s, true, false);
        let (back, pair, library) = store.read(&f).expect("read back");
        assert_eq!((back.width, back.height, back.codes(), pair, library), (WIDTH, 90, &codes[..], true, false));
        let good = std::fs::read(&f).unwrap();
        // Cut short, one bit turned, another size claimed.
        let mut turned = good.clone();
        turned[500] ^= 4;
        let mut tall = good.clone();
        tall[12] = 91;
        for bad in [&good[..good.len() - 1], &good[..10], &[], &turned, &tall] {
            std::fs::write(&f, bad).unwrap();
            assert!(store.read(&f).is_none());
        }
    }

    #[test]
    fn the_store_stays_within_its_size() {
        let dir = splice_testmedia::scratch("raw-thumbs-many");
        let store = Store { dir: dir.clone(), written: 0 };
        let old = SystemTime::now() - Duration::from_secs(1000);
        for i in 0..10u64 {
            let f = std::fs::File::create(dir.join(format!("{i}.thumb"))).unwrap();
            f.set_len(STORE_BYTES / 9).unwrap();
            f.set_modified(old + Duration::from_secs(i)).unwrap();
        }
        std::fs::write(dir.join("mine.txt"), "mine").unwrap();
        store.prune();
        let left = |i: u64| dir.join(format!("{i}.thumb")).exists();
        assert!((0..4).all(|i| !left(i)) && (4..10).all(left), "the oldest go");
        assert!(dir.join("mine.txt").exists());
    }
}
