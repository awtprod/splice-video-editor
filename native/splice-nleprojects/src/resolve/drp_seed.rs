//! A library `Project.db` made from a `.drp`, so a project opened from a `.drp` can seed a save
//! (`resolve/drp_seed.py`).
//!
//! A `.drp` is a zip of XML documents whose elements are the rows of a library project: an element
//! with a `DbId` is a row of the table its type lives in, its child elements are the row's columns
//! (a binary column as hex text), an object nested in a column is a row of its own whose id the
//! column holds and which names its owner in an `<Owner>_id` column, and a vector
//! (`<X><Element>...`) is a join table named after its two tables in sorted order. The
//! database's layout (tables, column types, indexes, Resolve's two triggers) is taken from a
//! Resolve 21 project in the target library (the schema donor), never invented; the few tables a
//! `.drp` does not carry are copied from it too. A Resolve export changes a few values on the way
//! to the `.drp`, which cannot all be undone exactly, so a project made from a `.drp` is written
//! only when the user allows unproven changes, and the report says so.

#![allow(clippy::type_complexity)]

use std::collections::HashMap;
use std::path::Path;

use rusqlite::Connection;

use super::rows::{Row, Value};
use super::source::{self, MAX_DRP_BYTES, MAX_ELEMENTS, MAX_MEMBER_BYTES, MAX_XML_BYTES};
use super::writer::{OPT_IN, Report, SResult, SaveError};
use crate::xml::Element;

const JOIN_COLUMNS: [&str; 4] = ["DbOwner", "DbAssociate", "DbPropertyName", "DbIndex"];

type Columns = Vec<(String, String, Option<String>)>;

struct Conversion {
    tables: Vec<(String, Columns)>,
    rows: Vec<(String, Vec<(String, Row)>)>,
    joins: Vec<(String, Vec<Row>)>,
    unplaced: Vec<(String, String)>,
    pending: Vec<(String, String, String, i64, String)>,
}

fn family(name: &str) -> Option<&'static str> {
    if name.starts_with("Sm2Ti") && name != "Sm2TiTrack" {
        return Some("Sm2TiItem");
    }
    let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_');
    if let Some(mid) = name.strip_prefix("Sm2Mp").and_then(|r| r.strip_suffix("Clip"))
        && (mid.is_empty() || word(mid))
    {
        return Some("Sm2MpMedia");
    }
    if let Some(pre) = name.strip_suffix("LockableBlob")
        && (pre.is_empty() || word(pre))
    {
        return Some("BtLockableBlob");
    }
    if name == "Sm2LockableBlobMap" {
        return Some("BtLockableBlobMap");
    }
    if name == "SmPTZRPreset" {
        return Some("SmPreset");
    }
    None
}

impl Conversion {
    fn cols(&self, table: &str) -> Option<&Columns> {
        self.tables.iter().find(|(n, _)| n == table).map(|(_, c)| c)
    }

    fn has_col(&self, table: &str, col: &str) -> bool {
        self.cols(table).is_some_and(|c| c.iter().any(|(n, _, _)| n == col))
    }

    fn table_for(&self, tag: &str) -> Option<String> {
        let name = tag.replace("__", "::");
        if self.has_col(&name, &format!("{name}_id")) {
            return Some(name);
        }
        family(&name).filter(|t| self.cols(t).is_some()).map(str::to_string)
    }

    fn table_rows(&mut self, table: &str) -> &mut Vec<(String, Row)> {
        if let Some(i) = self.rows.iter().position(|(n, _)| n == table) {
            return &mut self.rows[i].1;
        }
        self.rows.push((table.to_string(), Vec::new()));
        &mut self.rows.last_mut().expect("pushed").1
    }

    fn join(&mut self, table: String, row: Row) {
        match self.joins.iter_mut().find(|(n, _)| *n == table) {
            Some((_, l)) => l.push(row),
            None => self.joins.push((table, vec![row])),
        }
    }

    fn table_of_id(&self, id: &str) -> Option<String> {
        self.rows.iter().find(|(_, r)| r.iter().any(|(k, _)| k == id)).map(|(n, _)| n.clone())
    }
}

