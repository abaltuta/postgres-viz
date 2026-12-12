use crate::analysis::{self, ViewAnalysis};
use crate::snapshot::borrowed::{
    Node, catalog_row_fields, decode_catalog, decode_catalog_objects, decode_catalog_rows,
};
use crate::wire::{
    Record,
    value::{JsonValue, Kind},
};
use postgres::fallible_iterator::FallibleIterator;
use postgres::types::{ToSql, Type};
use postgres::{Error, IsolationLevel};
use serde::Deserialize;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

mod connection;

const CATALOG_SQL: &str = include_str!("catalog/catalog.sql");
const CONNECT_ERROR: &str =
    "cannot connect to PostgreSQL; check DATABASE_URL and server availability";

pub struct CaptureData<S> {
    pub snapshot: S,
    pub metadata: Vec<(String, Value)>,
    pub deferred: DeferredMetadata,
    pub version: i32,
}

pub type Capture = CaptureData<Value>;
type CompactCapture = CaptureData<Node<'static>>;

pub enum Scan {
    Compact(Node<'static>),
    Full(Value),
}

enum Captured {
    Compact(CompactCapture),
    Full(Capture),
}

impl Captured {
    fn prepare(&self) -> ViewAnalysis {
        match self {
            Self::Compact(capture) => analysis::prepare(capture),
            Self::Full(capture) => analysis::prepare(capture),
        }
    }

    fn set_deferred(&mut self, deferred: DeferredMetadata) {
        match self {
            Self::Compact(capture) => capture.deferred = deferred,
            Self::Full(capture) => capture.deferred = deferred,
        }
    }

    #[cfg(test)]
    fn materialize(self) -> Capture {
        match self {
            Self::Compact(capture) => capture.materialize(),
            Self::Full(capture) => capture,
        }
    }

    #[cfg(test)]
    fn has_inventory(&self, category: &str) -> bool {
        match self {
            Self::Compact(capture) => capture.has_inventory(category),
            Self::Full(capture) => capture.has_inventory(category),
        }
    }
}

impl CompactCapture {
    fn materialize(self) -> Capture {
        Capture {
            snapshot: self.snapshot.into_value(),
            metadata: self.metadata,
            deferred: self.deferred,
            version: self.version,
        }
    }

    fn complete(
        mut self,
        edges: impl Iterator<Item = Node<'static>>,
        proofs: impl Iterator<Item = Node<'static>>,
    ) -> Node<'static> {
        self.snapshot.array_mut("relationships").extend(edges);
        self.snapshot.array_mut("evidence").extend(proofs);
        let missing = analysis::missing_evidence(&self.snapshot);
        self.snapshot.array_mut("evidence").extend(
            missing
                .into_iter()
                .map(|proof| Node::from_value(proof, Some(Record::Evidence))),
        );
        self.snapshot
    }
}

#[derive(Default)]
pub struct DeferredMetadata {
    groups: HashMap<&'static str, DeferredGroup>,
}

#[derive(Default)]
struct DeferredGroup {
    json: String,
    rows: OnceCell<Vec<Value>>,
}

impl DeferredGroup {
    fn decode(&self) -> Vec<Value> {
        // These bounded records come from jsonb_build_object in the catalog SQL.
        serde_json::Deserializer::from_str(&self.json)
            .into_iter()
            .map(|row| row.expect("valid catalog JSON"))
            .collect()
    }

    fn rows(&self) -> &[Value] {
        self.rows.get_or_init(|| self.decode())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CallType<'a> {
    #[serde(borrow)]
    pub name: Cow<'a, str>,
    #[serde(borrow)]
    pub schema: Cow<'a, str>,
    #[serde(borrow)]
    pub oid: Cow<'a, str>,
    pub visible: bool,
    pub string_type: bool,
    pub cast_target: bool,
}

impl Capture {
    pub(crate) fn deferred_call_types(&self) -> impl Iterator<Item = CallType<'_>> {
        self.deferred
            .groups
            .get("call_type")
            .into_iter()
            .flat_map(|group| serde_json::Deserializer::from_str(&group.json).into_iter())
            .map(|row| row.expect("valid catalog JSON"))
    }

    pub(crate) fn metadata_rows<'a>(
        &'a self,
        category: &'a str,
    ) -> impl Iterator<Item = &'a Value> {
        self.metadata
            .iter()
            .filter(move |(kind, _)| kind == category)
            .map(|(_, row)| row)
    }

    pub fn inventory<'a>(&'a self, category: &'a str) -> impl Iterator<Item = &'a Value> {
        self.metadata_rows(category).chain(
            self.deferred
                .groups
                .get(category)
                .into_iter()
                .flat_map(DeferredGroup::rows),
        )
    }

    pub fn column_types(&self) -> impl Iterator<Item = (&str, &str)> {
        self.metadata
            .iter()
            .filter(|(kind, _)| kind == "column")
            .map(|(_, column)| (field(column, "id"), field(column, "typeOID")))
            .chain(
                self.snapshot["columns"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|column| {
                        Some((field(column, "id"), column.get("typeOID")?.as_str()?))
                    }),
            )
    }

    pub fn strip_column_types(&mut self) {
        for column in self.snapshot["columns"].as_array_mut().unwrap() {
            column.as_object_mut().unwrap().remove("typeOID");
        }
    }
}

impl<S> CaptureData<S> {
    pub fn has_inventory(&self, category: &str) -> bool {
        self.deferred.groups.contains_key(category)
            || self.metadata.iter().any(|(kind, _)| kind == category)
    }
}

