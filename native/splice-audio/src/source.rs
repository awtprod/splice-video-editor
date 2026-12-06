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

use crate::Error;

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
}

/// Opens [`SourceReader`]s for media items.
pub trait SourceProvider: Send + Sync {
    /// A reader of `media`'s sound at `rate` (stream `stream`, or the default one). `Ok(None)`
    /// when the media has no sound.
    fn open(&self, media: &Media, stream: Option<usize>, rate: u32) -> Result<Option<Box<dyn SourceReader>>, Error>;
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
    /// Interleaved.
    pub samples: Vec<f32>,
}

impl MemoryProvider {
    pub fn new() -> MemoryProvider {
        MemoryProvider::default()
    }

    /// Adds interleaved `samples` for media `id`.
    pub fn insert(&mut self, id: &str, rate: u32, channels: usize, samples: Vec<f32>) {
        self.sources.insert(id.to_string(), Arc::new(MemorySource { rate, channels, samples }));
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
        Ok(Some(Box::new(MemoryReader { src: src.clone(), pos: 0 })))
    }
}

/// Maps a media item to its file (`None`: offline).
pub type Resolver = Box<dyn Fn(&Media) -> Option<std::path::PathBuf> + Send + Sync>;

/// Decodes media files through `splice-media`.
#[cfg(feature = "media")]
pub struct MediaProvider {
    /// Maps a media item to a file path (`None`: offline).
    resolve: Resolver,
    /// Per path, the picture's first frame (the source's time 0) when it has one.
    origins: Mutex<HashMap<std::path::PathBuf, Option<splice_media::Timestamp>>>,
}

#[cfg(feature = "media")]
impl MediaProvider {
    /// `resolve` maps a media item to its file (from `src`, `path` or a project's media root).
    pub fn new(resolve: impl Fn(&Media) -> Option<std::path::PathBuf> + Send + Sync + 'static) -> MediaProvider {
        MediaProvider { resolve: Box::new(resolve), origins: Mutex::new(HashMap::new()) }
    }

    /// The first video frame's time, the origin a picture source's source times count from
    /// (`None` for sound files: their audio stream's own start).
    fn origin(&self, path: &std::path::Path) -> Option<splice_media::Timestamp> {
        if let Some(o) = self.origins.lock().ok().and_then(|m| m.get(path).copied()) {
            return o;
        }
        let options = splice_media::VideoOptions { hw: splice_media::HwPreference::Software, ..Default::default() };
        let origin = splice_media::VideoDecoder::open(path, &options).ok().map(|d| d.info().start);
        if let Ok(mut m) = self.origins.lock() {
            m.insert(path.to_path_buf(), origin);
        }
        origin
    }
}

#[cfg(feature = "media")]
struct MediaReader {
    reader: splice_media::AudioReader,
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
}

#[cfg(feature = "media")]
impl SourceProvider for MediaProvider {
    fn open(&self, media: &Media, stream: Option<usize>, rate: u32) -> Result<Option<Box<dyn SourceReader>>, Error> {
        let Some(path) = (self.resolve)(media) else {
            return Err(Error::Source(format!("Media {} is offline", media.name)));
        };
        if stream.is_some_and(|s| s > 0) {
            // splice-media opens the default stream only (see the crate README's limits).
            log::warn!("{}: audio stream {stream:?} requested; playing the default stream", media.name);
        }
        let origin = if media.kind == splice_model::schema::MediaKind::Video { self.origin(&path) } else { None };
        match splice_media::AudioReader::open(&path, origin, rate) {
            Ok(reader) => Ok(Some(Box::new(MediaReader { reader }))),
            Err(splice_media::Error::NoAudio) => Ok(None),
            Err(e) => Err(Error::Source(format!("{}: {e}", media.name))),
        }
    }
}

/// Adds nested sequences to a provider: a media item with a nested project plays that
/// sequence's own mix (stereo, its tracks and master effects; no limiter), rendered as it is read.
pub struct WithNested {
    inner: Arc<dyn SourceProvider>,
}

impl WithNested {
    pub fn new(inner: Arc<dyn SourceProvider>) -> WithNested {
        WithNested { inner }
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
        let opts = crate::mixer::MixerOptions { rate, preroll: rate as usize / 4, ..Default::default() };
        let provider: Arc<dyn SourceProvider> = Arc::new(WithNested { inner: self.inner.clone() });
        let mixer = crate::mixer::Mixer::new(Arc::new(plan), provider, opts);
        Ok(Some(Box::new(NestedReader { mixer, pos: 0, planar: vec![vec![0.0; crate::mixer::BLOCK]; 2] })))
    }
}
