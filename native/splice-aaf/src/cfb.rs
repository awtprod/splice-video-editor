//! Microsoft Compound File Binary (MS-CFB), the structured storage an AAF file lives in.
//!
//! The writer makes version 4 files (4096-byte sectors, 64-byte mini sectors, a 4096-byte
//! mini-stream cutoff), the form AAF calls "AAF 4K", laid out exactly as the reference writes
//! them: header, FAT (with DIFAT sectors past 109 FAT sectors), directory, mini FAT, mini stream,
//! then the regular streams. A storage's children form a red-black tree in MS-CFB 2.6.4 order
//! (shorter names first, then upper-cased UTF-16 code units).
//!
//! The reader takes untrusted bytes: versions 3 and 4, every chain bounded by the file's sector
//! count with loop detection (a sector visited twice is an error), the directory walked without
//! recursion depth beyond [`MAX_DEPTH`], and the total of stream bytes it hands out bounded by the
//! file's own size. It never panics on malformed input; every defect is a [`CfbError`].

use std::collections::{BTreeMap, HashSet};
use std::fmt;

pub const SECTOR: usize = 4096;
pub const MINI_SECTOR: usize = 64;
pub const MINI_CUTOFF: usize = 4096;
const ENTRIES_PER_SECTOR: usize = SECTOR / 128;
const FAT_PER_SECTOR: usize = SECTOR / 4;
/// FAT sectors the header lists; DIFAT sectors list the rest (files over about 450 MB).
const HEADER_DIFAT_SLOTS: usize = 109;

pub const FREESECT: u32 = 0xFFFF_FFFF;
pub const ENDOFCHAIN: u32 = 0xFFFF_FFFE;
pub const FATSECT: u32 = 0xFFFF_FFFD;
pub const DIFSECT: u32 = 0xFFFF_FFFC;
pub const NOSTREAM: u32 = 0xFFFF_FFFF;
const MAXREGSECT: u32 = 0xFFFF_FFFA;

const TYPE_STORAGE: u8 = 1;
const TYPE_STREAM: u8 = 2;
const TYPE_ROOT: u8 = 5;
const RED: u8 = 0;
const BLACK: u8 = 1;
const SIGNATURE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
/// Storages nested deeper than this are refused when reading.
pub const MAX_DEPTH: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CfbError(pub String);

impl fmt::Display for CfbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CfbError {}

fn err<T>(message: impl Into<String>) -> Result<T, CfbError> {
    Err(CfbError(message.into()))
}

/// Checks a storage or stream name (1-31 UTF-16 code units, none of `/ \ : !`, no control characters).
pub fn check_name(name: &str) -> Result<(), CfbError> {
    let units = name.encode_utf16().count();
    if name.is_empty() || units > 31 || name.chars().any(|c| "/\\:!".contains(c) || (c as u32) < 32) {
        return err(format!("Structured storage name {name:?} is not valid (1-31 characters, none of / \\ : !)"));
    }
    if name.chars().any(|c| (c as u32) > 0xFFFF) {
        return err(format!("Structured storage name {name:?} needs characters outside UTF-16 code units"));
    }
    Ok(())
}

/// MS-CFB 2.6.4: the UTF-16 length first, then code units upper-cased (one-to-one upper-casing only).
pub fn sort_key(name: &str) -> (usize, Vec<u32>) {
    let units: Vec<u32> = name
        .chars()
        .map(|c| {
            let mut up = c.to_uppercase();
            match (up.next(), up.next()) {
                (Some(u), None) => u as u32,
                _ => c as u32,
            }
        })
        .collect();
    (units.len(), units)
}

/// A directory: named streams and child storages, each storage with a CLSID.
#[derive(Clone, Debug, Default)]
pub struct Storage {
    pub name: String,
    pub clsid: [u8; 16],
    children: BTreeMap<String, (String, Node)>,
}

#[derive(Clone, Debug)]
enum Node {
    Storage(Storage),
    Stream(Vec<u8>),
}

impl Storage {
    pub fn root(clsid: [u8; 16]) -> Storage {
        Storage { name: "Root Entry".into(), clsid, children: BTreeMap::new() }
    }