fn filters(include: &[String], exclude: &[String]) -> (Option<Vec<String>>, Vec<String>) {
    let mut seen = HashSet::new();
    let [include, exclude] = [include, exclude].map(|values| -> Vec<String> {
        values
            .iter()
            .filter(|v| !v.is_empty() && seen.insert(v.as_str()))
            .cloned()
            .collect()
    });
    ((!include.is_empty()).then_some(include), exclude)
}

fn catalog_query(version: i32, inventory_only: bool) -> String {
    let sql = if inventory_only {
        let (prefix, _) = CATALOG_SQL
            .split_once("/*ANALYSIS_INVENTORY_END*/")
            .unwrap();
        format!("{prefix} SELECT category,data::text FROM analysis_inventory")
    } else {
        CATALOG_SQL.to_owned()
    };
    sql.replace(
        "/*NATIVE_ANALYSIS_METADATA*/true",
        if inventory_only {
            "true"
        } else {
            // Subsets admitted by the fast view and routine analyzers can skip
            // the inventory. Keep DISTINCT ON views, small view-only sets, and
            // set-returning routines with string bodies on a single catalog query.
            "EXISTS (SELECT FROM trg WHERE tgqual IS NOT NULL)
             OR EXISTS (SELECT FROM policies)
             OR EXISTS (SELECT FROM idx WHERE pg_catalog.strpos(sql, '.*') > 0)
             OR EXISTS (SELECT FROM cons WHERE contype='x')
             OR EXISTS (SELECT FROM view_sql WHERE ltrim(sql) LIKE 'SELECT DISTINCT ON %')
             OR EXISTS (SELECT FROM procs WHERE lanname IN ('sql','plpgsql') AND proretset AND NOT has_body)
             OR (NOT EXISTS (SELECT FROM procs WHERE lanname IN ('sql','plpgsql'))
                 AND (SELECT count(*) FROM (SELECT 1 FROM rels WHERE relkind IN ('v','m') LIMIT 8) views) BETWEEN 1 AND 7)"
        },
    )
    .replace(
        "/*NATIVE_DEFERRED_METADATA*/EXISTS (SELECT FROM rels WHERE relkind IN ('v','m'))",
        "(EXISTS (SELECT FROM rels WHERE relkind IN ('v','m'))
          OR EXISTS (SELECT FROM procs WHERE lanname IN ('sql','plpgsql')))",
    )
    .replace(
        "/*SQL_BODY*/",
        if version >= 140000 {
            "p.prosqlbody"
        } else {
            "NULL::pg_node_tree"
        },
    )
    .replace(
        "/*SEARCH_PATH_EXTRA_SPACE*/",
        if version >= 170000 { r"\013" } else { "" },
    )
}

// Connection errors can contain the connection string. Only report the stage
// and the server's SQLSTATE/severity, never its original diagnostic.
fn stage(name: &'static str) -> impl FnOnce(Error) -> String {
    move |err| match err.as_db_error() {
        Some(db) => format!(
            "{name}: PostgreSQL error {} ({})",
            db.code().code(),
            db.severity()
        ),
        None => name.to_owned(),
    }
}

pub fn scan(
    conn: &str,
    include: &[String],
    exclude: &[String],
    include_fk: bool,
) -> Result<Scan, String> {
    let settings = connection::settings(conn)?;
    let db = connection::connect(&settings)?;
    let (capture, views) = capture(db, include, exclude, include_fk)?;
    let capture = match capture {
        Captured::Full(capture) => return analysis::analyze(capture, views).map(Scan::Full),
        Captured::Compact(capture) => capture,
    };
    let projected = match views {
        ViewAnalysis::Pending => analysis::project_views(&capture),
        ViewAnalysis::Projected(records, _) => Some(records),
        ViewAnalysis::NeedsResolver => None,
    };
    if let Some((edges, proofs)) = projected {
        return Ok(Scan::Compact(
            capture.complete(edges.into_nodes(), proofs.into_nodes()),
        ));
    }
    analysis::analyze(capture.materialize(), ViewAnalysis::NeedsResolver).map(Scan::Full)
}

fn capture(
    mut db: postgres::Client,
    include: &[String],
    exclude: &[String],
    include_fk: bool,
) -> Result<(Captured, ViewAnalysis), String> {
    let (include, exclude) = filters(include, exclude);
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .map_err(stage("cannot start catalog snapshot"))?;
    tx.batch_execute("SET LOCAL jit = off")
        .map_err(stage("cannot configure catalog snapshot"))?;
    let info = tx
        .query_typed_one(
            "SELECT current_database()::text, current_setting('server_version_num')::int,
                to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
            &[],
        )
        .map_err(stage("cannot read database metadata"))?;
    let database: &str = info.get(0);
    let version = info.get(1);
    let timestamp: &str = info.get(2);
    // Roles without pg_control_system access can still capture the catalog.
    let mut probe = tx
        .transaction()
        .map_err(stage("cannot start database identity probe"))?;
    let identity: Option<String> = match probe.query_typed_one(
        "SELECT pg_catalog.encode(pg_catalog.sha256(pg_catalog.convert_to(
            ctl.system_identifier::text || ':' || db.oid::text, 'UTF8')), 'hex')
         FROM pg_catalog.pg_control_system() ctl CROSS JOIN pg_catalog.pg_database db
         WHERE db.datname = pg_catalog.current_database()",
        &[],
    ) {
        Ok(row) => {
            probe
                .commit()
                .map_err(stage("cannot complete database identity probe"))?;
            Some(row.get(0))
        }
        Err(_) => {
            probe
                .rollback()
                .map_err(stage("cannot recover database identity probe"))?;
            None
        }
    };
    let params: [&(dyn ToSql + Sync); 3] = [&include, &exclude, &include_fk];
    let rows = read_catalog(&mut tx, &catalog_query(version, false), params)?;
    let inventory_deferred = rows.inventory_deferred;
    let mut capture = rows.finish(database, timestamp, identity, &include, &exclude, version);
    let views = if inventory_deferred {
        let prepared = capture.prepare();
        if prepared.needs_inventory() {
            // The full resolver needs the inventory from the same snapshot.
            capture.set_deferred(
                read_catalog(&mut tx, &catalog_query(version, true), params)?.deferred,
            );
        }
        prepared
    } else {
        ViewAnalysis::Pending
    };
    tx.commit()
        .map_err(stage("cannot complete catalog snapshot"))?;
    Ok((capture, views))
}