fn value(text: Option<&str>, declared: &str, default: Option<&str>) -> Value {
    let declared = declared.to_lowercase();
    let text = text.unwrap_or("");
    if text.is_empty() {
        if default.is_some_and(|d| d.trim_matches('\'').is_empty()) && declared.contains("char") {
            return Value::Text(String::new());
        }
        return Value::Null;
    }
    if declared.contains("blob") {
        let t = text.trim();
        if t.len().is_multiple_of(2) && t.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Value::Blob(
                (0..t.len()).step_by(2).map(|i| u8::from_str_radix(&t[i..i + 2], 16).unwrap_or(0)).collect(),
            );
        }
        return Value::Text(text.into());
    }
    if declared.contains("bool") {
        return match text.trim() {
            "true" => Value::Integer(1),
            "false" => Value::Integer(0),
            _ => Value::Text(text.into()),
        };
    }
    if declared.contains("int") {
        return text.trim().parse().map(Value::Integer).unwrap_or(Value::Text(text.into()));
    }
    if declared.contains("double") || declared.contains("real") || declared.contains("float") {
        return text.trim().parse().map(Value::Real).unwrap_or(Value::Text(text.into()));
    }
    Value::Text(text.into())
}

fn element(conv: &mut Conversion, el: &Element, owner: Option<(&str, &str)>) -> Option<(String, String)> {
    let rid = el.get("DbId")?.to_string();
    let Some(table) = conv.table_for(&el.tag) else {
        conv.unplaced.push((el.tag.clone(), "no table of this type in the schema".into()));
        return None;
    };
    let columns: HashMap<String, (String, Option<String>)> =
        conv.cols(&table).expect("known").iter().map(|(c, t, d)| (c.clone(), (t.clone(), d.clone()))).collect();
    let mut row = Row::new();
    row.insert(format!("{table}_id"), Value::Text(rid.clone()));
    if columns.contains_key("DbType") {
        row.insert("DbType".into(), Value::Text(el.tag.replace("__", "::")));
    }
    if let Some((otable, oid)) = owner
        && columns.contains_key(&format!("{otable}_id"))
    {
        row.insert(format!("{otable}_id"), Value::Text(oid.into()));
    }
    for child in &el.children {
        let name = child.tag.replace("__", "::");
        let nested: Vec<&Element> = child.children.iter().filter(|g| g.get("DbId").is_some()).collect();
        let elements: Vec<&Element> = child.children.iter().filter(|g| g.tag == "Element").collect();
        if !nested.is_empty() && elements.is_empty() {
            let placed = element(conv, nested[0], Some((&table, &rid)));
            if columns.contains_key(&name)
                && let Some((_, id)) = placed
            {
                row.insert(name, Value::Text(id));
            }
            continue;
        }
        if !elements.is_empty() {
            for (index, holder) in elements.iter().enumerate() {
                let inner: Vec<&Element> = holder.children.iter().filter(|g| g.get("DbId").is_some()).collect();
                if !inner.is_empty() {
                    if let Some((ptable, pid)) = element(conv, inner[0], Some((&table, &rid))) {
                        let mut pair = [table.clone(), ptable];
                        pair.sort();
                        let join = super::rows::row(vec![
                            ("DbOwner", Value::Text(rid.clone())),
                            ("DbAssociate", Value::Text(pid)),
                            ("DbPropertyName", Value::Text(name.clone())),
                            ("DbIndex", Value::Integer(index as i64)),
                        ]);
                        conv.join(pair.join("_"), join);
                    }
                    continue;
                }
                let text = holder.text.as_deref().unwrap_or("").trim().to_string();
                if !text.is_empty() {
                    conv.pending.push((table.clone(), rid.clone(), name.clone(), index as i64, text));
                }
            }
            continue;
        }
        if !child.children.is_empty() {
            for grand in child.iter().into_iter().skip(1) {
                if grand.get("DbId").is_some() {
                    element(conv, grand, Some((&table, &rid)));
                }
            }
            continue;
        }
        let Some((declared, default)) = columns.get(&name) else {
            if child.text.as_deref().is_some_and(|t| !t.trim().is_empty()) {
                conv.unplaced.push((format!("{table}.{name}"), "no such column in the schema".into()));
            }
            continue;
        };
        row.insert(name, value(child.text.as_deref(), declared, default.as_deref()));
    }
    let list = conv.table_rows(&table);
    if let Some(slot) = list.iter_mut().find(|(k, _)| *k == rid) {
        slot.1 = row;
        let short: String = rid.chars().take(8).collect();
        conv.unplaced.push((format!("{table} {short}"), "the id occurs twice".into()));
    } else {
        list.push((rid.clone(), row));
    }
    Some((table, rid))
}

