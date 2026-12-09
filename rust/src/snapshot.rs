#[cfg(test)]
#[path = "snapshot/tests.rs"]
mod tests;
use crate::wire::{
    self, Record,
    value::{JsonValue, Kind},
};
use selectors::quote;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};

#[path = "snapshot/borrowed.rs"]
pub(crate) mod borrowed;
#[path = "snapshot/json.rs"]
mod json;
#[path = "snapshot/query.rs"]
mod query;
#[path = "snapshot/selectors.rs"]
mod selectors;
pub use query::{find, refs};

type Check = Result<(), String>;

const COLLECTIONS: &[(&str, Record)] = &[
    ("objects", Record::Object),
    ("columns", Record::Column),
    ("relationships", Record::Relationship),
    ("definitions", Record::Definition),
    ("evidence", Record::Evidence),
];
const OBJECT_KINDS: &[&str] = &[
    "table",
    "foreign",
    "view",
    "matview",
    "function",
    "procedure",
    "constraint",
    "index",
    "trigger",
    "policy",
];
const EDGE_KINDS: &[&str] = &[
    "selects",
    "reads",
    "inserts",
    "updates",
    "deletes",
    "writes",
    "modifies",
    "calls",
    "executes",
    "update-of",
    "fk",
    "constrains",
    "indexes",
    "default",
    "depends-on",
];

fn rows<'a, V: JsonValue>(s: &'a V, collection: &str) -> &'a [V] {
    s[collection].as_array().unwrap_or_default()
}

fn field<'a>(row: &'a impl JsonValue, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

fn number(value: &impl JsonValue) -> Option<i64> {
    value
        .as_f64()
        .filter(|x| x.fract() == 0.0 && x.abs() <= 9_007_199_254_740_991.0)
        .map(|x| x as i64)
}

fn timestamp(value: &str) -> bool {
    let b = value.as_bytes();
    let digits = |a: usize, n: usize| -> Option<u32> {
        b.get(a..a + n)?.iter().try_fold(0, |v, c| {
            c.is_ascii_digit().then(|| v * 10 + u32::from(c - b'0'))
        })
    };
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return false;
    }
    let (Some(year), Some(month), Some(day)) = (digits(0, 4), digits(5, 2), digits(8, 2)) else {
        return false;
    };
    let last = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            28 + u32::from(
                year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)),
            )
        }
        _ => 0,
    };
    if !(1..=last).contains(&day)
        || digits(11, 2).unwrap_or(24) > 23
        || digits(14, 2).unwrap_or(60) > 59
        || digits(17, 2).unwrap_or(60) > 59
    {
        return false;
    }
    let mut pos = 19;
    if b[pos] == b'.' {
        pos += 1;
        if !b.get(pos).is_some_and(u8::is_ascii_digit) {
            return false;
        }
        while b.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
    }
    &b[pos..] == b"Z"
        || (b.len() == pos + 6
            && matches!(b[pos], b'+' | b'-')
            && b[pos + 3] == b':'
            && digits(pos + 1, 2).unwrap_or(24) < 24
            && digits(pos + 4, 2).unwrap_or(60) < 60)
}

fn string(v: &impl JsonValue) -> Check {
    if v.as_str().is_some() {
        Ok(())
    } else {
        Err("expected a string".into())
    }
}

fn array<V: JsonValue>(v: &V, check: impl Fn(&V) -> Check) -> Check {
    let items = v.as_array().ok_or("expected an array")?;
    for (i, item) in items.iter().enumerate() {
        check(item).map_err(|e| format!("item {i}: {e}"))?;
    }
    Ok(())
}