fn read_catalog(
    tx: &mut postgres::Transaction<'_>,
    query: &str,
    params: [&(dyn ToSql + Sync); 3],
) -> Result<Rows, String> {
    let mut rows = Rows::default();
    let mut chunk = CatalogChunk::default();
    let mut stream = tx
        .query_typed_raw(
            query,
            params
                .into_iter()
                .zip([Type::TEXT_ARRAY, Type::TEXT_ARRAY, Type::BOOL]),
        )
        .map_err(stage("cannot query PostgreSQL catalogs"))?;
    loop {
        let next = stream.next();
        let Ok(Some(row)) = next else {
            chunk.flush(&mut rows)?;
            let _ = next.map_err(stage("cannot read catalog snapshot"))?;
            break;
        };
        let category = row.get(0);
        let data = row.get(1);
        rows.add_stream_row(&mut chunk, category, data)?;
    }
    Ok(rows)
}

#[derive(Default)]
struct CatalogChunk {
    text: String,
    pending: Vec<(Record, Range<usize>)>,
}

impl CatalogChunk {
    const LIMIT: usize = 64 * 1024;

    fn push_batch(&mut self, rows: &mut Rows, record: Record, data: &str) -> Result<(), String> {
        if data.len() > Self::LIMIT {
            for row in data.split('\n') {
                self.push(rows, record, row)?;
            }
        } else {
            self.flush(rows)?;
            let backing = Rc::from(data);
            let ranges = data.split('\n').scan(0, |start, row| {
                let end = *start + row.len();
                let range = *start..end;
                *start = end + 1;
                Some(range)
            });
            rows.add_catalog_group(record, &backing, ranges)?;
        }
        Ok(())
    }

    fn push(&mut self, rows: &mut Rows, record: Record, data: &str) -> Result<(), String> {
        if data.len() > Self::LIMIT - self.text.len() {
            self.flush(rows)?;
        }
        if data.len() > Self::LIMIT {
            return rows.add_catalog_group(record, &Rc::from(data), std::iter::once(0..data.len()));
        }
        let start = self.text.len();
        self.text.push_str(data);
        self.pending.push((record, start..self.text.len()));
        Ok(())
    }

    fn flush(&mut self, rows: &mut Rows) -> Result<(), String> {
        if !self.pending.is_empty() {
            let backing = Rc::from(self.text.as_str());
            for group in self
                .pending
                .chunk_by(|(record, _), (next, _)| record == next)
            {
                rows.add_catalog_group(
                    group[0].0,
                    &backing,
                    group.iter().map(|(_, range)| range.clone()),
                )?;
            }
            self.pending.clear();
            self.text.clear();
        }
        Ok(())
    }
}

#[derive(Default)]
struct Rows {
    objects: Vec<Node<'static>>,
    structure: Structure,
    definitions: Vec<Node<'static>>,
    metadata: Vec<(String, Value)>,
    deferred: DeferredMetadata,
    inventory_deferred: bool,
}

impl Collections<Value> {
    fn add_catalog(&mut self, record: Record, data: &str) -> Result<(), String> {
        let value = serde_json::from_str(data).map_err(|_| "invalid PostgreSQL catalog JSON")?;
        let value = if let Value::Array(values) = value {
            let fields = catalog_row_fields(record);
            if fields.len() != values.len() {
                return Err("invalid PostgreSQL catalog JSON".into());
            }
            Value::Object(
                fields
                    .iter()
                    .map(|&field| field.to_owned())
                    .zip(values)
                    .collect(),
            )
        } else {
            value
        };
        self.add(record, value)
    }
}

enum Structure {
    Compact(Collections<Node<'static>>),
    Full(Collections<Value>),
}

impl Default for Structure {
    fn default() -> Self {
        Self::Compact(Collections {
            columns: Vec::new(),
            edges: Vec::new(),
        })
    }
}

struct Collections<V> {
    columns: Vec<V>,
    edges: Vec<V>,
}

impl Collections<Node<'static>> {
    fn add_catalog_rows(
        &mut self,
        record: Record,
        backing: &Rc<str>,
        ranges: impl Iterator<Item = Range<usize>> + Clone,
    ) -> Result<(), String> {
        if let Ok(rows) = decode_catalog_rows(backing, record, ranges.clone()) {
            for row in rows {
                self.add(record, row)?;
            }
        } else {
            for range in ranges {
                self.add_catalog(record, backing, range)?;
            }
        }
        Ok(())
    }

    fn add_catalog(
        &mut self,
        record: Record,
        backing: &Rc<str>,
        range: Range<usize>,
    ) -> Result<(), String> {
        let value = decode_catalog(backing, range, record)
            .map_err(|_| "invalid PostgreSQL catalog JSON")?;
        self.add(record, value)
    }
}