fn owners(conv: &mut Conversion) {
    let sequences: Vec<(String, Row)> =
        conv.rows.iter().find(|(n, _)| n == "Sm2Sequence").map(|(_, r)| r.clone()).unwrap_or_default();
    for (sequence_id, sequence) in sequences {
        let blob = super::rows::blob(&sequence, "FieldsBlob").unwrap_or_default();
        let reference = super::blobs::keyed_dict(blob)
            .ok()
            .and_then(|k| k.get("SeqRef").and_then(super::blobs::Kd::as_str).map(str::to_string));
        if let Some(r) = reference
            && let Some((_, list)) = conv.rows.iter_mut().find(|(n, _)| n == "Sm2SequenceContainer")
            && let Some((_, container)) = list.iter_mut().find(|(k, _)| *k == r)
        {
            container.entry("Sm2Sequence_id".into()).or_insert(Value::Text(sequence_id.clone()));
        }
    }
    for (owner_table, child_table) in [("Sm2MediaPool", "Sm2MpFolder"), ("SM_Project", "Gallery::GyGallery")] {
        let owners: Vec<String> = conv
            .rows
            .iter()
            .find(|(n, _)| n == owner_table)
            .map(|(_, r)| r.iter().map(|(k, _)| k.clone()).collect())
            .unwrap_or_default();
        let column = format!("{owner_table}_id");
        if owners.len() == 1
            && conv.has_col(child_table, &column)
            && let Some((_, list)) = conv.rows.iter_mut().find(|(n, _)| n == child_table)
        {
            for (_, row) in list.iter_mut() {
                row.entry(column.clone()).or_insert(Value::Text(owners[0].clone()));
            }
        }
    }
    let joins = std::mem::take(&mut conv.joins);
    for (table, joined) in joins {
        if conv.cols(&table).is_some() {
            conv.joins.push((table, joined));
            continue;
        }
        for row in joined {
            let owner = super::rows::pystr(super::rows::get(&row, "DbOwner"));
            let child = super::rows::pystr(super::rows::get(&row, "DbAssociate"));
            let owner_table = conv.table_of_id(&owner);
            let child_tables: Vec<String> =
                conv.rows.iter().filter(|(_, r)| r.iter().any(|(k, _)| *k == child)).map(|(n, _)| n.clone()).collect();
            for child_table in child_tables {
                match &owner_table {
                    Some(ot) if conv.has_col(&child_table, &format!("{ot}_id")) => {
                        let col = format!("{ot}_id");
                        let list = conv.table_rows(&child_table);
                        if let Some((_, r)) = list.iter_mut().find(|(k, _)| *k == child) {
                            r.insert(col, Value::Text(owner.clone()));
                        }
                    }
                    _ => conv.unplaced.push((table.clone(), "a vector with no join table and no owner column".into())),
                }
            }
        }
    }
}

