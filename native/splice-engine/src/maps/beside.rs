//! What lies beside the frames of a subject's map, in the same folder: in which frames a thing was not
//! found, and what a run leaves for the next one that goes on ([`Shelf`]). It is as private and as easily
//! made again as the map, and goes with it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use splice_model::Time;
use splice_models::Error;
use splice_models::subject::shelf::{Kept, Shelf};

use super::{KEPT, Maps, crc, files, unique};

/// What the names of the files begin with.
const WAY: &str = "way-";
const PARTS: &str = "parts-";
const LOST: &str = "lost-";
const AGREED: &str = "agreed-";
/// No outline packed is longer.
const LONGEST: u64 = 1 << 20;

/// One run's shelf in the folder of a map that is there.
pub struct Beside {
    folder: PathBuf,
    /// This run's part of the names.
    own: String,
    ways: BTreeSet<Kept>,
    /// Those that this run has put there, and those it needs no more: they go once it has ended, for one that
    /// is cancelled leaves what was there.
    made: BTreeSet<Kept>,
    gone: BTreeSet<Kept>,
    parts: HashMap<Kept, Place>,
    /// The files parts are in, this run's last if it has one.
    runs: Vec<Arc<Path>>,
    writing: Option<(Arc<Path>, std::fs::File)>,
}

/// Which things in which frames of a map something is noted of.
pub struct Notes {
    path: PathBuf,
    file: Option<std::fs::File>,
}

struct Place {
    run: Arc<Path>,
    at: u64,
    long: u32,
    sum: u32,
}

/// Which: object and frame; how long it is and its checksum.
const HEAD: usize = 17;

fn failed(e: std::io::Error) -> String {
    format!("What was worked out could not be kept: {e}")
}

impl Maps {
    /// The frames in which something was not found, each with what (bit n: the clicks' object n).
    pub fn lost(&self, id: &str) -> BTreeMap<u64, u8> {
        self.noted(id, LOST)
    }

    /// Which of those the user has agreed to be drawn as they are.
    pub fn agreed(&self, id: &str) -> BTreeMap<u64, u8> {
        self.noted(id, AGREED)
    }

    /// The user agrees to what is not found in this map now.
    pub fn agree(&self, id: &str) -> Result<(), String> {
        let mut notes = Notes::new(self.folder(id).expect("an id"), AGREED);
        self.lost(id).into_iter().try_for_each(|(n, what)| notes.add(n, what))
    }

    /// What was not found in the frames of `times`, each given with a number of the caller's: that, the
    /// file's frame, and which things.
    pub fn lost_at(&self, id: &str, times: impl Iterator<Item = (i64, (Time, bool))>) -> Vec<(i64, u64, u8)> {
        let lost = self.lost(id);
        if lost.is_empty() {
            return Vec::new();
        }
        let spans = self.look(id, true, |k| k.spans()).unwrap_or_default();
        let one = |(f, t)| super::at(&spans, t).and_then(|n| Some((f, n, *lost.get(&n)?)));
        times.filter_map(one).collect()
    }

    fn noted(&self, id: &str, begin: &str) -> BTreeMap<u64, u8> {
        let mut all = BTreeMap::new();
        for f in self.folder(id).iter().flat_map(|f| files(f)).filter(|f| named(&f.file_name(), begin).is_some()) {
            let text = std::fs::read_to_string(f.path()).unwrap_or_default();
            // (A line that a crash cut off has no end, and its frame was not put there.)
            for (n, what) in text.split_inclusive('\n').filter_map(|l| l.strip_suffix('\n')?.split_once(' ')) {
                if let (Ok(n), Ok(what)) = (n.parse(), what.parse::<u8>()) {
                    *all.entry(n).or_default() |= what;
                }
            }
        }
        all
    }

    /// For whoever writes the map `id`: where something was not found.
    pub fn not_found(&self, id: &str) -> Notes {
        Notes::new(self.folder(id).expect("an id"), LOST)
    }