impl<V: JsonValue> Collections<V> {
    fn add(&mut self, record: Record, value: V) -> Result<(), String> {
        if record == Record::CatalogColumn {
            if !matches!(value.kind(), Kind::Object) {
                return Err("invalid catalog column".into());
            }
            if value.get("typeOID").is_none() {
                return Err("missing catalog column type".into());
            }
            self.columns.push(value);
        } else {
            self.edges.push(value);
        }
        Ok(())
    }

    fn reserve(&mut self, category: &str, count: usize) {
        if category == "edge_count" {
            self.edges.reserve(count);
        } else {
            self.columns.reserve(count);
        }
    }

    fn sort(&mut self) {
        sort_catalog_rows(&mut self.columns, |row| {
            (field(row, "objectId"), row["position"].as_i64())
        });
        fn edge_order(edge: &impl JsonValue) -> (&str, i64) {
            (
                edge["constraintId"]
                    .as_str()
                    .unwrap_or_else(|| field(edge, "id")),
                edge["position"].as_i64().unwrap_or(0),
            )
        }
        sort_catalog_rows(&mut self.edges, edge_order);
    }
}

fn sort_catalog_rows<V, P: Ord>(rows: &mut [V], key: impl Fn(&V) -> (&str, P)) {
    if rows.len() < 2 {
        return;
    }
    let mut order: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| (key(row), index))
        .collect();
    order.sort_unstable();
    let mut order: Vec<_> = order.into_iter().map(|(_, index)| index).collect();
    // Follow each cycle in the permutation and mark its sorted slots.
    for start in 0..order.len() {
        let mut current = start;
        while order[current] != start {
            let next = order[current];
            rows.swap(current, next);
            order[current] = current;
            current = next;
        }
        order[current] = current;
    }
}

fn field<'a>(row: &'a impl JsonValue, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

fn structural_record(category: &str) -> Option<Record> {
    match category {
        "column" => Some(Record::CatalogColumn),
        "edge" => Some(Record::Relationship),
        _ => None,
    }
}

impl Rows {
    fn add_catalog_group(
        &mut self,
        record: Record,
        backing: &Rc<str>,
        ranges: impl Iterator<Item = Range<usize>> + Clone,
    ) -> Result<(), String> {
        if record == Record::CatalogObject {
            let (objects, definitions) = decode_catalog_objects(backing, ranges)?;
            // Definitions follow their object rows, omitting objects without SQL.
            let mut definitions = definitions.peekable();
            for object in objects {
                let definition =
                    definitions.next_if(|row| field(row, "ownerId") == field(&object, "id"));
                if match field(&object, "kind") {
                    // Match the index shortcut in predicates::Catalog::definition.
                    "index" => definition
                        .as_ref()
                        .is_some_and(|row| field(row, "sql").contains(".*")),
                    "policy" | "trigger" => true,
                    _ => false,
                } {
                    self.require_full();
                }
                self.objects.push(object);
                self.definitions.extend(definition);
            }
            return Ok(());
        }
        match &mut self.structure {
            Structure::Compact(rows) => rows.add_catalog_rows(record, backing, ranges),
            Structure::Full(rows) => {
                for range in ranges {
                    rows.add_catalog(record, &backing[range])?;
                }
                Ok(())
            }
        }
    }

    fn add_stream_row(
        &mut self,
        chunk: &mut CatalogChunk,
        category: &str,
        data: &str,
    ) -> Result<(), String> {
        if let Some(category) = category.strip_suffix("_batch")
            && let Some(record) = structural_record(category)
        {
            return match &mut self.structure {
                Structure::Compact(_) => chunk.push_batch(self, record, data),
                Structure::Full(rows) => {
                    for row in data.split('\n') {
                        rows.add_catalog(record, row)?;
                    }
                    Ok(())
                }
            };
        }
        if category == "object" {
            return chunk.push(self, Record::CatalogObject, data);
        }
        if let (Structure::Compact(_), Some(record)) =
            (&self.structure, structural_record(category))
        {
            return chunk.push(self, record, data);
        }
        chunk.flush(self)?;
        self.add_json(category, data)
    }

    fn add_json(&mut self, category: &str, data: &str) -> Result<(), String> {
        if let Some(record) = structural_record(category) {
            return match &mut self.structure {
                Structure::Compact(rows) => {
                    rows.add_catalog(record, &Rc::from(data), 0..data.len())
                }
                Structure::Full(rows) => rows.add_catalog(record, data),
            };
        }
        let cold = match category {
            "catalog_overload" => "catalog_overload",
            "call_type" => "call_type",
            "explicit_cast" => "explicit_cast",
            "type_shape" => "type_shape",
            "inherited_row_type" => "inherited_row_type",
            "implicit_row_cast" => "implicit_row_cast",
            "pinned_set_function" => "pinned_set_function",
            "scalar_builtin_function" => "scalar_builtin_function",
            "view_inventory_deferred" => {
                self.inventory_deferred = true;
                return Ok(());
            }
            _ => {
                let value =
                    serde_json::from_str(data).map_err(|_| "invalid PostgreSQL catalog JSON")?;
                return self.add(category, value);
            }
        };
        let group = self.deferred.groups.entry(cold).or_default();
        group.json.push_str(data);
        group.json.push('\n');
        Ok(())
    }

    fn require_full(&mut self) {
        let Structure::Compact(rows) = &mut self.structure else {
            return;
        };
        fn materialize(rows: Vec<Node<'static>>) -> Vec<Value> {
            let mut values = Vec::with_capacity(rows.capacity());
            values.extend(rows.into_iter().map(Node::into_value));
            values
        }
        self.structure = Structure::Full(Collections {
            columns: materialize(std::mem::take(&mut rows.columns)),
            edges: materialize(std::mem::take(&mut rows.edges)),
        });
    }