fn read_members(drp: &Path) -> SResult<Vec<(String, Element)>> {
    // Its size first, then a read that stops past the limit: an oversize file is never read
    // whole (the limit is the one `--limit MAX_DRP_BYTES` sets).
    let limit = source::lim("MAX_DRP_BYTES", MAX_DRP_BYTES);
    let too_large = || SaveError::resolve("The .drp is larger than Splice opens.");
    if std::fs::metadata(drp).map_err(|e| SaveError::os(&e))?.len() > limit as u64 {
        return Err(too_large());
    }
    let mut data = Vec::new();
    {
        use std::io::Read;
        std::fs::File::open(drp)
            .and_then(|f| f.take(limit as u64 + 1).read_to_end(&mut data))
            .map_err(|e| SaveError::os(&e))?;
    }
    if data.len() > limit {
        return Err(too_large());
    }
    let members = crate::zip::members(&data, source::MAX_MEMBERS)
        .map_err(|_| SaveError::resolve("This is not a DaVinci Resolve project (.drp) file."))?;
    let mut budget = MAX_ELEMENTS;
    let mut xml_left = source::lim("MAX_XML_BYTES", MAX_XML_BYTES);
    let mut out = Vec::new();
    for m in &members {
        if m.is_dir() || !m.name.ends_with(".xml") {
            continue;
        }
        if m.size as usize > MAX_MEMBER_BYTES {
            return Err(SaveError::resolve("A .drp member is larger than Splice reads."));
        }
        // The size the archive declares can be false: what is read is what counts, member by
        // member and all together (`read` hands back one byte more than the limit when over it).
        let limit = source::lim("MAX_MEMBER_BYTES", MAX_MEMBER_BYTES).min(xml_left);
        let raw = crate::zip::read(&data, m, limit)
            .map_err(|e| SaveError::resolve(format!("{} cannot be read from the archive ({}).", m.name, e.0)))?;
        if raw.len() > limit {
            return Err(SaveError::resolve("A .drp member is larger than Splice reads."));
        }
        xml_left -= raw.len();
        out.push((m.name.clone(), source::parse_xml(&raw, &m.name, &mut budget)?));
    }
    Ok(out)
}

type Schema = (Vec<(String, String, String)>, Vec<(String, Columns)>, i64, String, i64, Vec<(String, Vec<Vec<Value>>)>);

fn schema(donor: &Path) -> SResult<Schema> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let conn = source::connect(donor, deadline)?;
    let statements: Vec<(String, String, String)> = {
        let mut st = conn.prepare("SELECT type, name, sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY rowid")?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?
    };
    let mut tables = Vec::new();
    for (kind, name, _) in &statements {
        if kind == "table" {
            let mut st = conn.prepare(&format!("PRAGMA table_info(\"{}\")", name.replace('"', "\"\"")))?;
            let cols: Columns = st
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        r.get::<_, Option<String>>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
            tables.push((name.clone(), cols));
        }
    }
    let page: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let encoding: String = conn.query_row("PRAGMA encoding", [], |r| r.get(0))?;
    let version: i64 = conn.query_row("SELECT ProjectVersion FROM SM_Project", [], |r| r.get(0))?;
    let mut carried = Vec::new();
    for (name, cols) in &tables {
        let names: Vec<&str> = cols.iter().map(|(c, _, _)| c.as_str()).collect();
        if !names.contains(&format!("{name}_id").as_str()) && !JOIN_COLUMNS.iter().all(|c| names.contains(c)) {
            let mut st = conn.prepare(&format!("SELECT * FROM \"{}\"", name.replace('"', "\"\"")))?;
            let n = st.column_count();
            let rows: Vec<Vec<Value>> = st
                .query_map([], |r| (0..n).map(|i| r.get::<_, Value>(i)).collect::<rusqlite::Result<Vec<_>>>())?
                .collect::<rusqlite::Result<_>>()?;
            carried.push((name.clone(), rows));
        }
    }
    Ok((statements, tables, page, encoding, version, carried))
}