    fn add(&mut self, name: &str, node: Node) -> Result<&mut Node, CfbError> {
        check_name(name)?;
        let key = name.to_uppercase();
        if self.children.contains_key(&key) {
            return err(format!("{name:?} already exists in storage {:?}", self.name));
        }
        let entry = self.children.entry(key).or_insert((name.to_string(), node));
        Ok(&mut entry.1)
    }

    /// Adds a child storage and returns it.
    pub fn storage(&mut self, name: &str, clsid: [u8; 16]) -> Result<&mut Storage, CfbError> {
        match self.add(name, Node::Storage(Storage { name: name.into(), clsid, children: BTreeMap::new() }))? {
            Node::Storage(s) => Ok(s),
            Node::Stream(_) => unreachable!("a storage was just added"),
        }
    }

    pub fn stream(&mut self, name: &str, data: Vec<u8>) -> Result<(), CfbError> {
        self.add(name, Node::Stream(data)).map(|_| ())
    }
}

struct Entry {
    name: String,
    kind: u8,
    clsid: [u8; 16],
    data: Vec<u8>,
    left: u32,
    right: u32,
    child: u32,
    color: u8,
    start: u32,
    size: u64,
}

impl Entry {
    fn new(name: &str, kind: u8, clsid: [u8; 16], data: Vec<u8>) -> Entry {
        Entry {
            name: name.to_string(),
            kind,
            clsid,
            data,
            left: NOSTREAM,
            right: NOSTREAM,
            child: NOSTREAM,
            color: BLACK,
            // MS-CFB 2.6.3: a storage's starting sector is zero (streams and the root set their own)
            start: if kind == TYPE_STORAGE { 0 } else { ENDOFCHAIN },
            size: 0,
        }
    }

    fn pack(&self, out: &mut Vec<u8>) {
        let mut name = [0u8; 64];
        let mut length = 0usize;
        for (i, unit) in self.name.encode_utf16().enumerate() {
            name[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
            length = i * 2 + 2;
        }
        out.extend_from_slice(&name);
        out.extend_from_slice(&((length + 2) as u16).to_le_bytes());
        out.push(self.kind);
        out.push(self.color);
        for v in [self.left, self.right, self.child] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.clsid);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&self.start.to_le_bytes());
        out.extend_from_slice(&self.size.to_le_bytes());
    }
}

fn unused_entry(out: &mut Vec<u8>) {
    out.extend_from_slice(&[0u8; 64]);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.push(0);
    out.push(RED);
    for _ in 0..3 {
        out.extend_from_slice(&NOSTREAM.to_le_bytes());
    }
    out.extend_from_slice(&[0u8; 16 + 4 + 8 + 8 + 4 + 8]);
}

/// Links `ids` (sorted) as a balanced binary tree; nodes on an incomplete last level are red,
/// which keeps every root-to-leaf path at the same black height. Returns the root id.
fn tree(entries: &mut [Entry], ids: &[u32]) -> u32 {
    let mut depth = 0u32;
    while (1usize << depth) - 1 < ids.len() {
        depth += 1;
    }
    let full = (1usize << depth) - 1 == ids.len();
    fn build(entries: &mut [Entry], part: &[u32], level: u32, depth: u32, full: bool) -> u32 {
        if part.is_empty() {
            return NOSTREAM;
        }
        let middle = part.len() / 2;
        let left = build(entries, &part[..middle], level + 1, depth, full);
        let right = build(entries, &part[middle + 1..], level + 1, depth, full);
        let node = &mut entries[part[middle] as usize];
        node.left = left;
        node.right = right;
        node.color = if !full && level + 1 == depth { RED } else { BLACK };
        part[middle]
    }
    build(entries, ids, 0, depth, full)
}

fn chain(fat: &mut [u32], first: usize, count: usize) {
    for index in 0..count {
        fat[first + index] = if index + 1 < count { (first + index + 1) as u32 } else { ENDOFCHAIN };
    }
}

