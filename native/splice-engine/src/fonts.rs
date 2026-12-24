//! The fonts titles are drawn in: the two bundled families (DM Sans and IBM Plex Mono, SIL Open
//! Font Licence, in `assets/fonts`), always first and always there, and every font installed on
//! the computer.
//!
//! Reading the computer's fonts takes a moment, so it happens once, on a thread of its own
//! ([`Fonts::start`]). Only each file's tables of names, style and characters are read then, not
//! its outlines. A font file is read whole when a title first uses it, and the least recently
//! used ones are let go of past [`FONT_BYTES`]. A file that cannot be read, or that the parser
//! gives up on, is left out of the list; one damaged since is drawn in the fallback, DM Sans.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use harfrust::{ShaperData, ShaperInstance};
use skrifa::raw::types::Tag;
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};

static DM_SANS: &[u8] = include_bytes!("../../../assets/fonts/dm-sans.ttf");
static PLEX_MONO: &[u8] = include_bytes!("../../../assets/fonts/plex-mono.ttf");

/// The bundled families, the fallback first.
pub const BUNDLED: [&str; 2] = ["DM Sans", "IBM Plex Mono"];
/// Font files kept in memory, together.
pub const FONT_BYTES: usize = 192 << 20;
/// The largest font file read (the largest emoji fonts are near 200 MB).
const MAX_FILE: u64 = 256 << 20;
/// The largest names, style or characters table read while listing.
const MAX_TABLE: u32 = 8 << 20;
/// Files looked at, faces in one collection, faces listed, folders deep.
const MAX_FILES: usize = 20_000;
const MAX_IN_COLLECTION: u32 = 64;
const MAX_FACES: usize = 20_000;
const MAX_DEPTH: usize = 8;
/// Runs of characters remembered per face.
const MAX_RANGES: usize = 40_000;

/// A weight and slant of a family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FaceStyle {
    /// 1 to 1000 (400 regular, 700 bold).
    pub weight: u16,
    pub italic: bool,
}

impl FaceStyle {
    pub const REGULAR: FaceStyle = FaceStyle { weight: 400, italic: false };

    /// "Bold Italic", say (CSS's names for the weights; the number between them).
    pub fn name(self) -> String {
        const NAMES: [&str; 9] =
            ["Thin", "ExtraLight", "Light", "Regular", "Medium", "SemiBold", "Bold", "ExtraBold", "Black"];
        let weight = match (self.weight / 100, self.weight % 100) {
            (n @ 1..=9, 0) => NAMES[usize::from(n) - 1].to_string(),
            (10, 0) => "ExtraBlack".into(),
            _ => format!("Weight {}", self.weight),
        };
        match (self.italic, weight.as_str()) {
            (true, "Regular") => "Italic".into(),
            (true, w) => format!("{w} Italic"),
            (false, w) => w.into(),
        }
    }
}

/// A font family and the styles it has here.
#[derive(Clone, Debug, PartialEq)]
pub struct Family {
    pub name: String,
    /// Lightest first, upright before italic.
    pub styles: Vec<FaceStyle>,
    pub bundled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Source {
    Bundled(usize),
    File(PathBuf),
}

/// One face of one file.
#[derive(Clone, Debug)]
struct Face {
    family: String,
    /// Other names it goes by (its legacy family name, its full name), in lower case.
    aliases: Vec<String>,
    source: Source,
    index: u32,
    weight: u16,
    /// A variable font's range of weights.
    weights: Option<(u16, u16)>,
    italic: bool,
    /// A variable font's axis that slants it, and its value there.
    slant: Option<(Tag, f32)>,
    /// The characters it has, as sorted ranges (shared by faces that share a table).
    chars: Arc<Vec<(u32, u32)>>,
    /// It has colour glyphs (an emoji font).
    colour: bool,
}

impl Face {
    fn has(&self, c: char) -> bool {
        let c = c as u32;
        let i = self.chars.partition_point(|r| r.1 < c);
        self.chars.get(i).is_some_and(|r| r.0 <= c)
    }

    fn weight_for(&self, weight: u16) -> u16 {
        match self.weights {
            Some((lo, hi)) => weight.clamp(lo, hi),
            None => self.weight,
        }
    }

