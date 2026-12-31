//! AAF objects in structured storage: the "AAF stored format" (AAF Low-Level Container
//! Specification), written exactly as the reference does.
//!
//! Every object is a storage whose CLSID is its class AUID and whose `properties` stream lists
//! `(pid, stored form, size)` then the values. Strong references are child storages; vectors and
//! sets of them keep an `<name> index` stream. Weak references name the target by its unique key
//! and by an entry of the root's `referenced properties` table (the property path of the target
//! set). The file's MetaDictionary declares every class, property and type the file uses, with all
//! their bases and the types those reach, as the AAF SDK does for the baseline.
//!
//! [`Obj`] builds the graph; [`write_file`] checks it (required properties present, every weak
//! reference resolving to an object of its target set, unique keys unique) and returns the bytes.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

use crate::cfb;
use crate::model::{TypeKind, auid, model};
use crate::q::Q;

pub const SF_DATA: u16 = 0x82;
pub const SF_STRONG: u16 = 0x22;
pub const SF_STRONG_VECTOR: u16 = 0x32;
pub const SF_STRONG_SET: u16 = 0x3A;
pub const SF_WEAK: u16 = 0x02;
pub const SF_WEAK_VECTOR: u16 = 0x12;
pub const SF_WEAK_SET: u16 = 0x1A;
pub const SF_DATA_SET: u16 = 0xDA;
pub const SF_STREAM: u16 = 0x42;
pub const PROPERTY_VERSION: u8 = 0x20;
pub const LITTLE_ENDIAN: u8 = 0x4C;
/// The CFB header CLSID for 4096-byte-sector AAF files (the AAF SDK's "AAF 4K" signature).
pub const AAF_4K_SIGNATURE: &str = "0d010201-0200-0000-060e-2b3403020101";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AafError(pub String);

impl fmt::Display for AafError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AafError {}

impl From<cfb::CfbError> for AafError {
    fn from(e: cfb::CfbError) -> AafError {
        AafError(e.0)
    }
}

fn fail<T>(message: impl Into<String>) -> Result<T, AafError> {
    Err(AafError(message.into()))
}