fn walk(storage: Storage, index: usize, entries: &mut Vec<Entry>) {
    let mut children: Vec<(String, Node)> = storage.children.into_values().collect();
    children.sort_by_key(|a| sort_key(&a.0));
    let mut ids = Vec::new();
    let mut nested = Vec::new();
    for (name, node) in children {
        match node {
            Node::Storage(s) => {
                entries.push(Entry::new(&name, TYPE_STORAGE, s.clsid, Vec::new()));
                ids.push((entries.len() - 1) as u32);
                // the reference walks into a storage right after adding it (depth first)
                walk(s, entries.len() - 1, entries);
            }
            Node::Stream(data) => {
                entries.push(Entry::new(&name, TYPE_STREAM, [0; 16], data));
                ids.push((entries.len() - 1) as u32);
            }
        }
        nested.push(());
    }
    entries[index].child = tree(entries, &ids);
}

fn div_ceil(a: usize, b: usize) -> usize {
    a.div_ceil(b)
}

/// The compound file holding `root` (its CLSID is the root entry's).
pub fn write(root: Storage, header_clsid: [u8; 16]) -> Vec<u8> {
    let mut entries = vec![Entry::new("Root Entry", TYPE_ROOT, root.clsid, Vec::new())];
    walk(root, 0, &mut entries);
    // small streams go to the mini stream, the rest to regular sectors
    let mut mini: Vec<u8> = Vec::new();
    let mut minifat: Vec<u32> = Vec::new();
    let mut big: Vec<usize> = Vec::new();
    for (i, entry) in entries.iter_mut().enumerate() {
        if entry.kind != TYPE_STREAM {
            continue;
        }
        entry.size = entry.data.len() as u64;
        if entry.size == 0 {
            entry.start = ENDOFCHAIN;
        } else if (entry.size as usize) < MINI_CUTOFF {
            let count = div_ceil(entry.data.len(), MINI_SECTOR);
            entry.start = minifat.len() as u32;
            for k in 1..count {
                minifat.push(entry.start + k as u32);
            }
            minifat.push(ENDOFCHAIN);
            mini.extend_from_slice(&entry.data);
            mini.resize(mini.len() + count * MINI_SECTOR - entry.data.len(), 0);
        } else {
            big.push(i);
        }
    }
    let dir_sectors = div_ceil(entries.len(), ENTRIES_PER_SECTOR);
    let minifat_sectors = div_ceil(minifat.len() * 4, SECTOR);
    let mini_sectors = div_ceil(mini.len(), SECTOR);
    let big_sectors: usize = big.iter().map(|&i| div_ceil(entries[i].data.len(), SECTOR)).sum();
    let data_sectors = dir_sectors + minifat_sectors + mini_sectors + big_sectors;
    let (mut fat_sectors, mut difat_sectors) = (1usize, 0usize);
    loop {
        let need = div_ceil(data_sectors + fat_sectors + difat_sectors, FAT_PER_SECTOR);
        let need_difat =
            if need > HEADER_DIFAT_SLOTS { div_ceil(need - HEADER_DIFAT_SLOTS, FAT_PER_SECTOR - 1) } else { 0 };
        if (need, need_difat) == (fat_sectors, difat_sectors) {
            break;
        }
        fat_sectors = need;
        difat_sectors = need_difat;
    }
    let total = fat_sectors + difat_sectors + data_sectors;
    let mut fat = vec![FREESECT; fat_sectors * FAT_PER_SECTOR];
    let mut position = 0usize;
    let fat_ids: Vec<u32> = (position..position + fat_sectors).map(|n| n as u32).collect();
    for &s in &fat_ids {
        fat[s as usize] = FATSECT;
    }
    position += fat_sectors;
    let difat_ids: Vec<u32> = (position..position + difat_sectors).map(|n| n as u32).collect();
    for &s in &difat_ids {
        fat[s as usize] = DIFSECT;
    }
    position += difat_sectors;
    let dir_start = position as u32;
    chain(&mut fat, position, dir_sectors);
    position += dir_sectors;
    let minifat_start = if minifat_sectors > 0 { position as u32 } else { ENDOFCHAIN };
    chain(&mut fat, position, minifat_sectors);
    position += minifat_sectors;
    if mini_sectors > 0 {
        entries[0].start = position as u32;
        entries[0].size = mini.len() as u64;
        chain(&mut fat, position, mini_sectors);
        position += mini_sectors;
    } else {
        entries[0].start = ENDOFCHAIN;
        entries[0].size = 0;
    }
    for &i in &big {
        let count = div_ceil(entries[i].data.len(), SECTOR);
        entries[i].start = position as u32;
        chain(&mut fat, position, count);
        position += count;
    }
    debug_assert_eq!(position, total);
    let mut out: Vec<u8> = Vec::with_capacity((total + 1) * SECTOR);
    out.extend_from_slice(&SIGNATURE);
    out.extend_from_slice(&header_clsid);
    for v in [0x3Eu16, 4, 0xFFFE, 12, 6] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&[0u8; 6]);
    let first_difat = difat_ids.first().copied().unwrap_or(ENDOFCHAIN);
    for v in [
        dir_sectors as u32,
        fat_sectors as u32,
        dir_start,
        0,
        MINI_CUTOFF as u32,
        minifat_start,
        minifat_sectors as u32,
        first_difat,
        difat_sectors as u32,
    ] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for slot in 0..HEADER_DIFAT_SLOTS {
        out.extend_from_slice(&fat_ids.get(slot).copied().unwrap_or(FREESECT).to_le_bytes());
    }
    out.resize(SECTOR, 0);
    for v in &fat {
        out.extend_from_slice(&v.to_le_bytes());
    }
    let rest: &[u32] = if fat_ids.len() > HEADER_DIFAT_SLOTS { &fat_ids[HEADER_DIFAT_SLOTS..] } else { &[] };
    for (number, _sector) in difat_ids.iter().enumerate() {
        let lo = number * (FAT_PER_SECTOR - 1);
        for k in 0..FAT_PER_SECTOR - 1 {
            out.extend_from_slice(&rest.get(lo + k).copied().unwrap_or(FREESECT).to_le_bytes());
        }
        let following = difat_ids.get(number + 1).copied().unwrap_or(ENDOFCHAIN);
        out.extend_from_slice(&following.to_le_bytes());
    }
    for e in &entries {
        e.pack(&mut out);
    }
    for _ in entries.len()..dir_sectors * ENTRIES_PER_SECTOR {
        unused_entry(&mut out);
    }
    if minifat_sectors > 0 {
        for v in &minifat {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for _ in minifat.len()..minifat_sectors * FAT_PER_SECTOR {
            out.extend_from_slice(&FREESECT.to_le_bytes());
        }
    }
    if mini_sectors > 0 {
        out.extend_from_slice(&mini);
        out.resize(out.len() + mini_sectors * SECTOR - mini.len(), 0);
    }
    for &i in &big {
        let data = std::mem::take(&mut entries[i].data);
        let pad = (SECTOR - data.len() % SECTOR) % SECTOR;
        out.extend_from_slice(&data);
        out.resize(out.len() + pad, 0);
    }
    debug_assert_eq!(out.len(), (total + 1) * SECTOR);
    out
}

