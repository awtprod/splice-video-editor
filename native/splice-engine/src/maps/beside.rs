//! What lies beside the frames of a subject's map, in the same folder: what a run leaves for the next one
//! that goes on ([`Shelf`]), and which frames the user has agreed to be seen though the thing was not found
//! in them. It is as private and as easily made again as the map, and goes with it. What is damaged is not
//! there: it is made, or asked about, again.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use splice_models::Error;
use splice_models::subject::shelf::{Kept, Shelf};

use super::{KEPT, Maps, crc, files, unique};

/// What the names of the files begin with.
const WAY: &str = "way-";
const PARTS: &str = "parts-";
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

struct Place {
    run: Arc<Path>,
    at: u64,
    long: u32,
    sum: u32,
}

/// Which: object and frame; how long it is; and the checksum of these and of it.
const HEAD: usize = 17;
const SUMMED: usize = 13;

fn failed(e: std::io::Error) -> String {
    format!("What was worked out could not be kept: {e}")
}

impl Maps {
    /// Which things of a map the user has agreed to be seen `at` a place (a clip of a sequence, as it and what
    /// is around it were then), and in which of the sequence's frames, though they were not found, as they are
    /// written down: bit n for the clicks' object n.
    pub fn agreed(&self, id: &str, at: &str) -> BTreeMap<u64, u8> {
        let mut all = BTreeMap::new();
        for f in self.folder(id).iter().flat_map(|f| files(f)).filter(|f| named(&f.file_name(), AGREED).is_some()) {
            let text = std::fs::read(f.path()).unwrap_or_default();
            for (n, what) in text.split(|b| *b == b'\n').filter_map(|l| agreement(l, at)) {
                *all.entry(n).or_default() |= what;
            }
        }
        all
    }

    /// The user agrees to these, at that place.
    pub fn agree(&self, id: &str, at: &str, what: &[(u64, u8)]) -> Result<(), String> {
        let Some(folder) = self.folder(id).filter(|_| !what.is_empty()) else { return Ok(()) };
        let line = |(n, what): &(u64, u8)| {
            let line = format!("{at} {n} {what}");
            format!("{line} {:08x}\n", crc(line.as_bytes()))
        };
        let (own, part) = (unique(), folder.join(format!("{}.part", unique())));
        let done = std::fs::write(&part, what.iter().map(line).collect::<String>());
        let done = done.and_then(|()| std::fs::rename(&part, folder.join(format!("{AGREED}{own}.{KEPT}"))));
        done.map_err(|e| {
            let _ = std::fs::remove_file(&part);
            failed(e)
        })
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
                let there =
                    if std::fs::read(f.path()).is_ok_and(|b| whole(b).is_some()) { &mut b.ways } else { &mut b.gone };
                there.insert(way);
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

/// A line of [`Maps::agree`] read again: only what is whole counts, for it lets something be seen.
fn agreement(line: &[u8], at: &str) -> Option<(u64, u8)> {
    let (line, sum) = std::str::from_utf8(line).ok()?.rsplit_once(' ')?;
    let mut of = line.split(' ');
    let (place, n, what) = (of.next()?, of.next()?.parse().ok()?, of.next()?.parse().ok()?);
    (place == at && of.next().is_none() && sum == format!("{:08x}", crc(line.as_bytes()))).then_some((n, what))
}

fn way_of(name: &std::ffi::OsStr) -> Option<Kept> {
    let name = named(name, WAY)?;
    let mut of = name.split('-');
    let (object, back, frame) = (of.next()?.parse().ok()?, of.next()? == "back", of.next()?.parse().ok()?);
    of.next().is_none().then_some(Kept::Way { object, back, frame })
}

/// What was put into a file of its own, if it is as it was.
fn whole(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    let sum = bytes.split_off(bytes.len().checked_sub(4)?);
    (crc(&bytes).to_le_bytes() == sum[..]).then_some(bytes)
}

/// The parts in a file. (One that is damaged is not there, and is made again.)
fn scan(run: &Arc<Path>, parts: &mut HashMap<Kept, Place>) -> std::io::Result<()> {
    let mut file = std::io::BufReader::new(std::fs::File::open(run)?);
    let (all, mut at) = (file.get_ref().metadata()?.len(), 0);
    loop {
        let mut h = [0; HEAD];
        file.read_exact(&mut h)?;
        let frame = i64::from_le_bytes(h[1..9].try_into().expect("eight"));
        let [long, sum] = [9, 13].map(|i| u32::from_le_bytes(h[i..i + 4].try_into().expect("four")));
        at += HEAD as u64;
        if u64::from(long) > LONGEST || at + u64::from(long) > all {
            return Ok(());
        }
        let mut summed = h[..SUMMED].to_vec();
        summed.resize(SUMMED + long as usize, 0);
        file.read_exact(&mut summed[SUMMED..])?;
        if crc(&summed) == sum {
            parts.insert(Kept::Part { object: h[0], frame }, Place { run: run.clone(), at, long, sum });
        }
        at += u64::from(long);
    }
}

/// What a part's record begins with, before the checksum.
fn head(object: u8, frame: i64, long: u32) -> [u8; SUMMED] {
    let mut out = [object; SUMMED];
    out[1..9].copy_from_slice(&frame.to_le_bytes());
    out[9..].copy_from_slice(&long.to_le_bytes());
    out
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

    /// Looks again at what is there, for this run to go on: something of it was damaged, or another window
    /// has thrown it away.
    pub fn again(&mut self, maps: &Maps, id: &str, there: &dyn Fn(u64) -> bool) {
        let mut now = maps.beside(id, there);
        std::mem::swap(&mut now.own, &mut self.own);
        std::mem::swap(&mut now.made, &mut self.made);
        now.gone.append(&mut self.gone);
        now.gone.retain(|w| !now.ways.contains(w));
        now.writing = self.writing.take().filter(|(run, _)| run.exists());
        *self = now;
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
        let long = packed.len() as u32;
        let head = head(object, frame, long);
        let sum = crc(&[&head, &packed[..]].concat());
        let record = [&head, &sum.to_le_bytes()[..], &packed].concat();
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
        if let Kept::Part { object, frame } = what {
            let place = self.parts.get(&what)?;
            let sum = |p: &Vec<u8>| crc(&[&head(object, frame, place.long), &p[..]].concat());
            let packed = read(place).ok().filter(|p| sum(p) == place.sum)?;
            let mut bytes = Vec::new();
            flate2::read::ZlibDecoder::new(&packed[..]).take(LONGEST).read_to_end(&mut bytes).ok()?;
            return Some(bytes);
        }
        whole(std::fs::read(self.file(what)).ok()?)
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
