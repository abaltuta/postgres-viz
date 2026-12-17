use crate::analysis::{self, ViewAnalysis};
use crate::wire::Record;
use postgres::fallible_iterator::FallibleIterator;
use postgres::types::{ToSql, Type};
use postgres::{Error, IsolationLevel};
use serde::Deserialize;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

mod connection;

const CATALOG_SQL: &str = include_str!("catalog/catalog.sql");
const CONNECT_ERROR: &str =
    "cannot connect to PostgreSQL; check DATABASE_URL and server availability";

pub struct Capture {
    pub snapshot: Value,
    pub metadata: Vec<(String, Value)>,
    pub deferred: DeferredMetadata,
    pub version: i32,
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

pub fn connect(
    uri: &str,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<postgres::Client, String> {
    connection::connect(&connection::settings(uri, env)?)
}

/// The worker executable must call `parser_worker()` when passed `__native-parser`.
pub fn scan(
    db: postgres::Client,
    include: &[String],
    exclude: &[String],
    include_fk: bool,
    worker: &std::path::Path,
) -> Result<Value, String> {
    let (capture, views) = capture(db, include, exclude, include_fk)?;
    analysis::analyze(capture, views, worker)
}

fn capture(
    mut db: postgres::Client,
    include: &[String],
    exclude: &[String],
    include_fk: bool,
) -> Result<(Capture, ViewAnalysis), String> {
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
        let prepared = analysis::prepare(&capture);
        if prepared.needs_inventory() {
            // The full resolver needs the inventory from the same snapshot.
            capture.deferred =
                read_catalog(&mut tx, &catalog_query(version, true), params)?.deferred;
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
        .query_typed_raw(
            query,
            params
                .into_iter()
                .zip([Type::TEXT_ARRAY, Type::TEXT_ARRAY, Type::BOOL]),
        )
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
    columns: Vec<Value>,
    edges: Vec<Value>,
    definitions: Vec<Value>,
    metadata: Vec<(String, Value)>,
    deferred: DeferredMetadata,
    inventory_deferred: bool,
}

fn catalog_row_fields(record: Record) -> &'static [&'static str] {
    match record {
        Record::Column => &["id", "objectId", "name", "type", "position", "typeOID"],
        Record::Relationship => &record.fields()[..5],
        _ => unreachable!(),
    }
}

impl Rows {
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
        if record == Record::Column {
            if !value.is_object() {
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
        fn edge_order(edge: &Value) -> (&str, i64) {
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

fn field<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

fn structural_record(category: &str) -> Option<Record> {
    match category {
        "column" => Some(Record::Column),
        "edge" => Some(Record::Relationship),
        _ => None,
    }
}

impl Rows {
    fn add_json(&mut self, category: &str, data: &str) -> Result<(), String> {
        if let Some(category) = category.strip_suffix("_batch")
            && let Some(record) = structural_record(category)
        {
            for row in data.split('\n') {
                self.add_catalog(record, row)?;
            }
            return Ok(());
        }
        if let Some(record) = structural_record(category) {
            return self.add_catalog(record, data);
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

    fn add(&mut self, category: &str, mut value: Value) -> Result<(), String> {
        match category {
            "edge_count" | "column_count" => {
                if let Some(n @ 1..=1_048_576) = value.as_u64() {
                    self.reserve(category, n as usize);
                }
            }
            "object" => {
                let object = value.as_object_mut().ok_or("invalid catalog object")?;
                for key in ["parentId", "detail"] {
                    if object
                        .get(key)
                        .and_then(Value::as_str)
                        .is_none_or(str::is_empty)
                    {
                        object.remove(key);
                    }
                }
                if let Some(Value::String(sql)) = object.remove("sql")
                    && !sql.is_empty()
                {
                    self.definitions
                        .push(json!({"ownerId": value["id"], "sql": sql}));
                }
                self.objects.push(value);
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
    ) -> Capture {
        self.sort();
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
        snapshot["columns"] = Value::Array(self.columns);
        snapshot["relationships"] = Value::Array(self.edges);
        Capture {
            snapshot,
            metadata: self.metadata,
            deferred: self.deferred,
            version,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn catalog_batches_keep_row_boundaries() {
        let mut rows = Rows::default();
        rows.add_json(
            "column_batch",
            r#"["c1_1","r1","first","integer",1,"23"]
["c1_2","r1","first\nsecond","text",2,"25"]"#,
        )
        .unwrap();
        rows.add_json(
            "edge_batch",
            r#"["c1_1|c1_2","c1_1","c1_2","reads","catalog"]"#,
        )
        .unwrap();
        assert_eq!(rows.columns[1]["name"], "first\nsecond");
        assert!(rows.edges[0].get("position").is_none());
        rows.add_json(
            "column_batch",
            r#"{"typeOID":"23","id":"c2_1"}
["c2_2","r2","third\nfourth","text",2,"25"]"#,
        )
        .unwrap();
        rows.add_json(
            "edge_batch",
            r#"["c1_2|c2_2","c1_2","c2_2","reads","catalog"]"#,
        )
        .unwrap();
        assert_eq!(rows.columns.len(), 4);
        assert_eq!(
            rows.columns[3],
            json!({"id":"c2_2","objectId":"r2","name":"third\nfourth","type":"text","position":2,"typeOID":"25"})
        );
        assert_eq!(
            rows.edges[1],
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
        let capture = rows.finish("db", "stamp", None, &None, &[], 160000);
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
    fn stream_objects_keep_definitions_and_omit_empty_fields() {
        let mut rows = Rows::default();
        for data in [
            r#"{"id":"r2","schema":"s","name":"v\u2028","kind":"view","sql":"SELECT 1","parentId":"","detail":false}"#,
            r#"{"id":"r1","schema":"s","name":"t","kind":"table","sql":{},"parentId":[],"detail":{"nested":true}}"#,
            r#"{"id":"k1","schema":"s","name":"check_t","kind":"constraint","sql":"","parentId":"r1","detail":"CHECK (n > 0)"}"#,
            r#"{"id":"r3","schema":"s","name":"second_v","kind":"view","sql":"SELECT 2"}"#,
        ] {
            rows.add_json("object", data).unwrap();
        }
        let snapshot = rows
            .finish("db", "stamp", None, &None, &[], 160000)
            .snapshot;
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
    fn simple_catalog_uses_full_capture() {
        let rows = Rows::default();
        let capture: Capture = rows.finish("db", "stamp", None, &None, &[], 160000);
        assert_eq!(capture.snapshot["objects"], json!([]));
    }

    #[test]
    fn catalog_rows_preserve_wire_fields_and_analysis_type() {
        let mut rows = Rows::default();
        rows.add_json(
            "object",
            r#"{"id":"r1","schema":"s","name":"tbl","kind":"table"}"#,
        )
        .unwrap();
        rows.add_json(
            "object",
            r#"{"id":"k1","schema":"s","name":"fk","kind":"constraint","parentId":"r1"}"#,
        )
        .unwrap();
        rows.add_json("column", r#"{"typeOID":"23","position":2,"name":"x\u2028","type":"integer","objectId":"r1","id":"c1_2"}"#).unwrap();
        rows.add_json("edge", r#"{"target":"c1_2","source":"c1_2","id":"fk:1:0","provenance":"catalog","kind":"fk","position":1,"constraintId":"k1"}"#).unwrap();
        let mut capture = rows.finish("db", "2026-01-01T00:00:00Z", None, &None, &[], 160000);
        assert_eq!(capture.snapshot["columns"][0]["typeOID"], "23");
        capture.strip_column_types();
        crate::snapshot::validate(&capture.snapshot).unwrap();
        let output = crate::wire::marshal_snapshot(&capture.snapshot);
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains(r#""columns":[{"id":"c1_2","objectId":"r1","name":"x\u2028","type":"integer","position":2}]"#));
        assert!(output.contains(r#""relationships":[{"id":"fk:1:0","source":"c1_2","target":"c1_2","kind":"fk","provenance":"catalog","constraintId":"k1","position":1}]"#));
    }

    fn capture_temp_views(count: usize, projection: &str) -> (Capture, ViewAnalysis) {
        let url = std::env::var("DATABASE_URL").unwrap();
        let settings = connection::settings(&url, |name| std::env::var_os(name)).unwrap();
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
        let settings = connection::settings(&url, |name| std::env::var_os(name)).unwrap();
        for (index, fallback, inventory) in [
            ("ordinary", false, false),
            ("\"quoted.*\"", false, true),
            ("ordinary", true, true),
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
            assert_eq!(matches!(views, ViewAnalysis::NeedsResolver), fallback);
            assert_eq!(capture.has_inventory("scalar_builtin_function"), inventory);
        }
    }

    #[test]
    #[ignore = "requires a disposable PostgreSQL database"]
    fn routines_load_cold_inventory_only_when_resolution_is_needed() {
        let url = std::env::var("DATABASE_URL").unwrap();
        let settings = connection::settings(&url, |name| std::env::var_os(name)).unwrap();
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
        rows.add_json(
            "object",
            r#"{"id":"r2","schema":"s","name":"v","kind":"view",
            "parentId":null,"detail":null,"sql":"SELECT 1"}"#,
        )
        .unwrap();
        rows.add_json(
            "column",
            r#"{"id":"c2_1","objectId":"r2","name":"n","position":1,"type":"integer","typeOID":"23"}"#,
        )
        .unwrap();
        let routine = json!({"id":"f9","schema":"s","name":"f","args":"",
            "language":"sql","returns":"integer","kind":"f","definition":null,"body":"SELECT 2"});
        rows.add_json("routine", &routine.to_string()).unwrap();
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
        let mut result = rows.finish("db", "stamp", None, &None, &[], 160000);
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