    fn can_slant(&self) -> bool {
        self.italic || self.slant.is_some()
    }

    /// How far it is from a style: the slant first, then the weight.
    fn distance(&self, want: FaceStyle) -> u32 {
        let slant = if want.italic { !self.can_slant() } else { self.italic };
        u32::from(slant) * 10_000 + u32::from(self.weight_for(want.weight).abs_diff(want.weight))
    }
}

/// A face read and ready to shape and draw with, at one weight and slant.
pub struct LoadedFont {
    data: Data,
    index: u32,
    pub(crate) shaper: ShaperData,
    pub(crate) instance: ShaperInstance,
    /// Which face of the library it is.
    pub(crate) face: usize,
    /// It has colour glyphs.
    pub(crate) colour: bool,
}

#[derive(Clone)]
enum Data {
    Bundled(&'static [u8]),
    File(Arc<Vec<u8>>),
}

impl Data {
    fn bytes(&self) -> &[u8] {
        match self {
            Data::Bundled(b) => b,
            Data::File(b) => b,
        }
    }
}

impl LoadedFont {
    /// The parsed face.
    pub(crate) fn font(&self) -> FontRef<'_> {
        FontRef::from_index(self.data.bytes(), self.index).expect("parsed when it was loaded")
    }

    pub(crate) fn units_per_em(&self) -> f32 {
        let m = self.font().metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
        f32::from(m.units_per_em.max(1))
    }

    fn bytes(&self) -> usize {
        match &self.data {
            Data::Bundled(_) => 0,
            Data::File(b) => b.len(),
        }
    }
}

/// What a title asked for and what it gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pick {
    pub face: usize,
    pub style: FaceStyle,
    /// The family is here.
    pub family: bool,
}

/// The faces found, the bundled ones first.
pub struct Library {
    faces: Vec<Face>,
    families: Vec<Family>,
    /// Loaded fonts, least recently used first.
    loaded: Mutex<Vec<(usize, FaceStyle, Arc<LoadedFont>)>>,
}

impl std::fmt::Debug for Library {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Library").field("faces", &self.faces.len()).field("families", &self.families.len()).finish()
    }
}

/// The families to look in first for a character the title's font lacks: a clear sans of each
/// platform. For Chinese characters, whose shapes differ by language, the text's own language
/// ([`Han`]) decides.
const PREFERRED: [&str; 12] = [
    "dm sans",
    "noto sans",
    "segoe ui",
    "sf pro",
    "helvetica neue",
    "arial",
    "liberation sans",
    "nirmala ui",
    "kohinoor",
    "geeza pro",
    "leelawadee ui",
    "dejavu sans",
];

/// The language whose shapes a line's Chinese characters take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Han {
    #[default]
    Chinese,
    Japanese,
    Korean,
}

impl Han {
    /// Kana says Japanese, Hangul Korean.
    pub fn of(text: &str) -> Han {
        for c in text.chars() {
            match c as u32 {
                0x3040..=0x30ff | 0x31f0..=0x31ff | 0xff66..=0xff9f => return Han::Japanese,
                0x1100..=0x11ff | 0x3130..=0x318f | 0xac00..=0xd7ff => return Han::Korean,
                _ => {}
            }
        }
        Han::Chinese
    }

    fn families(self) -> &'static [&'static str] {
        match self {
            Han::Chinese => {
                &["noto sans cjk sc", "noto sans sc", "source han sans sc", "microsoft yahei", "pingfang sc"]
            }
            Han::Japanese => {
                &["noto sans cjk jp", "noto sans jp", "source han sans", "yu gothic", "hiragino", "meiryo"]
            }
            Han::Korean => {
                &["noto sans cjk kr", "noto sans kr", "source han sans kr", "malgun gothic", "apple sd gothic"]
            }
        }
    }
}

impl Library {
    /// The bundled faces only.
    fn bundled() -> Library {
        Library::of(Vec::new())
    }

