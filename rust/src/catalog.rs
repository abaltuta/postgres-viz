use crate::analysis::{self, ViewAnalysis};
use crate::snapshot::borrowed::{Node, decode_catalog};
use crate::wire::{
    Record,
    value::{JsonValue, Kind},
};
use postgres::fallible_iterator::FallibleIterator;
use postgres::types::ToSql;
use postgres::{Error, IsolationLevel};
use serde_json::{Value, json};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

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

    fn complete(mut self, edges: Vec<Value>, proofs: Vec<Value>) -> Node<'static> {
        self.snapshot.array_mut("relationships").extend(
            edges
                .into_iter()
                .map(|edge| Node::from_value(edge, Some(Record::Relationship))),
        );
        self.snapshot.array_mut("evidence").extend(
            proofs
                .into_iter()
                .map(|proof| Node::from_value(proof, Some(Record::Evidence))),
        );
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

impl Capture {
    pub fn inventory<'a>(&'a self, category: &'a str) -> impl Iterator<Item = &'a Value> {
        self.metadata
            .iter()
            .filter(move |(kind, _)| kind == category)
            .map(|(_, row)| row)
            .chain(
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
            // the inventory. Keep small view-only sets and set-returning
            // routines with string bodies on a single catalog query.
            "EXISTS (SELECT FROM trg WHERE tgqual IS NOT NULL)
             OR EXISTS (SELECT FROM policies)
             OR EXISTS (SELECT FROM idx)
             OR EXISTS (SELECT FROM cons WHERE contype='x')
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
        ViewAnalysis::Projected(edges, proofs, _) => Some((edges, proofs)),
        ViewAnalysis::NeedsResolver => None,
    };
    if let Some((edges, proofs)) = projected {
        return Ok(Scan::Compact(capture.complete(edges, proofs)));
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
        .query_one(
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
    let identity: Option<String> = match probe.query_one(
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
    let mut stream = tx
        .query_raw(query, params)
        .map_err(stage("cannot query PostgreSQL catalogs"))?;
    while let Some(row) = stream
        .next()
        .map_err(stage("cannot read catalog snapshot"))?
    {
        rows.add_json(row.get(0), row.get(1))?;
    }
    Ok(rows)
}

#[derive(Default)]
struct Rows {
    objects: Vec<Value>,
    structure: Structure,
    definitions: Vec<Value>,
    metadata: Vec<(String, Value)>,
    deferred: DeferredMetadata,
    inventory_deferred: bool,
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
        self.columns.sort_by(|a, b| {
            field(a, "objectId")
                .cmp(field(b, "objectId"))
                .then_with(|| a["position"].as_i64().cmp(&b["position"].as_i64()))
        });
        fn edge_order(edge: &impl JsonValue) -> (&str, i64) {
            (
                edge["constraintId"]
                    .as_str()
                    .unwrap_or_else(|| field(edge, "id")),
                edge["position"].as_i64().unwrap_or(0),
            )
        }
        self.edges.sort_by(|a, b| edge_order(a).cmp(&edge_order(b)));
    }
}

fn field<'a>(row: &'a impl JsonValue, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

impl Rows {
    fn add_json(&mut self, category: &str, data: &str) -> Result<(), String> {
        let record = match category {
            "column" => Some(Record::CatalogColumn),
            "edge" => Some(Record::Relationship),
            _ => None,
        };
        if let Some(record) = record {
            return match &mut self.structure {
                Structure::Compact(rows) => rows.add(
                    record,
                    decode_catalog(data, record).map_err(|_| "invalid PostgreSQL catalog JSON")?,
                ),
                Structure::Full(rows) => rows.add(
                    record,
                    serde_json::from_str(data).map_err(|_| "invalid PostgreSQL catalog JSON")?,
                ),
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

    fn add(&mut self, category: &str, mut value: Value) -> Result<(), String> {
        if match category {
            "object" => matches!(field(&value, "kind"), "index" | "policy" | "trigger"),
            "routine" => matches!(field(&value, "language"), "sql" | "plpgsql"),
            "constraint_index" => true,
            _ => false,
        } {
            self.require_full();
        }
        match category {
            "object" => {
                let obj = value.as_object_mut().ok_or("invalid catalog object")?;
                if let Some(Value::String(sql)) = obj.remove("sql")
                    && !sql.is_empty()
                {
                    self.definitions
                        .push(json!({"ownerId": obj["id"], "sql": sql}));
                }
                for optional in ["parentId", "detail"] {
                    if obj
                        .get(optional)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .is_empty()
                    {
                        obj.remove(optional);
                    }
                }
                self.objects.push(value);
            }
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
                self.objects.push(
                    json!({"id": value["id"], "schema":value["schema"], "name":name,
                                         "kind":kind, "detail":detail}),
                );
                if let Some(sql) = ["definition", "body"]
                    .iter()
                    .map(|k| field(&value, k))
                    .find(|sql| !sql.is_empty())
                {
                    self.definitions
                        .push(json!({"ownerId": value["id"], "sql":sql}));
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
        snapshot["objects"] = Value::Array(self.objects);
        snapshot["definitions"] = Value::Array(self.definitions);
        match self.structure {
            Structure::Compact(mut rows) => {
                rows.sort();
                let mut snapshot = Node::from_value(snapshot, Some(Record::Snapshot));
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
    fn compact_catalog_rows_preserve_wire_fields_and_fallback_type() {
        let mut rows = Rows::default();
        rows.add(
            "object",
            json!({"id":"r1","schema":"s","name":"tbl","kind":"table"}),
        )
        .unwrap();
        rows.add(
            "object",
            json!({"id":"k1","schema":"s","name":"fk","kind":"constraint","parentId":"r1"}),
        )
        .unwrap();
        rows.add_json("column", r#"{"typeOID":"23","position":2,"name":"x\u2028","type":"integer","objectId":"r1","id":"c1_2"}"#).unwrap();
        rows.add_json("edge", r#"{"target":"c1_2","source":"c1_2","id":"fk:1:0","provenance":"catalog","kind":"fk","position":1,"constraintId":"k1"}"#).unwrap();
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
        assert!(matches!(views, ViewAnalysis::Projected(_, _, _)));
        assert!(!capture.has_inventory("scalar_builtin_function"));

        let (capture, views) = capture_temp_views(8, "SELECT DISTINCT 1 AS n");
        assert!(matches!(views, ViewAnalysis::NeedsResolver));
        assert!(capture.has_inventory("pinned_set_function"));
        assert!(capture.has_inventory("scalar_builtin_function"));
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
    fn capture_preserves_analysis_data_and_strips_private_fields() {
        let mut rows = Rows::default();
        rows.add(
            "object",
            json!({"id":"r2","schema":"s","name":"v","kind":"view",
            "parentId":null,"detail":null,"sql":"SELECT 1"}),
        )
        .unwrap();
        rows.add_json(
            "column",
            r#"{"id":"c2_1","objectId":"r2","name":"n","position":1,"type":"integer","typeOID":"23"}"#,
        )
        .unwrap();
        let routine = json!({"id":"f9","schema":"s","name":"f","args":"",
            "language":"sql","returns":"integer","kind":"f","definition":null,"body":"SELECT 2"});
        rows.add("routine", routine.clone()).unwrap();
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
