//! Where the mixer's source samples come from.
//!
//! A [`SourceReader`] gives one media item's sound at the mixer's output rate, positioned by
//! sample on the media's own timeline (sample 0 is source time 0: the first video frame of a
//! picture source, the first sample of a sound file). It always fills what is asked: silence
//! before the source starts and after it ends.
//!
//! [`MediaProvider`] (feature `media`) decodes files through `splice-media`'s `AudioReader`:
//! exact at the source rate, `rubato`'s FFT resampler at the exact rational ratio otherwise.
//! [`MemoryProvider`] serves in-memory signals (tests, generated sound).

use std::collections::HashMap;
use std::sync::Arc;
#[cfg(feature = "media")]
use std::sync::Mutex;

use splice_model::schema::Media;
use splice_model::separate::SeparateInto;

use crate::Error;
use crate::layout::SourceLayout;

/// One source's sound, read sequentially from a position.
pub trait SourceReader: Send {
    /// Channels per frame.
    fn channels(&self) -> usize;
    /// The next `read` starts at media sample `sample` (output rate).
    fn seek(&mut self, sample: i64) -> Result<(), Error>;
    /// The media sample (output rate) the next `read` starts at.
    fn position(&self) -> i64;
    /// Fills `out` (interleaved, `channels()` per frame) and advances.
    fn read(&mut self, out: &mut [f32]) -> Result<(), Error>;
    /// Which speaker each channel is (`channels()` of them).
    fn layout(&self) -> SourceLayout;
    /// Problems met while reading that did not stop it (a nested sequence's silenced sources).
    fn take_warnings(&mut self) -> Vec<String> {
        Vec::new()
    }
}

/// Opens [`SourceReader`]s for media items.
pub trait SourceProvider: Send + Sync {
    /// A reader of `media`'s sound at `rate` (stream `stream`, or the default one). `Ok(None)`
    /// when the media has no sound.
    fn open(&self, media: &Media, stream: Option<usize>, rate: u32) -> Result<Option<Box<dyn SourceReader>>, Error>;

    /// A reader of what `media`'s sound was taken apart into, on the same samples as [`Self::open`]'s.
    /// Its channels are those of each part but the last (everything else), one or two as the sound folds
    /// to, and then how much they are there: 1, or 0 where they are not worked out. `Ok(None)` when none
    /// are.
    fn open_parts(
        &self,
        _media: &Media,
        _stream: Option<usize>,
        _into: SeparateInto,
        _channels: usize,
        _rate: u32,
    ) -> Result<Option<Box<dyn SourceReader>>, Error> {
        Ok(None)
    }

    /// `plan` is played from now on: what it takes long to know of its files can be found out ahead.
    fn coming(&self, _plan: &crate::plan::Plan) {}
}

/// In-memory sources: planar or interleaved `f32` at a given rate, keyed by media id.
#[derive(Default, Clone)]
pub struct MemoryProvider {
    sources: HashMap<String, Arc<MemorySource>>,
}

/// One in-memory source.
pub struct MemorySource {
    pub rate: u32,
    pub channels: usize,
    /// `None`: a channel count with no default layout (refused when opened).
    pub layout: Option<SourceLayout>,
    /// Interleaved.
    pub samples: Vec<f32>,
}

impl MemoryProvider {
    pub fn new() -> MemoryProvider {
        MemoryProvider::default()
    }

    /// Adds interleaved `samples` for media `id` (mono, stereo, 5.1 or 7.1 by its count).
    pub fn insert(&mut self, id: &str, rate: u32, channels: usize, samples: Vec<f32>) {
        let layout = SourceLayout::default_for(channels);
        self.sources.insert(id.to_string(), Arc::new(MemorySource { rate, channels, layout, samples }));
    }

    /// Adds interleaved `samples` with the speakers `layout` names.
    pub fn insert_with_layout(&mut self, id: &str, rate: u32, layout: SourceLayout, samples: Vec<f32>) {
        let channels = layout.channels();
        self.sources.insert(id.to_string(), Arc::new(MemorySource { rate, channels, layout: Some(layout), samples }));
    }
}