    fn of(found: Vec<Face>) -> Library {
        let mut faces = Vec::new();
        for (i, data) in [DM_SANS, PLEX_MONO].into_iter().enumerate() {
            let mut face = read_faces(&mut std::io::Cursor::new(data), Source::Bundled(i)).remove(0);
            face.family = BUNDLED[i].into();
            faces.push(face);
        }
        // An installed copy of a bundled family would only shadow it.
        faces.extend(found.into_iter().filter(|f| !BUNDLED.contains(&f.family.as_str())));
        let mut families: Vec<Family> = Vec::new();
        let mut at: HashMap<&str, usize> = HashMap::new();
        for f in &faces {
            let i = *at.entry(&f.family).or_insert_with(|| {
                families.push(Family {
                    name: f.family.clone(),
                    styles: Vec::new(),
                    bundled: matches!(f.source, Source::Bundled(_)),
                });
                families.len() - 1
            });
            let weights: Vec<u16> = match f.weights {
                Some((lo, hi)) => (1..=9).map(|n| n * 100).filter(|w| (lo..=hi).contains(w)).collect(),
                None => vec![f.weight],
            };
            for weight in weights {
                if !f.italic {
                    families[i].styles.push(FaceStyle { weight, italic: false });
                }
                if f.can_slant() {
                    families[i].styles.push(FaceStyle { weight, italic: true });
                }
            }
        }
        for f in &mut families {
            f.styles.sort_unstable();
            f.styles.dedup();
        }
        families.sort_by_key(|f| (!f.bundled, f.name.to_lowercase()));
        Library { faces, families, loaded: Mutex::default() }
    }

    /// Every family: the bundled ones, then the computer's by name.
    pub fn families(&self) -> &[Family] {
        &self.families
    }

    /// The family of that name (in any letter case, or by a face's other names).
    pub fn family(&self, name: &str) -> Option<&Family> {
        let face = self.pick(name, FaceStyle::REGULAR);
        let family = &self.faces.get(face.face).filter(|_| face.family)?.family;
        self.families.iter().find(|f| f.name == *family)
    }

    /// The style a title of `family` that asks for `want` is drawn in (`None`: the family is not
    /// here).
    pub fn drawn(&self, family: &str, want: FaceStyle) -> Option<FaceStyle> {
        let pick = self.pick(family, want);
        pick.family.then_some(pick.style)
    }

    /// The face for a family and style: the nearest style the family has; DM Sans when the
    /// family is not here.
    pub(crate) fn pick(&self, family: &str, want: FaceStyle) -> Pick {
        let name = family.trim().to_lowercase();
        let nearest = |of: &dyn Fn(&Face) -> bool| {
            let faces = self.faces.iter().enumerate().filter(|(_, f)| of(f));
            faces.min_by_key(|(_, f)| f.distance(want)).map(|(i, _)| i)
        };
        let here = nearest(&|f| f.family.to_lowercase() == name).or_else(|| nearest(&|f| f.aliases.contains(&name)));
        let i = here.unwrap_or(0);
        let f = &self.faces[i];
        let italic = f.italic || (want.italic && f.slant.is_some());
        Pick { face: i, style: FaceStyle { weight: f.weight_for(want.weight), italic }, family: here.is_some() }
    }

    pub(crate) fn has(&self, face: usize, c: char) -> bool {
        self.faces[face].has(c)
    }

    /// The face to draw `cluster` (one character to a reader) with when the title's own lacks
    /// it: a colour one for an emoji if there is one, else a face near `want` in style from a
    /// family that is usual for it. `None`: no font here has it.
    pub(crate) fn fallback(&self, cluster: &str, want: FaceStyle, emoji: bool, han: Han) -> Option<Pick> {
        let needed: Vec<char> = cluster.chars().filter(|c| !ignorable(*c)).collect();
        let ideographs = needed.iter().any(|c| is_han(*c));
        let rank = |f: &Face| {
            let name = f.family.to_lowercase();
            let place = |list: &[&str]| list.iter().position(|p| name.starts_with(p)).unwrap_or(list.len());
            // The language's own families, then a sans of any CJK family, then the rest.
            let cjk = if ideographs { place(han.families()) } else { 0 };
            (f.colour != emoji, cjk, place(&PREFERRED), f.distance(want))
        };
        let faces = self.faces.iter().enumerate().filter(|(_, f)| needed.iter().all(|c| f.has(*c)));
        let (i, f) = faces.min_by_key(|(_, f)| rank(f))?;
        Some(Pick { face: i, style: FaceStyle { weight: f.weight_for(want.weight), italic: f.italic }, family: true })
    }

