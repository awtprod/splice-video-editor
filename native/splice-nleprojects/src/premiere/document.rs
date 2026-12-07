//! A `.prproj` document: gzip framing, the XML tree, the object table and payloads
//! (py-premiere `xml/document.py`, `xml/gzip_io.py`).

use std::collections::{HashMap, HashSet};
use std::io::Read;

use base64::Engine;
use flate2::read::DeflateDecoder;

use crate::xml::{self, Element, Limits};
use crate::{Error, Result};

/// Largest `.prproj` accepted (premiere.py `_check_size`).
pub const MAX_PROJECT_BYTES: usize = 50 * 1024 * 1024;
/// Largest decompressed XML accepted.
pub const MAX_EXPANDED_BYTES: usize = 250 * 1024 * 1024;

/// The original gzip header, re-emitted verbatim on save.
#[derive(Debug, Clone)]
pub struct Framing {
    /// Header bytes.
    pub header: Vec<u8>,
}

impl Framing {
    /// py-premiere's default header for new files: mtime 0, OS byte 10.
    pub fn default_header() -> Framing {
        Framing { header: vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 10] }
    }
}

fn header_length(data: &[u8]) -> Result<usize> {
    let bad = || Error::invalid("not a Premiere project file: truncated gzip header");
    if data.len() < 10 {
        return Err(bad());
    }
    let flags = data[3];
    let mut pos = 10usize;
    if flags & 0x04 != 0 {
        let x = data.get(pos..pos + 2).ok_or_else(bad)?;
        pos += 2 + u16::from_le_bytes([x[0], x[1]]) as usize;
    }
    for flag in [0x08u8, 0x10] {
        if flags & flag != 0 {
            let rest = data.get(pos..).ok_or_else(bad)?;
            let z = rest.iter().position(|&b| b == 0).ok_or_else(bad)?;
            pos += z + 1;
        }
    }
    if flags & 0x02 != 0 {
        pos += 2;
    }
    if pos > data.len() {
        return Err(bad());
    }
    Ok(pos)
}

/// The words a project over [`MAX_PROJECT_BYTES`] is refused with (the reference's).
pub fn too_large() -> Error {
    Error::invalid("Premiere project is too large")
}

/// The project bytes as XML plus framing (`None` for an uncompressed file), bounded.
pub fn decompress(data: &[u8]) -> Result<(Vec<u8>, Option<Framing>)> {
    if data.len() > MAX_PROJECT_BYTES {
        return Err(too_large());
    }
    if !data.starts_with(&[0x1f, 0x8b]) {
        return Ok((data.to_vec(), None));
    }
    let start = header_length(data)?;
    let body = &data[start..];
    let mut cursor = std::io::Cursor::new(body);
    let mut xml = Vec::new();
    {
        let mut decoder = DeflateDecoder::new(&mut cursor);
        let mut limited = (&mut decoder).take(MAX_EXPANDED_BYTES as u64 + 1);
        limited
            .read_to_end(&mut xml)
            .map_err(|e| Error::invalid(format!("not a Premiere project file: corrupt deflate stream: {e}")))?;
        if xml.len() > MAX_EXPANDED_BYTES {
            return Err(Error::invalid("Premiere project expands beyond the supported size"));
        }
        // Drain the decoder to the end of the deflate stream so the trailer position is known.
        let mut probe = [0u8; 1];
        if decoder.read(&mut probe).map_err(|e| Error::invalid(format!("corrupt deflate stream: {e}")))? != 0 {
            return Err(Error::invalid("Premiere project expands beyond the supported size"));
        }
    }
    let consumed = deflate_consumed(body, xml.len())?;
    let trailer = &body[consumed..];
    if trailer.len() < 8 {
        return Err(Error::invalid("not a Premiere project file: truncated gzip trailer"));
    }
    if trailer.len() > 8 {
        return Err(Error::invalid("not a Premiere project file: multi-member gzip files are not supported"));
    }
    let crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let isize = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
    let mut c = flate2::Crc::new();
    c.update(&xml);
    if crc != c.sum() || isize != (xml.len() as u32) {
        return Err(Error::invalid("not a Premiere project file: gzip CRC/length mismatch"));
    }
    Ok((xml, Some(Framing { header: data[..start].to_vec() })))
}

