//! Reading an AAF file's objects back: the stored format of any writer, through the file's own
//! MetaDictionary for properties outside the baseline.
//!
//! The input is untrusted: the container is read by [`crate::cfb::File`] (bounded, loop-checked),
//! objects are walked with an explicit stack (no recursion), each object storage is visited once
//! (a storage named twice is an error), and the total number of objects and properties is capped
//! ([`MAX_OBJECTS`], [`MAX_PROPERTIES`]), so memory stays proportional to the file.

use std::collections::HashMap;

use crate::cfb::File;
use crate::model::{auid_text, model};
use crate::objects::{
    AafError, SF_DATA, SF_DATA_SET, SF_STRONG, SF_STRONG_SET, SF_STRONG_VECTOR, SF_WEAK, SF_WEAK_SET, SF_WEAK_VECTOR,
};

pub const MAX_OBJECTS: usize = 2_000_000;
pub const MAX_PROPERTIES: usize = 20_000_000;

fn fail<T>(message: impl Into<String>) -> Result<T, AafError> {
    Err(AafError(message.into()))
}

/// A property value as stored.
#[derive(Clone, Debug)]
pub enum Stored {
    Data(Vec<u8>),
    Strong(usize),
    Strongs(Vec<usize>),
    Weak(Vec<u8>),
    Weaks(Vec<Vec<u8>>),
    /// A stream property or a form this reader does not interpret.
    Other(u16),
}

#[derive(Clone, Debug)]
pub struct Property {
    pub pid: u16,
    pub name: String,
    pub value: Stored,
}

#[derive(Clone, Debug)]
pub struct Object {
    /// The class name (baseline, or the file's own definition; the AUID text when unknown).
    pub class: String,
    pub props: Vec<Property>,
}

/// An AAF file's objects.
pub struct Aaf {
    pub objects: Vec<Object>,
    pub header: usize,
    /// Class name → parent class name, from the file's MetaDictionary and the baseline.
    parents: HashMap<String, String>,
}

fn utf16_name(data: &[u8]) -> String {
    let units: Vec<u16> =
        data.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes([b[0], b[1]])).take_while(|u| *u != 0).collect();
    String::from_utf16_lossy(&units)
}