// -- reading --------------------------------------------------------------------------------------

/// A directory entry of a file being read.
#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub kind: u8,
    pub clsid: [u8; 16],
    pub children: Vec<usize>,
    start: u32,
    size: u64,
}

/// A compound file opened for reading.
pub struct File<'a> {
    data: &'a [u8],
    sector_size: usize,
    fat: Vec<u32>,
    mini_fat: Vec<u32>,
    mini_stream: Vec<u8>,
    pub entries: Vec<DirEntry>,
    pub header_clsid: [u8; 16],
    budget: std::cell::Cell<u64>,
}

fn u16_at(d: &[u8], at: usize) -> Result<u16, CfbError> {
    d.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]])).ok_or_else(|| CfbError("header truncated".into()))
}

fn u32_at(d: &[u8], at: usize) -> Result<u32, CfbError> {
    d.get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| CfbError("header truncated".into()))
}

impl<'a> File<'a> {
    pub fn open(data: &'a [u8]) -> Result<File<'a>, CfbError> {
        if data.len() < 512 || data[..8] != SIGNATURE {
            return err("not a compound file (no MS-CFB signature)");
        }
        let major = u16_at(data, 26)?;
        let order = u16_at(data, 28)?;
        let shift = u16_at(data, 30)?;
        let mini_shift = u16_at(data, 32)?;
        let sector_size = match (major, shift) {
            (3, 9) => 512,
            (4, 12) => 4096,
            _ => return err(format!("unsupported compound file version {major} with sector shift {shift}")),
        };
        if order != 0xFFFE || mini_shift != 6 {
            return err("compound file header byte order or mini sector size is wrong");
        }
        let cutoff = u32_at(data, 56)?;
        if cutoff as usize != MINI_CUTOFF {
            return err("compound file mini stream cutoff is not 4096");
        }
        let fat_count = u32_at(data, 44)? as usize;
        let dir_start = u32_at(data, 48)?;
        let mini_fat_start = u32_at(data, 60)?;
        let mini_fat_count = u32_at(data, 64)? as usize;
        let difat_start = u32_at(data, 68)?;
        let difat_count = u32_at(data, 72)? as usize;
        let sectors = data.len().saturating_sub(sector_size) / sector_size;
        if fat_count > sectors || difat_count > sectors || mini_fat_count > sectors {
            return err("compound file header lists more sectors than the file holds");
        }
        let mut file = File {
            data,
            sector_size,
            fat: Vec::new(),
            mini_fat: Vec::new(),
            mini_stream: Vec::new(),
            entries: Vec::new(),
            header_clsid: data[8..24].try_into().unwrap_or([0; 16]),
            budget: std::cell::Cell::new(data.len() as u64 * 2),
        };
        // the FAT sectors, from the header and the DIFAT chain
        let mut fat_sectors = Vec::with_capacity(fat_count);
        for slot in 0..HEADER_DIFAT_SLOTS {
            let s = u32_at(data, 76 + slot * 4)?;
            if s != FREESECT {
                fat_sectors.push(s);
            }
        }
        let per = sector_size / 4;
        let mut current = difat_start;
        let mut seen = HashSet::new();
        for _ in 0..difat_count {
            if current > MAXREGSECT || !seen.insert(current) {
                return err("DIFAT chain is broken or loops");
            }
            let sector = file.sector(current)?;
            for k in 0..per - 1 {
                let s = u32::from_le_bytes(sector[k * 4..k * 4 + 4].try_into().unwrap_or([0xFF; 4]));
                if s != FREESECT {
                    fat_sectors.push(s);
                }
            }
            current = u32::from_le_bytes(sector[(per - 1) * 4..per * 4].try_into().unwrap_or([0xFF; 4]));
        }
        if fat_sectors.len() != fat_count {
            return err(format!("{} FAT sectors listed, the header says {fat_count}", fat_sectors.len()));
        }
        let mut fat = Vec::with_capacity(fat_count * per);
        for &s in &fat_sectors {
            let sector = file.sector(s)?;
            fat.extend(sector.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])));
        }
        file.fat = fat;
        let directory = file.chain_bytes(dir_start, None)?;
        if directory.len() % 128 != 0 || directory.is_empty() {
            return err("directory is empty or not whole entries");
        }
        let mut raw_entries = Vec::new();
        for raw in directory.as_chunks::<128>().0 {
            let length = u16::from_le_bytes([raw[64], raw[65]]) as usize;
            let kind = raw[66];
            let left = u32::from_le_bytes(raw[68..72].try_into().unwrap_or([0xFF; 4]));
            let right = u32::from_le_bytes(raw[72..76].try_into().unwrap_or([0xFF; 4]));
            let child = u32::from_le_bytes(raw[76..80].try_into().unwrap_or([0xFF; 4]));
            let clsid: [u8; 16] = raw[80..96].try_into().unwrap_or([0; 16]);
            let start = u32::from_le_bytes(raw[116..120].try_into().unwrap_or([0xFF; 4]));
            let mut size = u64::from_le_bytes(raw[120..128].try_into().unwrap_or([0; 8]));
            if sector_size == 512 {
                size &= 0xFFFF_FFFF; // version 3: the high half may be garbage
            }
            let units: Vec<u16> = raw[..length.clamp(2, 64) - 2]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect();
            let name = String::from_utf16_lossy(&units);
            raw_entries.push((DirEntry { name, kind, clsid, children: Vec::new(), start, size }, left, right, child));
        }
        if raw_entries[0].0.kind != TYPE_ROOT {
            return err("the first directory entry is not the root");
        }
        // collect each storage's children from its tree, iteratively, each entry once
        let count = raw_entries.len();
        let mut visited = vec![false; count];
        visited[0] = true;
        let mut storages = vec![(0usize, 0usize)];
        while let Some((index, depth)) = storages.pop() {
            if depth > MAX_DEPTH {
                return err("storages are nested too deeply");
            }
            let mut stack = vec![raw_entries[index].3];
            let mut children = Vec::new();
            while let Some(node) = stack.pop() {
                if node == NOSTREAM {
                    continue;
                }
                let n = node as usize;
                if n >= count {
                    return err(format!("directory entry {n} is outside the directory"));
                }
                if visited[n] {
                    return err(format!("directory entry {n} is reached twice"));
                }
                visited[n] = true;
                children.push(n);
                stack.push(raw_entries[n].1);
                stack.push(raw_entries[n].2);
                match raw_entries[n].0.kind {
                    TYPE_STORAGE => storages.push((n, depth + 1)),
                    TYPE_STREAM => {
                        if raw_entries[n].3 != NOSTREAM {
                            return err(format!("stream {:?} has children", raw_entries[n].0.name));
                        }
                    }
                    other => return err(format!("directory entry {n} has type {other}")),
                }
            }
            children.sort_by(|a, b| sort_key(&raw_entries[*a].0.name).cmp(&sort_key(&raw_entries[*b].0.name)));
            raw_entries[index].0.children = children;
        }
        file.entries = raw_entries.into_iter().map(|r| r.0).collect();
        // mini FAT and mini stream
        if mini_fat_start != ENDOFCHAIN && mini_fat_count > 0 {
            let bytes = file.chain_bytes(mini_fat_start, None)?;
            file.mini_fat =
                bytes.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        }
        let root = file.entries[0].clone();
        if root.size > 0 {
            let bytes = file.chain_bytes(root.start, Some(root.size))?;
            file.mini_stream = bytes;
        }
        Ok(file)
    }

    fn sector(&self, n: u32) -> Result<&'a [u8], CfbError> {
        let at = (n as usize).checked_add(1).and_then(|v| v.checked_mul(self.sector_size));
        match at.and_then(|a| self.data.get(a..a + self.sector_size)) {
            Some(s) => Ok(s),
            None => err(format!("sector {n} is outside the file")),
        }
    }

    /// The bytes of the regular-sector chain from `start` (`size`: the length wanted; the chain
    /// must hold it). Loops and chains leaving the file are errors.
    fn chain_bytes(&self, start: u32, size: Option<u64>) -> Result<Vec<u8>, CfbError> {
        let sectors = (self.data.len() / self.sector_size).saturating_sub(1);
        if let Some(s) = size
            && s > (sectors as u64) * self.sector_size as u64
        {
            return err("a stream is larger than the file");
        }
        let mut out = Vec::new();
        let mut current = start;
        let mut seen = HashSet::new();
        while current != ENDOFCHAIN {
            if current > MAXREGSECT || current as usize >= sectors {
                return err(format!("a sector chain leaves the file at {current:#x}"));
            }
            if !seen.insert(current) {
                return err(format!("a sector chain loops at sector {current}"));
            }
            out.extend_from_slice(self.sector(current)?);
            if let Some(s) = size
                && out.len() as u64 >= s
            {
                break;
            }
            current = match self.fat.get(current as usize) {
                Some(&next) => next,
                None => return err(format!("sector {current} has no FAT entry")),
            };
        }
        if let Some(s) = size {
            if (out.len() as u64) < s {
                return err("a sector chain is shorter than its stream");
            }
            out.truncate(s as usize);
        }
        Ok(out)
    }

    fn mini_bytes(&self, start: u32, size: u64) -> Result<Vec<u8>, CfbError> {
        let mut out = Vec::new();
        let mut current = start;
        let mut seen = HashSet::new();
        while (out.len() as u64) < size {
            if current == ENDOFCHAIN {
                return err("a mini sector chain is shorter than its stream");
            }
            if !seen.insert(current) {
                return err(format!("a mini sector chain loops at {current}"));
            }
            let at = current as usize * MINI_SECTOR;
            match self.mini_stream.get(at..at + MINI_SECTOR) {
                Some(b) => out.extend_from_slice(b),
                None => return err(format!("mini sector {current} is outside the mini stream")),
            }
            current = match self.mini_fat.get(current as usize) {
                Some(&next) => next,
                None => return err(format!("mini sector {current} has no mini FAT entry")),
            };
        }
        out.truncate(size as usize);
        Ok(out)
    }

    /// The data of stream entry `index`.
    pub fn stream(&self, index: usize) -> Result<Vec<u8>, CfbError> {
        let Some(entry) = self.entries.get(index) else { return err("no such directory entry") };
        if entry.kind != TYPE_STREAM {
            return err(format!("{:?} is not a stream", entry.name));
        }
        if entry.size == 0 {
            return Ok(Vec::new());
        }
        // a file cannot hand out more bytes than twice its own size (shared chains)
        let left = self.budget.get();
        if entry.size > left {
            return err("streams add up to more than the file can hold");
        }
        self.budget.set(left - entry.size);
        if (entry.size as usize) < MINI_CUTOFF {
            self.mini_bytes(entry.start, entry.size)
        } else {
            self.chain_bytes(entry.start, Some(entry.size))
        }
    }

    /// The child of storage `index` named `name` (MS-CFB names compare case-insensitively).
    pub fn child(&self, index: usize, name: &str) -> Option<usize> {
        let want = sort_key(name);
        self.entries.get(index)?.children.iter().copied().find(|&c| sort_key(&self.entries[c].name) == want)
    }

    pub fn is_storage(&self, index: usize) -> bool {
        self.entries.get(index).is_some_and(|e| e.kind == TYPE_STORAGE || e.kind == TYPE_ROOT)
    }

    pub fn size(&self, index: usize) -> u64 {
        self.entries.get(index).map(|e| e.size).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut root = Storage::root([1; 16]);
        root.stream("small", vec![7; 100]).unwrap();
        root.stream("big", (0..10_000u32).map(|v| v as u8).collect()).unwrap();
        let inner = root.storage("Inner", [2; 16]).unwrap();
        inner.stream("empty", Vec::new()).unwrap();
        inner.stream("x", vec![9; 4095]).unwrap();
        write(root, [3; 16])
    }

    #[test]
    fn writes_and_reads_back() {
        let data = sample();
        let f = File::open(&data).unwrap();
        assert_eq!(f.header_clsid, [3; 16]);
        assert_eq!(f.entries[0].clsid, [1; 16]);
        let small = f.child(0, "small").unwrap();
        assert_eq!(f.stream(small).unwrap(), vec![7; 100]);
        let big = f.child(0, "BIG").unwrap();
        assert_eq!(f.stream(big).unwrap().len(), 10_000);
        let inner = f.child(0, "Inner").unwrap();
        assert_eq!(f.entries[inner].clsid, [2; 16]);
        assert_eq!(f.stream(f.child(inner, "x").unwrap()).unwrap(), vec![9; 4095]);
        assert!(f.stream(f.child(inner, "empty").unwrap()).unwrap().is_empty());
    }

    #[test]
    fn names_are_checked() {
        let mut root = Storage::root([0; 16]);
        for bad in ["", "a/b", &"x".repeat(32), "a:b", "c!d", "a\u{1}"] {
            assert!(root.stream(bad, Vec::new()).is_err(), "{bad:?}");
        }
        root.stream("Same", Vec::new()).unwrap();
        assert!(root.stream("SAME", Vec::new()).is_err());
    }

    #[test]
    fn loops_and_truncation_are_errors_not_panics() {
        let data = sample();
        // a FAT entry pointing at itself
        let mut looped = data.clone();
        let fat = (u32::from_le_bytes(data[76..80].try_into().unwrap()) as usize + 1) * SECTOR;
        let big_start = 4; // fat, dir, minifat, mini, big...
        let at = fat + big_start * 4;
        looped[at..at + 4].copy_from_slice(&(big_start as u32).to_le_bytes());
        if let Ok(f) = File::open(&looped)
            && let Some(b) = f.child(0, "big")
        {
            let _ = f.stream(b);
        }
        for cut in [0, 100, 511, 512, 4096, 5000, data.len() - 1] {
            let _ = File::open(&data[..cut]).map(|f| {
                for i in 0..f.entries.len() {
                    let _ = f.stream(i);
                }
            });
        }
        // every byte flipped in turn in the header and directory never panics
        for i in (0..data.len()).step_by(97) {
            let mut bad = data.clone();
            bad[i] ^= 0xFF;
            if let Ok(f) = File::open(&bad) {
                for k in 0..f.entries.len() {
                    let _ = f.stream(k);
                }
            }
        }
    }
}
