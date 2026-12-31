//! The AAF object model the writer declares: the baseline classes, properties and types
//! ([`crate::baseline`]) resolved into lookups, with every property's local identifier (pid).
//!
//! Properties without a baseline pid get a dynamic one, from 0xFFFF down in table order, as the
//! AAF SDK assigns them (and as the reference does).

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::baseline;

pub struct PropDef {
    pub name: &'static str,
    pub auid: &'static str,
    pub pid: Option<u16>,
    pub ty: &'static str,
    pub optional: bool,
    pub unique: bool,
}

pub struct ClassDef {
    pub name: &'static str,
    pub auid: &'static str,
    pub parent: Option<&'static str>,
    pub concrete: bool,
    pub props: &'static [PropDef],
}

#[derive(Debug)]
pub enum TypeKind {
    Int { size: u8, signed: bool },
    Enum { element: &'static str, values: &'static [(i64, &'static str)] },
    ExtEnum { values: &'static [(&'static str, &'static str)] },
    Record { members: &'static [(&'static str, &'static str)] },
    Fixed { element: &'static str, count: u32 },
    VArray { element: &'static str },
    Set { element: &'static str },
    Str { element: &'static str },
    Rename { target: &'static str },
    StrongRef { class: &'static str },
    WeakRef { class: &'static str, path: &'static [(&'static str, &'static str)] },
    Stream,
    Opaque,
    Char,
    GenericChar { size: u8 },
    Indirect,
}

pub struct TypeDef {
    pub name: &'static str,
    pub auid: &'static str,
    pub kind: TypeKind,
}

/// One property of a class with its resolved pid.
#[derive(Clone, Copy)]
pub struct Prop {
    pub name: &'static str,
    pub auid: &'static str,
    pub pid: u16,
    pub ty: &'static str,
    pub optional: bool,
    pub unique: bool,
    /// The class that declares it.
    pub owner: &'static str,
}

pub struct Model {
    classes: HashMap<&'static str, &'static ClassDef>,
    types: HashMap<&'static str, &'static TypeDef>,
    own: HashMap<&'static str, Vec<Prop>>,
    by_class_auid: HashMap<String, &'static str>,
    by_type_auid: HashMap<String, &'static str>,
    by_pid: HashMap<u16, Prop>,
}

pub fn model() -> &'static Model {
    static MODEL: OnceLock<Model> = OnceLock::new();
    MODEL.get_or_init(Model::build)
}

impl Model {
    fn build() -> Model {
        let mut free: u16 = 0xFFFF;
        let mut own = HashMap::new();
        let mut by_pid = HashMap::new();
        for class in baseline::CLASSES {
            let mut rows = Vec::new();
            for p in class.props {
                let pid = match p.pid {
                    Some(pid) => pid,
                    None => {
                        let pid = free;
                        free -= 1;
                        pid
                    }
                };
                let prop = Prop {
                    name: p.name,
                    auid: p.auid,
                    pid,
                    ty: p.ty,
                    optional: p.optional,
                    unique: p.unique,
                    owner: class.name,
                };
                by_pid.insert(pid, prop);
                rows.push(prop);
            }
            own.insert(class.name, rows);
        }
        Model {
            classes: baseline::CLASSES.iter().map(|c| (c.name, c)).collect(),
            types: baseline::TYPES.iter().map(|t| (t.name, t)).collect(),
            by_class_auid: baseline::CLASSES.iter().map(|c| (c.auid.to_string(), c.name)).collect(),
            by_type_auid: baseline::TYPES.iter().map(|t| (t.auid.to_string(), t.name)).collect(),
            own,
            by_pid,
        }
    }

    pub fn class(&self, name: &str) -> Option<&'static ClassDef> {
        self.classes.get(name).copied()
    }

    pub fn ty(&self, name: &str) -> Option<&'static TypeDef> {
        self.types.get(name).copied()
    }

    pub fn class_by_auid(&self, auid: &str) -> Option<&'static str> {
        self.by_class_auid.get(auid).copied()
    }

    pub fn type_by_auid(&self, auid: &str) -> Option<&'static str> {
        self.by_type_auid.get(auid).copied()
    }

    /// The baseline property with this pid (any class).
    pub fn prop_by_pid(&self, pid: u16) -> Option<Prop> {
        self.by_pid.get(&pid).copied()
    }

    /// The class and its bases, most derived first.
    pub fn lineage(&self, name: &str) -> Vec<&'static str> {
        let mut chain = Vec::new();
        let mut current = self.class(name).map(|c| c.name);
        while let Some(c) = current {
            if chain.contains(&c) || chain.len() > 64 {
                break;
            }
            chain.push(c);
            current = self.class(c).and_then(|d| d.parent);
        }
        chain
    }

    pub fn is_a(&self, name: &str, base: &str) -> bool {
        self.lineage(name).contains(&base)
    }

    pub fn own(&self, class: &str) -> &[Prop] {
        self.own.get(class).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Every property of `class`, its bases' first.
    pub fn properties(&self, class: &str) -> Vec<Prop> {
        let mut out: Vec<Prop> = Vec::new();
        for c in self.lineage(class).into_iter().rev() {
            for p in self.own(c) {
                if let Some(slot) = out.iter_mut().find(|q| q.name == p.name) {
                    *slot = *p;
                } else {
                    out.push(*p);
                }
            }
        }
        out
    }

    pub fn property(&self, class: &str, prop: &str) -> Option<Prop> {
        for c in self.lineage(class) {
            if let Some(p) = self.own(c).iter().find(|p| p.name == prop) {
                return Some(*p);
            }
        }
        None
    }

    /// `(property, key type)` of the class's unique identifier.
    pub fn unique(&self, class: &str) -> Option<Prop> {
        self.properties(class).into_iter().find(|p| p.unique)
    }

    /// Follows renames to the underlying type.
    pub fn resolve(&self, name: &str) -> Option<&'static TypeDef> {
        let mut t = self.ty(name)?;
        for _ in 0..16 {
            match t.kind {
                TypeKind::Rename { target } => t = self.ty(target)?,
                _ => return Some(t),
            }
        }
        None
    }
}

/// An AUID's stored bytes (GUID little-endian) from its `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` form.
pub fn auid(text: &str) -> [u8; 16] {
    let hex: Vec<u8> = text.bytes().filter(|b| *b != b'-').collect();
    let mut raw = [0u8; 16];
    for (i, chunk) in hex.chunks(2).take(16).enumerate() {
        let s = std::str::from_utf8(chunk).unwrap_or("00");
        raw[i] = u8::from_str_radix(s, 16).unwrap_or(0);
    }
    let mut out = raw;
    out[0..4].copy_from_slice(&[raw[3], raw[2], raw[1], raw[0]]);
    out[4..6].copy_from_slice(&[raw[5], raw[4]]);
    out[6..8].copy_from_slice(&[raw[7], raw[6]]);
    out
}

/// The text form of stored AUID bytes.
pub fn auid_text(b: &[u8]) -> String {
    if b.len() < 16 {
        return String::new();
    }
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// The AUID of a definition in the Dictionary (`kind` "data", "operation", ...).
pub fn definition(kind: &str, name: &str) -> &'static str {
    baseline::DEFINITIONS.iter().find(|(k, n, _)| *k == kind && *n == name).map(|(_, _, a)| *a).unwrap_or("")
}

/// The name of a definition AUID, if the baseline has it.
pub fn definition_name(auid: &str) -> Option<(&'static str, &'static str)> {
    baseline::DEFINITIONS.iter().find(|(_, _, a)| *a == auid).map(|(k, n, _)| (*k, *n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auids_round_trip() {
        let text = "0d010101-0101-0100-060e-2b3402060101";
        assert_eq!(auid_text(&auid(text)), text);
        assert_eq!(auid(text)[0], 0x01);
    }

    #[test]
    fn dynamic_pids_count_down() {
        let m = model();
        let p = m.property("EssenceDescriptor", "SubDescriptors").unwrap();
        assert_eq!(p.pid, 0xFFFF);
        assert_eq!(m.property("SourceClip", "StartTime").unwrap().owner, "SourceClip");
        assert!(m.is_a("WAVEDescriptor", "EssenceDescriptor"));
        assert_eq!(m.unique("MasterMob").unwrap().name, "MobID");
    }
}