/// Bytes of `body` the raw deflate stream occupies (found with a low-level decompressor).
fn deflate_consumed(body: &[u8], expected: usize) -> Result<usize> {
    let mut d = flate2::Decompress::new(false);
    let mut out = vec![0u8; 1 << 16];
    let mut produced = 0usize;
    loop {
        let before_in = d.total_in() as usize;
        let before_out = d.total_out();
        let status = d
            .decompress(&body[before_in..], &mut out, flate2::FlushDecompress::None)
            .map_err(|e| Error::invalid(format!("not a Premiere project file: corrupt deflate stream: {e}")))?;
        produced += (d.total_out() - before_out) as usize;
        if produced > expected {
            return Err(Error::invalid("corrupt deflate stream"));
        }
        if status == flate2::Status::StreamEnd {
            return Ok(d.total_in() as usize);
        }
        if d.total_in() as usize == before_in && d.total_out() == before_out {
            return Err(Error::invalid("not a Premiere project file: truncated deflate stream"));
        }
    }
}

/// Frame XML the way Premiere writes it (zlib level 6, raw deflate inside the kept header).
pub fn compress(xml: &[u8], framing: Option<&Framing>) -> Vec<u8> {
    let Some(framing) = framing else { return xml.to_vec() };
    let mut out = framing.header.clone();
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(6));
    use std::io::Write;
    enc.write_all(xml).expect("in-memory write");
    out.extend(enc.finish().expect("in-memory write"));
    let mut c = flate2::Crc::new();
    c.update(xml);
    out.extend(c.sum().to_le_bytes());
    out.extend((xml.len() as u32).to_le_bytes());
    out
}

/// The parsed document with its top-level object table.
#[derive(Debug, Clone)]
pub struct Document {
    /// `PremiereData`.
    pub root: Element,
    /// Gzip framing of the original.
    pub framing: Option<Framing>,
    by_id: HashMap<String, usize>,
    by_uid: HashMap<String, usize>,
    highest_id: u64,
    payloads: Option<HashMap<String, Vec<u8>>>,
    /// Top-level objects removed by an edit; dropped from the tree on [`Document::finish`], so
    /// root positions held by the model stay valid while a save runs.
    removed: std::collections::BTreeSet<usize>,
}

fn element_addr(e: &Element) -> usize {
    e as *const Element as usize
}

impl Document {
    /// Parse and self-check a project file (bytes as stored on disk).
    pub fn from_bytes(data: &[u8]) -> Result<Document> {
        let (xml_bytes, framing) = decompress(data)?;
        let parsed = xml::parse(&xml_bytes, Limits { max_depth: 256, max_elements: 5_000_000, max_attributes: 64 })
            .map_err(|e| Error::invalid(format!("not a Premiere project file: {e}")))?;
        let doc = Document::new(parsed.root, framing)?;
        // The serializer reproduces exactly what Premiere wrote; anything it would change is refused.
        let again = xml::serialize_premiere(&doc.root)
            .map_err(|e| Error::invalid(format!("cannot faithfully round-trip this file; {e}")))?;
        if again != xml_bytes {
            let off =
                again.iter().zip(&xml_bytes).position(|(a, b)| a != b).unwrap_or(again.len().min(xml_bytes.len()));
            return Err(Error::invalid(format!(
                "cannot faithfully round-trip this file; first divergence at payload offset {off}"
            )));
        }
        Ok(doc)
    }

    /// Index a root element.
    pub fn new(root: Element, framing: Option<Framing>) -> Result<Document> {
        let mut doc = Document {
            root,
            framing,
            by_id: HashMap::new(),
            by_uid: HashMap::new(),
            highest_id: 0,
            payloads: None,
            removed: Default::default(),
        };
        doc.reindex()?;
        Ok(doc)
    }