/// A property value, in the terms the type encodes.
#[derive(Clone, Debug)]
pub enum Value {
    Int(i64),
    Bool(bool),
    Str(String),
    /// An AUID in text form (also extendible enumeration values and weak references to definitions).
    Auid(String),
    MobId([u8; 32]),
    Rational(i32, i32),
    Bytes(Vec<u8>),
    /// An enumeration value by name.
    Enum(&'static str),
    Timestamp {
        year: i16,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
        centi: u8,
    },
    Record(Vec<Value>),
    List(Vec<Value>),
    Obj(Box<Obj>),
    Objs(Vec<Obj>),
    /// An indirect value: its type name and value.
    Indirect(&'static str, Box<Value>),
}

impl Value {
    pub fn rational(q: Q) -> Value {
        Value::Rational(
            q.numer().clamp(i32::MIN as i128, i32::MAX as i128) as i32,
            q.denom().min(i32::MAX as i128) as i32,
        )
    }
}

/// One AAF object: a class name and its property values.
#[derive(Clone, Debug)]
pub struct Obj {
    pub class: &'static str,
    pub props: Vec<(&'static str, Value)>,
}

impl Obj {
    /// A new object of a concrete baseline class. Panics only on a programming error (an unknown
    /// or abstract class name in Splice's own code).
    pub fn new(class: &'static str) -> Obj {
        let def = model().class(class).unwrap_or_else(|| panic!("unknown AAF class {class}"));
        assert!(def.concrete, "AAF class {class} is abstract");
        Obj { class, props: Vec::new() }
    }

    /// Sets property `name` (replacing any value it had).
    pub fn set(&mut self, name: &'static str, value: Value) -> &mut Obj {
        assert!(model().property(self.class, name).is_some(), "{} has no property {name}", self.class);
        if let Some(slot) = self.props.iter_mut().find(|(n, _)| *n == name) {
            slot.1 = value;
        } else {
            self.props.push((name, value));
        }
        self
    }

    pub fn with(mut self, name: &'static str, value: Value) -> Obj {
        self.set(name, value);
        self
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.props.iter().find(|(n, _)| *n == name).map(|(_, v)| v)
    }

    pub fn remove(&mut self, name: &str) {
        self.props.retain(|(n, _)| *n != name);
    }
}

// -- data encoding --------------------------------------------------------------------------------

fn int_bytes(size: u8, signed: bool, v: i64) -> Result<Vec<u8>, AafError> {
    let fits = match (size, signed) {
        (1, true) => i8::try_from(v).is_ok(),
        (1, false) => u8::try_from(v).is_ok(),
        (2, true) => i16::try_from(v).is_ok(),
        (2, false) => u16::try_from(v).is_ok(),
        (4, true) => i32::try_from(v).is_ok(),
        (4, false) => u32::try_from(v).is_ok(),
        (8, _) => !(!signed && v < 0),
        _ => false,
    };
    if !fits {
        return fail(format!(
            "{v} does not fit a {} {}-bit integer",
            if signed { "signed" } else { "unsigned" },
            size * 8
        ));
    }
    Ok(v.to_le_bytes()[..size as usize].to_vec())
}

fn utf16z(text: &str) -> Vec<u8> {
    let mut out: Vec<u8> = text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    out.extend_from_slice(&[0, 0]);
    out
}

/// The stored bytes of `value` as AAF type `ty` (little-endian).
pub fn encode(ty: &str, value: &Value) -> Result<Vec<u8>, AafError> {
    let m = model();
    let Some(t) = m.resolve(ty) else { return fail(format!("unknown AAF type {ty}")) };
    match (&t.kind, value) {
        (TypeKind::Int { size, signed }, Value::Int(v)) => int_bytes(*size, *signed, *v),
        (TypeKind::Int { size, signed }, Value::Bool(b)) => int_bytes(*size, *signed, *b as i64),
        (TypeKind::Enum { element, values }, v) => {
            let number = match v {
                Value::Enum(name) => match values.iter().find(|(_, n)| n == name) {
                    Some((num, _)) => *num,
                    None => return fail(format!("{name:?} is not a {} value", t.name)),
                },
                Value::Bool(b) => *b as i64,
                Value::Int(i) => *i,
                _ => return fail(format!("{} needs an enumeration value", t.name)),
            };
            encode(element, &Value::Int(number))
        }
        (TypeKind::ExtEnum { .. }, Value::Auid(text)) => Ok(auid(text).to_vec()),
        (TypeKind::Record { members }, v) => match (t.name, v) {
            ("AUID", Value::Auid(text)) => Ok(auid(text).to_vec()),
            ("AUID", Value::Bytes(b)) if b.len() == 16 => Ok(b.clone()),
            ("MobIDType", Value::MobId(b)) => Ok(b.to_vec()),
            ("Rational", Value::Rational(n, d)) => {
                let mut out = n.to_le_bytes().to_vec();
                out.extend_from_slice(&d.to_le_bytes());
                Ok(out)
            }
            ("TimeStamp", Value::Timestamp { year, month, day, hour, minute, second, centi }) => {
                let mut out = year.to_le_bytes().to_vec();
                out.extend_from_slice(&[*month, *day, *hour, *minute, *second, *centi]);
                Ok(out)
            }
            (_, Value::Record(parts)) => {
                if parts.len() != members.len() {
                    return fail(format!("{} has {} members", t.name, members.len()));
                }
                let mut out = Vec::new();
                for ((_, member), part) in members.iter().zip(parts) {
                    out.extend(encode(member, part)?);
                }
                Ok(out)
            }
            _ => fail(format!("{} cannot hold {value:?}", t.name)),
        },
        (TypeKind::Fixed { element, count }, v) => {
            let element_is_byte = matches!(m.resolve(element).map(|e| &e.kind), Some(TypeKind::Int { size: 1, .. }));
            match v {
                Value::Bytes(b) if element_is_byte => {
                    if b.len() != *count as usize {
                        return fail(format!("{} holds {count} bytes", t.name));
                    }
                    Ok(b.clone())
                }
                Value::List(items) => {
                    if items.len() != *count as usize {
                        return fail(format!("{} holds {count} elements", t.name));
                    }
                    let mut out = Vec::new();
                    for item in items {
                        out.extend(encode(element, item)?);
                    }
                    Ok(out)
                }
                _ => fail(format!("{} needs {count} elements", t.name)),
            }
        }
        (TypeKind::VArray { element } | TypeKind::Set { element }, v) => {
            if *element == "aafCharacter" {
                // a string array: each string null-terminated
                let Value::List(items) = v else { return fail("a string array needs strings") };
                let mut out = Vec::new();
                for item in items {
                    let Value::Str(s) = item else { return fail("a string array needs strings") };
                    out.extend(utf16z(s));
                }
                return Ok(out);
            }
            match v {
                Value::Bytes(b) if *element == "aafUInt8" => Ok(b.clone()),
                Value::List(items) => {
                    let mut out = Vec::new();
                    for item in items {
                        out.extend(encode(element, item)?);
                    }
                    Ok(out)
                }
                _ => fail(format!("{} needs a list", t.name)),
            }
        }
        (TypeKind::Str { element }, Value::Str(text)) => {
            if *element != "aafCharacter" {
                return fail(format!("{} strings are not written", t.name));
            }
            if text.contains('\0') {
                return fail("AAF strings cannot hold NUL characters");
            }
            Ok(utf16z(text))
        }
        (TypeKind::Indirect, Value::Indirect(inner_type, inner)) => {
            let Some(it) = m.ty(inner_type) else { return fail(format!("unknown AAF type {inner_type}")) };
            let mut out = vec![LITTLE_ENDIAN];
            out.extend_from_slice(&auid(it.auid));
            out.extend(encode(inner_type, inner)?);
            Ok(out)
        }
        _ => fail(format!("AAF type {} cannot hold {value:?}", t.name)),
    }
}

/// The stored form of a property of type `ty`.
pub fn form_of(ty: &str) -> Result<u16, AafError> {
    let m = model();
    let Some(t) = m.resolve(ty) else { return fail(format!("unknown AAF type {ty}")) };
    Ok(match &t.kind {
        TypeKind::StrongRef { .. } => SF_STRONG,
        TypeKind::WeakRef { .. } => SF_WEAK,
        TypeKind::VArray { element } | TypeKind::Set { element } => {
            let is_set = matches!(t.kind, TypeKind::Set { .. });
            match m.resolve(element).map(|e| &e.kind) {
                Some(TypeKind::StrongRef { .. }) => {
                    if is_set {
                        SF_STRONG_SET
                    } else {
                        SF_STRONG_VECTOR
                    }
                }
                Some(TypeKind::WeakRef { .. }) => {
                    if is_set {
                        SF_WEAK_SET
                    } else {
                        SF_WEAK_VECTOR
                    }
                }
                _ if is_set => SF_DATA_SET,
                _ => SF_DATA,
            }
        }
        TypeKind::Stream => SF_STREAM,
        _ => SF_DATA,
    })
}

fn squeeze(name: &str, size: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= size {
        return name.to_string();
    }
    let half = size / 2;
    let tail = size - half - 1;
    let mut out: String = chars[..half].iter().collect();
    out.push('-');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// The storage name of property `name` (pid `pid`), shortened to `size` characters with its pid.
pub fn mangle(name: &str, pid: u16, size: usize) -> String {
    let tag = format!("{pid:x}");
    format!("{}-{tag}", squeeze(name, size - tag.len() - 2))
}

fn class_clsid(class: &str) -> [u8; 16] {
    auid(model().class(class).map(|c| c.auid).unwrap_or(""))
}

struct Writer {
    paths: Vec<Vec<u16>>,
    sets: HashMap<Vec<u16>, HashSet<Vec<u8>>>,
    weak: Vec<(Vec<u16>, Vec<u8>, String)>,
}

impl Writer {
    fn tag(&mut self, path: &[(&str, &str)]) -> Result<(usize, Vec<u16>), AafError> {
        let m = model();
        let mut pids = Vec::new();
        for (class, prop) in path {
            match m.property(class, prop) {
                Some(p) => pids.push(p.pid),
                None => return fail(format!("{class} has no property {prop}")),
            }
        }
        let index = match self.paths.iter().position(|p| *p == pids) {
            Some(i) => i,
            None => {
                self.paths.push(pids.clone());
                self.paths.len() - 1
            }
        };
        Ok((index, pids))
    }

    /// `(table index, pid path, key pid, key type)` of a weak reference type's target.
    fn weak_target(&mut self, ty: &str) -> Result<(usize, Vec<u16>, u16, &'static str), AafError> {
        let m = model();
        let Some(TypeKind::WeakRef { class, path }) = m.resolve(ty).map(|t| &t.kind) else {
            return fail(format!("{ty} is not a weak reference"));
        };
        let Some(unique) = m.unique(class) else { return fail(format!("AAF class {class} has no unique identifier")) };
        let (index, pids) = self.tag(path)?;
        Ok((index, pids, unique.pid, unique.ty))
    }

    fn key_of(&self, obj: &Obj) -> Result<Vec<u8>, AafError> {
        let m = model();
        let Some(unique) = m.unique(obj.class) else {
            return fail(format!("AAF class {} has no unique identifier", obj.class));
        };
        match obj.get(unique.name) {
            Some(v) => encode(unique.ty, v),
            None => fail(format!("{} needs its {}", obj.class, unique.name)),
        }
    }

    fn store(&mut self, obj: &Obj, storage: &mut cfb::Storage, path: &[u16]) -> Result<(), AafError> {
        let m = model();
        let defined = m.properties(obj.class);
        for p in &defined {
            if !p.optional && p.name != "ObjClass" && obj.get(p.name).is_none() {
                return fail(format!("{} is missing its required property {}", obj.class, p.name));
            }
        }
        let mut entries: Vec<(u16, u16, Vec<u8>)> = Vec::new();
        for (name, value) in &obj.props {
            let Some(p) = defined.iter().find(|p| p.name == *name) else {
                return fail(format!("{} has no property {name}", obj.class));
            };
            let form = form_of(p.ty)?;
            let mut here = path.to_vec();
            here.push(p.pid);
            let data = match form {
                SF_DATA | SF_DATA_SET => encode(p.ty, value)?,
                SF_STRONG => {
                    let Value::Obj(child) = value else { return fail(format!("{}.{name} needs an object", obj.class)) };
                    let child_name = mangle(name, p.pid, 32);
                    let sub = storage.storage(&child_name, class_clsid(child.class))?;
                    self.store(child, sub, &here)?;
                    utf16z(&child_name)
                }
                SF_STRONG_VECTOR | SF_STRONG_SET => {
                    let Value::Objs(items) = value else {
                        return fail(format!("{}.{name} holds objects only", obj.class));
                    };
                    let index_name = mangle(name, p.pid, 22);
                    let mut index = Vec::new();
                    let n = items.len() as u32;
                    for v in [n, n, 0xFFFF_FFFF] {
                        index.extend_from_slice(&v.to_le_bytes());
                    }
                    let mut keys: HashSet<Vec<u8>> = HashSet::new();
                    if form == SF_STRONG_SET {
                        let mut key_pid = None;
                        for item in items {
                            if key_pid.is_none() {
                                key_pid = m.unique(item.class).map(|u| u.pid);
                            }
                        }
                        let key_size = match items.first() {
                            Some(first) => self.key_of(first)?.len(),
                            None => 16,
                        };
                        let key_pid = match key_pid {
                            Some(k) => k,
                            None => {
                                let element = match m.resolve(p.ty).map(|t| &t.kind) {
                                    Some(TypeKind::Set { element }) => *element,
                                    _ => "",
                                };
                                let class = match m.resolve(element).map(|t| &t.kind) {
                                    Some(TypeKind::StrongRef { class }) => *class,
                                    _ => "",
                                };
                                m.unique(class).map(|u| u.pid).unwrap_or(0)
                            }
                        };
                        index.extend_from_slice(&key_pid.to_le_bytes());
                        index.push(key_size as u8);
                    }
                    for (number, item) in items.iter().enumerate() {
                        let child_name = format!("{index_name}{{{number:x}}}");
                        let sub = storage.storage(&child_name, class_clsid(item.class))?;
                        self.store(item, sub, &here)?;
                        if form == SF_STRONG_SET {
                            let key = self.key_of(item)?;
                            if !keys.insert(key.clone()) {
                                return fail(format!("{}.{name} holds two objects with one key", obj.class));
                            }
                            index.extend_from_slice(&(number as u32).to_le_bytes());
                            index.extend_from_slice(&1u32.to_le_bytes());
                            index.extend_from_slice(&key);
                        } else {
                            index.extend_from_slice(&(number as u32).to_le_bytes());
                        }
                    }
                    if form == SF_STRONG_SET {
                        self.sets.entry(here.clone()).or_default().extend(keys);
                    }
                    storage.stream(&format!("{index_name} index"), index)?;
                    utf16z(&index_name)
                }
                SF_WEAK => {
                    let (tag, pids, key_pid, key_type) = self.weak_target(p.ty)?;
                    let key = encode(key_type, value)?;
                    self.weak.push((pids, key.clone(), format!("{}.{name}", obj.class)));
                    let mut out = (tag as u16).to_le_bytes().to_vec();
                    out.extend_from_slice(&key_pid.to_le_bytes());
                    out.push(key.len() as u8);
                    out.extend(key);
                    out
                }
                SF_WEAK_VECTOR | SF_WEAK_SET => {
                    let element = match m.resolve(p.ty).map(|t| &t.kind) {
                        Some(TypeKind::VArray { element } | TypeKind::Set { element }) => *element,
                        _ => return fail(format!("{} is not a reference array", p.ty)),
                    };
                    let (tag, pids, key_pid, key_type) = self.weak_target(element)?;
                    let Value::List(items) = value else { return fail(format!("{}.{name} needs a list", obj.class)) };
                    let mut keys = Vec::new();
                    for item in items {
                        keys.push(encode(key_type, item)?);
                    }
                    for key in &keys {
                        self.weak.push((pids.clone(), key.clone(), format!("{}.{name}", obj.class)));
                    }
                    let index_name = mangle(name, p.pid, 22);
                    let size = keys.first().map(Vec::len).unwrap_or(16);
                    let mut index = (keys.len() as u32).to_le_bytes().to_vec();
                    index.extend_from_slice(&(tag as u16).to_le_bytes());
                    index.extend_from_slice(&key_pid.to_le_bytes());
                    index.push(size as u8);
                    for key in keys {
                        index.extend(key);
                    }
                    storage.stream(&format!("{index_name} index"), index)?;
                    utf16z(&index_name)
                }
                other => return fail(format!("stored form {other:#x} is not written")),
            };
            if data.len() > 0xFFFF {
                return fail(format!("{}.{name} is larger than an AAF property can hold (64 KB)", obj.class));
            }
            entries.push((p.pid, form, data));
        }
        entries.sort();
        storage.stream("properties", properties_stream(&entries))?;
        Ok(())
    }
}

fn properties_stream(entries: &[(u16, u16, Vec<u8>)]) -> Vec<u8> {
    let mut stream = vec![LITTLE_ENDIAN, PROPERTY_VERSION];
    stream.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (pid, form, data) in entries {
        stream.extend_from_slice(&pid.to_le_bytes());
        stream.extend_from_slice(&form.to_le_bytes());
        stream.extend_from_slice(&(data.len() as u16).to_le_bytes());
    }
    for (_, _, data) in entries {
        stream.extend_from_slice(data);
    }
    stream
}

/// Classes (with bases) and types reachable from `classes` through property types, in the
/// reference's discovery order.
fn type_closure(classes: &[&'static str]) -> (Vec<&'static str>, Vec<&'static str>) {
    let m = model();
    let mut done_classes: Vec<&'static str> = Vec::new();
    let mut done_types: Vec<&'static str> = Vec::new();
    let mut work: Vec<&'static str> = classes.to_vec();
    while let Some(cls) = work.pop() {
        for name in m.lineage(cls) {
            if done_classes.contains(&name) {
                continue;
            }
            done_classes.push(name);
            let mut types: Vec<&'static str> = m.own(name).iter().map(|p| p.ty).collect();
            while let Some(ty) = types.pop() {
                if done_types.contains(&ty) {
                    continue;
                }
                done_types.push(ty);
                let Some(t) = m.ty(ty) else { continue };
                match &t.kind {
                    TypeKind::Enum { element, .. }
                    | TypeKind::Fixed { element, .. }
                    | TypeKind::VArray { element }
                    | TypeKind::Set { element }
                    | TypeKind::Str { element } => types.push(element),
                    TypeKind::Rename { target } => types.push(target),
                    TypeKind::Record { members } => types.extend(members.iter().map(|(_, t)| *t)),
                    TypeKind::StrongRef { class } => work.push(class),
                    TypeKind::WeakRef { class, path } => {
                        work.push(class);
                        work.extend(path.iter().filter(|(c, _)| *c != "Root").map(|(c, _)| *c));
                    }
                    _ => {}
                }
            }
        }
    }
    (done_classes, done_types)
}

fn type_class(kind: &TypeKind) -> &'static str {
    match kind {
        TypeKind::Int { .. } => "TypeDefinitionInteger",
        TypeKind::Enum { .. } => "TypeDefinitionEnumeration",
        TypeKind::Record { .. } => "TypeDefinitionRecord",
        TypeKind::Fixed { .. } => "TypeDefinitionFixedArray",
        TypeKind::VArray { .. } => "TypeDefinitionVariableArray",
        TypeKind::Rename { .. } => "TypeDefinitionRename",
        TypeKind::Str { .. } => "TypeDefinitionString",
        TypeKind::Stream => "TypeDefinitionStream",
        TypeKind::Opaque => "TypeDefinitionOpaque",
        TypeKind::ExtEnum { .. } => "TypeDefinitionExtendibleEnumeration",
        TypeKind::Char => "TypeDefinitionCharacter",
        TypeKind::GenericChar { .. } => "TypeDefinitionGenericCharacter",
        TypeKind::Indirect => "TypeDefinitionIndirect",
        TypeKind::Set { .. } => "TypeDefinitionSet",
        TypeKind::StrongRef { .. } => "TypeDefinitionStrongObjectReference",
        TypeKind::WeakRef { .. } => "TypeDefinitionWeakObjectReference",
    }
}

fn tid(ty: &str) -> Value {
    Value::Auid(model().ty(ty).map(|t| t.auid).unwrap_or("").to_string())
}

fn cid(class: &str) -> Value {
    Value::Auid(model().class(class).map(|c| c.auid).unwrap_or("").to_string())
}

fn type_definition(name: &'static str) -> Obj {
    let m = model();
    let t = m.ty(name).expect("closure types are baseline types");
    let mut obj = Obj::new(type_class(&t.kind))
        .with("Identification", Value::Auid(t.auid.into()))
        .with("Name", Value::Str(name.into()));
    match &t.kind {
        TypeKind::Int { size, signed } => {
            obj.set("Size", Value::Int(*size as i64));
            obj.set("IsSigned", Value::Bool(*signed));
        }
        TypeKind::Enum { element, values } => {
            obj.set("ElementType", tid(element));
            obj.set("ElementNames", Value::List(values.iter().map(|(_, n)| Value::Str((*n).into())).collect()));
            obj.set("ElementValues", Value::List(values.iter().map(|(v, _)| Value::Int(*v)).collect()));
        }
        TypeKind::ExtEnum { values } => {
            obj.set("ElementNames", Value::List(values.iter().map(|(_, n)| Value::Str((*n).into())).collect()));
            obj.set("ElementValues", Value::List(values.iter().map(|(a, _)| Value::Auid((*a).into())).collect()));
        }
        TypeKind::Record { members } => {
            obj.set("MemberTypes", Value::List(members.iter().map(|(_, t)| tid(t)).collect()));
            obj.set("MemberNames", Value::List(members.iter().map(|(n, _)| Value::Str((*n).into())).collect()));
        }
        TypeKind::Fixed { element, count } => {
            obj.set("ElementType", tid(element));
            obj.set("ElementCount", Value::Int(*count as i64));
        }
        TypeKind::VArray { element } | TypeKind::Set { element } | TypeKind::Str { element } => {
            obj.set("ElementType", tid(element));
        }
        TypeKind::Rename { target } => {
            obj.set("RenamedType", tid(target));
        }
        TypeKind::StrongRef { class } => {
            obj.set("ReferencedType", cid(class));
        }
        TypeKind::WeakRef { class, path } => {
            obj.set("ReferencedType", cid(class));
            obj.set(
                "TargetSet",
                Value::List(
                    path.iter()
                        .map(|(c, p)| Value::Auid(m.property(c, p).map(|p| p.auid).unwrap_or("").into()))
                        .collect(),
                ),
            );
        }
        TypeKind::GenericChar { size } => {
            obj.set("CharacterSize", Value::Int(*size as i64));
        }
        _ => {}
    }
    obj
}

fn class_definition(name: &'static str) -> Obj {
    let m = model();
    let c = m.class(name).expect("closure classes are baseline classes");
    let mut properties = Vec::new();
    for p in m.own(name) {
        let mut d = Obj::new("PropertyDefinition")
            .with("Identification", Value::Auid(p.auid.into()))
            .with("Name", Value::Str(p.name.into()))
            .with("Type", tid(p.ty))
            .with("IsOptional", Value::Bool(p.optional))
            .with("LocalIdentification", Value::Int(p.pid as i64));
        if p.unique {
            d.set("IsUniqueIdentifier", Value::Bool(true));
        }
        properties.push(d);
    }
    let parent = c.parent.and_then(|p| m.class(p)).map(|p| p.auid).unwrap_or(c.auid);
    let mut obj = Obj::new("ClassDefinition")
        .with("Identification", Value::Auid(c.auid.into()))
        .with("Name", Value::Str(name.into()))
        .with("IsConcrete", Value::Bool(c.concrete))
        .with("ParentClass", Value::Auid(parent.into()));
    if !properties.is_empty() {
        obj.set("Properties", Value::Objs(properties));
    }
    obj
}

fn graph_classes(obj: &Obj, found: &mut BTreeSet<&'static str>) {
    found.insert(obj.class);
    for (_, v) in &obj.props {
        match v {
            Value::Obj(o) => graph_classes(o, found),
            Value::Objs(list) => list.iter().for_each(|o| graph_classes(o, found)),
            _ => {}
        }
    }
}

/// The AAF file (bytes) whose Header object is `header`.
pub fn write_file(header: &Obj) -> Result<Vec<u8>, AafError> {
    if header.class != "Header" {
        return fail("An AAF file starts at its Header");
    }
    let m = model();
    let mut used = BTreeSet::new();
    graph_classes(header, &mut used);
    used.extend(["MetaDictionary", "ClassDefinition", "PropertyDefinition"]);
    let start: Vec<&'static str> = used.iter().copied().collect();
    let (mut classes, mut types) = type_closure(&start);
    // the type definitions themselves are objects of TypeDefinition* classes, which reach more types
    for _ in 0..4 {
        let mut all: BTreeSet<&'static str> = classes.iter().copied().collect();
        for t in &types {
            if let Some(td) = m.ty(t) {
                all.insert(type_class(&td.kind));
            }
        }
        let sorted: Vec<&'static str> = all.into_iter().collect();
        let (more_classes, more_types) = type_closure(&sorted);
        let same = more_classes.iter().collect::<HashSet<_>>() == classes.iter().collect::<HashSet<_>>()
            && more_types.iter().collect::<HashSet<_>>() == types.iter().collect::<HashSet<_>>();
        classes = more_classes;
        types = more_types;
        if same {
            break;
        }
    }
    let mut classes: Vec<&'static str> = classes.into_iter().filter(|c| *c != "Root").collect();
    classes.sort();
    types.sort();
    let metadict = Obj::new("MetaDictionary")
        .with("ClassDefinitions", Value::Objs(classes.iter().map(|c| class_definition(c)).collect()))
        .with("TypeDefinitions", Value::Objs(types.iter().map(|t| type_definition(t)).collect()));
    let mut writer = Writer { paths: Vec::new(), sets: HashMap::new(), weak: Vec::new() };
    let mut root = cfb::Storage::root(class_clsid("Root"));
    let mut entries = Vec::new();
    for (prop, value) in [("MetaDictionary", &metadict), ("Header", header)] {
        let pid = m.property("Root", prop).map(|p| p.pid).unwrap_or(0);
        let child = format!("{prop}-{pid}");
        let sub = root.storage(&child, class_clsid(value.class))?;
        writer.store(value, sub, &[pid])?;
        entries.push((pid, SF_STRONG, utf16z(&child)));
    }
    entries.sort();
    root.stream("properties", properties_stream(&entries))?;
    for (pids, key, place) in &writer.weak {
        if !writer.sets.get(pids).is_some_and(|s| s.contains(key)) {
            return fail(format!("{place} refers to an object the file does not hold"));
        }
    }
    let mut table = vec![LITTLE_ENDIAN];
    table.extend_from_slice(&(writer.paths.len() as u16).to_le_bytes());
    table.extend_from_slice(&(writer.paths.iter().map(|p| p.len() + 1).sum::<usize>() as u32).to_le_bytes());
    for pids in &writer.paths {
        for pid in pids.iter().chain(std::iter::once(&0)) {
            table.extend_from_slice(&pid.to_le_bytes());
        }
    }
    root.stream("referenced properties", table)?;
    Ok(cfb::write(root, auid(AAF_4K_SIGNATURE)))
}