    /// The face read and ready (kept for the next title). An error says why it cannot be read.
    pub(crate) fn load(&self, face: usize, style: FaceStyle) -> Result<Arc<LoadedFont>, String> {
        let mut loaded = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = loaded.iter().position(|l| l.0 == face && l.1 == style) {
            let l = loaded.remove(i);
            let font = l.2.clone();
            loaded.push(l);
            return Ok(font);
        }
        let f = &self.faces[face];
        let data = match &f.source {
            Source::Bundled(i) => Data::Bundled([DM_SANS, PLEX_MONO][*i]),
            Source::File(path) => {
                // Another style of the same file shares its bytes.
                let same = loaded.iter().find(|l| self.faces[l.0].source == f.source).map(|l| l.2.data.clone());
                match same {
                    Some(d) => d,
                    None => Data::File(Arc::new(read_file(path).map_err(|e| format!("{}: {e}", path.display()))?)),
                }
            }
        };
        let font = FontRef::from_index(data.bytes(), f.index).map_err(|e| format!("{}: {e}", f.family))?;
        let mut axes = vec![(Tag::new(b"wght"), f32::from(style.weight))];
        axes.extend(f.slant.filter(|_| style.italic));
        let instance = ShaperInstance::from_variations(&font, axes);
        let shaper = ShaperData::new(&font);
        let made = Arc::new(LoadedFont { shaper, instance, index: f.index, face, colour: f.colour, data });
        loaded.push((face, style, made.clone()));
        while loaded.len() > 1 && self.held(&loaded) > FONT_BYTES {
            loaded.remove(0);
        }
        Ok(made)
    }

    /// The font files' bytes in memory, each file once.
    fn held(&self, loaded: &[(usize, FaceStyle, Arc<LoadedFont>)]) -> usize {
        let mut seen: Vec<&Source> = Vec::new();
        let mut sum = 0;
        for (face, _, font) in loaded {
            let source = &self.faces[*face].source;
            if !seen.contains(&source) {
                seen.push(source);
                sum += font.bytes();
            }
        }
        sum
    }
}

/// Characters that need no glyph of their own (joiners, variation selectors, marks of direction).
pub(crate) fn ignorable(c: char) -> bool {
    matches!(c as u32, 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x2069 | 0xfe00..=0xfe0f | 0xfeff | 0xad
        | 0xe0000..=0xe0fff)
}

fn is_han(c: char) -> bool {
    matches!(c as u32, 0x2e80..=0x2fdf | 0x3000..=0x303f | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff
        | 0x20000..=0x3ffff)
}

/// A set of fonts being read, or read.
pub struct Fonts {
    dirs: Vec<PathBuf>,
    state: Mutex<State>,
    done: Condvar,
}

enum State {
    Unread,
    Reading,
    Read(Arc<Library>),
}

impl Fonts {
    /// The fonts under `dirs`, and the bundled ones. Nothing is read before [`Fonts::start`] or
    /// [`Fonts::wait`].
    pub fn under(dirs: Vec<PathBuf>) -> Arc<Fonts> {
        Arc::new(Fonts { dirs, state: Mutex::new(State::Unread), done: Condvar::new() })
    }

    /// Reads them on a thread of its own, once.
    pub fn start(self: &Arc<Self>) {
        let mut state = self.lock();
        if !matches!(*state, State::Unread) {
            return;
        }
        *state = State::Reading;
        drop(state);
        let fonts = self.clone();
        let spawned = std::thread::Builder::new().name("splice-fonts".into()).spawn(move || {
            let t = Instant::now();
            // (A panic outside one file's own guard must not leave a title waiting for ever.)
            let library =
                std::panic::catch_unwind(|| Library::of(scan(&fonts.dirs))).unwrap_or_else(|_| Library::bundled());
            log::info!(
                "{} font families ({} faces) in {:.0} ms",
                library.families.len(),
                library.faces.len(),
                t.elapsed().as_secs_f64() * 1e3
            );
            fonts.finish(library);
        });
        if let Err(e) = spawned {
            log::warn!("the computer's fonts cannot be read ({e}): titles have the bundled ones");
            self.finish(Library::bundled());
        }
    }