    /// Rebuild the object indexes (after a top-level object was removed or inserted).
    pub fn reindex(&mut self) -> Result<()> {
        self.by_id.clear();
        self.by_uid.clear();
        for (i, e) in self.root.children.iter().enumerate() {
            if self.removed.contains(&i) {
                continue;
            }
            if let Some(id) = e.get("ObjectID") {
                if self.by_id.insert(id.to_string(), i).is_some() {
                    return Err(Error::invalid(format!("not a Premiere project file: duplicate ObjectID {id:?}")));
                }
                if let Ok(n) = id.parse::<u64>()
                    && id.bytes().all(|b| b.is_ascii_digit())
                {
                    self.highest_id = self.highest_id.max(n);
                }
            }
            if let Some(uid) = e.get("ObjectUID")
                && self.by_uid.insert(uid.to_string(), i).is_some()
            {
                return Err(Error::invalid(format!("not a Premiere project file: duplicate ObjectUID {uid:?}")));
            }
        }
        self.payloads = None;
        Ok(())
    }

    /// Follow an element's `ObjectRef`/`ObjectURef` to its top-level target.
    pub fn resolve(&self, e: &Element) -> Result<&Element> {
        Ok(&self.root.children[self.resolve_index(e)?])
    }

    /// The root position of an element's reference target.
    pub fn resolve_index(&self, e: &Element) -> Result<usize> {
        if let Some(r) = e.get("ObjectRef") {
            return self.by_id.get(r).copied().ok_or_else(|| Error::invalid(format!("unknown ObjectID {r:?}")));
        }
        if let Some(r) = e.get("ObjectURef") {
            return self.by_uid.get(r).copied().ok_or_else(|| Error::invalid(format!("unknown ObjectUID {r:?}")));
        }
        Err(Error::invalid(format!("<{}> carries no ObjectRef/ObjectURef", e.tag)))
    }

    /// The object with an id.
    pub fn by_object_id(&self, id: &str) -> Option<&Element> {
        self.by_id.get(id).map(|&i| &self.root.children[i])
    }

    /// Root position of an object id.
    pub fn index_of_id(&self, id: &str) -> Option<usize> {
        self.by_id.get(id).copied()
    }

    /// Root position of an object uid.
    pub fn index_of_uid(&self, uid: &str) -> Option<usize> {
        self.by_uid.get(uid).copied()
    }

    /// The object with a uid.
    pub fn by_object_uid(&self, uid: &str) -> Option<&Element> {
        self.by_uid.get(uid).map(|&i| &self.root.children[i])
    }

    /// Decode a base64 payload element, following `BinaryHash` to its stored copy.
    pub fn payload(&mut self, e: &Element) -> Option<Vec<u8>> {
        let text = e.text_str().trim();
        if text.is_empty() {
            let hash = e.get("BinaryHash")?;
            if self.payloads.is_none() {
                self.payloads = Some(index_payloads(&self.root));
            }
            return self.payloads.as_ref().and_then(|m| m.get(hash).cloned());
        }
        decode_b64(text)
    }

    /// Like [`Document::payload`] without caching (for shared borrows).
    pub fn payload_ref(&self, e: &Element) -> Option<Vec<u8>> {
        let text = e.text_str().trim();
        if text.is_empty() {
            let hash = e.get("BinaryHash")?;
            if let Some(m) = &self.payloads {
                return m.get(hash).cloned();
            }
            for el in self.root.iter() {
                if el.get("BinaryHash") == Some(hash) && !el.text_str().trim().is_empty() {
                    return decode_b64(el.text_str().trim());
                }
            }
            return None;
        }
        decode_b64(text)
    }

    /// Forget the payload index (after a payload was rewritten).
    pub fn reset_payloads(&mut self) {
        self.payloads = None;
    }

    /// Build the payload index now (so shared-borrow reads are fast).
    pub fn warm_payloads(&mut self) {
        if self.payloads.is_none() {
            self.payloads = Some(index_payloads(&self.root));
        }
    }

    /// Whether some element already stores this hash's payload.
    pub fn payload_stored(&mut self, hash: &str) -> bool {
        self.warm_payloads();
        self.payloads.as_ref().is_some_and(|m| m.contains_key(hash))
    }