    /// The shelf for whoever writes the map `id`. `there`: the frames that need no parts any more.
    pub fn beside(&self, id: &str, there: &dyn Fn(u64) -> bool) -> Beside {
        let folder = self.folder(id).expect("an id");
        let mut b = Beside {
            own: unique(),
            ways: BTreeSet::new(),
            made: BTreeSet::new(),
            gone: BTreeSet::new(),
            parts: HashMap::new(),
            runs: Vec::new(),
            writing: None,
            folder,
        };
        for f in files(&b.folder) {
            if let Some(way) = way_of(&f.file_name()) {
                b.ways.insert(way);
            } else if named(&f.file_name(), PARTS).is_some() {
                let run: Arc<Path> = f.path().into();
                b.runs.push(run.clone());
                let _ = scan(&run, &mut b.parts);
            }
        }
        b.parts.retain(|k, _| matches!(k, Kept::Part { frame, .. } if !there(*frame as u64)));
        b
    }
}

fn named(name: &std::ffi::OsStr, begin: &str) -> Option<String> {
    let name = name.to_str()?.strip_suffix(KEPT)?.strip_suffix('.')?;
    name.strip_prefix(begin).map(String::from)
}

fn way_of(name: &std::ffi::OsStr) -> Option<Kept> {
    let name = named(name, WAY)?;
    let mut of = name.split('-');
    let (object, back, frame) = (of.next()?.parse().ok()?, of.next()? == "back", of.next()?.parse().ok()?);
    of.next().is_none().then_some(Kept::Way { object, back, frame })
}

/// The parts in a file, as far as it is whole.
fn scan(run: &Arc<Path>, parts: &mut HashMap<Kept, Place>) -> std::io::Result<()> {
    let mut file = std::io::BufReader::new(std::fs::File::open(run)?);
    let (whole, mut at) = (file.get_ref().metadata()?.len(), 0);
    loop {
        let mut h = [0; HEAD];
        file.read_exact(&mut h)?;
        let frame = i64::from_le_bytes(h[1..9].try_into().expect("eight"));
        let [long, sum] = [9, 13].map(|i| u32::from_le_bytes(h[i..i + 4].try_into().expect("four")));
        at += HEAD as u64;
        if u64::from(long) > LONGEST || at + u64::from(long) > whole {
            return Ok(());
        }
        parts.insert(Kept::Part { object: h[0], frame }, Place { run: run.clone(), at, long, sum });
        at += u64::from(long);
        file.seek_relative(i64::from(long))?;
    }
}

impl Notes {
    fn new(folder: PathBuf, begin: &str) -> Notes {
        Notes { path: folder.join(format!("{begin}{}.{KEPT}", unique())), file: None }
    }

    /// Bit n of `what`: the clicks' object n. Before the frame itself is put there.
    pub fn add(&mut self, frame: u64, what: u8) -> Result<(), String> {
        if what == 0 {
            return Ok(());
        }
        let new = || std::fs::File::options().append(true).create_new(true).open(&self.path).map_err(failed);
        let mut file = self.file.take().map_or_else(new, Ok)?;
        file.write_all(format!("{frame} {what}\n").as_bytes()).map_err(failed)?;
        self.file = Some(file);
        Ok(())
    }