fn convert(drp: &Path, donor: &Path) -> SResult<(Conversion, Schema)> {
    let schema = schema(donor)?;
    let mut conv = Conversion {
        tables: schema.1.clone(),
        rows: Vec::new(),
        joins: Vec::new(),
        unplaced: Vec::new(),
        pending: Vec::new(),
    };
    for (name, root) in read_members(drp)? {
        if root.get("DbId").is_some() {
            element(&mut conv, &root, None);
        } else {
            conv.unplaced.push((name, "a document without an object at its root".into()));
        }
    }
    let mut values: Vec<((String, String, String), Vec<(i64, String)>)> = Vec::new();
    for (table, rid, prop, index, child) in std::mem::take(&mut conv.pending) {
        match conv.table_of_id(&child) {
            None => match values.iter_mut().find(|(k, _)| *k == (table.clone(), rid.clone(), prop.clone())) {
                Some((_, l)) => l.push((index, child)),
                None => values.push(((table, rid, prop), vec![(index, child)])),
            },
            Some(other) => {
                let mut pair = [table.clone(), other];
                pair.sort();
                let row = super::rows::row(vec![
                    ("DbOwner", Value::Text(rid)),
                    ("DbAssociate", Value::Text(child)),
                    ("DbPropertyName", Value::Text(prop)),
                    ("DbIndex", Value::Integer(index)),
                ]);
                conv.join(pair.join("_"), row);
            }
        }
    }
    for ((table, rid, prop), mut listed) in values {
        if conv.has_col(&table, &prop) {
            listed.sort();
            let text = format!("{{{}}}", listed.into_iter().map(|(_, v)| v).collect::<Vec<_>>().join(","));
            if let Some((_, r)) = conv.table_rows(&table).iter_mut().find(|(k, _)| *k == rid) {
                r.insert(prop, Value::Text(text));
            }
        } else {
            conv.unplaced.push((format!("{table}.{prop}"), "a vector of values with no column".into()));
        }
    }
    owners(&mut conv);
    Ok((conv, schema))
}

/// A table or column name as SQLite takes it inside double quotes.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn write(conv: &mut Conversion, schema: &Schema, target: &Path) -> SResult<()> {
    let (statements, _tables, page, encoding, _version, carried) = schema;
    let conn = Connection::open(target)?;
    let result = (|| -> SResult<()> {
        conn.execute_batch(&format!(
            "PRAGMA page_size = {page}; PRAGMA encoding = '{}'; PRAGMA journal_mode = DELETE;",
            encoding.replace('\'', "")
        ))?;
        conn.execute_batch("BEGIN")?;
        for (kind, _name, sql) in statements {
            if kind == "table" {
                conn.execute(sql, [])?;
            }
        }
        for (table, list) in carried {
            for row in list {
                let marks = vec!["?"; row.len()].join(",");
                conn.execute(
                    &format!("INSERT INTO {} VALUES ({marks})", quoted(table)),
                    rusqlite::params_from_iter(row),
                )?;
            }
        }
        for (table, list) in &conv.rows {
            for (_, row) in list {
                let names: Vec<&String> = row.keys().collect();
                conn.execute(
                    &format!(
                        "INSERT INTO {} ({}) VALUES ({})",
                        quoted(table),
                        names.iter().map(|n| quoted(n)).collect::<Vec<_>>().join(","),
                        vec!["?"; names.len()].join(",")
                    ),
                    rusqlite::params_from_iter(names.iter().map(|n| &row[*n])),
                )?;
            }
        }
        for (table, list) in &conv.joins {
            if conv.cols(table).is_none() {
                conv.unplaced.push((table.clone(), "no such join table in the schema".into()));
                continue;
            }
            for row in list {
                conn.execute(
                    &format!(
                        "INSERT INTO {} (DbOwner, DbAssociate, DbPropertyName, DbIndex) VALUES (?,?,?,?)",
                        quoted(table)
                    ),
                    rusqlite::params![row["DbOwner"], row["DbAssociate"], row["DbPropertyName"], row["DbIndex"]],
                )?;
            }
        }
        for (kind, _name, sql) in statements {
            if kind == "index" || kind == "trigger" {
                conn.execute(sql, [])?;
            }
        }
        conn.execute_batch("COMMIT")?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = conn.execute_batch("ROLLBACK");
        return Err(e);
    }
    if super::writer::integrity(&conn)? != ["ok"] {
        return Err(SaveError::resolve("The project made from the .drp fails SQLite's integrity check."));
    }
    Ok(())
}