    fn add(&mut self, category: &str, value: Value) -> Result<(), String> {
        if match category {
            "routine" => matches!(field(&value, "language"), "sql" | "plpgsql"),
            "constraint_index" => true,
            _ => false,
        } {
            self.require_full();
        }
        match category {
            "edge_count" | "column_count" => {
                if let Some(n @ 1..=1_048_576) = value.as_u64() {
                    match &mut self.structure {
                        Structure::Compact(rows) => rows.reserve(category, n as usize),
                        Structure::Full(rows) => rows.reserve(category, n as usize),
                    }
                }
            }
            "routine" => {
                let language = field(&value, "language");
                let (kind, detail) = if field(&value, "kind") == "p" {
                    ("procedure", language.to_owned())
                } else {
                    (
                        "function",
                        format!("{language} returns {}", field(&value, "returns")),
                    )
                };
                let name = format!("{}({})", field(&value, "name"), field(&value, "args"));
                self.objects.push(Node::from_value(
                    json!({"id": value["id"], "schema":value["schema"], "name":name,
                                         "kind":kind, "detail":detail}),
                    Some(Record::Object),
                ));
                if let Some(sql) = ["definition", "body"]
                    .iter()
                    .map(|k| field(&value, k))
                    .find(|sql| !sql.is_empty())
                {
                    self.definitions.push(Node::from_value(
                        json!({"ownerId": value["id"], "sql":sql}),
                        Some(Record::Definition),
                    ));
                }
                self.metadata.push((category.to_owned(), value));
            }
            _ => self.metadata.push((category.to_owned(), value)),
        }
        Ok(())
    }