    /// The next free integer ObjectID.
    pub fn next_object_id(&self) -> String {
        (self.highest_id + 1).to_string()
    }

    /// Append a top-level object under a fresh ObjectID; returns the id.
    pub fn add_object(&mut self, mut e: Element) -> Result<String> {
        let id = self.next_object_id();
        if e.get("ObjectID").is_some() {
            e.set("ObjectID", &id);
        } else {
            e.attrs.insert(0, ("ObjectID".to_string(), id.clone()));
        }
        self.attach_object(e)?;
        Ok(id)
    }

    /// Append a top-level object that already carries its identifier.
    pub fn attach_object(&mut self, e: Element) -> Result<usize> {
        self.root.append_uniform(e).map_err(|e| Error::invalid(e.0))?;
        let i = self.root.children.len() - 1;
        let e = &self.root.children[i];
        if let Some(id) = e.get("ObjectID") {
            self.by_id.insert(id.to_string(), i);
            if let Ok(n) = id.parse::<u64>() {
                self.highest_id = self.highest_id.max(n);
            }
        }
        if let Some(uid) = e.get("ObjectUID") {
            self.by_uid.insert(uid.to_string(), i);
        }
        self.payloads = None;
        Ok(i)
    }

    /// Detach a top-level object by root position (dropped from the indexes now, from the
    /// tree on [`Document::finish`]).
    pub fn remove_object_at(&mut self, index: usize) -> Result<()> {
        if !self.removed.insert(index) {
            return Ok(());
        }
        let e = &self.root.children[index];
        if let Some(id) = e.get("ObjectID") {
            self.by_id.remove(id);
        }
        if let Some(uid) = e.get("ObjectUID") {
            self.by_uid.remove(uid);
        }
        self.payloads = None;
        Ok(())
    }

    /// Whether a root position was removed.
    pub fn is_removed(&self, index: usize) -> bool {
        self.removed.contains(&index)
    }

    /// Apply pending removals to the tree (positions change afterwards).
    pub fn finish(&mut self) -> Result<()> {
        let removed = std::mem::take(&mut self.removed);
        for &i in removed.iter().rev() {
            self.root.remove_child_at(i);
        }
        let keep = self.highest_id;
        self.reindex()?;
        self.highest_id = self.highest_id.max(keep);
        Ok(())
    }

    /// Detach the object a reference names.
    pub fn remove_object_by_id(&mut self, id: &str) -> Result<()> {
        if let Some(i) = self.index_of_id(id) {
            self.remove_object_at(i)?;
        }
        Ok(())
    }

    /// The XML payload bytes.
    pub fn to_xml_bytes(&self) -> Result<Vec<u8>> {
        xml::serialize_premiere(&self.root).map_err(|e| Error::invalid(e.0))
    }

    /// The file as written to disk.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        Ok(compress(&self.to_xml_bytes()?, self.framing.as_ref()))
    }

    /// Set of addresses of elements under nested ObjectID/ObjectUID carriers (scoped refs).
    pub fn scoped(&self) -> HashSet<usize> {
        let mut out = HashSet::new();
        for top in &self.root.children {
            for nested in top.iter().into_iter().skip(1) {
                if nested.get("ObjectID").is_some() || nested.get("ObjectUID").is_some() {
                    for d in nested.iter() {
                        out.insert(element_addr(d));
                    }
                }
            }
        }
        out
    }
}

fn decode_b64(text: &str) -> Option<Vec<u8>> {
    let clean: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD.decode(clean.as_bytes()).ok()
}

fn index_payloads(root: &Element) -> HashMap<String, Vec<u8>> {
    let mut m = HashMap::new();
    for e in root.iter() {
        let Some(h) = e.get("BinaryHash") else { continue };
        let t = e.text_str().trim();
        if t.is_empty() || m.contains_key(h) {
            continue;
        }
        if let Some(bytes) = decode_b64(t) {
            m.insert(h.to_string(), bytes);
        }
    }
    m
}

/// Encode a payload the way Premiere stores block-form base64 (no wrapping needed for reads).
pub fn encode_b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