fn check_row(row: &impl JsonValue, record: Record) -> Check {
    if !matches!(row.kind(), Kind::Object) {
        return Err("expected an object".into());
    }
    for &key in record.fields() {
        let Some(v) = row.get(key) else {
            if matches!(
                key,
                "databaseIdentity"
                    | "parentId"
                    | "detail"
                    | "constraintId"
                    | "start"
                    | "end"
                    | "candidateIds"
            ) || (key == "position" && record == Record::Relationship)
            {
                continue;
            }
            return Err(format!("missing {key}"));
        };
        if matches!(key, "parentId" | "databaseIdentity") && v.as_str() == Some("") {
            return Err(format!("empty {key}"));
        }
        let result = match key {
            "version" | "position" | "start" | "end" => {
                if !matches!(v.kind(), Kind::Number(_)) {
                    Err("expected an integer".into())
                } else if number(v).is_none() {
                    Err("expected a safe integer".into())
                } else {
                    Ok(())
                }
            }
            "include" if v.is_null() => Ok(()),
            "include" | "exclude" | "warnings" | "candidateIds" => array(v, string),
            "schemas" => check_row(v, Record::Filters),
            "diagnostics" => check_row(v, Record::Diagnostics),
            "unresolved" => array(v, |d| check_row(d, Record::Diagnostic)),
            _ if record == Record::Snapshot
                && let Some(&(_, schema)) = COLLECTIONS.iter().find(|(k, _)| *k == key) =>
            {
                array(v, |r| check_row(r, schema))
            }
            _ => string(v),
        };
        result.map_err(|e| format!("{key}: {e}"))?;
    }
    Ok(())
}