    fn finish(
        mut self,
        database: &str,
        timestamp: &str,
        identity: Option<String>,
        include: &Option<Vec<String>>,
        exclude: &[String],
        version: i32,
    ) -> Captured {
        self.objects
            .sort_by(|a, b| field(a, "id").cmp(field(b, "id")));
        self.definitions
            .sort_by(|a, b| field(a, "ownerId").cmp(field(b, "ownerId")));
        let mut snapshot = json!({
            "format": "postgres-viz", "version": 1, "capturedAt": timestamp, "database": database,
            "schemas":{"include":include,"exclude":exclude}, "evidence":[],
            "diagnostics":{"warnings":[],"unresolved":[]}
        });
        if let Some(id) = identity {
            snapshot["databaseIdentity"] = Value::String(id);
        }
        match self.structure {
            Structure::Compact(mut rows) => {
                rows.sort();
                let mut snapshot = Node::from_value(snapshot, Some(Record::Snapshot));
                *snapshot.slot("objects") = Some(Node::Array(self.objects));
                *snapshot.slot("definitions") = Some(Node::Array(self.definitions));
                *snapshot.slot("columns") = Some(Node::Array(rows.columns));
                *snapshot.slot("relationships") = Some(Node::Array(rows.edges));
                Captured::Compact(CompactCapture {
                    snapshot,
                    metadata: self.metadata,
                    deferred: self.deferred,
                    version,
                })
            }
            Structure::Full(mut rows) => {
                rows.sort();
                snapshot["objects"] = Node::Array(self.objects).into_value();
                snapshot["definitions"] = Node::Array(self.definitions).into_value();
                snapshot["columns"] = Value::Array(rows.columns);
                snapshot["relationships"] = Value::Array(rows.edges);
                Captured::Full(Capture {
                    snapshot,
                    metadata: self.metadata,
                    deferred: self.deferred,
                    version,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compact_catalog_chunk_shares_backing_and_keeps_row_boundaries() {
        let mut rows = Rows::default();
        let mut chunk = CatalogChunk::default();
        chunk
            .push(
                &mut rows,
                Record::CatalogColumn,
                r#"{"typeOID":"23","id":"c1_1"}"#,
            )
            .unwrap();
        chunk
            .push(
                &mut rows,
                Record::CatalogColumn,
                r#"{"typeOID":"23","id":"c1_2"}"#,
            )
            .unwrap();
        chunk
            .push(&mut rows, Record::Relationship, r#"{"id":"c1_1|c2_1"}"#)
            .unwrap();
        chunk.flush(&mut rows).unwrap();
        let Structure::Compact(compact) = &rows.structure else {
            panic!("expected compact catalog rows");
        };
        let (Node::SharedObject(_, first_fields, _), Node::SharedObject(_, second_fields, _)) =
            (&compact.columns[0], &compact.columns[1])
        else {
            panic!("expected columns to share field storage");
        };
        assert!(Rc::ptr_eq(first_fields, second_fields));
        let column_id = &compact.columns[0]["id"];
        let edge_id = &compact.edges[0]["id"];
        let (Node::CatalogString(column_data, ..), Node::CatalogString(edge_data, ..)) =
            (column_id, edge_id)
        else {
            panic!("expected strings backed by the catalog chunk");
        };
        assert!(Rc::ptr_eq(column_data, edge_data));
        assert_eq!(column_id.as_str(), Some("c1_1"));
        assert_eq!(edge_id.as_str(), Some("c1_1|c2_1"));
    }

    #[test]
    fn catalog_batches_keep_compact_and_full_row_boundaries() {
        let mut rows = Rows::default();
        let mut chunk = CatalogChunk::default();
        rows.add_stream_row(
            &mut chunk,
            "column_batch",
            r#"["c1_1","r1","first","integer",1,"23"]
["c1_2","r1","first\nsecond","text",2,"25"]"#,
        )
        .unwrap();
        rows.add_stream_row(
            &mut chunk,
            "edge_batch",
            r#"["c1_1|c1_2","c1_1","c1_2","reads","catalog"]"#,
        )
        .unwrap();
        let Structure::Compact(compact) = &rows.structure else {
            panic!("expected compact catalog rows");
        };
        assert_eq!(compact.columns.len(), 2);
        let (Node::SharedObject(_, first_fields, _), Node::SharedObject(_, second_fields, _)) =
            (&compact.columns[0], &compact.columns[1])
        else {
            panic!("expected columns to share field storage");
        };
        assert!(Rc::ptr_eq(first_fields, second_fields));
        assert_eq!(compact.columns[1]["name"].as_str(), Some("first\nsecond"));
        let (Node::CatalogString(first, ..), Node::CatalogString(second, ..)) =
            (&compact.columns[0]["id"], &compact.columns[1]["id"])
        else {
            panic!("expected strings backed by the catalog batch");
        };
        assert!(Rc::ptr_eq(first, second));
        assert_eq!(compact.columns[1]["typeOID"].as_str(), Some("25"));
        assert_eq!(compact.edges[0]["source"].as_str(), Some("c1_1"));
        assert_eq!(compact.edges[0]["kind"].as_str(), Some("reads"));
        assert!(compact.edges[0].get("position").is_none());

        rows.require_full();
        rows.add_stream_row(
            &mut chunk,
            "column_batch",
            r#"{"typeOID":"23","id":"c2_1"}
["c2_2","r2","third\nfourth","text",2,"25"]"#,
        )
        .unwrap();
        rows.add_stream_row(
            &mut chunk,
            "edge_batch",
            r#"["c1_2|c2_2","c1_2","c2_2","reads","catalog"]"#,
        )
        .unwrap();
        let Structure::Full(full) = &rows.structure else {
            panic!("expected full catalog rows");
        };
        assert_eq!(full.columns.len(), 4);
        assert_eq!(
            full.columns[3],
            json!({"id":"c2_2","objectId":"r2","name":"third\nfourth","type":"text","position":2,"typeOID":"25"})
        );
        assert_eq!(
            full.edges[1],
            json!({"id":"c1_2|c2_2","source":"c1_2","target":"c2_2","kind":"reads","provenance":"catalog"})
        );
    }

    #[test]
    fn deferred_call_types_borrow_plain_strings_and_decode_escapes() {
        let mut rows = Rows::default();
        for row in [
            r#"{"oid":"23","name":"int4","schema":"pg_catalog","visible":true,"stringType":false,"castTarget":true}"#,
            r#"{"oid":"42","name":"quote\"type","schema":"test\u2028schema","visible":false,"stringType":true,"castTarget":false}"#,
        ] {
            rows.add_json("call_type", row).unwrap();
        }
        let capture = rows
            .finish("db", "stamp", None, &None, &[], 160000)
            .materialize();
        let types: Vec<_> = capture.deferred_call_types().collect();
        assert_eq!(types.len(), 2);
        assert!(matches!(types[0].name, std::borrow::Cow::Borrowed("int4")));
        assert!(matches!(types[0].oid, std::borrow::Cow::Borrowed("23")));
        assert!(matches!(types[1].name, std::borrow::Cow::Owned(_)));
        assert_eq!(types[1].name, "quote\"type");
        assert_eq!(types[1].schema, "test\u{2028}schema");
        assert!(!types[1].visible && types[1].string_type && !types[1].cast_target);
        assert!(capture.deferred.groups["call_type"].rows.get().is_none());
    }

    #[test]
    fn stream_objects_keep_definitions_and_share_storage_until_materialized() {
        let mut rows = Rows::default();
        let mut chunk = CatalogChunk::default();
        for data in [
            r#"{"id":"r2","schema":"s","name":"v\u2028","kind":"view","sql":"SELECT 1","parentId":"","detail":false}"#,
            r#"{"id":"r1","schema":"s","name":"t","kind":"table","sql":{},"parentId":[],"detail":{"nested":true}}"#,
            r#"{"id":"k1","schema":"s","name":"check_t","kind":"constraint","sql":"","parentId":"r1","detail":"CHECK (n > 0)"}"#,
            r#"{"id":"r3","schema":"s","name":"second_v","kind":"view","sql":"SELECT 2"}"#,
        ] {
            rows.add_stream_row(&mut chunk, "object", data).unwrap();
        }
        chunk.flush(&mut rows).unwrap();
        let Captured::Compact(capture) = rows.finish("db", "stamp", None, &None, &[], 160000)
        else {
            panic!("expected compact catalog rows");
        };
        let objects = capture.snapshot["objects"].as_array().unwrap();
        let definitions = capture.snapshot["definitions"].as_array().unwrap();
        let (Node::CatalogString(first, ..), Node::CatalogString(second, ..)) =
            (&objects[0]["id"], &definitions[1]["sql"])
        else {
            panic!("expected object and definition strings backed by the catalog chunk");
        };
        assert!(Rc::ptr_eq(first, second));
        let snapshot = capture.materialize().snapshot;
        assert_eq!(
            snapshot["objects"],
            json!([
                {"id":"k1","schema":"s","name":"check_t","kind":"constraint","parentId":"r1","detail":"CHECK (n > 0)"},
                {"id":"r1","schema":"s","name":"t","kind":"table"},
                {"id":"r2","schema":"s","name":"v\u{2028}","kind":"view"},
                {"id":"r3","schema":"s","name":"second_v","kind":"view"}
            ])
        );
        assert_eq!(
            snapshot["definitions"],
            json!([{"ownerId":"r2","sql":"SELECT 1"},{"ownerId":"r3","sql":"SELECT 2"}])
        );
    }

    #[test]
    fn index_catalog_requires_full_only_for_whole_row_syntax() {
        for (index_sql, full) in [
            ("CREATE INDEX i ON t (a)", false),
            ("CREATE INDEX i ON t ((a + 1)) WHERE b > 0", false),
            ("CREATE INDEX i ON t (hash_record(t.*))", true),
            ("CREATE INDEX i ON t (a) WHERE hash_record(t.*) > 0", true),
            ("CREATE INDEX \"i.*\" ON t (a)", true),
        ] {
            let mut rows = Rows::default();
            let mut chunk = CatalogChunk::default();
            for object in [
                json!({"id":"r2","kind":"view","sql":"SELECT '.*'"}),
                json!({"id":"r1","kind":"table"}),
                json!({"id":"i1","kind":"index","parentId":"r1","sql":index_sql}),
            ] {
                rows.add_stream_row(&mut chunk, "object", &object.to_string())
                    .unwrap();
            }
            chunk.flush(&mut rows).unwrap();
            let capture = rows.finish("db", "stamp", None, &None, &[], 160000);
            assert_eq!(matches!(capture, Captured::Full(_)), full, "{index_sql}");
            let snapshot = capture.materialize().snapshot;
            assert_eq!(snapshot["objects"][0]["id"], "i1");
            assert_eq!(
                snapshot["definitions"],
                json!([{"ownerId":"i1","sql":index_sql},{"ownerId":"r2","sql":"SELECT '.*'"}])
            );
        }
    }

    #[test]
    fn compact_catalog_rows_preserve_wire_fields_and_fallback_type() {
        let mut rows = Rows::default();
        let mut chunk = CatalogChunk::default();
        rows.add_stream_row(
            &mut chunk,
            "object",
            r#"{"id":"r1","schema":"s","name":"tbl","kind":"table"}"#,
        )
        .unwrap();
        rows.add_stream_row(
            &mut chunk,
            "object",
            r#"{"id":"k1","schema":"s","name":"fk","kind":"constraint","parentId":"r1"}"#,
        )
        .unwrap();
        rows.add_stream_row(&mut chunk, "column", r#"{"typeOID":"23","position":2,"name":"x\u2028","type":"integer","objectId":"r1","id":"c1_2"}"#).unwrap();
        rows.add_stream_row(&mut chunk, "edge", r#"{"target":"c1_2","source":"c1_2","id":"fk:1:0","provenance":"catalog","kind":"fk","position":1,"constraintId":"k1"}"#).unwrap();
        chunk.flush(&mut rows).unwrap();
        let Captured::Compact(capture) =
            rows.finish("db", "2026-01-01T00:00:00Z", None, &None, &[], 160000)
        else {
            panic!("expected compact catalog rows");
        };
        crate::snapshot::validate(&capture.snapshot).unwrap();
        let output = crate::wire::marshal_snapshot(&capture.snapshot);
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains(r#""columns":[{"id":"c1_2","objectId":"r1","name":"x\u2028","type":"integer","position":2}]"#));
        assert!(output.contains(r#""relationships":[{"id":"fk:1:0","source":"c1_2","target":"c1_2","kind":"fk","provenance":"catalog","constraintId":"k1","position":1}]"#));
        assert_eq!(
            capture.materialize().snapshot["columns"][0]["typeOID"],
            "23"
        );
    }

    fn capture_temp_views(count: usize, projection: &str) -> (Captured, ViewAnalysis) {
        let url = std::env::var("DATABASE_URL").unwrap();
        let settings = connection::settings(&url).unwrap();
        let mut db = connection::connect(&settings).unwrap();
        for i in 0..count {
            db.batch_execute(&format!(
                "CREATE TEMP VIEW inventory_test_{i} AS {projection}"
            ))
            .unwrap();
        }
        let row = db
            .query_one(
                "SELECT nspname::text FROM pg_namespace WHERE oid=pg_my_temp_schema()",
                &[],
            )
            .unwrap();
        let schema: String = row.get(0);
        capture(db, &[schema], &[], true).unwrap()
    }

    #[test]
    #[ignore = "requires a disposable PostgreSQL database"]
    fn view_inventory_is_deferred_for_large_view_sets() {
        let (capture, views) = capture_temp_views(2, "SELECT 1 AS n");
        assert!(matches!(views, ViewAnalysis::Pending));
        assert!(capture.has_inventory("scalar_builtin_function"));

        let (capture, views) = capture_temp_views(8, "SELECT 1 AS n");
        assert!(matches!(views, ViewAnalysis::Projected(_, _)));
        assert!(!capture.has_inventory("scalar_builtin_function"));

        let (capture, views) = capture_temp_views(8, "SELECT DISTINCT 1 AS n");
        assert!(matches!(views, ViewAnalysis::Projected(_, _)));
        assert!(!capture.has_inventory("scalar_builtin_function"));
        assert!(!capture.has_inventory("rowtype_relation"));

        let (capture, views) = capture_temp_views(8, "SELECT DISTINCT ON (1) 1 AS n");
        assert!(matches!(views, ViewAnalysis::Pending));
        assert!(capture.has_inventory("pinned_set_function"));
        assert!(capture.has_inventory("scalar_builtin_function"));
    }

    #[test]
    #[ignore = "requires a disposable PostgreSQL database"]
    fn index_inventory_is_loaded_when_analysis_requires_it() {
        let url = std::env::var("DATABASE_URL").unwrap();
        let settings = connection::settings(&url).unwrap();
        for (index, fallback, full, inventory) in [
            ("ordinary", false, false, false),
            ("\"quoted.*\"", false, true, true),
            ("ordinary", true, false, true),
        ] {
            let mut db = connection::connect(&settings).unwrap();
            db.batch_execute(&format!(
                "CREATE TEMP TABLE indexed (n int);
                 CREATE INDEX {index} ON indexed (n)"
            ))
            .unwrap();
            if fallback {
                for i in 0..8 {
                    db.batch_execute(&format!(
                        "CREATE TEMP VIEW indexed_view_{i} AS SELECT n FROM indexed LIMIT 1"
                    ))
                    .unwrap();
                }
            }
            let row = db
                .query_one(
                    "SELECT nspname::text FROM pg_namespace WHERE oid=pg_my_temp_schema()",
                    &[],
                )
                .unwrap();
            let (capture, views) = capture(db, &[row.get(0)], &[], true).unwrap();
            assert_eq!(matches!(capture, Captured::Full(_)), full);
            assert_eq!(matches!(views, ViewAnalysis::NeedsResolver), fallback);
            assert_eq!(capture.has_inventory("scalar_builtin_function"), inventory);
        }
    }

    #[test]
    #[ignore = "requires a disposable PostgreSQL database"]
    fn routines_load_cold_inventory_only_when_resolution_is_needed() {
        let url = std::env::var("DATABASE_URL").unwrap();
        let settings = connection::settings(&url).unwrap();
        for (return_type, body, needs_inventory, eager) in [
            ("int", "SELECT $1", false, false),
            ("int", "SELECT abs($1)", true, false),
            ("SETOF int", "SELECT $1", true, true),
        ] {
            let mut db = connection::connect(&settings).unwrap();
            db.batch_execute(&format!(
                "CREATE TEMP VIEW inventory_test AS SELECT 1 AS n;
                 CREATE FUNCTION pg_temp.inventory_test(int) RETURNS {return_type} LANGUAGE sql AS '{body}'"
            ))
            .unwrap();
            let row = db
                .query_one(
                    "SELECT nspname::text FROM pg_namespace WHERE oid=pg_my_temp_schema()",
                    &[],
                )
                .unwrap();
            let schema: String = row.get(0);
            let (capture, analysis) = capture(db, &[schema], &[], true).unwrap();
            assert!(matches!(capture, Captured::Full(_)));
            assert_eq!(matches!(analysis, ViewAnalysis::Pending), eager);
            assert!(capture.has_inventory("routine"));
            assert_eq!(
                capture.has_inventory("scalar_builtin_function"),
                needs_inventory
            );
        }
    }

    #[test]
    fn filters_keep_first_spelling_and_include_wins() {
        let names = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let (include, exclude) = filters(
            &names(&["", "sales", "Sales", "sales"]),
            &names(&["archive", "sales", "", "archive"]),
        );
        assert_eq!(include, Some(names(&["sales", "Sales"])));
        assert_eq!(exclude, names(&["archive"]));
        assert_eq!(filters(&[], &[]), (None, vec![]));
    }

    #[test]
    fn catalog_sort_preserves_the_input_order_for_ties() {
        let mut rows = [("b", 2, 0), ("a", 1, 1), ("b", 1, 2), ("a", 1, 3)];
        sort_catalog_rows(&mut rows, |&(owner, position, _)| (owner, position));
        assert_eq!(rows, [("a", 1, 1), ("a", 1, 3), ("b", 1, 2), ("b", 2, 0)]);
    }

    #[test]
    fn capture_preserves_analysis_data_and_strips_private_fields() {
        let mut rows = Rows::default();
        let mut chunk = CatalogChunk::default();
        rows.add_stream_row(
            &mut chunk,
            "object",
            r#"{"id":"r2","schema":"s","name":"v","kind":"view",
            "parentId":null,"detail":null,"sql":"SELECT 1"}"#,
        )
        .unwrap();
        rows.add_stream_row(
            &mut chunk,
            "column",
            r#"{"id":"c2_1","objectId":"r2","name":"n","position":1,"type":"integer","typeOID":"23"}"#,
        )
        .unwrap();
        let routine = json!({"id":"f9","schema":"s","name":"f","args":"",
            "language":"sql","returns":"integer","kind":"f","definition":null,"body":"SELECT 2"});
        rows.add_stream_row(&mut chunk, "routine", &routine.to_string())
            .unwrap();
        rows.add_json(
            "edge",
            r#"{"id":"fk:1:2","constraintId":"fk:1","position":2}"#,
        )
        .unwrap();
        rows.add_json(
            "edge",
            r#"{"id":"fk:1:1","constraintId":"fk:1","position":1}"#,
        )
        .unwrap();
        let mut result = rows
            .finish("db", "stamp", None, &None, &[], 160000)
            .materialize();
        assert_eq!(
            result.snapshot["objects"][0],
            json!({"id":"f9","schema":"s","name":"f()",
            "kind":"function","detail":"sql returns integer"})
        );
        assert_eq!(
            result.snapshot["objects"][1],
            json!({"id":"r2","schema":"s","name":"v","kind":"view"})
        );
        assert_eq!(result.column_types().collect::<Vec<_>>(), [("c2_1", "23")]);
        result.strip_column_types();
        assert!(result.snapshot["columns"][0].get("typeOID").is_none());
        assert_eq!(
            result.snapshot["definitions"][0],
            json!({"ownerId":"f9","sql":"SELECT 2"})
        );
        assert_eq!(result.snapshot["relationships"][0]["position"], 1);
        assert_eq!(result.metadata, vec![("routine".into(), routine)]);
    }
}