fn le_u16(d: &[u8], at: usize) -> Option<u16> {
    d.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn le_u32(d: &[u8], at: usize) -> Option<u32> {
    d.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

struct Entry {
    pid: u16,
    form: u16,
    data: Vec<u8>,
}

fn parse_properties(stream: &[u8]) -> Result<Vec<Entry>, AafError> {
    if stream.len() < 4 || stream[0] != 0x4C {
        return fail("a properties stream is not little-endian AAF");
    }
    let count = le_u16(stream, 2).unwrap_or(0) as usize;
    let mut offset = 4 + count * 6;
    if offset > stream.len() {
        return fail("a properties stream is shorter than its property list");
    }
    let mut out = Vec::with_capacity(count);
    for n in 0..count {
        let at = 4 + n * 6;
        let (Some(pid), Some(form), Some(size)) = (le_u16(stream, at), le_u16(stream, at + 2), le_u16(stream, at + 4))
        else {
            return fail("a properties stream is truncated");
        };
        let Some(data) = stream.get(offset..offset + size as usize) else {
            return fail("a property value runs past its stream");
        };
        out.push(Entry { pid, form, data: data.to_vec() });
        offset += size as usize;
    }
    Ok(out)
}

/// Names of properties by pid: the baseline's, then the file's own definitions.
struct Names {
    by_pid: HashMap<u16, String>,
    /// Class AUID text → class name, from the file's MetaDictionary.
    by_class: HashMap<String, String>,
}

impl Names {
    /// The name of the class with this AUID: the baseline's, else the file's own; the AUID text
    /// when neither knows it.
    fn class(&self, auid: String) -> String {
        match model().class_by_auid(&auid).map(String::from).or_else(|| self.by_class.get(&auid).cloned()) {
            Some(name) => name,
            None => auid,
        }
    }

    fn name(&self, pid: u16) -> String {
        if let Some(n) = self.by_pid.get(&pid) {
            return n.clone();
        }
        if pid < 0x8000
            && let Some(p) = model().prop_by_pid(pid)
        {
            return p.name.to_string();
        }
        format!("pid-{pid:04x}")
    }
}

impl Aaf {
    /// Reads `data` (a whole AAF file).
    pub fn read(data: &[u8]) -> Result<Aaf, AafError> {
        let cfb = File::open(data)?;
        let root_props =
            cfb.child(0, "properties").ok_or_else(|| AafError("the root has no properties stream".into()))?;
        let entries = parse_properties(&cfb.stream(root_props)?)?;
        let mut aaf = Aaf { objects: Vec::new(), header: usize::MAX, parents: HashMap::new() };
        let mut names = Names { by_pid: HashMap::new(), by_class: HashMap::new() };
        let mut visited = vec![false; cfb.entries.len()];
        let mut budget = MAX_PROPERTIES;
        // the MetaDictionary first (pid 1), with baseline pids, to learn the file's own pids
        let mut meta = None;
        let mut header = None;
        for e in &entries {
            if e.form != SF_STRONG {
                continue;
            }
            let child = cfb.child(0, &utf16_name(&e.data));
            match (e.pid, child) {
                (1, Some(c)) => meta = Some(c),
                (2, Some(c)) => header = Some(c),
                _ => {}
            }
        }
        let Some(header_storage) = header else { return fail("the file has no AAF Header") };
        if let Some(m) = meta {
            let meta_index = aaf.walk(&cfb, m, &names, &mut visited, &mut budget)?;
            aaf.learn(meta_index, &mut names);
            // the walk used baseline names; re-name dynamic pids now known
            for obj in aaf.objects.iter_mut() {
                for p in obj.props.iter_mut() {
                    if p.name.starts_with("pid-") {
                        p.name = names.name(p.pid);
                    }
                }
            }
        }
        aaf.header = aaf.walk(&cfb, header_storage, &names, &mut visited, &mut budget)?;
        Ok(aaf)
    }

    /// Learns dynamic pids and class parents from the MetaDictionary object `meta`.
    fn learn(&mut self, meta: usize, names: &mut Names) {
        let classes = self.objs(meta, "ClassDefinitions");
        let mut by_auid: HashMap<String, String> = HashMap::new();
        for &c in &classes {
            if let (Some(id), Some(name)) = (self.auid(c, "Identification"), self.string(c, "Name")) {
                by_auid.insert(id, name);
            }
        }
        for &c in &classes {
            let name = self.string(c, "Name").unwrap_or_default();
            // (A parent the file does not redeclare is a baseline class.)
            if let Some(parent) = self
                .auid(c, "ParentClass")
                .and_then(|a| by_auid.get(&a).cloned().or_else(|| model().class_by_auid(&a).map(String::from)))
                && parent != name
            {
                self.parents.insert(name.clone(), parent);
            }
            for p in self.objs(c, "Properties") {
                if let (Some(pid), Some(pname)) = (self.int(p, "LocalIdentification"), self.string(p, "Name")) {
                    names.by_pid.insert(pid as u16, pname);
                }
            }
        }
        // objects of classes the baseline does not know were named by AUID; name them now
        for obj in self.objects.iter_mut() {
            if let Some(n) = by_auid.get(&obj.class) {
                obj.class = n.clone();
            }
        }
        // (and the ones walked later)
        names.by_class = by_auid;
    }

    /// Reads the object in storage `storage` and everything it strongly references.
    fn walk(
        &mut self,
        cfb: &File,
        storage: usize,
        names: &Names,
        visited: &mut [bool],
        budget: &mut usize,
    ) -> Result<usize, AafError> {
        let first = self.objects.len();
        let mut stack = vec![(storage, first)];
        self.objects.push(Object { class: String::new(), props: Vec::new() });
        while let Some((st, index)) = stack.pop() {
            if visited.get(st).copied().unwrap_or(true) {
                return fail("an object storage is referenced twice");
            }
            visited[st] = true;
            let clsid = cfb.entries[st].clsid;
            let class_auid = auid_text(&clsid);
            let class = names.class(class_auid);
            let Some(props_stream) = cfb.child(st, "properties") else {
                return fail(format!("object storage {:?} has no properties", cfb.entries[st].name));
            };
            let entries = parse_properties(&cfb.stream(props_stream)?)?;
            if entries.len() > *budget {
                return fail("the file holds more properties than this reader accepts");
            }
            *budget -= entries.len();
            let mut props = Vec::with_capacity(entries.len());
            for e in entries {
                let value = match e.form {
                    SF_DATA | SF_DATA_SET => Stored::Data(e.data),
                    SF_STRONG => {
                        let Some(child) = cfb.child(st, &utf16_name(&e.data)).filter(|&c| cfb.is_storage(c)) else {
                            return fail(format!(
                                "a strong reference names a missing storage {:?}",
                                utf16_name(&e.data)
                            ));
                        };
                        let ix = self.alloc()?;
                        stack.push((child, ix));
                        Stored::Strong(ix)
                    }
                    SF_STRONG_VECTOR | SF_STRONG_SET => {
                        let base = utf16_name(&e.data);
                        let Some(index_stream) = cfb.child(st, &format!("{base} index")) else {
                            return fail(format!("the index of {base:?} is missing"));
                        };
                        let index = cfb.stream(index_stream)?;
                        let count = le_u32(&index, 0).unwrap_or(0) as usize;
                        let (mut at, step) = if e.form == SF_STRONG_SET {
                            let key_size = index.get(14).copied().unwrap_or(0) as usize;
                            (15usize, 8 + key_size)
                        } else {
                            (12usize, 4)
                        };
                        if count.saturating_mul(step) > index.len() {
                            return fail(format!("the index of {base:?} is shorter than its count"));
                        }
                        let mut items = Vec::with_capacity(count);
                        for _ in 0..count {
                            let Some(local) = le_u32(&index, at) else {
                                return fail("a strong reference index is truncated");
                            };
                            at += step;
                            let Some(child) =
                                cfb.child(st, &format!("{base}{{{local:x}}}")).filter(|&c| cfb.is_storage(c))
                            else {
                                return fail(format!("{base}{{{local:x}}} is missing"));
                            };
                            let ix = self.alloc()?;
                            stack.push((child, ix));
                            items.push(ix);
                        }
                        Stored::Strongs(items)
                    }
                    SF_WEAK => {
                        let size = e.data.get(4).copied().unwrap_or(0) as usize;
                        match e.data.get(5..5 + size) {
                            Some(k) => Stored::Weak(k.to_vec()),
                            None => return fail("a weak reference is truncated"),
                        }
                    }
                    SF_WEAK_VECTOR | SF_WEAK_SET => {
                        let base = utf16_name(&e.data);
                        let Some(index_stream) = cfb.child(st, &format!("{base} index")) else {
                            return fail(format!("the index of {base:?} is missing"));
                        };
                        let index = cfb.stream(index_stream)?;
                        let count = le_u32(&index, 0).unwrap_or(0) as usize;
                        let size = index.get(8).copied().unwrap_or(0) as usize;
                        if size == 0 || count.saturating_mul(size) > index.len() {
                            return fail(format!("the index of {base:?} does not hold its keys"));
                        }
                        Stored::Weaks(
                            (0..count)
                                .filter_map(|n| index.get(9 + n * size..9 + (n + 1) * size).map(<[u8]>::to_vec))
                                .collect(),
                        )
                    }
                    other => Stored::Other(other),
                };
                props.push(Property { pid: e.pid, name: names.name(e.pid), value });
            }
            self.objects[index] = Object { class, props };
        }
        Ok(first)
    }

    fn alloc(&mut self) -> Result<usize, AafError> {
        if self.objects.len() >= MAX_OBJECTS {
            return fail("the file holds more objects than this reader accepts");
        }
        self.objects.push(Object { class: String::new(), props: Vec::new() });
        Ok(self.objects.len() - 1)
    }

    pub fn class(&self, o: usize) -> &str {
        &self.objects[o].class
    }

    /// `o`'s class is `base` or derives from it.
    pub fn is_a(&self, o: usize, base: &str) -> bool {
        let mut c = self.objects[o].class.clone();
        for _ in 0..64 {
            if c == base {
                return true;
            }
            let next =
                self.parents.get(&c).cloned().or_else(|| model().class(&c).and_then(|d| d.parent).map(String::from));
            match next {
                Some(p) => c = p,
                None => return false,
            }
        }
        false
    }

    pub fn prop(&self, o: usize, name: &str) -> Option<&Stored> {
        self.objects.get(o)?.props.iter().find(|p| p.name == name).map(|p| &p.value)
    }

    pub fn has(&self, o: usize, name: &str) -> bool {
        self.prop(o, name).is_some()
    }

    pub fn data(&self, o: usize, name: &str) -> Option<&[u8]> {
        match self.prop(o, name)? {
            Stored::Data(d) => Some(d),
            _ => None,
        }
    }

    pub fn int(&self, o: usize, name: &str) -> Option<i64> {
        let d = self.data(o, name)?;
        Some(match d.len() {
            1 => d[0] as i64,
            2 => i16::from_le_bytes([d[0], d[1]]) as i64,
            4 => i32::from_le_bytes([d[0], d[1], d[2], d[3]]) as i64,
            8 => i64::from_le_bytes(d.try_into().ok()?),
            _ => return None,
        })
    }

    /// An unsigned 32-bit value (slot ids, track numbers).
    pub fn uint(&self, o: usize, name: &str) -> Option<i64> {
        let d = self.data(o, name)?;
        match d.len() {
            4 => Some(u32::from_le_bytes([d[0], d[1], d[2], d[3]]) as i64),
            _ => self.int(o, name),
        }
    }

    pub fn string(&self, o: usize, name: &str) -> Option<String> {
        self.data(o, name).map(utf16_name)
    }

    pub fn auid(&self, o: usize, name: &str) -> Option<String> {
        match self.prop(o, name)? {
            Stored::Data(d) | Stored::Weak(d) if d.len() == 16 => Some(auid_text(d)),
            _ => None,
        }
    }

    pub fn mob_id(&self, o: usize, name: &str) -> Option<[u8; 32]> {
        match self.prop(o, name)? {
            Stored::Data(d) | Stored::Weak(d) if d.len() == 32 => d.as_slice().try_into().ok(),
            _ => None,
        }
    }

    pub fn rational(&self, o: usize, name: &str) -> Option<(i32, i32)> {
        let d = self.data(o, name)?;
        (d.len() == 8)
            .then(|| (i32::from_le_bytes([d[0], d[1], d[2], d[3]]), i32::from_le_bytes([d[4], d[5], d[6], d[7]])))
    }

    /// An indirect value holding a Rational.
    pub fn indirect_rational(&self, o: usize, name: &str) -> Option<(i32, i32)> {
        let d = self.data(o, name)?;
        if d.len() != 1 + 16 + 8 || auid_text(&d[1..17]) != "03010100-0000-0000-060e-2b3401040101" {
            return None;
        }
        let v = &d[17..];
        Some((i32::from_le_bytes([v[0], v[1], v[2], v[3]]), i32::from_le_bytes([v[4], v[5], v[6], v[7]])))
    }

    /// An indirect value holding a string.
    pub fn indirect_string(&self, o: usize, name: &str) -> Option<String> {
        let d = self.data(o, name)?;
        if d.len() < 17 || auid_text(&d[1..17]) != "01100200-0000-0000-060e-2b3401040101" {
            return None;
        }
        Some(utf16_name(&d[17..]))
    }

    pub fn obj(&self, o: usize, name: &str) -> Option<usize> {
        match self.prop(o, name)? {
            Stored::Strong(i) => Some(*i),
            _ => None,
        }
    }

    pub fn objs(&self, o: usize, name: &str) -> Vec<usize> {
        match self.prop(o, name) {
            Some(Stored::Strongs(v)) => v.clone(),
            _ => Vec::new(),
        }
    }

    pub fn weak_auids(&self, o: usize, name: &str) -> Vec<String> {
        match self.prop(o, name) {
            Some(Stored::Weaks(v)) => v.iter().filter(|k| k.len() == 16).map(|k| auid_text(k)).collect(),
            _ => Vec::new(),
        }
    }

    pub fn content_mobs(&self) -> Vec<usize> {
        self.obj(self.header, "Content").map(|c| self.objs(c, "Mobs")).unwrap_or_default()
    }

    pub fn dictionary(&self) -> Option<usize> {
        self.obj(self.header, "Dictionary")
    }

    /// The mob whose MobID is `id`.
    pub fn mob(&self, id: &[u8; 32]) -> Option<usize> {
        self.content_mobs().into_iter().find(|&m| self.mob_id(m, "MobID").as_ref() == Some(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::auid;

    fn text(s: &str) -> Vec<u8> {
        s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
    }

    fn prop(name: &str, value: Stored) -> Property {
        Property { pid: 0, name: name.into(), value }
    }

    /// A class the file defines under a baseline class it does not declare again: an object of it
    /// is named by the file's definition, and is a kind of its baseline parent.
    #[test]
    fn a_class_the_file_defines_is_named_and_derives_from_its_baseline_parent() {
        let custom = "12345678-1234-4234-8234-123456789abc";
        let source_mob = model().class("SourceMob").expect("baseline class").auid;
        let definition = Object {
            class: "ClassDefinition".into(),
            props: vec![
                prop("Identification", Stored::Data(auid(custom).to_vec())),
                prop("Name", Stored::Data(text("CustomSourceMob"))),
                prop("ParentClass", Stored::Data(auid(source_mob).to_vec())),
            ],
        };
        let dictionary =
            Object { class: "MetaDictionary".into(), props: vec![prop("ClassDefinitions", Stored::Strongs(vec![1]))] };
        let mut aaf = Aaf { objects: vec![dictionary, definition], header: 0, parents: HashMap::new() };
        let mut names = Names { by_pid: HashMap::new(), by_class: HashMap::new() };
        aaf.learn(0, &mut names);
        // an object of that class under the Header, read after the MetaDictionary
        let class = names.class(custom.to_string());
        assert_eq!(class, "CustomSourceMob");
        aaf.objects.push(Object { class, props: Vec::new() });
        assert!(aaf.is_a(2, "SourceMob") && aaf.is_a(2, "Mob"));
        assert_eq!(names.class("87654321-1234-4234-8234-123456789abc".into()), "87654321-1234-4234-8234-123456789abc");
    }
}