pub fn validate<V: JsonValue>(s: &V) -> Check {
    if s["format"].as_str().unwrap_or("").is_empty() && !s["graph"].is_null() {
        return Err("legacy graph-only export lacks SQL evidence; scan again".into());
    }
    check_row(s, Record::Snapshot).map_err(|e| format!("invalid snapshot: {e}"))?;
    if s["format"].as_str() != Some("postgres-viz") {
        return Err("expected postgres-viz snapshot".into());
    }
    if number(&s["version"]) != Some(1) {
        return Err(format!(
            "unsupported snapshot version {}",
            number(&s["version"]).unwrap()
        ));
    }
    if let Some(identity) = s.get("databaseIdentity")
        && !identity.as_str().is_some_and(|v| {
            v.len() == 64
                && v.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
    {
        return Err("invalid database identity".into());
    }
    if !timestamp(field(s, "capturedAt")) {
        return Err("invalid capture timestamp".into());
    }
    let objects_rows = rows(s, "objects");
    let column_rows = rows(s, "columns");
    let relationship_rows = rows(s, "relationships");
    let definition_rows = rows(s, "definitions");
    let evidence_rows = rows(s, "evidence");
    let mut ids = HashSet::with_capacity(
        objects_rows.len() + column_rows.len() + relationship_rows.len() + evidence_rows.len(),
    );
    let mut insert = |id| !str::is_empty(id) && ids.insert(id);
    let mut objects = HashMap::with_capacity(objects_rows.len());
    for o in objects_rows {
        if !insert(field(o, "id")) || !OBJECT_KINDS.contains(&field(o, "kind")) {
            return Err(format!("invalid object {}", quote(field(o, "id"))));
        }
        objects.insert(field(o, "id"), o);
    }
    let relation = |id: &str| {
        objects
            .get(id)
            .is_some_and(|&o| matches!(field(o, "kind"), "table" | "foreign" | "view" | "matview"))
    };
    for o in objects_rows {
        if let Some(parent) = o["parentId"].as_str()
            && (!relation(parent)
                || !matches!(
                    field(o, "kind"),
                    "index" | "constraint" | "trigger" | "policy"
                ))
        {
            return Err(format!("invalid parent for {}", quote(field(o, "id"))));
        }
    }
    let mut cols = HashMap::with_capacity(column_rows.len());
    let mut positions = HashSet::with_capacity(column_rows.len());
    for c in column_rows {
        let owner = field(c, "objectId");
        let pos = number(&c["position"]).unwrap();
        if !insert(field(c, "id")) || !relation(owner) || pos < 1 || !positions.insert((owner, pos))
        {
            return Err(format!("invalid column {}", quote(field(c, "id"))));
        }
        cols.insert(field(c, "id"), owner);
    }
    let endpoint = |id: &str| objects.contains_key(id) || cols.contains_key(id);
    let origin = |r: &V| matches!(field(r, "provenance"), "catalog" | "parsed" | "fallback");
    let mut edges = HashMap::with_capacity(relationship_rows.len());
    let mut fks: HashMap<&str, (&str, HashSet<i64>)> = HashMap::new();
    for r in relationship_rows {
        let (source, target, kind) = (field(r, "source"), field(r, "target"), field(r, "kind"));
        if !insert(field(r, "id"))
            || !endpoint(source)
            || !endpoint(target)
            || !origin(r)
            || !EDGE_KINDS.contains(&kind)
        {
            return Err(format!("invalid relationship {}", quote(field(r, "id"))));
        }
        if kind == "fk" {
            let constraint = field(r, "constraintId");
            let (Some(&o), Some(a), Some(b)) =
                (objects.get(constraint), cols.get(source), cols.get(target))
            else {
                return Err(format!("invalid foreign key {}", quote(field(r, "id"))));
            };
            let pos = number(&r["position"]).unwrap_or(0);
            let (first, seen) = fks
                .entry(constraint)
                .or_insert_with(|| (*b, HashSet::new()));
            if field(o, "kind") != "constraint" || field(o, "parentId") != *a || pos < 1 {
                return Err(format!("invalid foreign key {}", quote(field(r, "id"))));
            }
            if first != b || !seen.insert(pos) {
                return Err(format!("invalid foreign key mapping {}", quote(constraint)));
            }
        }
        edges.insert(field(r, "id"), source);
    }
    for (constraint, (_, seen)) in fks {
        if seen.iter().any(|&p| p > seen.len() as i64) {
            return Err(format!("missing foreign key position on {constraint}"));
        }
    }
    let mut lengths = HashMap::with_capacity(definition_rows.len());
    for d in definition_rows {
        let owner = field(d, "ownerId");
        if !objects.contains_key(owner)
            || lengths
                .insert(owner, field(d, "sql").encode_utf16().count() as i64)
                .is_some()
        {
            return Err(format!("invalid definition {}", quote(owner)));
        }
    }
    for e in evidence_rows {
        let owner = field(e, "ownerId");
        let len = lengths.get(owner);
        if !insert(field(e, "id"))
            || len.is_none()
            || edges.get(field(e, "relationshipId")) != Some(&owner)
            || !origin(e)
        {
            return Err(format!("invalid evidence {}", quote(field(e, "id"))));
        }
        match (number(&e["start"]), number(&e["end"])) {
            (None, None) => (),
            (Some(a), Some(b)) if 0 <= a && a <= b && b <= *len.unwrap() => (),
            _ => {
                return Err(format!(
                    "invalid evidence range on {}",
                    quote(field(e, "id"))
                ));
            }
        }
    }
    for d in rows(&s["diagnostics"], "unresolved") {
        if !objects.contains_key(field(d, "ownerId")) {
            return Err("invalid diagnostic owner".into());
        }
        for id in rows(d, "candidateIds").iter().map(|v| v.as_str().unwrap()) {
            if !endpoint(id) {
                return Err(format!("unknown diagnostic candidate {}", quote(id)));
            }
        }
    }
    Ok(())
}

fn retain(row: &mut Value, fields: &[&str]) {
    row.as_object_mut()
        .unwrap()
        .retain(|k, _| fields.contains(&k.as_str()));
}

fn read_validated(bytes: &[u8]) -> Result<Value, String> {
    let s = json::decode(bytes).map_err(|e| format!("invalid snapshot JSON: {e}"))?;
    validate(&s)?;
    Ok(s)
}

pub fn read(bytes: &[u8]) -> Result<Value, String> {
    let mut s = read_validated(bytes)?;
    retain(
        &mut s,
        &[
            "format",
            "version",
            "database",
            "databaseIdentity",
            "capturedAt",
            "schemas",
            "objects",
            "columns",
            "relationships",
            "definitions",
            "evidence",
            "diagnostics",
        ],
    );
    s["version"] = json!(1);
    retain(&mut s["schemas"], &["include", "exclude"]);
    retain(&mut s["diagnostics"], &["warnings", "unresolved"]);
    for d in s["diagnostics"]["unresolved"].as_array_mut().unwrap() {
        retain(d, Record::Diagnostic.fields());
        if d["candidateIds"].as_array().is_some_and(Vec::is_empty) {
            d.as_object_mut().unwrap().remove("candidateIds");
        }
    }
    for &(collection, record) in COLLECTIONS {
        for r in s[collection].as_array_mut().unwrap() {
            retain(r, record.fields());
            for key in ["position", "start", "end"] {
                if let Some(n) = number(&r[key]) {
                    if n == 0 && collection == "relationships" && key == "position" {
                        r.as_object_mut().unwrap().remove(key);
                    } else {
                        r[key] = json!(n);
                    }
                }
            }
            for key in ["detail", "constraintId"] {
                if r[key] == "" {
                    r.as_object_mut().unwrap().remove(key);
                }
            }
        }
    }
    normalize_procedures(&mut s);
    Ok(s)
}

fn procedure_ids(s: &impl JsonValue) -> HashSet<&str> {
    rows(s, "definitions")
        .iter()
        .filter(|&d| {
            let mut words = field(d, "sql").split_ascii_whitespace();
            let mut next_is =
                |want: &str| words.next().is_some_and(|x| x.eq_ignore_ascii_case(want));
            if !next_is("create") {
                return false;
            }
            let next = words.next().unwrap_or("");
            let keyword = if next.eq_ignore_ascii_case("or")
                && words
                    .next()
                    .is_some_and(|w| w.eq_ignore_ascii_case("replace"))
            {
                words.next().unwrap_or("")
            } else {
                next
            };
            keyword.eq_ignore_ascii_case("procedure")
                && (words.next().is_some()
                    || field(d, "sql").ends_with(|c: char| c.is_ascii_whitespace()))
        })
        .map(|d| field(d, "ownerId"))
        .collect()
}

fn normalize_procedures(s: &mut Value) {
    let mut objects = s["objects"].take();
    let procedures = procedure_ids(s);
    if !procedures.is_empty() {
        for o in objects.as_array_mut().unwrap() {
            if o["kind"] == "function" && procedures.contains(field(o, "id")) {
                o["kind"] = json!("procedure");
            }
        }
    }
    s["objects"] = objects;
}

pub struct Structure<'a>(StructureData<'a>);

enum StructureData<'a> {
    Borrowed(borrowed::Node<'a>),
    Owned(Value),
}

impl Structure<'_> {
    pub fn write(&self, writer: impl Write) -> io::Result<()> {
        match &self.0 {
            StructureData::Borrowed(snapshot) => wire::write_snapshot(writer, snapshot),
            StructureData::Owned(snapshot) => wire::write_snapshot(writer, snapshot),
        }
    }
}

pub fn read_structure(bytes: &[u8]) -> Result<Structure<'_>, String> {
    if let Ok(mut snapshot) = borrowed::decode(bytes)
        && validate(&snapshot).is_ok()
    {
        snapshot.redact();
        return Ok(Structure(StructureData::Borrowed(snapshot)));
    }
    let mut s = read_validated(bytes)?;
    normalize_procedures(&mut s);
    Ok(Structure(StructureData::Owned(structure(s))))
}

fn structure(mut s: Value) -> Value {
    retain(
        &mut s,
        &[
            "format",
            "version",
            "capturedAt",
            "database",
            "schemas",
            "objects",
            "columns",
            "relationships",
            "definitions",
            "evidence",
            "diagnostics",
        ],
    );
    for o in s["objects"].as_array_mut().unwrap() {
        o.as_object_mut().unwrap().remove("detail");
    }
    s["definitions"] = Value::Array(Vec::new());
    s["evidence"] = Value::Array(Vec::new());
    s["diagnostics"]["warnings"] = Value::Array(Vec::new());
    s["diagnostics"]["unresolved"] = Value::Array(Vec::new());
    s
}