struct MemoryReader {
    src: Arc<MemorySource>,
    pos: i64,
}

impl SourceReader for MemoryReader {
    fn channels(&self) -> usize {
        self.src.channels
    }
    fn seek(&mut self, sample: i64) -> Result<(), Error> {
        self.pos = sample;
        Ok(())
    }
    fn position(&self) -> i64 {
        self.pos
    }
    fn read(&mut self, out: &mut [f32]) -> Result<(), Error> {
        let ch = self.src.channels;
        let frames = (self.src.samples.len() / ch) as i64;
        for (i, frame) in out.chunks_exact_mut(ch).enumerate() {
            let at = self.pos + i as i64;
            if (0..frames).contains(&at) {
                let a = at as usize * ch;
                frame.copy_from_slice(&self.src.samples[a..a + ch]);
            } else {
                frame.fill(0.0);
            }
        }
        self.pos += (out.len() / ch) as i64;
        Ok(())
    }
    fn layout(&self) -> SourceLayout {
        self.src.layout.unwrap_or(SourceLayout { mask: 0 })
    }
}

impl SourceProvider for MemoryProvider {
    fn open(&self, media: &Media, _stream: Option<usize>, rate: u32) -> Result<Option<Box<dyn SourceReader>>, Error> {
        let Some(src) = self.sources.get(&*media.id) else { return Ok(None) };
        if src.rate != rate {
            return Err(Error::Source(format!(
                "in-memory source {} is at {} Hz, the mix at {rate} Hz",
                media.id, src.rate
            )));
        }
        let Some(layout) = src.layout else {
            return Err(Error::Source(format!(
                "in-memory source {} has {} channels and no layout naming its speakers",
                media.id, src.channels
            )));
        };
        layout.fold()?;
        Ok(Some(Box::new(MemoryReader { src: src.clone(), pos: 0 })))
    }
}

/// How long sound that is made while it is heard waits to be told which file it plays. (The ring a device
/// plays from holds more.)
#[cfg(feature = "media")]
const LIVE_WAIT: std::time::Duration = std::time::Duration::from_millis(50);

/// How much of a nested sequence's mix is run before where it is read from, seconds.
pub(crate) const NESTED_PREROLL: f64 = 0.25;

/// Maps a media item to its file (`None`: offline).
pub type Resolver = Box<dyn Fn(&Media) -> Option<std::path::PathBuf> + Send + Sync>;

/// Decodes media files through `splice-media`.
#[cfg(feature = "media")]
pub struct MediaProvider {
    /// Maps a media item to a file path (`None`: offline).
    resolve: Resolver,
    /// Per path, the picture's first frame (the source's time 0) when it has one.
    origins: Mutex<HashMap<std::path::PathBuf, Option<splice_media::Timestamp>>>,
    /// Where separated sound is kept.
    parts: Option<crate::parts::Store>,
    live: bool,
    /// The media whose files were looked at ahead.
    ahead: Mutex<std::collections::HashSet<splice_model::MediaId>>,
}

#[cfg(feature = "media")]
impl MediaProvider {
    /// `resolve` maps a media item to its file (from `src`, `path` or a project's media root).
    pub fn new(resolve: impl Fn(&Media) -> Option<std::path::PathBuf> + Send + Sync + 'static) -> MediaProvider {
        MediaProvider {
            resolve: Box::new(resolve),
            origins: Mutex::new(HashMap::new()),
            parts: None,
            live: false,
            ahead: Mutex::default(),
        }
    }

    /// Clips whose sound is separated are heard from the parts in `store` (without it they are heard as
    /// they are).
    pub fn with_parts(mut self, store: crate::parts::Store) -> MediaProvider {
        self.parts = Some(store);
        self
    }

    /// For sound that is made while it is heard: which file it is that a clip plays is found out beside it.
    /// (That can read a megabyte from 64 places.) Until it is known the clip is heard as it is.
    pub fn live(self) -> MediaProvider {
        MediaProvider { live: true, ..self }
    }