    pub fn forget(mut self) {
        self.file = None;
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Beside {
    fn file(&self, what: Kept) -> PathBuf {
        let Kept::Way { object, back, frame } = what else { unreachable!("parts are in one file") };
        self.folder.join(format!("{WAY}{object}-{}-{frame}.{KEPT}", if back { "back" } else { "on" }))
    }

    /// Takes over from the shelf of another map what is `good` for this one too.
    pub fn take_over(&mut self, from: &Beside, good: &dyn Fn(u8, i64) -> bool) {
        for way in &from.ways {
            let Kept::Way { object, frame, .. } = *way else { continue };
            // (Not to have it costs time, nothing else.)
            if !self.ways.contains(way) && good(object, frame) {
                let part = self.folder.join(format!("{}.part", unique()));
                let done = std::fs::copy(from.file(*way), &part).and_then(|_| std::fs::rename(&part, self.file(*way)));
                match done {
                    Ok(()) => _ = self.ways.insert(*way),
                    Err(_) => _ = std::fs::remove_file(&part),
                }
            }
        }
    }

    /// The run has ended: throws away what is needed no more, the parts if none is waited for.
    pub fn end(mut self) {
        self.gone.iter().for_each(|w| _ = std::fs::remove_file(self.file(*w)));
        if self.parts.is_empty() {
            self.writing = None;
            // (Another window may be writing into one: then it stays, where the system says so.)
            self.runs.iter().for_each(|r| _ = std::fs::remove_file(r));
        }
    }

    /// Nothing of this run is to be kept, and all that was there before it.
    pub fn forget(mut self) {
        self.writing = None;
        self.made.iter().for_each(|w| _ = std::fs::remove_file(self.file(*w)));
        let _ = std::fs::remove_file(self.folder.join(format!("{PARTS}{}.{KEPT}", self.own)));
    }

    fn put_part(&mut self, what: Kept, object: u8, frame: i64, bytes: &[u8]) -> std::io::Result<()> {
        if self.writing.is_none() {
            let run: Arc<Path> = self.folder.join(format!("{PARTS}{}.{KEPT}", self.own)).into();
            let file = std::fs::File::options().append(true).create_new(true).open(&run)?;
            self.runs.push(run.clone());
            self.writing = Some((run, file));
        }
        let Some((run, file)) = &mut self.writing else { return Ok(()) };
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(bytes)?;
        let packed = z.finish()?;
        let (long, sum) = (packed.len() as u32, crc(&packed));
        let mut record = vec![object];
        record.extend(frame.to_le_bytes());
        record.extend(long.to_le_bytes());
        record.extend(sum.to_le_bytes());
        record.extend(packed);
        let at = file.metadata()?.len() + HEAD as u64;
        file.write_all(&record)?;
        self.parts.insert(what, Place { run: run.clone(), at, long, sum });
        Ok(())
    }
}

impl Shelf for Beside {
    fn has(&mut self, what: Kept) -> bool {
        match what {
            Kept::Part { .. } => self.parts.contains_key(&what),
            Kept::Way { .. } => self.ways.contains(&what),
        }
    }

    fn get(&mut self, what: Kept) -> Option<Vec<u8>> {
        let read = |p: &Place| -> std::io::Result<Vec<u8>> {
            let mut file = std::fs::File::open(&p.run)?;
            file.seek(SeekFrom::Start(p.at))?;
            let mut packed = vec![0; p.long as usize];
            file.read_exact(&mut packed)?;
            Ok(packed)
        };
        if let Kept::Part { .. } = what {
            let place = self.parts.get(&what)?;
            let packed = read(place).ok().filter(|p| crc(p) == place.sum)?;
            let mut bytes = Vec::new();
            flate2::read::ZlibDecoder::new(&packed[..]).take(LONGEST).read_to_end(&mut bytes).ok()?;
            return Some(bytes);
        }
        let mut bytes = std::fs::read(self.file(what)).ok()?;
        let sum = bytes.split_off(bytes.len().checked_sub(4)?);
        (crc(&bytes).to_le_bytes() == sum[..]).then_some(bytes)
    }

    fn put(&mut self, what: Kept, bytes: &[u8]) -> Result<(), Error> {
        let done = match what {
            Kept::Part { object, frame } => self.put_part(what, object, frame, bytes),
            Kept::Way { .. } => {
                let part = self.folder.join(format!("{}.part", unique()));
                let whole = [bytes, &crc(bytes).to_le_bytes()].concat();
                let done = std::fs::write(&part, whole).and_then(|()| std::fs::rename(&part, self.file(what)));
                if done.is_err() {
                    let _ = std::fs::remove_file(&part);
                }
                done.map(|()| {
                    if self.ways.insert(what) && !self.gone.remove(&what) {
                        self.made.insert(what);
                    }
                })
            }
        };
        done.map_err(|e| Error::Model(failed(e)))
    }

    fn drop(&mut self, what: Kept) {
        self.parts.remove(&what);
        if self.ways.remove(&what) {
            if self.made.remove(&what) {
                let _ = std::fs::remove_file(self.file(what));
            } else {
                self.gone.insert(what);
            }
        }
    }
}
