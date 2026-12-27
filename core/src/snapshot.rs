#[cfg(test)]
mod tests;
use crate::wire::{
    self, Record,
    value::{JsonValue, Kind},
};
use borrowed::Node;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};

mod borrowed;
mod diff;
mod impact;
mod query;
mod review;
mod selectors;

pub use diff::diff;
pub use impact::ImpactOptions;
pub const MAX_MIGRATION_BYTES: usize = 1024 * 1024;

type Check = Result<(), String>;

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

const UNKNOWN_DIAGNOSTICS: &str =
    "Diagnostic coverage is unknown. Redacted snapshots omit warnings and unresolved references.";

// Version 1 has no redaction flag. Look for data that redaction removes.
fn diagnostics_known(s: &Node<'_>) -> bool {
    s.get("databaseIdentity").is_some()
        || !rows(s, "definitions").is_empty()
        || !rows(s, "evidence").is_empty()
        || !rows(&s["diagnostics"], "warnings").is_empty()
        || !rows(&s["diagnostics"], "unresolved").is_empty()
        || rows(s, "objects")
            .iter()
            .any(|o| !field(o, "detail").is_empty())
}

fn group_rows<'a>(rows: &'a [Node<'a>], key: &str) -> HashMap<&'a str, Vec<&'a Node<'a>>> {
    let mut groups: HashMap<_, Vec<_>> = HashMap::new();
    for row in rows {
        groups.entry(field(row, key)).or_default().push(row);
    }
    groups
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
    static FORMAT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?-u)\A\d{4}-\d{2}-\d{2}T(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d",
            r"(?:\.\d+)?(?:Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)\z",
        ))
        .unwrap()
    });
    if !FORMAT.is_match(value) {
        return false;
    }
    let year: u32 = value[..4].parse().unwrap();
    let day: u8 = value[8..10].parse().unwrap();
    let last = match &value[5..7] {
        "01" | "03" | "05" | "07" | "08" | "10" | "12" => 31,
        "04" | "06" | "09" | "11" => 30,
        "02" => {
            28 + u8::from(
                year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)),
            )
        }
        _ => return false,
    };
    (1..=last).contains(&day)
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
            _ => match record.child(key) {
                Some(child @ (Record::Filters | Record::Diagnostics)) => check_row(v, child),
                Some(child) => array(v, |row| check_row(row, child)),
                None => string(v),
            },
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
    enum Identifier<T> {
        Object,
        Relation,
        Constraint(T),
        Column(T),
        Relationship(T),
        Evidence,
    }
    impl<T> Identifier<T> {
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
            "constraint" => Identifier::Constraint(o),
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
            || ids.insert(id, Identifier::Column(c)).is_some()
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
        let duplicate = ids.insert(id, Identifier::Relationship(r)).is_some();
        let source = ids.get(field(r, "source"));
        let target = ids.get(field(r, "target"));
        let kind = field(r, "kind");
        if id.is_empty()
            || duplicate
            || !source.is_some_and(Identifier::is_endpoint)
            || !target.is_some_and(Identifier::is_endpoint)
            || !origin(r)
            || !EDGE_KINDS.contains(&kind)
        {
            return Err(format!("invalid relationship {}", wire::json_string(id)));
        }
        if kind == "fk" {
            let constraint = field(r, "constraintId");
            let (
                Some(Identifier::Constraint(key)),
                Some(Identifier::Column(a)),
                Some(Identifier::Column(b)),
            ) = (ids.get(constraint), source, target)
            else {
                return Err(format!("invalid foreign key {}", wire::json_string(id)));
            };
            let pos = number(&r["position"]).unwrap_or(0);
            if field(*key, "parentId") != field(*a, "objectId") || pos < 1 {
                return Err(format!("invalid foreign key {}", wire::json_string(id)));
            }
            let owner = field(*b, "objectId");
            let (first, seen) = fks.entry(constraint).or_insert((owner, HashSet::new()));
            if *first != owner || !seen.insert(pos) {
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
        let sql = field(d, "sql");
        let units = if sql.is_ascii() {
            sql.len()
        } else {
            sql.encode_utf16().count()
        };
        if !ids.get(owner).is_some_and(Identifier::is_object)
            || lengths.insert(owner, units as i64).is_some()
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
                Some(Identifier::Relationship(r)) if field(*r, "source") == owner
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

fn read_validated(bytes: &[u8]) -> Result<Node<'_>, String> {
    let snapshot =
        borrowed::decode(bytes).map_err(|error| format!("invalid snapshot JSON: {error}"))?;
    validate_snapshot(&snapshot)?;
    Ok(snapshot)
}

pub fn read(bytes: &[u8]) -> Result<Value, String> {
    Ok(read_validated(bytes)?.to_value())
}

pub struct Query<'a> {
    snapshot: Node<'a>,
    worker_path: &'a std::path::Path,
    bytes: &'a [u8],
}

pub struct Reviewer<'a> {
    query: &'a Query<'a>,
    index: std::sync::OnceLock<review::Index<'a>>,
}

impl Reviewer<'_> {
    pub fn review(&self, sql: &str) -> Result<Value, String> {
        review::analyze(self, sql)
    }
}

impl Query<'_> {
    /// Keep one reviewer per loaded snapshot to reuse its index and fingerprint.
    pub fn reviewer(&self) -> Reviewer<'_> {
        Reviewer {
            query: self,
            index: Default::default(),
        }
    }

    /// Review one migration. For repeated calls use [Self::reviewer].
    pub fn review(&self, sql: &str) -> Result<Value, String> {
        self.reviewer().review(sql)
    }

    pub fn find(&self, term: &str) -> Result<String, String> {
        query::find(&self.snapshot, term)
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
            &self.snapshot,
            self.worker_path,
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
            &self.snapshot,
            self.worker_path,
            (selector, column),
            direction,
            depth,
            json_output,
            options,
        )
    }
}

/// Decode and validate once. Only migration SQL and Unicode escape selectors need the worker.
pub fn read_query<'a>(
    bytes: &'a [u8],
    worker_path: &'a std::path::Path,
) -> Result<Query<'a>, String> {
    Ok(Query {
        snapshot: read_validated(bytes)?,
        worker_path,
        bytes,
    })
}

pub struct RedactedSnapshot<'a>(Node<'a>);

impl RedactedSnapshot<'_> {
    pub fn write(&self, writer: impl Write) -> io::Result<()> {
        wire::write_snapshot(writer, &self.0)
    }
}

pub fn redact(bytes: &[u8]) -> Result<RedactedSnapshot<'_>, String> {
    let mut snapshot = read_validated(bytes)?;
    snapshot.redact();
    Ok(RedactedSnapshot(snapshot))
}