    /// The first video frame's time, the origin a picture source's source times count from
    /// (`None` for sound files: their audio stream's own start).
    fn origin(&self, path: &std::path::Path) -> Option<splice_media::Timestamp> {
        if let Some(o) = self.origins.lock().ok().and_then(|m| m.get(path).copied()) {
            return o;
        }
        let origin = splice_media::known_start(path).or_else(|| {
            let options = splice_media::VideoOptions { hw: splice_media::HwPreference::Software, ..Default::default() };
            splice_media::VideoDecoder::open(path, &options).ok().map(|d| d.info().start)
        });
        if let Ok(mut m) = self.origins.lock() {
            m.insert(path.to_path_buf(), origin);
        }
        origin
    }
}

#[cfg(feature = "media")]
struct MediaReader {
    reader: splice_media::AudioReader,
    layout: SourceLayout,
}

/// The speakers of a file's sound: its channel mask when that names exactly as many speakers as the
/// decoder has channels, else FFmpeg's default layout for the count, else an error.
#[cfg(feature = "media")]
fn layout_of(info: &splice_media::AudioInfo, path: &std::path::Path) -> Result<SourceLayout, Error> {
    let (mask, channels) = (info.speakers, info.channels.max(1) as usize);
    if mask != 0 && mask.count_ones() as usize == channels {
        return Ok(SourceLayout { mask });
    }
    if channels == 1 || channels == 2 {
        return Ok(SourceLayout::default_for(channels).expect("mono and stereo have defaults"));
    }
    let default = ffmpeg_next::ChannelLayout::default(channels as i32).bits();
    if default != 0 && default.count_ones() as usize == channels {
        return Ok(SourceLayout { mask: default });
    }
    Err(Error::Source(format!("{}: {channels} channels whose speakers are not known", path.display())))
}

#[cfg(feature = "media")]
impl SourceReader for MediaReader {
    fn channels(&self) -> usize {
        self.reader.channels().max(1) as usize
    }
    fn seek(&mut self, sample: i64) -> Result<(), Error> {
        self.reader.seek(sample).map_err(|e| Error::Source(e.to_string()))
    }
    fn position(&self) -> i64 {
        self.reader.position()
    }
    fn read(&mut self, out: &mut [f32]) -> Result<(), Error> {
        self.reader.read(out).map(|_| ()).map_err(|e| Error::Source(e.to_string()))
    }
    fn layout(&self) -> SourceLayout {
        self.layout
    }
}

#[cfg(feature = "media")]
impl SourceProvider for MediaProvider {
    fn open(&self, media: &Media, stream: Option<usize>, rate: u32) -> Result<Option<Box<dyn SourceReader>>, Error> {
        let Some(path) = (self.resolve)(media) else {
            return Err(Error::Source(format!("Media {} is offline. Relink it to its original file.", media.name)));
        };
        if stream.is_some_and(|s| s > 0) {
            // splice-media opens the default stream only (see the crate README's limits).
            log::warn!(
                "{}: audio stream {stream:?} requested; playing the default stream",
                splice_media::redact::Redacted::name(&media.name)
            );
        }
        let origin = if media.kind == splice_model::schema::MediaKind::Video { self.origin(&path) } else { None };
        match splice_media::AudioReader::open(&path, origin, rate) {
            Ok(reader) => {
                let layout = layout_of(reader.info(), &path)?;
                layout.fold().map_err(|e| Error::Source(format!("{}: {e}", media.name)))?;
                Ok(Some(Box::new(MediaReader { reader, layout })))
            }
            Err(splice_media::Error::NoAudio) => Ok(None),
            Err(e) => Err(Error::Source(format!("{}: {e}", media.name))),
        }
    }

    fn open_parts(
        &self,
        media: &Media,
        _stream: Option<usize>,
        into: SeparateInto,
        channels: usize,
        rate: u32,
    ) -> Result<Option<Box<dyn SourceReader>>, Error> {
        let Some((store, path)) = self.parts.as_ref().zip((self.resolve)(media)) else { return Ok(None) };
        // (Also when none are there yet: they are heard as soon as they are.)
        let picture = media.kind == splice_model::schema::MediaKind::Video;
        let kept = if self.live {
            let (tell, told) = std::sync::mpsc::channel();
            let store = store.clone();
            let look = move || store.of_file(&path, picture, into).map(|kept| tell.send(kept));
            std::thread::Builder::new().name("splice-parts-of".into()).spawn(look)?;
            crate::parts::Which::Soon(told, LIVE_WAIT)
        } else {
            crate::parts::Which::Known(store.of_file(&path, picture, into)?)
        };
        crate::parts::open(kept, crate::parts::grid(into), channels, rate).map(Some)
    }