/// Write `target` (a `Project.db`) from the `.drp` at `drp` with `donor`'s layout.
pub fn make_seed(drp: &Path, donor: &Path, target: &Path, report: &mut Report, allow_unproven: bool) -> SResult<()> {
    if !allow_unproven {
        report.add(
            OPT_IN,
            "A project opened from a .drp is first turned into a library project; that conversion is not proven exact \
             (a Resolve export changes a few values on the way out). Allow unproven changes to save it",
            None,
            Some("unproven"),
        );
        return Err(SaveError::write(
            "Saving a project opened from a .drp needs “Allow unproven changes”: the .drp is turned into a library \
             project first, and that conversion is not proven exact.",
        ));
    }
    let (mut conv, schema) = convert(drp, donor)?;
    let version = schema.4;
    let versions: std::collections::BTreeSet<String> = conv
        .rows
        .iter()
        .find(|(n, _)| n == "SM_Project")
        .map(|(_, r)| r.iter().map(|(_, row)| super::rows::pystr(super::rows::get(row, "ProjectVersion"))).collect())
        .unwrap_or_default();
    if versions != std::collections::BTreeSet::from([version.to_string()]) {
        return Err(SaveError::write(format!(
            "The .drp is of another project version ({:?}) than this library's Resolve ({version}); open it in Resolve 21 \
             and export it again.",
            versions
        )));
    }
    write(&mut conv, &schema, target)?;
    let objects: usize = conv.rows.iter().map(|(_, r)| r.len()).sum();
    report.add(
        OPT_IN,
        "Seed made from the .drp (converted into a library project; not proven exact; you allowed it)",
        Some(format!("{objects} objects")),
        Some("unproven"),
    );
    if !conv.unplaced.is_empty() {
        report.add(
            OPT_IN,
            "Parts of the .drp the conversion could not place (left out of the new project)",
            Some(conv.unplaced.iter().take(20).map(|(w, y)| format!("{w} ({y})")).collect::<Vec<_>>().join("; ")),
            Some("unproven"),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_with_a_double_quote_is_written_as_the_name_it_is() {
        let dir = std::env::temp_dir().join(format!("splice-drp-quote-{}", super::super::uuid4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("Project.db");
        let (table, column, joined) = ("odd\"table", "odd\"column", "odd\"join");
        let statements = vec![
            (
                "table".to_string(),
                table.to_string(),
                "CREATE TABLE \"odd\"\"table\" (\"odd\"\"column\" TEXT)".to_string(),
            ),
            (
                "table".to_string(),
                joined.to_string(),
                "CREATE TABLE \"odd\"\"join\" (DbOwner TEXT, DbAssociate TEXT, DbPropertyName TEXT, DbIndex INTEGER)"
                    .to_string(),
            ),
        ];
        let join_columns: Columns = JOIN_COLUMNS.iter().map(|c| (c.to_string(), String::new(), None)).collect();
        let tables = vec![
            (table.to_string(), vec![(column.to_string(), "TEXT".to_string(), None)]),
            (joined.to_string(), join_columns),
        ];
        let schema: Schema = (
            statements,
            tables.clone(),
            4096,
            "UTF-8".into(),
            17,
            vec![(table.to_string(), vec![vec![Value::Text("kept".into())]])],
        );
        let mut row = Row::new();
        row.insert(column.to_string(), Value::Text("written".into()));
        let join: Row = JOIN_COLUMNS
            .iter()
            .map(|c| (c.to_string(), if *c == "DbIndex" { Value::Integer(0) } else { Value::Text("x".into()) }))
            .collect();
        let mut conv = Conversion {
            tables,
            rows: vec![(table.to_string(), vec![("r".into(), row)])],
            joins: vec![(joined.to_string(), vec![join])],
            unplaced: Vec::new(),
            pending: Vec::new(),
        };
        write(&mut conv, &schema, &target).unwrap();
        let conn = Connection::open(&target).unwrap();
        let held: Vec<String> = conn
            .prepare("SELECT \"odd\"\"column\" FROM \"odd\"\"table\" ORDER BY 1")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(held, ["kept", "written"]);
        let joins: i64 = conn.query_row("SELECT COUNT(*) FROM \"odd\"\"join\"", [], |r| r.get(0)).unwrap();
        assert_eq!(joins, 1);
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
