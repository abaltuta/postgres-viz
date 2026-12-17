#[cfg(test)]
#[path = "snapshot/tests.rs"]
mod tests;
use crate::wire::{
    self, Record,
    value::{JsonValue, Kind},
};
use borrowed::{Node, SnapshotContent};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};

#[path = "snapshot/borrowed.rs"]
mod borrowed;
#[path = "snapshot/diff.rs"]
mod diff;
#[path = "snapshot/impact.rs"]
mod impact;
#[path = "snapshot/query.rs"]
mod query;
#[path = "snapshot/selectors.rs"]
mod selectors;

pub use diff::diff;
pub use impact::ImpactOptions;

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
    for (key, value) in record.fields_with_values(row) {
        let Some(v) = value else {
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

pub fn validate(s: &Value) -> Check {
    validate_snapshot(s)
}

fn validate_snapshot<V: JsonValue>(s: &V) -> Check {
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
    enum Identifier<'a> {
        Object,
        Relation,
        Constraint(&'a str),
        Column(&'a str),
        Relationship(&'a str),
        Evidence,
    }
    impl Identifier<'_> {
        fn is_object(&self) -> bool {
            matches!(self, Self::Object | Self::Relation | Self::Constraint(_))
        }

        fn is_endpoint(&self) -> bool {
            self.is_object() || matches!(self, Self::Column(_))
        }
    }
    let mut ids = HashMap::with_capacity(
        objects_rows.len() + column_rows.len() + relationship_rows.len() + evidence_rows.len(),
    );
    for o in objects_rows {
        let id = field(o, "id");
        let kind = field(o, "kind");
        let entry = match kind {
            "table" | "foreign" | "view" | "matview" => Identifier::Relation,
            "constraint" => Identifier::Constraint(field(o, "parentId")),
            _ => Identifier::Object,
        };
        if id.is_empty() || ids.insert(id, entry).is_some() || !OBJECT_KINDS.contains(&kind) {
            return Err(format!("invalid object {}", wire::json_string(id)));
        }
    }
    for o in objects_rows {
        if let Some(parent) = o["parentId"].as_str()
            && (!matches!(ids.get(parent), Some(Identifier::Relation))
                || !matches!(
                    field(o, "kind"),
                    "index" | "constraint" | "trigger" | "policy"
                ))
        {
            return Err(format!(
                "invalid parent for {}",
                wire::json_string(field(o, "id"))
            ));
        }
    }
    let mut previous = ("", 0);
    let mut positions: Option<HashSet<(&str, i64)>> = None;
    for (index, c) in column_rows.iter().enumerate() {
        let id = field(c, "id");
        let owner = field(c, "objectId");
        let pos = number(&c["position"]).unwrap();
        if id.is_empty()
            || ids.insert(id, Identifier::Column(owner)).is_some()
            || !matches!(ids.get(owner), Some(Identifier::Relation))
            || pos < 1
        {
            return Err(format!("invalid column {}", wire::json_string(id)));
        }
        let position = (owner, pos);
        let unique = match &mut positions {
            Some(seen) => seen.insert(position),
            None if position > previous => {
                previous = position;
                true
            }
            None if position == previous => false,
            None => {
                // Captures order columns by owner and position. Seed the set at the first inversion.
                let mut seen = HashSet::with_capacity(column_rows.len());
                seen.extend(
                    column_rows[..index]
                        .iter()
                        .map(|row| (field(row, "objectId"), number(&row["position"]).unwrap())),
                );
                positions.insert(seen).insert(position)
            }
        };
        if !unique {
            return Err(format!("invalid column {}", wire::json_string(id)));
        }
    }
    let origin = |r: &V| matches!(field(r, "provenance"), "catalog" | "parsed" | "fallback");
    let mut fks: HashMap<&str, (&str, HashSet<i64>)> = HashMap::new();
    for r in relationship_rows {
        let id = field(r, "id");
        let (source, target, kind) = (field(r, "source"), field(r, "target"), field(r, "kind"));
        if id.is_empty()
            || ids.insert(id, Identifier::Relationship(source)).is_some()
            || !ids.get(source).is_some_and(Identifier::is_endpoint)
            || !ids.get(target).is_some_and(Identifier::is_endpoint)
            || !origin(r)
            || !EDGE_KINDS.contains(&kind)
        {
            return Err(format!("invalid relationship {}", wire::json_string(id)));
        }
        if kind == "fk" {
            let constraint = field(r, "constraintId");
            let (
                Some(Identifier::Constraint(parent)),
                Some(Identifier::Column(a)),
                Some(Identifier::Column(b)),
            ) = (ids.get(constraint), ids.get(source), ids.get(target))
            else {
                return Err(format!("invalid foreign key {}", wire::json_string(id)));
            };
            let pos = number(&r["position"]).unwrap_or(0);
            let (first, seen) = fks
                .entry(constraint)
                .or_insert_with(|| (*b, HashSet::new()));
            if parent != a || pos < 1 {
                return Err(format!("invalid foreign key {}", wire::json_string(id)));
            }
            if first != b || !seen.insert(pos) {
                return Err(format!(
                    "invalid foreign key mapping {}",
                    wire::json_string(constraint)
                ));
            }
        }
    }
    for (constraint, (_, seen)) in fks {
        if seen.iter().any(|&p| p > seen.len() as i64) {
            return Err(format!("missing foreign key position on {constraint}"));
        }
    }
    let mut lengths = HashMap::with_capacity(definition_rows.len());
    for d in definition_rows {
        let owner = field(d, "ownerId");
        if !ids.get(owner).is_some_and(Identifier::is_object)
            || lengths
                .insert(owner, field(d, "sql").encode_utf16().count() as i64)
                .is_some()
        {
            return Err(format!("invalid definition {}", wire::json_string(owner)));
        }
    }
    for e in evidence_rows {
        let id = field(e, "id");
        let owner = field(e, "ownerId");
        let len = lengths.get(owner);
        if id.is_empty()
            || ids.insert(id, Identifier::Evidence).is_some()
            || len.is_none()
            || !matches!(
                ids.get(field(e, "relationshipId")),
                Some(Identifier::Relationship(source)) if *source == owner
            )
            || !origin(e)
        {
            return Err(format!("invalid evidence {}", wire::json_string(id)));
        }
        match (number(&e["start"]), number(&e["end"])) {
            (None, None) => (),
            (Some(a), Some(b)) if 0 <= a && a <= b && b <= *len.unwrap() => (),
            _ => {
                return Err(format!(
                    "invalid evidence range on {}",
                    wire::json_string(field(e, "id"))
                ));
            }
        }
    }
    for d in rows(&s["diagnostics"], "unresolved") {
        if !ids
            .get(field(d, "ownerId"))
            .is_some_and(Identifier::is_object)
        {
            return Err("invalid diagnostic owner".into());
        }
        for id in rows(d, "candidateIds").iter().map(|v| v.as_str().unwrap()) {
            if !ids.get(id).is_some_and(Identifier::is_endpoint) {
                return Err(format!(
                    "unknown diagnostic candidate {}",
                    wire::json_string(id)
                ));
            }
        }
    }
    Ok(())
}

fn read_validated(bytes: &[u8], content: SnapshotContent) -> Result<Node<'_>, String> {
    let mut snapshot = borrowed::decode(bytes, content)
        .map_err(|error| format!("invalid snapshot JSON: {error}"))?;
    validate_snapshot(&snapshot)?;
    snapshot.normalize_procedures();
    Ok(snapshot)
}

pub fn validate_for_open(bytes: &[u8]) -> Result<(), String> {
    read_validated(bytes, SnapshotContent::Full).map(|_| ())
}

pub fn read(bytes: &[u8]) -> Result<Value, String> {
    Ok(read_validated(bytes, SnapshotContent::Full)?.to_value())
}

fn procedure_ids<'a>(s: &'a Node<'_>) -> HashSet<&'a str> {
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

pub struct Query<'a>(Node<'a>, &'a std::path::Path);

impl Query<'_> {
    pub fn find(&self, term: &str) -> Result<String, String> {
        query::find(&self.0, term)
    }

    pub fn refs(
        &self,
        selector: &str,
        column: bool,
        direction: &str,
        depth: usize,
        json_output: bool,
    ) -> Result<String, String> {
        query::refs(
            &self.0,
            self.1,
            selector,
            column,
            direction,
            depth,
            json_output,
        )
    }

    pub fn impact(
        &self,
        selector: &str,
        column: bool,
        direction: &str,
        depth: Option<usize>,
        json_output: bool,
        options: ImpactOptions<'_>,
    ) -> Result<String, String> {
        impact::impact(
            &self.0,
            self.1,
            (selector, column),
            direction,
            depth,
            json_output,
            options,
        )
    }
}

pub fn read_query<'a>(bytes: &'a [u8], worker: &'a std::path::Path) -> Result<Query<'a>, String> {
    Ok(Query(read_validated(bytes, SnapshotContent::Full)?, worker))
}

pub struct Structure<'a>(Node<'a>);

impl Structure<'_> {
    pub fn write(&self, writer: impl Write) -> io::Result<()> {
        wire::write_snapshot(writer, &self.0)
    }
}

pub fn read_structure(bytes: &[u8]) -> Result<Structure<'_>, String> {
    let mut snapshot = read_validated(bytes, SnapshotContent::Structure)?;
    snapshot.redact();
    Ok(Structure(snapshot))
}