    fn coming(&self, plan: &crate::plan::Plan) {
        if !self.live || self.parts.is_none() {
            return;
        }
        let Ok(mut ahead) = self.ahead.lock() else { return };
        let of = plan.events.iter().filter(|e| e.separate.is_some() && e.media.nested_project.is_none());
        let new = of.filter(|e| ahead.insert(e.media.id.clone()));
        let files: Vec<_> = new.filter_map(|e| (self.resolve)(&e.media)).collect();
        if !files.is_empty() {
            let look = move || files.iter().for_each(|f| drop(splice_models::Content::known(f)));
            let _ = std::thread::Builder::new().name("splice-parts-ahead".into()).spawn(look);
        }
    }
}

/// Adds nested sequences to a provider: a media item with a nested project plays that
/// sequence's own mix (stereo, its tracks and master effects; no limiter), rendered as it is read.
pub struct WithNested {
    inner: Arc<dyn SourceProvider>,
    /// A nested sequence's missing or unreadable source fails the read (exports), as one at the
    /// top level does; otherwise it is silenced and reported through `take_warnings`.
    strict: bool,
}

impl WithNested {
    pub fn new(inner: Arc<dyn SourceProvider>, strict: bool) -> WithNested {
        WithNested { inner, strict }
    }
}

struct NestedReader {
    mixer: crate::mixer::Mixer,
    pos: i64,
    planar: Vec<Vec<f32>>,
}

impl SourceReader for NestedReader {
    fn channels(&self) -> usize {
        2
    }
    fn seek(&mut self, sample: i64) -> Result<(), Error> {
        self.pos = sample;
        Ok(())
    }
    fn position(&self) -> i64 {
        self.pos
    }
    fn layout(&self) -> SourceLayout {
        SourceLayout::STEREO
    }
    fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.mixer.warnings)
    }
    fn read(&mut self, out: &mut [f32]) -> Result<(), Error> {
        let frames = out.len() / 2;
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(self.planar[0].len());
            self.mixer.render(self.pos, &mut self.planar, n)?;
            for i in 0..n {
                out[(done + i) * 2] = self.planar[0][i];
                out[(done + i) * 2 + 1] = self.planar[1][i];
            }
            self.pos += n as i64;
            done += n;
        }
        Ok(())
    }
}

impl SourceProvider for WithNested {
    fn open(&self, media: &Media, stream: Option<usize>, rate: u32) -> Result<Option<Box<dyn SourceReader>>, Error> {
        let Some(nested) = &media.nested_project else { return self.inner.open(media, stream, rate) };
        let plan = crate::plan::Plan::new(nested, &Default::default())?;
        let opts = crate::mixer::MixerOptions {
            rate,
            preroll: (f64::from(rate) * NESTED_PREROLL) as usize,
            strict: self.strict,
            ..Default::default()
        };
        let provider: Arc<dyn SourceProvider> = Arc::new(WithNested { inner: self.inner.clone(), strict: self.strict });
        let mixer = crate::mixer::Mixer::new(Arc::new(plan), provider, opts);
        Ok(Some(Box::new(NestedReader { mixer, pos: 0, planar: vec![vec![0.0; crate::mixer::BLOCK]; 2] })))
    }

    /// (A nested sequence's own clips are separated, each in its mix; not the sequence.)
    fn open_parts(
        &self,
        media: &Media,
        stream: Option<usize>,
        into: SeparateInto,
        channels: usize,
        rate: u32,
    ) -> Result<Option<Box<dyn SourceReader>>, Error> {
        if media.nested_project.is_some() {
            return Ok(None);
        }
        self.inner.open_parts(media, stream, into, channels, rate)
    }
}