    fn finish(&self, library: Library) {
        *self.lock() = State::Read(Arc::new(library));
        self.done.notify_all();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The fonts if they have been read (never waits: for an interface).
    pub fn ready(&self) -> Option<Arc<Library>> {
        match &*self.lock() {
            State::Read(l) => Some(l.clone()),
            _ => None,
        }
    }

    /// The fonts, read now if need be, waiting at most `limit` (a font folder on a drive that
    /// does not answer). `None`: still being read.
    pub fn wait(self: &Arc<Self>, limit: Duration) -> Option<Arc<Library>> {
        self.start();
        let until = Instant::now() + limit;
        let mut state = self.lock();
        loop {
            if let State::Read(l) = &*state {
                return Some(l.clone());
            }
            let left = until.checked_duration_since(Instant::now())?;
            state = self.done.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// The bundled faces, which need no reading.
pub(crate) fn bundled() -> Arc<Library> {
    static ONE: OnceLock<Arc<Library>> = OnceLock::new();
    ONE.get_or_init(|| Arc::new(Library::bundled())).clone()
}

fn current() -> &'static RwLock<Arc<Fonts>> {
    static ONE: OnceLock<RwLock<Arc<Fonts>>> = OnceLock::new();
    ONE.get_or_init(|| RwLock::new(Fonts::under(computer_dirs())))
}

/// The fonts titles are drawn in: the computer's, unless [`use_fonts`] gave others.
pub fn fonts() -> Arc<Fonts> {
    current().read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Draws titles in other fonts from now on (tests, a host with fonts of its own). Pictures an
/// engine has already made stay until [`crate::Engine::release`].
pub fn use_fonts(fonts: Arc<Fonts>) {
    *current().write().unwrap_or_else(|e| e.into_inner()) = fonts;
}

/// Where this computer keeps fonts. `SPLICE_FONT_DIRS` (a path list) names other places instead.
fn computer_dirs() -> Vec<PathBuf> {
    if let Some(d) = std::env::var_os("SPLICE_FONT_DIRS") {
        return std::env::split_paths(&d).filter(|d| !d.as_os_str().is_empty()).collect();
    }
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut dirs = Vec::new();
    if cfg!(windows) {
        dirs.push(var("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()).join("Fonts"));
        dirs.extend(var("LOCALAPPDATA").map(|d| d.join("Microsoft").join("Windows").join("Fonts")));
    } else if cfg!(target_os = "macos") {
        dirs.extend(["/System/Library/Fonts", "/Library/Fonts"].map(PathBuf::from));
        dirs.extend(var("HOME").map(|d| d.join("Library/Fonts")));
    } else {
        let shared = var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        dirs.extend(std::env::split_paths(&shared).filter(|d| d.is_absolute()).map(|d| d.join("fonts")));
        let home = var("HOME");
        dirs.extend(var("XDG_DATA_HOME").or(home.as_ref().map(|h| h.join(".local/share"))).map(|d| d.join("fonts")));
        dirs.extend(home.map(|h| h.join(".fonts")));
    }
    dirs
}

/// Every face of every font file under `dirs`, in the files' order.
fn scan(dirs: &[PathBuf]) -> Vec<Face> {
    let mut files = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut looked = 0;
    for d in dirs {
        font_files(d, 0, &mut looked, &mut seen, &mut files);
    }
    files.sort();
    let mut faces = Vec::new();
    for path in files {
        // A file the parser gives up on is one font less, not all of them.
        let read = splice_render::catch_panic(|| {
            let mut f = std::fs::File::open(&path).map_err(|e| splice_render::Error::Unsupported(e.to_string()))?;
            Ok(read_faces(&mut f, Source::File(path.clone())))
        });
        match read {
            Ok(found) => faces.extend(found),
            Err(e) => log::warn!("{}: not a font Splice can use: {e}", splice_media::redact::Redacted(&path)),
        }
        if faces.len() > MAX_FACES {
            log::warn!("more than {MAX_FACES} faces: the rest are not listed");
            faces.truncate(MAX_FACES);
            break;
        }
    }
    faces
}

fn font_files(
    dir: &Path,
    depth: usize,
    looked: &mut usize,
    seen: &mut std::collections::HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    // Each folder once, whatever links lead to it.
    if depth > MAX_DEPTH || !std::fs::canonicalize(dir).is_ok_and(|d| seen.insert(d)) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        *looked += 1;
        if *looked > MAX_FILES {
            return;
        }
        let path = e.path();
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.is_dir() {
            font_files(&path, depth + 1, looked, seen, out);
        } else if meta.is_file()
            && meta.len() <= MAX_FILE
            && path.extension().is_some_and(|x| ["ttf", "otf", "ttc", "otc"].iter().any(|k| x.eq_ignore_ascii_case(k)))
        {
            out.push(path);
        }
    }
}

fn read_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    if f.metadata()?.len() > MAX_FILE {
        return Err(std::io::Error::other("the font file is too large"));
    }
    let mut bytes = Vec::new();
    f.by_ref().take(MAX_FILE).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The faces of a font file, from the few tables that describe them (nothing for a file that is
/// not a font).
fn read_faces<R: Read + Seek>(file: &mut R, source: Source) -> Vec<Face> {
    let mut at = |pos: u64, n: usize| -> Option<Vec<u8>> {
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut b = vec![0; n];
        file.read_exact(&mut b).ok()?;
        Some(b)
    };
    let be32 = |b: &[u8], i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let Some(head) = at(0, 12) else { return Vec::new() };
    let starts: Vec<u32> = if &head[..4] == b"ttcf" {
        let n = be32(&head, 8).min(MAX_IN_COLLECTION) as usize;
        let Some(b) = at(12, n * 4) else { return Vec::new() };
        (0..n).map(|i| be32(&b, i * 4)).collect()
    } else {
        vec![0]
    };
    let mut faces = Vec::new();
    // Characters by where their table is: a collection's faces mostly share one.
    let mut characters: HashMap<u32, Arc<Vec<(u32, u32)>>> = HashMap::new();
    for (index, start) in starts.into_iter().enumerate() {
        let Some(head) = at(u64::from(start), 12) else { continue };
        let n = usize::from(u16::from_be_bytes([head[4], head[5]]));
        let Some(records) = at(u64::from(start) + 12, n * 16) else { continue };
        // A small font of the wanted tables only, for the parser to read.
        let mut kept: Vec<([u8; 4], Vec<u8>)> = Vec::new();
        let (mut colour, mut cmap) = (false, 0);
        for r in records.as_chunks::<16>().0 {
            let tag = [r[0], r[1], r[2], r[3]];
            colour |= [b"COLR", b"CBDT", b"sbix"].contains(&&tag);
            if ![b"name", b"OS/2", b"head", b"post", b"fvar", b"cmap"].contains(&&tag) {
                continue;
            }
            let (offset, mut len) = (be32(r, 8), be32(r, 12));
            if &tag == b"post" {
                // Its header only (the slant); the glyph names after it can be large.
                len = len.min(32);
            }
            if len > MAX_TABLE {
                continue;
            }
            if let Some(bytes) = at(u64::from(offset), len as usize) {
                if &tag == b"cmap" {
                    cmap = offset;
                }
                kept.push((tag, bytes));
            }
        }
        let small = small_font(&mut kept);
        let Ok(font) = FontRef::new(&small) else { continue };
        let chars = characters.entry(cmap).or_insert_with(|| Arc::new(ranges(&font))).clone();
        if let Some(f) = describe(&font, source.clone(), index as u32, chars, colour) {
            faces.push(f);
        }
    }
    faces
}

/// A font file of just these tables.
fn small_font(tables: &mut [([u8; 4], Vec<u8>)]) -> Vec<u8> {
    tables.sort_by_key(|t| t.0);
    let mut out = vec![0, 1, 0, 0];
    out.extend((tables.len() as u16).to_be_bytes());
    out.extend([0; 6]);
    let mut offset = 12 + 16 * tables.len() as u32;
    for (tag, bytes) in tables.iter() {
        out.extend(tag);
        out.extend([0; 4]);
        out.extend(offset.to_be_bytes());
        out.extend((bytes.len() as u32).to_be_bytes());
        offset += (bytes.len() as u32).next_multiple_of(4);
    }
    for (_, bytes) in tables.iter() {
        out.extend(bytes);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

/// The characters a font maps, as sorted ranges.
fn ranges(font: &FontRef<'_>) -> Vec<(u32, u32)> {
    let mut chars: Vec<u32> = font.charmap().mappings().map(|m| m.0).take(0x11_0000).collect();
    chars.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::new();
    for c in chars {
        let full = out.len() >= MAX_RANGES;
        match out.last_mut() {
            Some(r) if c <= r.1.saturating_add(1) => r.1 = r.1.max(c),
            _ if full => break,
            _ => out.push((c, c)),
        }
    }
    out.shrink_to_fit();
    out
}

/// A name from a font, tidied and bounded.
fn name(font: &FontRef<'_>, id: StringId) -> Option<String> {
    let s: String =
        font.localized_strings(id).english_or_first()?.chars().filter(|c| !c.is_control()).take(100).collect();
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

fn describe(font: &FontRef<'_>, source: Source, index: u32, chars: Arc<Vec<(u32, u32)>>, colour: bool) -> Option<Face> {
    let legacy = name(font, StringId::FAMILY_NAME);
    let mut family = name(font, StringId::TYPOGRAPHIC_FAMILY_NAME).or_else(|| legacy.clone())?;
    // The system's own hidden faces, and the ones that have a box for everything.
    let lower = family.to_lowercase();
    if family.starts_with(['.', '@']) || lower.contains("lastresort") || lower.contains("adobe blank") {
        return None;
    }
    let a = font.attributes();
    // A condensed or wide cut is a family of its own, whatever its family calls itself.
    let width = match a.stretch.percentage() {
        p if p < 70.0 => Some("ExtraCondensed"),
        p if p < 95.0 => Some("Condensed"),
        p if p > 105.0 => Some("Expanded"),
        _ => None,
    };
    if let Some(w) = width
        && !["condensed", "narrow", "compressed", "expanded", "extended", "wide"].iter().any(|k| lower.contains(k))
    {
        family = format!("{family} {w}");
    }
    // (Some old fonts count weights from 1 to 9.)
    let own = a.weight.value();
    let weight = if own < 10.0 { own * 100.0 } else { own }.clamp(1.0, 1000.0) as u16;
    let axes = font.axes();
    let bound = |v: f32| v.clamp(1.0, 1000.0) as u16;
    let weights =
        axes.get_by_tag(Tag::new(b"wght")).map(|x| (bound(x.min_value()), bound(x.max_value()))).filter(|w| w.0 < w.1);
    let ital = axes.get_by_tag(Tag::new(b"ital")).filter(|x| x.max_value() >= 1.0).map(|x| (x.tag(), 1.0));
    let slnt = axes.get_by_tag(Tag::new(b"slnt")).filter(|x| x.min_value() <= -5.0).map(|x| (x.tag(), x.min_value()));
    let mut aliases: Vec<String> =
        [legacy, name(font, StringId::FULL_NAME)].into_iter().flatten().map(|n| n.to_lowercase()).collect();
    aliases.retain(|n| *n != family.to_lowercase());
    aliases.dedup();
    Some(Face {
        family,
        aliases,
        source,
        index,
        weight,
        weights,
        italic: a.style != skrifa::attribute::Style::Normal,
        slant: ital.or(slnt),
        chars,
        colour,
    })
}

/// The bundled fonts and the test ones.
#[cfg(test)]
pub(crate) fn testing() -> Arc<Library> {
    Arc::new(Library::of(scan(&[Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fonts")])))
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn style(weight: u16, italic: bool) -> FaceStyle {
        FaceStyle { weight, italic }
    }

    #[test]
    fn the_nearest_style_is_picked_and_named() {
        let l = testing();
        let pick = |w, i| l.pick("splice TEST sans", style(w, i)).style;
        assert_eq!(pick(400, false), style(400, false));
        assert_eq!(pick(900, false), style(700, false), "the boldest it has");
        assert_eq!(pick(700, true), style(400, true), "slanted before bold");
        assert_eq!(l.pick("DM Sans", style(650, false)).style, style(650, false), "a variable font has every weight");
        assert!(!l.pick("Splice", FaceStyle::REGULAR).family);
        assert_eq!(l.pick("Splice", FaceStyle::REGULAR).face, 0, "DM Sans instead");
        assert_eq!(
            [style(700, true).name(), style(400, true).name(), style(450, false).name()],
            ["Bold Italic", "Italic", "Weight 450"]
        );
    }

    #[test]
    fn a_variable_font_that_slants_has_italics() {
        // DM Sans, its optical size axis made a slant from -10 to 0 degrees.
        let mut data = DM_SANS.to_vec();
        let table = data.windows(4).position(|w| w == b"fvar").expect("the axes' table") + 8;
        let fvar = u32::from_be_bytes(data[table..table + 4].try_into().unwrap()) as usize;
        let axis = fvar + data[fvar..].windows(4).position(|w| w == b"opsz").expect("the axis");
        data[axis..axis + 4].copy_from_slice(b"slnt");
        for (i, v) in [-10i32, 0, 0].into_iter().enumerate() {
            data[axis + 4 + i * 4..axis + 8 + i * 4].copy_from_slice(&(v << 16).to_be_bytes());
        }
        let mut faces = read_faces(&mut std::io::Cursor::new(&data[..]), Source::Bundled(0));
        faces[0].family = "Slanting".into();
        let l = Library::of(faces);
        assert!(l.family("slanting").unwrap().styles.contains(&style(700, true)));
        assert_eq!(l.drawn("Slanting", style(700, true)), Some(style(700, true)));
        assert_eq!(l.drawn("Slanting", style(700, false)), Some(style(700, false)));
        assert_eq!(l.drawn("DM Sans", style(700, true)), Some(style(700, false)), "this one has none");
    }

    #[test]
    fn a_title_does_not_wait_for_ever_for_fonts() {
        // Fonts that are never done being read: a folder on a drive that does not answer.
        let fonts = Fonts::under(Vec::new());
        *fonts.lock() = State::Reading;
        assert!(fonts.ready().is_none());
        assert!(fonts.wait(Duration::from_millis(1)).is_none());
        fonts.finish(Library::bundled());
        assert_eq!(fonts.wait(Duration::ZERO).unwrap().families().len(), 2);
    }

    #[test]
    fn font_files_in_memory_are_bounded() {
        let dir = splice_testmedia::scratch("fonts-bounded");
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fonts");
        for name in ["sans-regular", "sans-bold", "sans-italic", "arabic"] {
            // Padded to the size of a large CJK collection.
            let to = dir.join(format!("{name}.ttf"));
            std::fs::copy(from.join(format!("{name}.ttf")), &to).unwrap();
            std::fs::OpenOptions::new().write(true).open(&to).unwrap().set_len(80 << 20).unwrap();
        }
        let l = Library::of(scan(std::slice::from_ref(&dir)));
        assert_eq!(l.faces.len(), 6);
        for face in 2..6 {
            l.load(face, FaceStyle::REGULAR).unwrap();
        }
        let loaded = l.loaded.lock().unwrap();
        assert_eq!(loaded.iter().map(|f| f.0).collect::<Vec<_>>(), [4, 5], "the ones used last");
        assert!(l.held(&loaded) <= FONT_BYTES);
        drop(loaded);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_links_to_itself_is_read_once() {
        let dir = splice_testmedia::scratch("fonts-loop");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fonts").join("arabic.ttf"),
            dir.join("a.ttf"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&dir, dir.join("again")).unwrap();
        assert_eq!(scan(std::slice::from_ref(&dir)).len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
